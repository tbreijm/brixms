//! Read-only chase over reopened, disk-backed snapshots.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use brix_canon::Digest;
use brix_kb::world::categorical::chase::{
    admit_read_only_spec, check_read_only_goal, read_only_chase, verify_read_only_log,
    CheckedReadOnlySpec, ReadOnlyBirth, ReadOnlyEqualityCause, ReadOnlyEvent, ReadOnlyFinish,
    ReadOnlyGoal, ReadOnlyIssue, ReadOnlyLog, ReadOnlyOrigin, ReadOnlyResult, ReadOnlySpec,
    ReadOnlyTgd,
};
use brix_kb::world::categorical::{scan_at, Catalogue, PinnedStore};
use brix_kb::world::transition_contract::{
    canonical_json, decode_doc_canonical, doc_digest, doc_digest_of_bytes, doc_ref, encode_doc,
    Atom, Attr, Const, Doc, Id, Limit, Meter, MeterLimits, Null, Pattern, Pin, Ref, ReplayProfile,
    RowKey, Run, Sort, SymRow, Term, Value as SymValue, WireDoc, WireLimits, WorldIds,
};
use brix_kb::world::transition_preview::{AttrType, PathEquation, Relation, Schema};
use brix_kb::world::{RelationDecl, WorldBatch, WorldManifest, WorldSession};
use serde_json::{json, Value};

struct WorldDir(PathBuf);

impl WorldDir {
    fn new() -> Self {
        let parent = std::env::temp_dir();
        let prefix = format!("brix-chase-pins-{}-", std::process::id());
        for suffix in 0.. {
            let path = parent.join(format!("{prefix}{suffix}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create test directory: {err}"),
            }
        }
        unreachable!()
    }
}

impl Drop for WorldDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn limits() -> MeterLimits {
    MeterLimits {
        work: 100_000,
        bytes: 1_000_000,
        firings: 100,
        unions: 100,
        rows: 100,
        nulls: 100,
        depth: 64,
        matches: 100,
        attempts: 100,
    }
}

fn meter() -> Meter {
    Meter::new(limits())
}

fn current_pin(world: &WorldSession) -> Pin {
    Pin {
        manifest_digest: world.manifest().digest(),
        revision_seq: world.current_revision(),
        revision_digest: world.current_revision_digest().unwrap(),
    }
}

fn write_batch(world: &mut WorldSession, key: &str, operation: Value) {
    let batch = WorldBatch::from_json(&json!({
        "schema": "brix.world.batch@1",
        "expected_base_revision": world.current_revision(),
        "idempotency_key": key,
        "operations": [operation]
    }))
    .unwrap();
    world.apply_batch(batch).unwrap();
}

fn key_only_catalogue() -> Catalogue {
    Catalogue::new(Schema {
        relations: ["source", "target"]
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    Relation {
                        key_field: "id".into(),
                        attributes: BTreeMap::new(),
                        arrows: BTreeMap::new(),
                    },
                )
            })
            .collect(),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    })
    .unwrap()
}

fn create_world(root: &Path, catalogue: &Catalogue) -> WorldSession {
    let manifest = WorldManifest::new(
        "chase-pins",
        "genesis",
        catalogue.digest(),
        catalogue
            .schema()
            .relations
            .iter()
            .map(|(name, relation)| {
                RelationDecl::new(
                    name,
                    vec![relation.key_field.clone()],
                    relation
                        .attributes
                        .keys()
                        .chain(relation.arrows.keys())
                        .cloned()
                        .collect(),
                    vec![],
                )
            })
            .collect(),
    );
    WorldSession::create(root, manifest).unwrap()
}

fn reopen_store(root: &Path, catalogue: Catalogue, ids: WorldIds) -> PinnedStore {
    PinnedStore::from_world(catalogue, WorldSession::open_read_only(root).unwrap())
        .with_policy(ids.policy)
}

fn world_ids(world: &WorldSession, catalogue: &Catalogue) -> WorldIds {
    WorldIds {
        schema: catalogue.digest(),
        program: world.manifest().program_digest,
        profile: doc_digest(&ReplayProfile::BETA1).unwrap(),
        policy: Digest::from_bytes([1; 32]),
    }
}

fn key_pattern(relation: &str, key: &str) -> Pattern {
    Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::from([(
            "row".into(),
            Atom {
                relation: relation.into(),
                key: Term::Const(Const::key(relation, key)),
                fields: BTreeMap::new(),
            },
        )]),
        tests: Default::default(),
    }
}

