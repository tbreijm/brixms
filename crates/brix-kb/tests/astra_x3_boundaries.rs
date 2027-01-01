use brix_canon::Digest;
use brix_kb::world::categorical::{scan_at, Catalogue, PinnedStore};
use brix_kb::world::{transition_contract as tc, transition_preview as p};
use brix_kb::world::{WorldBatch, WorldKey, WorldSession};
use serde_json::json;
use std::collections::BTreeMap;

struct TestDir(std::path::PathBuf);
impl TestDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "astra-x3-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn date_in_generic_record_must_reject_mixed_comparison_at_lowering() {
    use brix_lower::{
        canonicalize_input_shards, decode_input_shard, lower_finite_decision_plan,
        FiniteDecisionRuntime, InputLimits, FINITE_DECISION_PROFILE,
    };
    let src = "config Box<T> = { value: T }\ninput b: Box<Date>\nrule r() = b.value < 1\npropose yes(r) priority 1 when true = r\ncommit c from (yes)\n";
    let module = brix_syntax::parse(src).unwrap();
    let Ok(plan) = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE) else {
        return;
    };
    let payload = br#"{"schema":"brix.input@6","values":{"b":{"type":"record","nominal":"Box<Date>","fields":[{"name":"value","value":{"type":"date","value":"2000-02-29"}}]}}}"#;
    let limits = InputLimits::default();
    let snapshot =
        canonicalize_input_shards(vec![decode_input_shard(payload, &limits).unwrap()], &limits)
            .unwrap();
    let result = FiniteDecisionRuntime::build_with_inputs(&plan, &snapshot)
        .unwrap()
        .run();
    panic!(
        "lowered a mixed comparison on a declared Date field, runtime fault = {:?}",
        result.first_fault()
    );
}

#[test]
fn real_scan_with_explicit_policy_accepts_only_matching_ids() {
    let dir = TestDir::new();
    let schema: p::Schema = serde_json::from_value(
        json!({"relations":{"r":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]}),
    )
    .unwrap();
    let cat = Catalogue::new(schema.clone()).unwrap();
    let policy = Digest::from_bytes([1; 32]);
    let manifest = brix_kb::world::WorldManifest::new(
        "x3",
        "genesis",
        cat.digest(),
        vec![brix_kb::world::RelationDecl::new(
            "r",
            vec!["id".into()],
            vec![],
            vec![],
        )],
    );
    let world = WorldSession::create(dir.path().join("store"), manifest).unwrap();
    let pin = p::Base {
        manifest_digest: world.manifest().digest(),
        revision_seq: world.current_revision(),
        revision_digest: world.current_revision_digest().unwrap(),
    };
    let ids = tc::WorldIds {
        schema: cat.digest(),
        program: world.manifest().program_digest,
        profile: tc::doc_digest(&tc::ReplayProfile::BETA1).unwrap(),
        policy,
    };
    let store = PinnedStore::from_world(cat, world).with_policy(policy);
    let read = |coords| {
        scan_at(
            &store,
            pin,
            &coords,
            &mut tc::Meter::new(tc::MeterLimits {
                work: 100,
                rows: 100,
                ..Default::default()
            }),
        )
    };
    assert!(matches!(read(ids), Ok(tc::Run::Finished(_))));
    let bad = Digest::from_bytes([7; 32]);
    for coords in [
        tc::WorldIds { policy: bad, ..ids },
        tc::WorldIds {
            program: bad,
            ..ids
        },
        tc::WorldIds {
            profile: bad,
            ..ids
        },
        tc::WorldIds { schema: bad, ..ids },
    ] {
        assert!(read(coords).is_err());
    }
}