#[test]
fn replay_authenticates_the_expected_disk_pin_even_when_rows_match() {
    let dir = WorldDir::new();
    let root = dir.0.join("world");
    let catalogue = key_only_catalogue();
    let mut world = create_world(&root, &catalogue);
    let ids = world_ids(&world, &catalogue);
    write_batch(
        &mut world,
        "seed",
        json!({"op":"upsert","relation":"source","key":"s","tuple":{"id":"s"}}),
    );
    let origin = current_pin(&world);
    write_batch(
        &mut world,
        "intervening-add",
        json!({"op":"upsert","relation":"source","key":"temp","tuple":{"id":"temp"}}),
    );
    write_batch(
        &mut world,
        "intervening-remove",
        json!({"op":"remove","relation":"source","key":"temp"}),
    );
    let later = current_pin(&world);
    drop(world);

    let head_path = root.join("HEAD");
    let head = fs::read(&head_path).unwrap();
    let store = reopen_store(&root, catalogue.clone(), ids);
    let scan = |pin| {
        let result = scan_at(&store, pin, &ids, &mut meter()).unwrap();
        let Run::Finished(snapshot) = result else {
            panic!("disk fixture failed to read {pin:?}");
        };
        snapshot
    };
    assert_ne!(origin, later);
    assert_eq!(scan(origin).rows(), scan(later).rows());

    let declaration = ReadOnlySpec {
        target: vec![ReadOnlyTgd {
            body: key_pattern("source", "s"),
            head: key_pattern("target", "generated"),
            exists: BTreeMap::new(),
        }],
        equalities: Vec::new(),
        denials: Vec::new(),
    };
    let declaration_bytes = encode_doc(&declaration).unwrap();
    let Run::Finished(spec) = admit_read_only_spec(&catalogue, declaration, &mut meter()).unwrap()
    else {
        panic!("fixture spec admission exhausted");
    };
    let goal = ReadOnlyGoal {
        pin: origin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: spec.digest(),
        },
    };
    let Run::Finished(chased) = read_only_chase(&store, &goal, &spec, &mut meter()).unwrap() else {
        panic!("fixture chase exhausted");
    };
    assert!(matches!(
        chased.log.events.as_slice(),
        [ReadOnlyEvent::Keep { .. }, ReadOnlyEvent::Fire { .. }]
    ));
    assert_eq!(chased.finish, ReadOnlyFinish::Satisfied);
    let bytes = encode_doc(&chased.log).unwrap();
    let log = decode_doc_canonical::<ReadOnlyLog>(&bytes, &WireLimits::V1).unwrap();
    let goal_bytes = encode_doc(&goal).unwrap();

    // The verifier only gets the expected wire goal/declaration, the proposed
    // wire log, and the reopened world, not the producer's admitted spec.
    let fresh_store = reopen_store(&root, catalogue.clone(), ids);
    let goal = decode_doc_canonical::<ReadOnlyGoal>(&goal_bytes, &WireLimits::V1).unwrap();
    let declaration =
        decode_doc_canonical::<ReadOnlySpec>(&declaration_bytes, &WireLimits::V1).unwrap();
    let Run::Finished(spec) =
        admit_read_only_spec(fresh_store.catalogue(), declaration, &mut meter()).unwrap()
    else {
        panic!("verifier spec admission exhausted");
    };
    let Run::Finished(reopened) =
        read_only_chase(&fresh_store, &goal, &spec, &mut meter()).unwrap()
    else {
        panic!("reopened chase exhausted");
    };
    assert_eq!(encode_doc(&reopened.log).unwrap(), bytes);
    assert!(matches!(
        check_read_only_goal(&fresh_store, &goal, &spec, &mut meter()).unwrap(),
        Run::Finished(ReadOnlyFinish::Remaining(issues))
            if matches!(issues.as_slice(), [ReadOnlyIssue::Tgd { .. }])
    ));
    assert_eq!(
        verify_read_only_log(&fresh_store, &goal, &spec, &log, &mut meter()).unwrap(),
        Run::Finished(chased),
    );

    // Completion is a checker result and has no field in a proposed wire log.
    let mut claimed: Value = serde_json::from_slice(&bytes).unwrap();
    claimed["body"]["finish"] = json!("satisfied");
    let claimed = canonical_json(&claimed).unwrap();
    assert!(decode_doc_canonical::<ReadOnlyLog>(&claimed, &WireLimits::V1).is_err());

    // A proposed log cannot claim that the simulated target was already at the pin.
    let mut forged_completion = log.clone();
    forged_completion.events[1] = ReadOnlyEvent::Keep {
        pin: origin,
        row: Id {
            relation: "target".into(),
            key: "generated".into(),
        },
    };
    assert_eq!(
        verify_read_only_log(&fresh_store, &goal, &spec, &forged_completion, &mut meter())
            .unwrap_err()
            .path,
        "$.log.events"
    );
    let mut bounded = Meter::new(MeterLimits {
        firings: 0,
        ..limits()
    });
    assert!(matches!(
        verify_read_only_log(&fresh_store, &goal, &spec, &log, &mut bounded).unwrap(),
        Run::Unfinished(stop) if stop.limit == Limit::Firings && !stop.unsearched.is_empty()
    ));

    let later_goal = ReadOnlyGoal {
        pin: later,
        ..goal.clone()
    };
    assert!(verify_read_only_log(&fresh_store, &later_goal, &spec, &log, &mut meter()).is_err());

    let mut forged = log.clone();
    forged.goal = doc_ref(&later_goal).unwrap();
    assert!(verify_read_only_log(&fresh_store, &later_goal, &spec, &forged, &mut meter()).is_err());

    let Run::Finished(later_result) =
        read_only_chase(&fresh_store, &later_goal, &spec, &mut meter()).unwrap()
    else {
        panic!("later fixture chase exhausted");
    };
    assert_eq!(
        verify_read_only_log(
            &fresh_store,
            &later_goal,
            &spec,
            &later_result.log,
            &mut meter()
        )
        .unwrap(),
        Run::Finished(later_result.clone()),
    );
    assert_ne!(log, later_result.log);

    let wrong_pin = Pin {
        revision_digest: origin.revision_digest,
        ..later
    };
    let wrong_goal = ReadOnlyGoal {
        pin: wrong_pin,
        ..goal
    };
    forged.goal = doc_ref(&wrong_goal).unwrap();
    for event in &mut forged.events {
        if let ReadOnlyEvent::Keep { pin, .. } = event {
            *pin = wrong_pin;
        }
    }
    assert!(verify_read_only_log(&fresh_store, &wrong_goal, &spec, &forged, &mut meter()).is_err());

    let wrong_ids = WorldIds {
        policy: Digest::from_bytes([2; 32]),
        ..ids
    };
    let wrong_policy_goal = ReadOnlyGoal {
        ids: wrong_ids,
        ..later_goal
    };
    let mut wrong_policy_log = later_result.log;
    wrong_policy_log.goal = doc_ref(&wrong_policy_goal).unwrap();
    assert!(verify_read_only_log(
        &fresh_store,
        &wrong_policy_goal,
        &spec,
        &wrong_policy_log,
        &mut meter()
    )
    .is_err());
    assert_eq!(fs::read(&head_path).unwrap(), head);
    drop(store);
    drop(fresh_store);

    let mut world = WorldSession::open(&root).unwrap();
    write_batch(
        &mut world,
        "materialize-target-for-finish-control",
        json!({"op":"upsert","relation":"target","key":"generated","tuple":{"id":"generated"}}),
    );
    let completed = ReadOnlyGoal {
        pin: current_pin(&world),
        ids,
        ..wrong_policy_goal
    };
    drop(world);
    let completed_head = fs::read(&head_path).unwrap();
    let completed_store = reopen_store(&root, catalogue, ids);
    assert_eq!(
        check_read_only_goal(&completed_store, &completed, &spec, &mut meter()).unwrap(),
        Run::Finished(ReadOnlyFinish::Satisfied),
    );
    assert_eq!(fs::read(head_path).unwrap(), completed_head);
}