fn check_count_sources(parents: &str, plays: &str) {
    let dir = TestDir::new();
    let src = format!(
        r#"
rel input songs_a: {{ id: Str }} key id
rel input songs_b: {{ id: Str }} key id
rel input plays_a: {{ id: Str, song: Str }} key id
rel input plays_b: {{ id: Str, song: Str }} key id
{parents}
{plays}
rel derived totals = select {{ id: s.id, n: count_or_zero() }}
  from s in songs, p in plays where p.song == s.id group by s.id
decide total for t in totals per id {{ propose count priority 1 when true = t.n }}
"#
    );
    let mut world = WorldSession::from_program_with_sources(
        dir.path(),
        "root",
        &BTreeMap::from([("root".into(), src)]),
    )
    .unwrap();
    let batch = WorldBatch::from_json(
        &json!({"schema":"brix.world.batch@1","expected_base_revision":0,
        "idempotency_key":"seed","operations":[
        {"op":"upsert","relation":"root::songs_a","key":"s","tuple":{"id":"s"}},
        {"op":"upsert","relation":"root::plays_a","key":"p","tuple":{"id":"p","song":"s"}}]}),
    )
    .unwrap();
    world.apply_batch(batch).unwrap();
    let exp = world
        .explain_decision_for("root::total", "s")
        .unwrap()
        .unwrap();
    assert_eq!(
        exp.value,
        Some(brix_kb::world::decision_codec::Value::Int(1))
    );
    assert_eq!(
        exp.contributing_facts,
        vec![
            ("root::plays_a".into(), WorldKey::from_str("p")),
            ("root::songs_a".into(), WorldKey::from_str("s"))
        ]
    );
}
#[test]
fn count_tracks_distinct_parent_and_child() {
    check_count_sources(
        "rel derived songs = union distinct songs_a, songs_b",
        "rel derived plays = union distinct plays_a, plays_b",
    );
}
#[test]
fn count_tracks_disjoint_union_child() {
    check_count_sources(
        "rel derived songs = union distinct songs_a, songs_b",
        "rel derived plays = union plays_a, plays_b key id",
    );
}
#[test]
fn count_tracks_disjoint_union_parent() {
    check_count_sources(
        "rel derived songs = union songs_a, songs_b key id",
        "rel derived plays = union distinct plays_a, plays_b",
    );
}

#[test]
fn foreach_cannot_rewrite_l_to_drop_a_bound_constant() {
    use brix_kb::world::categorical::instantiate_detailed;
    use tc::*;
    let schema = serde_json::from_value(json!({"relations":{
        "target":{"key_field":"id","attributes":{"n":"int"},"arrows":{}},
        "donor":{"key_field":"id","attributes":{"n":"int"},"arrows":{}}},"equations":[]}))
    .unwrap();
    let cat = Catalogue::new(schema).unwrap();
    let parent: p::Rows = [
        ("target", "t", "0"),
        ("donor", "a", "1"),
        ("donor", "b", "2"),
    ]
    .into_iter()
    .map(|(r, k, n)| {
        (
            Id {
                relation: r.into(),
                key: k.into(),
            },
            BTreeMap::from([("n".into(), n.into())]),
        )
    })
    .collect();
    let pattern = Pattern {
        rows: BTreeMap::from([
            (
                "t".into(),
                Atom {
                    relation: "target".into(),
                    key: Term::Const(Const::key("target", "t")),
                    fields: BTreeMap::from([("n".into(), Term::Const(Const::int(0)))]),
                },
            ),
            (
                "d".into(),
                Atom {
                    relation: "donor".into(),
                    key: Term::Var("k".into()),
                    fields: BTreeMap::from([("n".into(), Term::Var("v".into()))]),
                },
            ),
        ]),
        vars: BTreeMap::from([
            (
                "k".into(),
                Sort::Key {
                    relation: "donor".into(),
                },
            ),
            ("v".into(), Sort::Attr { ty: Attr::Int }),
        ]),
        tests: Default::default(),
    };
    let tpl = Template {
        left: pattern,
        keep: ["t".into(), "d".into()].into(),
        set_attrs: BTreeMap::from([(
            "t".into(),
            BTreeMap::from([("n".into(), Term::Var("v".into()))]),
        )]),
        add: Default::default(),
        preserved_alias_groups: vec![],
    };
    let mut m = Meter::new(MeterLimits {
        work: 10000,
        bytes: 100000,
        depth: 10,
        rows: 100,
        matches: 100,
        attempts: 100,
        firings: 10,
        ..Default::default()
    });
    let Run::Finished(t) = check_template(&cat, tpl, &mut m).unwrap() else {
        panic!()
    };
    let q = Query {
        mode: Mode::Monic,
        require: Require::All,
        seed: Default::default(),
    };
    let result = find(
        &Instance::from_rows(&cat, &parent).unwrap(),
        t.left(),
        &q,
        Engine::Scan,
        &mut m,
    )
    .unwrap();
    assert!(matches!(&result.result,Run::Finished(Matches::Exhaustive(v)) if v.len()==2));
    let d = cat.digest();
    let scope = Scoped {
        at: At {
            pin: Pin {
                manifest_digest: d,
                revision_seq: 1,
                revision_digest: d,
            },
            logical: d,
        },
        ids: WorldIds {
            schema: d,
            program: d,
            policy: d,
            profile: d,
        },
    };
    let result = instantiate_detailed(
        &scope,
        &parent,
        &t,
        &q,
        &Selection::ForEach,
        &result,
        &mut m,
    );
    assert!(
        matches!(
            result,
            Err(brix_kb::world::categorical::DpoRefusal::MatchInvalid(_))
        ),
        "a later match whose precondition changed must be refused: {result:?}"
    );
}

#[test]
fn parallel_check_respects_live_row_cap_on_intermediate_results() {
    use tc::*;
    let schema = serde_json::from_value(
        json!({"relations":{"r":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]}),
    )
    .unwrap();
    let cat = Catalogue::new(schema).unwrap();
    let d = cat.digest();
    let pin = Pin {
        manifest_digest: d,
        revision_seq: 0,
        revision_digest: d,
    };
    let store = PinnedStore::in_memory(cat, vec![(pin, p::Rows::new())]);
    let add = |key: &str| Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![Row {
            id: Id {
                relation: "r".into(),
                key: key.into(),
            },
            fields: Default::default(),
        }],
    };
    let run = |rows| {
        let mut meter = Meter::new(MeterLimits {
            work: 10000,
            bytes: 10000,
            rows,
            ..Default::default()
        });
        let out = brix_kb::world::categorical::independent(
            &store,
            pin,
            &add("a"),
            &add("b"),
            OrderMode::Parallel,
            &mut meter,
        )
        .unwrap();
        (out, meter.used().rows)
    };
    assert!(matches!(run(100).0, Run::Finished(Indep::Confirmed)));
    let (out, high_water) = run(1);
    assert!(
        matches!(&out,Run::Unfinished(stop) if stop.limit==Limit::Rows),
        "two simultaneous rows under cap 1: {out:?}, high-water {high_water}"
    );
}