#[test]
fn disk_profile_boundary_valid_tgd_output_budget() {
    check_disk_output_budget(false);
}

#[test]
fn disk_profile_boundary_existential_birth_output_budget() {
    check_disk_output_budget(true);
}

fn check_disk_output_budget(existential: bool) {
    let dir = WorldDir::new();
    let root = dir.0.join("world");
    let wire_cap = WireLimits::V1.max_bytes;
    let aliases = ReplayProfile::BETA1.pattern_rows as usize;
    let fields = || (0..aliases).map(|n| format!("p{n}"));
    let mut schema = key_only_catalogue().schema().clone();
    schema
        .relations
        .get_mut("source")
        .unwrap()
        .attributes
        .insert("payload".into(), AttrType::Str);
    if existential {
        schema
            .relations
            .get_mut("target")
            .unwrap()
            .attributes
            .extend(fields().map(|name| (name, AttrType::Str)));
    }
    let catalogue = Catalogue::new(schema).unwrap();
    let mut world = create_world(&root, &catalogue);
    let ids = world_ids(&world, &catalogue);
    let mut pins = Vec::new();
    // One small on-disk record and one firing suffice: each body atom binds
    // the same payload under a separate name, amplifying it in the witness.
    for (batch, payload) in [
        ("under-wire", "é\"\\\n\t".repeat(1_000)),
        ("over-wire", "x".repeat(wire_cap / aliases + 1)),
    ] {
        write_batch(
            &mut world,
            batch,
            json!({"op":"upsert","relation":"source","key":"r",
                   "tuple":{"id":"r","payload":payload}}),
        );
        pins.push(current_pin(&world));
    }
    drop(world);
    let store = reopen_store(&root, catalogue, ids);

    let mut body = Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::new(),
        tests: Default::default(),
    };
    for n in 0..aliases {
        let var = format!("p{n}");
        body.vars.insert(var.clone(), Sort::Attr { ty: Attr::Str });
        body.rows.insert(
            format!("source{n}"),
            Atom {
                relation: "source".into(),
                key: Term::Const(Const::key("source", "r")),
                fields: BTreeMap::from([("payload".into(), Term::Var(var))]),
            },
        );
    }
    let mut head = key_pattern("target", "generated");
    let mut exists = BTreeMap::new();
    let target_sort = Sort::Key {
        relation: "target".into(),
    };
    if existential {
        head.vars = body.vars.clone();
        head.vars.insert("z".into(), target_sort.clone());
        let atom = head.rows.get_mut("row").unwrap();
        atom.key = Term::Var("z".into());
        atom.fields = fields()
            .map(|name| (name.clone(), Term::Var(name)))
            .collect();
        exists.insert("z".into(), target_sort.clone());
    }
    let Run::Finished(spec) = admit_read_only_spec(
        store.catalogue(),
        ReadOnlySpec {
            target: vec![ReadOnlyTgd { body, head, exists }],
            denials: vec![],
            equalities: vec![],
        },
        &mut meter(),
    )
    .unwrap() else {
        panic!("fixture admission exhausted")
    };
    let goal = |pin| ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: spec.digest(),
        },
    };
    let candidate = |goal: &ReadOnlyGoal| {
        let Run::Finished(ReadOnlyFinish::Remaining(issues)) =
            check_read_only_goal(&store, goal, &spec, &mut meter()).unwrap()
        else {
            panic!("expected an active TGD on the pinned rows")
        };
        let Ok([ReadOnlyIssue::Tgd { rule, witness }]) = <[_; 1]>::try_from(issues) else {
            panic!("expected exactly one active TGD")
        };
        // Construct the exact typed event for this pin. For the oversized
        // case we can hash the canonical preimage directly in the fixture
        // even though the production wire codec must refuse to encode it.
        let (key, values, births) = if existential {
            const FORMAT: &str = "brix.world.chase-null@1";
            let preimage = canonical_json(&json!({
                "format": FORMAT,
                "body": {"frontier": &witness.bindings, "rule": rule.to_hex(), "slot": "z"},
            }))
            .unwrap();
            assert_eq!(preimage.len() > wire_cap, goal.pin == pins[1]);
            let null = Null {
                sort: target_sort.clone(),
                birth: doc_digest_of_bytes(FORMAT, &preimage),
            };
            (
                SymValue::Null(null.clone()),
                witness.bindings.clone(),
                vec![ReadOnlyBirth {
                    null,
                    rule,
                    slot: "z".into(),
                    frontier: witness.bindings.clone(),
                }],
            )
        } else {
            (
                SymValue::Const(Const::key("target", "generated")),
                BTreeMap::new(),
                vec![],
            )
        };
        ReadOnlyLog {
            goal: doc_ref(goal).unwrap(),
            events: vec![
                ReadOnlyEvent::Keep {
                    pin: goal.pin,
                    row: Id {
                        relation: "source".into(),
                        key: "r".into(),
                    },
                },
                ReadOnlyEvent::Fire {
                    rule,
                    witness,
                    produced: vec![SymRow {
                        id: RowKey {
                            relation: "target".into(),
                            key,
                        },
                        fields: values,
                    }],
                    births,
                },
            ],
        }
    };
    let budget = |bytes| Meter::new(MeterLimits { bytes, ..limits() });
    let run_both = |goal, log, bytes| {
        [
            (
                "chase",
                read_only_chase(&store, goal, &spec, &mut budget(bytes)),
            ),
            (
                "typed replay",
                verify_read_only_log(&store, goal, &spec, log, &mut budget(bytes)),
            ),
        ]
    };

    let short_goal = goal(pins[0]);
    let short_log = candidate(&short_goal);
    let short_len = encode_doc(&short_log).unwrap().len();
    assert!(short_len < wire_cap);
    for (engine, result) in run_both(&short_goal, &short_log, short_len as u64) {
        let Run::Finished(output) = result.unwrap() else {
            panic!("{engine}: exact encoded-byte allowance must finish")
        };
        assert_eq!(output.finish, ReadOnlyFinish::Satisfied);
        assert!(output.log == short_log, "{engine}: unexpected log");
    }
    let mut malformed = short_log.clone();
    malformed.events.pop().unwrap();
    assert_eq!(
        verify_read_only_log(
            &store,
            &short_goal,
            &spec,
            &malformed,
            &mut budget(short_len as u64)
        )
        .unwrap_err()
        .path,
        "$.log.events"
    );

    let long_goal = goal(pins[1]);
    let long_log = candidate(&long_goal);
    let long_len = canonical_json(&Doc {
        format: ReadOnlyLog::FORMAT.into(),
        body: &long_log,
    })
    .unwrap()
    .len();
    assert!(long_len > wire_cap);

    // Compare both engines in every case even when an engine misclassifies
    // the byte stop, without dumping multi-megabyte logs on assertion failure.
    let mut failures = Vec::new();
    for (case, goal, log, cap) in [
        (
            "under wire, one byte short",
            &short_goal,
            &short_log,
            short_len - 1,
        ),
        (
            "over wire, caller budget below wire cap",
            &long_goal,
            &long_log,
            short_len,
        ),
        (
            "over wire, ample caller budget",
            &long_goal,
            &long_log,
            long_len + 1,
        ),
    ] {
        for (engine, result) in run_both(goal, log, cap as u64) {
            let reason = match result {
                Ok(Run::Unfinished(stop))
                    if stop.limit == Limit::Bytes && !stop.unsearched.is_empty() =>
                {
                    continue
                }
                Ok(Run::Unfinished(stop)) => format!("unexpected stop: {stop:?}"),
                Ok(Run::Finished(_)) => "finished".into(),
                Err(err) => format!("input error: {err}"),
            };
            failures.push(format!("{case}, {engine}: {reason}"));
        }
    }
    assert!(
        failures.is_empty(),
        "expected scoped Unfinished(Bytes):\n{}",
        failures.join("\n")
    );
}