#[test]
fn filtered_replacement_preserves_storage_keys_in_cold_and_pinned_facts() {
    use brix_kb::world::{OpenMode, TupleRecord, WorldBatchOp};
    let dir = TestDir::new();
    let src = r#"
rel input songs: { id: Str } key id
rel input plays: { id: Str, song: Str, active: Bool } key id
rel derived totals = select { id: s.id, n: count_or_zero() }
  from s in songs, p in plays where p.song == s.id && p.active group by s.id
decide total for t in totals per id { propose count priority 1 when true = t.n }
"#;
    let mut world = WorldSession::from_program_with_sources(
        dir.path(),
        "root",
        &BTreeMap::from([("root".into(), src.into())]),
    )
    .unwrap();
    let old = WorldKey::from_str("p/β");
    let new = WorldKey::new(vec![0xff, 0x01]);
    let row = |r: &str, key: WorldKey, id: &str, active: bool| {
        let mut t = TupleRecord::new();
        t.set_str("id", id);
        if r == "plays" {
            t.set_str("song", "s");
            t.set(
                "active",
                brix_kb::world::decision_codec::Value::Bool(active).to_bytes(),
            );
        }
        WorldBatchOp::Upsert {
            relation: format!("root::{r}"),
            key,
            tuple: t.to_tuple(),
        }
    };
    world
        .apply_batch(WorldBatch::new(
            0,
            "first",
            vec![
                row("songs", WorldKey::from_str("parent-storage"), "s", true),
                row("plays", old.clone(), "old-logical", true),
                row("plays", new.clone(), "new-logical", false),
            ],
        ))
        .unwrap();
    world
        .apply_batch(WorldBatch::new(
            1,
            "replace",
            vec![
                row("plays", old.clone(), "old-logical", false),
                row("plays", new.clone(), "new-logical", true),
            ],
        ))
        .unwrap();
    let check = |e: brix_kb::world::DecisionExplanation, k: &WorldKey, display: &str| {
        assert_eq!(e.value, Some(brix_kb::world::decision_codec::Value::Int(1)));
        assert_eq!(
            e.contributing_facts,
            vec![
                ("root::plays".into(), k.clone()),
                ("root::songs".into(), WorldKey::from_str("parent-storage"))
            ]
        );
        assert_eq!(e.to_json()["contributing_facts"][0]["key"], display);
    };
    check(
        world
            .explain_decision_for("root::total", "s")
            .unwrap()
            .unwrap(),
        &new,
        "ff01",
    );
    drop(world);
    let restored = WorldSession::open_for_inspection(dir.path()).unwrap();
    assert_eq!(restored.open_mode, OpenMode::Restored);
    let net = restored.network.as_ref().unwrap();
    assert!(!net.base_resident());
    check(
        restored
            .historical_explain_decision_for(1, "root::total", "s")
            .unwrap()
            .unwrap(),
        &old,
        "p/β",
    );
    check(
        restored
            .historical_explain_decision_for(2, "root::total", "s")
            .unwrap()
            .unwrap(),
        &new,
        "ff01",
    );
    check(
        restored
            .explain_decision_for("root::total", "s")
            .unwrap()
            .unwrap(),
        &new,
        "ff01",
    );
    check(
        net.explain_decision_for("root::total", "s")
            .unwrap()
            .unwrap(),
        &new,
        "ff01",
    );
}

#[test]
fn parallel_delete_snapshots_obey_row_limit() {
    use tc::*;
    let schema = serde_json::from_value(
        json!({"relations":{"r":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]}),
    )
    .unwrap();
    let cat = Catalogue::new(schema).unwrap();
    let d = cat.digest();
    let pin = Pin {
        manifest_digest: d,
        revision_seq: 0,
        revision_digest: d,
    };
    let rows = ["a", "b", "c", "d"]
        .into_iter()
        .map(|key| {
            (
                Id {
                    relation: "r".into(),
                    key: key.into(),
                },
                BTreeMap::new(),
            )
        })
        .collect();
    let store = PinnedStore::in_memory(cat, vec![(pin, rows)]);
    let delete = |key: &str| Rule2 {
        left: vec![Row {
            id: Id {
                relation: "r".into(),
                key: key.into(),
            },
            fields: Default::default(),
        }],
        interface: vec![],
        right: vec![],
    };
    for (cap, finished) in [(13, false), (14, true)] {
        let mut meter = Meter::new(MeterLimits {
            work: 10000,
            bytes: 10000,
            rows: cap,
            ..Default::default()
        });
        let out = brix_kb::world::categorical::independent(
            &store,
            pin,
            &delete("a"),
            &delete("b"),
            OrderMode::Parallel,
            &mut meter,
        )
        .unwrap();
        if finished {
            assert!(matches!(out, Run::Finished(Indep::Confirmed)));
            assert_eq!(meter.used().rows, 14);
        } else {
            assert!(matches!(out, Run::Unfinished(stop) if stop.limit == Limit::Rows));
        }
    }
}