#[test]
fn generated_arrow_obligations_remain_until_a_rule_supplies_the_target() {
    let dir = WorldDir::new();
    let root = dir.0.join("world");
    let mut schema = key_only_catalogue().schema().clone();
    schema
        .relations
        .get_mut("target")
        .unwrap()
        .arrows
        .insert("ref".into(), "source".into());
    let catalogue = Catalogue::new(schema).unwrap();
    let mut world = create_world(&root, &catalogue);
    write_batch(
        &mut world,
        "seed",
        json!({"op":"upsert","relation":"source","key":"s","tuple":{"id":"s"}}),
    );
    let pin = current_pin(&world);
    let ids = world_ids(&world, &catalogue);
    drop(world);
    let head_path = root.join("HEAD");
    let head_bytes = fs::read(&head_path).unwrap();
    let store = reopen_store(&root, catalogue, ids);
    let mut head = key_pattern("target", "generated");
    head.rows
        .get_mut("row")
        .unwrap()
        .fields
        .insert("ref".into(), Term::Const(Const::key("source", "absent")));
    let mut declaration = ReadOnlySpec {
        target: vec![ReadOnlyTgd {
            body: key_pattern("source", "s"),
            head,
            exists: BTreeMap::new(),
        }],
        denials: Vec::new(),
        equalities: Vec::new(),
    };
    assert_eq!(
        chase_references(&store, pin, ids, declaration.clone())
            .2
            .finish,
        ReadOnlyFinish::Remaining(vec![ReadOnlyIssue::DanglingArrow {
            source: row_key("target", "generated"),
            arrow: "ref".into(),
            target: row_key("source", "absent"),
        }]),
    );
    declaration.target.push(ReadOnlyTgd {
        body: key_pattern("target", "generated"),
        head: key_pattern("source", "absent"),
        exists: BTreeMap::new(),
    });
    assert_eq!(
        chase_references(&store, pin, ids, declaration).2.finish,
        ReadOnlyFinish::Satisfied,
    );
    assert_eq!(fs::read(head_path).unwrap(), head_bytes);
}

fn row_key(relation: &str, key: &str) -> RowKey {
    RowKey {
        relation: relation.into(),
        key: SymValue::Const(Const::key(relation, key)),
    }
}

fn chase_references(
    store: &PinnedStore,
    pin: Pin,
    ids: WorldIds,
    declaration: ReadOnlySpec,
) -> (ReadOnlyGoal, CheckedReadOnlySpec, ReadOnlyResult) {
    let Run::Finished(spec) =
        admit_read_only_spec(store.catalogue(), declaration, &mut meter()).unwrap()
    else {
        panic!("expected spec");
    };
    let goal = ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: spec.digest(),
        },
    };
    let Run::Finished(result) = read_only_chase(store, &goal, &spec, &mut meter()).unwrap() else {
        panic!("expected bounded result");
    };
    let bytes = encode_doc(&result.log).unwrap();
    let log = decode_doc_canonical::<ReadOnlyLog>(&bytes, &WireLimits::V1).unwrap();
    assert_eq!(
        verify_read_only_log(store, &goal, &spec, &log, &mut meter()).unwrap(),
        Run::Finished(result.clone()),
    );
    (goal, spec, result)
}

#[test]
fn path_equation_merge_rewrites_arrows_and_replay_checks_every_hop() {
    let dir = WorldDir::new();
    let root = dir.0.join("world");
    let relation = |arrows: &[(&str, &str)]| Relation {
        key_field: "id".into(),
        attributes: BTreeMap::new(),
        arrows: arrows
            .iter()
            .map(|(field, target)| ((*field).into(), (*target).into()))
            .collect(),
    };
    let equation = PathEquation {
        source: "span".into(),
        left: vec!["via".into(), "endpoint".into()],
        right: vec!["direct".into()],
    };
    let catalogue = Catalogue::new(Schema {
        relations: BTreeMap::from([
            ("seed".into(), relation(&[])),
            ("node".into(), relation(&[])),
            ("bridge".into(), relation(&[("endpoint", "node")])),
            (
                "span".into(),
                relation(&[("direct", "node"), ("via", "bridge")]),
            ),
        ]),
        equations: vec![equation.clone()],
        gates: BTreeMap::new(),
    })
    .unwrap();
    let mut world = create_world(&root, &catalogue);
    for (name, key) in [("seed", "s"), ("node", "n")] {
        write_batch(
            &mut world,
            name,
            json!({"op":"upsert","relation":name,"key":key,"tuple":{"id":key}}),
        );
    }
    let pin = current_pin(&world);
    let ids = world_ids(&world, &catalogue);
    drop(world);
    let head_path = root.join("HEAD");
    let head_bytes = fs::read(&head_path).unwrap();
    let store = reopen_store(&root, catalogue, ids);
    let endpoint = Sort::Key {
        relation: "node".into(),
    };
    let var = Term::Var("endpoint".into());
    let atom = |relation: &str, key, fields| Atom {
        relation: relation.into(),
        key,
        fields,
    };
    let key = |relation: &str, key: &str| Term::Const(Const::key(relation, key));
    let mut declaration = ReadOnlySpec {
        target: vec![ReadOnlyTgd {
            body: key_pattern("seed", "s"),
            head: Pattern {
                vars: BTreeMap::from([("endpoint".into(), endpoint.clone())]),
                rows: BTreeMap::from([
                    ("node".into(), atom("node", var.clone(), BTreeMap::new())),
                    (
                        "bridge".into(),
                        atom(
                            "bridge",
                            key("bridge", "b"),
                            BTreeMap::from([("endpoint".into(), var)]),
                        ),
                    ),
                    (
                        "span".into(),
                        atom(
                            "span",
                            key("span", "s"),
                            BTreeMap::from([
                                ("direct".into(), key("node", "n")),
                                ("via".into(), key("bridge", "b")),
                            ]),
                        ),
                    ),
                ]),
                tests: Default::default(),
            },
            exists: BTreeMap::from([("endpoint".into(), endpoint)]),
        }],
        equalities: Vec::new(),
        denials: Vec::new(),
    };
    let (goal, spec, result) = chase_references(&store, pin, ids, declaration.clone());
    let Some(ReadOnlyEvent::Merge {
        cause:
            ReadOnlyEqualityCause::PathEquation {
                equation: id,
                source,
                left,
                right,
                support,
            },
        representative,
        ..
    }) = result.log.events.last()
    else {
        panic!("expected a path merge");
    };
    let bytes =
        canonical_json(&json!({"format": "brix.world.path-equation@1", "body": equation})).unwrap();
    assert_eq!(
        *id,
        doc_digest_of_bytes("brix.world.path-equation@1", &bytes)
    );
    assert_eq!(*source, row_key("span", "s"));
    assert_eq!(&left[..2], &[row_key("span", "s"), row_key("bridge", "b")]);
    assert!(matches!(left.last().unwrap().key, SymValue::Null(_)));
    assert_eq!(right, &[row_key("span", "s"), row_key("node", "n")]);
    assert_eq!(
        support,
        &[(0, "~frame"), (2, "bridge"), (2, "node"), (2, "span")].map(|(event, label)| {
            ReadOnlyOrigin {
                event,
                label: label.into(),
            }
        }),
    );
    assert_eq!(*representative, row_key("node", "n").key);
    assert_eq!(result.finish, ReadOnlyFinish::Satisfied);
    let bridge = result
        .target
        .iter()
        .find(|r| r.id == row_key("bridge", "b"))
        .unwrap();
    assert_eq!(bridge.fields["endpoint"], row_key("node", "n").key);

    let mut changed = result.log.clone();
    let Some(ReadOnlyEvent::Merge {
        cause: ReadOnlyEqualityCause::PathEquation { left, .. },
        ..
    }) = changed.events.last_mut()
    else {
        unreachable!();
    };
    left.remove(1);
    assert!(verify_read_only_log(&store, &goal, &spec, &changed, &mut meter()).is_err());
    changed.events.pop();
    assert!(verify_read_only_log(&store, &goal, &spec, &changed, &mut meter()).is_err());
    let mut no_unions = Meter::new(MeterLimits {
        unions: 0,
        ..limits()
    });
    let Run::Unfinished(stop) = read_only_chase(&store, &goal, &spec, &mut no_unions).unwrap()
    else {
        panic!("path merge needs a union");
    };
    assert_eq!(stop.limit, Limit::Unions);

    let mut rigid = declaration.clone();
    let rigid_rule = &mut rigid.target[0];
    rigid_rule.exists.clear();
    rigid_rule.head.vars.clear();
    rigid_rule.head.rows.get_mut("node").unwrap().key = key("node", "other");
    rigid_rule
        .head
        .rows
        .get_mut("bridge")
        .unwrap()
        .fields
        .insert("endpoint".into(), key("node", "other"));
    let (_, _, conflict) = chase_references(&store, pin, ids, rigid);
    assert!(matches!(
        conflict.finish,
        ReadOnlyFinish::Contradicted { cause, a, b, .. }
            if matches!(*cause, ReadOnlyEqualityCause::PathEquation { .. })
                && a.text == "n" && b.text == "other"
    ));

    // Removing the intermediate leaves a typed arrow obligation.
    let head = &mut declaration.target[0].head;
    head.rows.remove("bridge");
    head.rows.remove("node");
    head.vars.clear();
    declaration.target[0].exists.clear();
    let (_, _, partial) = chase_references(&store, pin, ids, declaration);
    assert_eq!(
        partial.finish,
        ReadOnlyFinish::Remaining(vec![ReadOnlyIssue::DanglingArrow {
            source: row_key("span", "s"),
            arrow: "via".into(),
            target: row_key("bridge", "b"),
        }])
    );
    assert!(partial.log.events.iter().all(|event| matches!(
        event,
        ReadOnlyEvent::Keep { .. } | ReadOnlyEvent::Fire { .. }
    )));
    assert_eq!(fs::read(head_path).unwrap(), head_bytes);
}
