//! Qualify the Studio motif cutover on the real chase -> plot -> checked
//! publication (policy @2) -> completion path, with the actual Sweet Tea
//! Studio model sources (read-only).
//!
//! `cargo run -p brix-kb --example studio_transition_cutover -- STUDIO_ROOT NEW_DIR`
//!
//! The managed catalogue uses Studio's own relation names. The full Studio
//! program runs in a separate world with synthetic occurrence/claim rows.
//! The replay is driven by a declared F8 `ProjectionMap` (the managed `status`
//! attribute and the directive relation are explicit exclusions) and closed by
//! a verified `ProjectionReceipt`, recomputed from both worlds' rows at the
//! exact pins.

use brix_canon::{CanonWriter, Digest, Domain};
use brix_csets_oracle::dpo::{apply as oracle_apply, GRows, OSchema};
use brix_csets_oracle::model::{Row as ORow, Rule2 as ORule};
use brix_kb::world::categorical::execute::{
    check_goal, execute_next, plot, verify_completion, verify_plan, BoundIntent, Completion,
    Finish, Plan, Plot,
};
use brix_kb::world::categorical::plot::{
    lower, rows_digest, successor_id, Goal, MigrationSpec, Retirement, Rewire,
};
use brix_kb::world::categorical::PinnedStore;
use brix_kb::world::impact::delta::Edge;
use brix_kb::world::impact::transport::InventoryScope;
use brix_kb::world::projection::{
    build_projection_receipt, verify_projection, ProjectionMap, ProjectionTarget, RelationMap,
    WorldProgram,
};
use brix_kb::world::transition_contract::{
    decode_doc_admit, doc_ref, Meter, MeterLimits, Pin, ReplayProfile, Run, WireLimits,
};
use brix_kb::world::transition_policy::{admit_schema2, Schema2};
use brix_kb::world::transition_preview::proof_gate::decision::profile_ref;
use brix_kb::world::transition_preview::proof_gate::wire::{GateEvidence, Side, Site};
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, apply2, verify_violation, ApplyError, FailureKind, Purpose, RecordV2,
};
use brix_kb::world::transition_preview::proof_publication::{
    self as proof, ProofPublicationReceipt,
};
use brix_kb::world::transition_preview::{
    current_base, AttrType, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[path = "../tests/oracle_ops_support/mod.rs"]
mod oracle_ops_support;
use oracle_ops_support::record::published;

const MOTIFS: &str = "catalogue::motifs";
const USES: &str = "catalogue::motif_uses";
const SONGS: &str = "identity::songs";
/// Managed-only relation: the consolidation directive. Not a Studio relation.
const DIRECTIVES: &str = "catalogue::motif_consolidations";
const MEMBERSHIP: &str = "catalogue::motif_membership";
const STANDING: &str = "claims::standing";
const CLAIMS: &str = "claims::claims";
const GATE: &str = "retire_only_unreferenced_drafts";
const OLD: &str = "draft-motif";
const NEW: &str = "canonical-motif";
const DIRECTIVE: &str = "cons-1";
const STUDIO_CLAIM: &str = "occurrence-review";
const EVIDENCE_SONG: &str = "song-evidence";
const OLD_USES: [(&str, &str); 2] = [("use-a-old", "song-a"), ("use-b-old", "song-b")];

const RETIRE_POLICY: &str = "input status: Str\n\
input uses: Int\n\
propose allow() priority 1 when status == \"draft\" && uses == 0 = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 50_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls: 1000,
        depth: 256,
        matches: 100_000,
        attempts: 100_000,
    })
}
fn fin<T>(r: Run<T>) -> T {
    match r {
        Run::Finished(v) => v,
        Run::Unfinished(stop) => panic!("unfinished: {stop:?}"),
    }
}
fn row(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}
fn fields(f: &[(&str, &str)]) -> BTreeMap<String, String> {
    f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}
fn relation(arrows: &[(&str, &str)], attrs: &[(&str, AttrType)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, t)| ((*k).into(), *t)).collect(),
        arrows: arrows
            .iter()
            .map(|(a, t)| ((*a).into(), (*t).into()))
            .collect(),
    }
}

fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            (MOTIFS.into(), relation(&[], &[("status", AttrType::Str)])),
            (SONGS.into(), relation(&[], &[])),
            (
                USES.into(),
                relation(&[("motif", MOTIFS), ("song", SONGS)], &[]),
            ),
            (
                DIRECTIVES.into(),
                relation(&[("from", MOTIFS), ("into", MOTIFS)], &[]),
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}

/// The Studio managed policy: parent-authorizing decision gate, an equivalent
/// `KernelHolds` empty-incoming check, the directive-removal guard
/// (Authorization at the unit parent) and the independent successor guard
/// (result Integrity at the finish site). The world keeps this document, so
/// its records can be verified by the independent oracle.
fn policy() -> Schema2 {
    let limits = json!({"nodes":4096,"extent_rows":256,"bytes":65536,"steps":100_000,"depth":64});
    let id = |var: Value, arrows: &[&str]| json!({"kind":"field","var":var,"arrows":arrows,"field":"id"});
    let subject = |arrows: &[&str]| id(json!({"kind":"subject"}), arrows);
    // No use points at the motif that `other` names.
    let unused = |other: Value| {
        json!({"kind":"kernel_holds","limits":limits,"prop":{
            "kind":"for_all","var":"u","scope":{"kind":"all","relation":USES},"body":{
                "kind":"cmp","op":"ne","lhs":id(json!({"kind":"bound","name":"u"}), &["motif"]),"rhs":other}}})
    };
    let removal = |relation: &str| json!({"kind":"row","relation":relation,"change":"remove"});
    let gates = json!({
        GATE:{"on":removal(MOTIFS),"role":"authorization","requirement":{
            "kind":"decision_allows","source":RETIRE_POLICY,"profile":profile_ref(),"inputs":{
                "status":{"ty":"str","read":{"kind":"subject","field":"status"}},
                "uses":{"ty":"int","read":{"kind":"incoming_count","relation":USES,"arrow":"motif"}}}}},
        "retire_motif_empty_incoming":{"on":removal(MOTIFS),"role":"authorization","requirement":unused(subject(&[]))},
        "directive_removal_guard":{"on":removal(DIRECTIVES),"role":"authorization","requirement":unused(subject(&["from"]))},
        "successor_guard":{"on":{"kind":"finish_integrity"},"role":"integrity",
            "requirement":unused(json!({"kind":"lit","value":{"kind":"str","value":OLD}}))},
    });
    let mut actions = Vec::new();
    for relation in [MOTIFS, SONGS, USES, DIRECTIVES] {
        for change in ["add", "remove", "update"] {
            let required: &[&str] = match (relation, change) {
                (MOTIFS, "remove") => &[GATE, "retire_motif_empty_incoming"],
                (DIRECTIVES, "remove") => &["directive_removal_guard"],
                _ => &[],
            };
            actions.push(json!({"on":{"relation":relation,"change":change},
                "grant":{"kind":"schema_permit","name":"studio"},"authorization":required,
                "integrity":[],"successors":[],"selection_guard":null}));
        }
    }
    let document = json!({"format":"brix.world.transition-schema@2","body":{
        "catalogue":{"relations":schema().relations,"equations":[]},
        "policy":{"actions":actions,"immutable_fields":[],"denials":[],"gates":gates},
        "profile":doc_ref(&ReplayProfile::BETA1).unwrap()}});
    decode_doc_admit(&serde_json::to_vec(&document).unwrap(), &WireLimits::V1)
        .expect("the Studio policy document")
}

fn seed_rows() -> Rows {
    let mut rows = Rows::from([
        (row(MOTIFS, OLD), fields(&[("status", "draft")])),
        (row(MOTIFS, NEW), fields(&[("status", "canonical")])),
        (row(SONGS, EVIDENCE_SONG), fields(&[])),
        (
            row(DIRECTIVES, DIRECTIVE),
            fields(&[("from", OLD), ("into", NEW)]),
        ),
    ]);
    for (key, song) in OLD_USES {
        rows.insert(row(SONGS, song), fields(&[]));
        rows.insert(row(USES, key), fields(&[("motif", OLD), ("song", song)]));
    }
    rows
}

// ---------------------------------------------------------------------------
// Independent helpers: oracle replay, logical-result digest, retained records
// ---------------------------------------------------------------------------

fn oracle_rule(rule: &Rule) -> ORule {
    let conv = |rows: &Rows| -> Vec<ORow> {
        rows.iter()
            .map(|(i, f)| ORow {
                relation: i.relation.clone(),
                key: i.key.clone(),
                fields: f.clone(),
            })
            .collect()
    };
    ORule {
        left: conv(&rule.left),
        interface: conv(&rule.interface),
        right: conv(&rule.right),
    }
}

fn oracle_replay(schema: &Schema, start: &Rows, rules: &[Rule]) -> Rows {
    let osc = OSchema::from_json(&serde_json::to_vec(schema).unwrap()).expect("oracle schema");
    let mut rows: GRows = start
        .iter()
        .map(|(i, f)| ((i.relation.clone(), i.key.clone()), f.clone()))
        .collect();
    for rule in rules {
        rows = oracle_apply(&osc, &rows, &oracle_rule(rule)).expect("oracle DPO step");
    }
    rows.into_iter()
        .map(|((r, k), f)| (row(&r, &k), f))
        .collect()
}

/// Recomputes the managed writer's logical-result digest from rows alone.
fn logical_result_digest(rows: &Rows, schema: &Schema) -> Digest {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.transition.logical-result@1");
    w.write_uint(rows.len() as u64);
    for (rid, fields) in rows {
        let mut rec = TupleRecord::new();
        rec.set_str(&schema.relations[&rid.relation].key_field, &rid.key);
        for (k, v) in fields {
            rec.set_str(k, v);
        }
        w.write_str(&rid.relation);
        w.write_str(&rid.key);
        w.write_bytes(rec.to_tuple().as_bytes());
    }
    w.digest(Domain::Value)
}

fn record_of(root: &Path, seq: u64) -> RecordV2 {
    fn walk(dir: &Path, name: &str, out: &mut Option<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, name, out);
            } else if p.file_name().is_some_and(|n| n == name) {
                *out = Some(p);
            }
        }
    }
    let mut found = None;
    walk(root, &format!("{seq}.transition"), &mut found);
    RecordV2::from_json(&std::fs::read(found.expect("retained record")).unwrap())
        .expect("retained record decodes")
}

fn unit_rules(plan: &Plan, unit: usize) -> Vec<Rule> {
    plan.units[unit]
        .steps
        .iter()
        .flat_map(|sid| lower(plan.steps.iter().find(|s| s.id == sid.0).unwrap()))
        .collect()
}

fn head_bytes(root: &Path) -> Vec<u8> {
    std::fs::read(root.join("HEAD")).unwrap()
}

fn refuse(root: &Path, base: Pin, rules: Vec<Rule>, key: &str) -> v2::Refusal {
    let head = head_bytes(root);
    let request = v2::unchecked_request(root, base, rules, key, Purpose::Direct)
        .expect("request builds without running any gate");
    let ApplyError::Refused(refusal) = apply2(root, &request, budget()).unwrap_err() else {
        panic!("a refusal was expected")
    };
    assert_eq!(head_bytes(root), head, "refusal leaves HEAD unchanged");
    if refusal.kind == FailureKind::ProofViolated {
        let evidence = refusal.evidence.clone().expect("retained dual");
        let site = refusal.site.clone().expect("site");
        let verified = verify_violation(root, &request, &site, &evidence, budget())
            .expect("the refusal replays from its retained dual");
        assert_eq!(Some(verified.gate().to_owned()), refusal.gate);
    }
    *refusal
}

// ---------------------------------------------------------------------------
// Studio sources
// ---------------------------------------------------------------------------

fn load_studio(root: &Path) -> BTreeMap<String, String> {
    let mut sources = BTreeMap::new();
    for entry in std::fs::read_dir(root.join("crates/model/brix")).expect("Studio model directory")
    {
        let path = entry.expect("Studio model entry").path();
        if path.extension().is_some_and(|ext| ext == "brix") {
            let module = path.file_stem().unwrap().to_str().unwrap().to_owned();
            sources.insert(
                module,
                std::fs::read_to_string(path).expect("Studio source"),
            );
        }
    }
    sources
}

/// Digest over the sorted (module name, bytes) pairs actually run against.
fn source_digest(sources: &BTreeMap<String, String>) -> Digest {
    let mut w = CanonWriter::new();
    w.write_tag("brix.studio.example.sources@1");
    w.write_uint(sources.len() as u64);
    for (name, text) in sources {
        w.write_str(name);
        w.write_bytes(text.as_bytes());
    }
    w.digest(Domain::Value)
}

// ---------------------------------------------------------------------------
// Fresh-process receipt replay (this binary re-executes itself)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize)]
struct Packet {
    goal: Goal,
    receipts: Vec<ProofPublicationReceipt>,
    completion: Completion,
    final_target: Pin,
}

fn child(root: &Path, packet: &Path) {
    let packet: Packet = serde_json::from_slice(&std::fs::read(packet).unwrap()).unwrap();
    for r in &packet.receipts {
        v2::verify_edge(root, &v2::ApplyReceipt::from(r).edge, budget()).expect("edge replay");
        proof::verify(root, r, budget()).expect("receipt replay");
    }
    assert_eq!(current_base(root).unwrap(), packet.final_target);
    let intent = BoundIntent {
        goal: doc_ref(&packet.goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };
    fin(verify_completion(
        root,
        &packet.goal,
        &intent,
        packet.final_target,
        &packet.completion,
        &mut meter(),
    )
    .expect("completion verifies against the original goal"));
    println!(
        "Fresh process: replayed {} receipts and the completion at revision {}.",
        packet.receipts.len(),
        packet.final_target.revision_seq
    );
}

// ---------------------------------------------------------------------------
// Full Studio replay helpers
// ---------------------------------------------------------------------------

fn studio_input(relation: &str, key: &str, tuple: Value) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: relation.into(),
        key: WorldKey::from_str(key),
        tuple: TupleRecord::from_batch_fields(tuple.as_object().unwrap()).to_tuple(),
    }
}

/// The declared F8 map from the managed catalogue to Studio's relations. The
/// managed `status` attribute and the directive relation have no Studio form;
/// the map says so instead of a helper silently skipping them (CQ-S1).
fn projection_map() -> ProjectionMap {
    let rm = |rel: &str, fields: &[&str], dropped: &[&str]| RelationMap {
        source: rel.into(),
        dest: rel.into(),
        key_field: "id".into(),
        fields: fields.iter().map(|f| ((*f).into(), (*f).into())).collect(),
        dropped_fields: dropped.iter().map(|f| (*f).into()).collect(),
    };
    ProjectionMap {
        relations: vec![
            rm(MOTIFS, &[], &["status"]),
            rm(USES, &["motif", "song"], &[]),
            rm(SONGS, &[], &[]),
        ],
        excluded_relations: [DIRECTIVES.to_string()].into_iter().collect(),
    }
}

/// Managed rows to Studio batch operations through the declared map.
fn project(before: &Rows, after: &Rows) -> Vec<WorldBatchOp> {
    projection_map()
        .mapped_edits(before, after)
        .iter()
        .map(|e| match &e.new {
            Some(f) => {
                let obj: serde_json::Map<String, Value> = f
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                studio_input(&e.id.relation, &e.id.key, Value::Object(obj))
            }
            None => WorldBatchOp::Remove {
                relation: e.id.relation.clone(),
                key: WorldKey::from_str(&e.id.key),
            },
        })
        .collect()
}

fn studio_pin(w: &WorldSession) -> Pin {
    Pin {
        manifest_digest: w.manifest().digest(),
        revision_seq: w.current_revision(),
        revision_digest: w.current_revision_digest().unwrap(),
    }
}

fn variant(nominal: &str, name: &str) -> Value {
    json!({"type":"sum", "nominal":nominal, "variant":name, "args":[]})
}

fn occurrence_inputs() -> [WorldBatchOp; 5] {
    [
        studio_input(
            "identity::recordings",
            "take-evidence",
            json!({"id":"take-evidence", "song":EVIDENCE_SONG, "pcm":"synthetic-pcm", "ms":200_000}),
        ),
        studio_input(
            "identity::selected",
            EVIDENCE_SONG,
            json!({"song":EVIDENCE_SONG, "recording":"take-evidence"}),
        ),
        studio_input(
            "claims::subjects",
            "occurrence_of@take-evidence",
            json!({"id":"occurrence_of@take-evidence", "recording":"take-evidence", "concept":"occurrence_of"}),
        ),
        studio_input(
            "claims::runs",
            "occurrence-run",
            json!({"id":"occurrence-run", "subject":"occurrence_of@take-evidence", "pcm":"synthetic-pcm",
                   "tool":"motif_finder", "source":variant("claims::Source", "Measured"),
                   "output":"synthetic-run", "current":true}),
        ),
        studio_input(
            CLAIMS,
            STUDIO_CLAIM,
            json!({"id":STUDIO_CLAIM, "run":"occurrence-run", "about":"take-evidence", "concept":"occurrence_of",
                   "value":OLD, "status":variant("claims::Status", "Proven"), "checker":"occurrence_checker",
                   "basis":"synthetic checked occurrence"}),
        ),
    ]
}

fn decision_key(song: &str, motif: &str) -> String {
    json!([song, motif]).to_string()
}

fn candidate(world: &WorldSession, decision: &str, entity: &str) -> Option<String> {
    world
        .explain_decision_for(decision, entity)
        .unwrap()
        .and_then(|explanation| explanation.winning_candidate)
}

fn member_candidate(world: &WorldSession, song: &str, motif: &str) -> Option<String> {
    candidate(world, MEMBERSHIP, &decision_key(song, motif))
}

// ---------------------------------------------------------------------------

fn run(studio: &Path, scratch: &Path) {
    let sources = load_studio(studio);
    println!(
        "Studio sources: {} modules, digest {}.",
        sources.len(),
        source_digest(&sources).to_hex()
    );
    let studio_head = std::process::Command::new("git")
        .arg("-C")
        .arg(studio)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into());
    println!("Studio git HEAD {studio_head} (read-only).");
    std::fs::create_dir(scratch).expect("scratch directory must be new");
    let managed_root = scratch.join("checked-catalogue");
    let decision_root = scratch.join("studio-model");
    let sch = schema();
    let seed = seed_rows();

    // -- Managed world: genesis and seed through the checked path.
    let policy = policy();
    let admitted = fin(admit_schema2(&policy, |_| None, &mut meter()).expect("admitted policy"));
    let genesis =
        v2::init(&managed_root, "studio-curated-motifs", admitted.policy()).expect("genesis");
    let seed_request = v2::preview_unit(
        &managed_root,
        genesis,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right: seed.clone(),
        }],
        "studio-seed",
        Purpose::Direct,
        budget(),
    )
    .expect("seed unit");
    let seed_receipt = v2::apply_unit(&managed_root, &seed_request, budget()).expect("seed");
    let origin = seed_receipt.child;
    println!(
        "Seeded the managed catalogue at revision {} ({} rows: draft/canonical motifs, two uses, directive {DIRECTIVE}).",
        origin.revision_seq,
        seed.len()
    );
    let goal = Goal {
        origin,
        dest_origin: origin,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            st: vec![],
            rewires: vec![Rewire {
                victim: row(MOTIFS, OLD),
                into: row(MOTIFS, NEW),
            }],
            // The consolidation directive is retired with the motif, not rewired.
            retire: vec![Retirement {
                relation: DIRECTIVES.into(),
                arrow: "from".into(),
                victim: row(MOTIFS, OLD),
            }],
            ..Default::default()
        },
    };
    let intent = BoundIntent {
        goal: doc_ref(&goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };

    // -- Full Studio program: separate world, synthetic occurrence/claim rows.
    let mut world = WorldSession::from_program_with_sources(&decision_root, "main", &sources)
        .expect("open Studio's full executable BrixMS model");
    println!(
        "Studio program {}.",
        world.manifest().program_digest.to_hex()
    );
    let studio_before = world
        .apply_batch(WorldBatch::new(
            0,
            "studio-seed",
            project(&Rows::new(), &seed)
                .into_iter()
                .chain(occurrence_inputs())
                .collect(),
        ))
        .expect("seed Studio memberships and a synthetic occurrence claim");
    let old_key = decision_key(EVIDENCE_SONG, OLD);
    assert_eq!(
        member_candidate(&world, EVIDENCE_SONG, OLD).as_deref(),
        Some("suggested")
    );
    assert_eq!(
        member_candidate(&world, "song-b", OLD).as_deref(),
        Some("member")
    );
    assert_eq!(
        candidate(&world, STANDING, STUDIO_CLAIM).as_deref(),
        Some("established")
    );
    let old_evidence = world
        .request_decision_evidence(
            studio_before.revision_seq,
            MEMBERSHIP,
            &old_key,
            Vec::new(),
            true,
        )
        .expect("capture portable old Suggested decision evidence");
    let old_claim = world
        .get(CLAIMS, &WorldKey::from_str(STUDIO_CLAIM))
        .unwrap()
        .unwrap();

    // -- 1. Plot from the exact seed pin; two sufficient budgets agree.
    let plan = match fin(plot(&managed_root, &goal, origin, &[], &mut meter(), budget()).unwrap()) {
        Plot::Ready(p) => p,
        other => panic!("expected a ready plan: {other:?}"),
    };
    let mut small = Meter::new(MeterLimits {
        work: 5_000_000,
        bytes: 50_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls: 1000,
        depth: 256,
        matches: 100_000,
        attempts: 100_000,
    });
    let again = match fin(plot(
        &managed_root,
        &goal,
        origin,
        &[],
        &mut small,
        Budget::new(900_000, 64),
    )
    .unwrap())
    {
        Plot::Ready(p) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        plan.canonical_bytes().unwrap(),
        again.canonical_bytes().unwrap()
    );
    assert_eq!(plan.units.len(), 2);
    println!(
        "Plot at the seed pin: plan {} with {} units ({} + {} steps); two sufficient budgets gave identical bytes.",
        plan.id().unwrap().to_hex(),
        plan.units.len(),
        plan.units[0].steps.len(),
        plan.units[1].steps.len()
    );
    let all_rules: Vec<Rule> = (0..plan.units.len())
        .flat_map(|u| unit_rules(&plan, u))
        .collect();
    let oracle_target = oracle_replay(&sch, &seed, &all_rules);
    assert_eq!(rows_digest(&oracle_target), plan.units[1].after.0);
    let succ = |old_use: &str| {
        successor_id(
            &goal.origin.manifest_digest,
            &row(USES, old_use),
            &[("motif".to_owned(), &goal.spec.rewires[0])],
        )
    };
    for (old_use, song) in OLD_USES {
        assert_eq!(
            oracle_target[&succ(old_use)],
            fields(&[("motif", NEW), ("song", song)])
        );
    }
    assert!(oracle_target.keys().all(|k| k.relation != DIRECTIVES));
    assert!(oracle_target
        .values()
        .all(|f| f.get("from").is_none() || f.get("from") != f.get("into")));
    println!(
        "The independent oracle replay of both units reaches the same target (rows digest equal): both canonical successors, no directive row, no from == into row."
    );

    // -- 4. Negative runs from the seed pin; every refusal leaves HEAD unchanged.
    let drop_rows = |uses: &[(&str, &str)]| {
        let mut left = Rows::from([(row(MOTIFS, OLD), fields(&[("status", "draft")]))]);
        let mut keep = Rows::new();
        for (k, song) in uses {
            left.insert(row(USES, k), fields(&[("motif", OLD), ("song", song)]));
            left.insert(row(SONGS, song), fields(&[]));
            keep.insert(row(SONGS, song), fields(&[]));
        }
        left.insert(
            row(DIRECTIVES, DIRECTIVE),
            fields(&[("from", OLD), ("into", NEW)]),
        );
        left.insert(row(MOTIFS, NEW), fields(&[("status", "canonical")]));
        keep.insert(row(MOTIFS, NEW), fields(&[("status", "canonical")]));
        Rule {
            left,
            right: keep.clone(),
            interface: keep,
        }
    };
    let omitted = v2::unchecked_request(
        &managed_root,
        origin,
        vec![drop_rows(&OLD_USES[..1])],
        "omit-use-b-old",
        Purpose::Direct,
    )
    .unwrap_err();
    let PreviewError::Blocked(witness) = &omitted else {
        panic!("{omitted:?}")
    };
    println!(
        "Omitting use-b-old: dangling witness {witness:?}. HEAD stayed at revision {}.",
        origin.revision_seq
    );
    let canonical = Rule {
        left: Rows::from([
            (row(MOTIFS, NEW), fields(&[("status", "canonical")])),
            (row(MOTIFS, OLD), fields(&[("status", "draft")])),
            (
                row(DIRECTIVES, DIRECTIVE),
                fields(&[("from", OLD), ("into", NEW)]),
            ),
        ]),
        interface: Rows::from([(row(MOTIFS, OLD), fields(&[("status", "draft")]))]),
        right: Rows::from([(row(MOTIFS, OLD), fields(&[("status", "draft")]))]),
    };
    let denied = refuse(&managed_root, origin, vec![canonical], "retire-canonical");
    println!(
        "Retiring the canonical motif (with its directive): refused, kind {:?}, gate {:?}, rows {:?}; the retained dual replays; HEAD unchanged.",
        denied.kind, denied.gate, denied.rows
    );
    let sneaky = refuse(
        &managed_root,
        origin,
        vec![drop_rows(&OLD_USES)],
        "uses-and-motif-together",
    );
    println!(
        "Deleting both uses together with the motif: refused, gate {:?}; the parent-side count binds; HEAD unchanged.",
        sneaky.gate
    );

    // -- 2. Execute unit 0 from its real pin, verify from separate opens.
    fin(verify_plan(
        &managed_root,
        &goal,
        &intent,
        origin,
        &plan,
        &mut meter(),
        budget(),
    )
    .unwrap());
    let r0 = fin(execute_next(
        &managed_root,
        &goal,
        &intent,
        origin,
        &plan,
        &mut meter(),
        budget(),
    )
    .unwrap());
    proof::verify(&managed_root, &r0, budget()).expect("verify unit 0");
    let after0 = oracle_replay(&sch, &seed, &unit_rules(&plan, 0));
    assert_eq!(r0.result_digest, logical_result_digest(&after0, &sch));
    let Finish::Remaining(items) =
        fin(check_goal(&managed_root, &goal, r0.child, &[], &mut meter()).unwrap())
    else {
        panic!("unit 0 cannot complete the goal")
    };
    for (old_use, _) in OLD_USES {
        let s = succ(old_use);
        assert!(items
            .iter()
            .any(|i| i.satisfied && i.item == format!("successor:{}/{}", s.relation, s.key)));
    }
    println!(
        "Unit 0 committed and verified: revision {} {}. Both successors are present; the result digest equals the oracle rows' digest.",
        r0.child.revision_seq,
        r0.child.revision_digest.to_hex()
    );

    // Retry of the first intent/key through `execute_next` after HEAD advanced:
    // the historical plan still verifies and the old receipt answers.
    let head = head_bytes(&managed_root);
    fin(verify_plan(
        &managed_root,
        &goal,
        &intent,
        origin,
        &plan,
        &mut meter(),
        budget(),
    )
    .unwrap());
    let retry = fin(execute_next(
        &managed_root,
        &goal,
        &intent,
        origin,
        &plan,
        &mut meter(),
        budget(),
    )
    .unwrap());
    assert!(retry.is_idempotent_replay && retry.child == r0.child);
    assert_eq!(head_bytes(&managed_root), head);
    println!("Retrying unit 0's intent and key returned the old receipt; HEAD did not move.");

    // Replot on the actual HEAD with the original goal; unit 1 finishes.
    let plan1 =
        match fin(plot(&managed_root, &goal, r0.child, &[], &mut meter(), budget()).unwrap()) {
            Plot::Ready(p) => p,
            other => panic!("{other:?}"),
        };
    assert_eq!(plan1.current, r0.child);
    assert_eq!(plan1.units.len(), 1);
    assert_eq!(plan1.units[0].after, plan.units[1].after);
    let r1 = fin(execute_next(
        &managed_root,
        &goal,
        &intent,
        r0.child,
        &plan1,
        &mut meter(),
        budget(),
    )
    .unwrap());
    assert_eq!(
        r1.result_digest,
        logical_result_digest(&oracle_target, &sch)
    );
    let record = record_of(&managed_root, r1.child.revision_seq);
    assert_eq!(
        record.finish.as_ref().map(|f| f.outcome.as_str()),
        Some("satisfied")
    );
    for site in &record.sites {
        for report in &site.reports {
            let side = match report.judged_at.side {
                Side::Parent => "parent",
                Side::Result => "result",
            };
            let kind = match &report.evidence {
                GateEvidence::Decision { .. } => "decision bundle",
                GateEvidence::Kernel { .. } => "kernel certificate",
            };
            println!(
                "  gate {} [{:?}, {kind}] at {:?}: judged in the {side} world of the unit whose parent is revision {}, subject {:?}, positive={}",
                report.target.gate,
                report.target.role,
                site.site,
                report.judged_at.parent.revision_seq,
                report
                    .target
                    .subject
                    .as_ref()
                    .map(|s| format!("{}/{}", s.relation, s.key)),
                report.is_positive()
            );
        }
    }
    assert!(record.sites.iter().any(|s| s.site == Site::Finish));
    let Plot::Satisfied(completion) =
        fin(plot(&managed_root, &goal, r1.child, &[], &mut meter(), budget()).unwrap())
    else {
        panic!("the goal must be complete")
    };
    fin(verify_completion(
        &managed_root,
        &goal,
        &intent,
        r1.child,
        &completion,
        &mut meter(),
    )
    .unwrap());
    println!(
        "Unit 1 (Finish) committed and verified: revision {} {}. The completion verifies against the original goal.",
        r1.child.revision_seq,
        r1.child.revision_digest.to_hex()
    );

    // Every published record, verified from its retained goal and history by
    // the independent implementation.
    for seq in 1..=r1.child.revision_seq {
        let supplied = published(&managed_root, &policy, seq);
        let (answer, _) = oracle_ops_support::oracle("record", &supplied);
        let verification = oracle_ops_support::result_of(&answer)["verification"].clone();
        assert_eq!(verification["verified"], true, "revision {seq}");
        // The seed is a direct unit. Both migration units retain their goal.
        assert_eq!(verification["intent_checked"], seq > origin.revision_seq);
    }
    println!(
        "The independent oracle verified all {} published records.",
        r1.child.revision_seq
    );

    // Fresh-process replay of both receipts and the completion.
    let packet_path = scratch.join("receipts.json");
    std::fs::write(
        &packet_path,
        serde_json::to_vec(&Packet {
            goal: goal.clone(),
            receipts: vec![r0.clone(), r1.clone()],
            completion,
            final_target: r1.child,
        })
        .unwrap(),
    )
    .unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--child")
        .arg(&managed_root)
        .arg(&packet_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    print!("{}", String::from_utf8_lossy(&out.stdout));

    // -- 3. Replay the verified row changes through the full Studio program.
    let ops = project(&seed, &oracle_target);
    println!(
        "Mapped delta through the declared projection map: {} operations. Managed revision {} and Studio revision {} are different worlds.",
        ops.len(),
        r1.child.revision_seq,
        studio_before.revision_seq
    );
    let unchecked = world
        .preview_batch(&WorldBatch::new(
            studio_before.revision_seq,
            "unchecked-control",
            ops.iter()
                .filter(|op| !(op.relation() == USES && op.key().to_string() == "use-b-old"))
                .cloned()
                .collect(),
        ))
        .expect("ordinary Studio preview permits a stale membership");
    let stale = unchecked
        .explain_decision_for(MEMBERSHIP, &decision_key("song-b", OLD))
        .unwrap()
        .unwrap();
    assert_eq!(stale.winning_candidate.as_deref(), Some("member"));
    println!("An unchecked Studio preview that omits use-b-old still settled Member for the retired motif.");
    let studio_after = world
        .apply_batch(WorldBatch::new(
            studio_before.revision_seq,
            "studio-cutover",
            ops,
        ))
        .expect("settle the full Studio model after the checked catalogue delta");
    for (_, song) in OLD_USES {
        assert_eq!(
            member_candidate(&world, song, NEW).as_deref(),
            Some("member")
        );
        assert_eq!(member_candidate(&world, song, OLD), None);
    }
    assert_eq!(member_candidate(&world, EVIDENCE_SONG, OLD), None);
    assert_eq!(
        candidate(&world, STANDING, STUDIO_CLAIM).as_deref(),
        Some("established")
    );
    assert_eq!(
        world
            .get(CLAIMS, &WorldKey::from_str(STUDIO_CLAIM))
            .unwrap(),
        Some(old_claim)
    );
    // F8: the typed projection, recomputed from both worlds' rows at the pins.
    {
        let map = projection_map();
        let edge = Edge {
            parent: origin,
            child: r1.child,
        };
        let (store, _) = PinnedStore::open_proof_world(&managed_root).expect("managed store");
        let program = WorldProgram {
            root: decision_root.clone(),
        };
        let (before_pin, after_pin) = (
            Pin {
                manifest_digest: world.manifest().digest(),
                revision_seq: studio_before.revision_seq,
                revision_digest: world
                    .pin_revision(studio_before.revision_seq)
                    .unwrap()
                    .revision_digest(),
            },
            studio_pin(&world),
        );
        let receipt = fin(build_projection_receipt(
            &store,
            &program,
            &map,
            edge,
            before_pin,
            after_pin,
            &mut meter(),
        )
        .expect("projection receipt"));
        let expected = ProjectionTarget {
            source: edge,
            program_before: before_pin,
            program_after: after_pin,
            mapping: doc_ref(&map).unwrap(),
            required_scope: InventoryScope::RegisteredWorld,
        };
        let vp = fin(
            verify_projection(&store, &program, &expected, &receipt, &map, &mut meter())
                .expect("the projection verifies against both worlds' rows"),
        );
        println!(
            "F8 projection verified: receipt {}, {} mapped edits over {} covered relations; declared exclusions {:?}; coverage gaps {:?}.",
            vp.receipt().digest.to_hex(),
            vp.mapped_delta().len(),
            vp.covered_relations().len(),
            vp.excluded_relations(),
            vp.destination_gaps()
        );
    }
    let destination_key = decision_key("song-a", NEW);
    let destination_evidence = world
        .request_decision_evidence(
            studio_after.revision_seq,
            MEMBERSHIP,
            &destination_key,
            Vec::new(),
            true,
        )
        .expect("capture fresh Member evidence at the destination");
    let reopened = WorldSession::open(&decision_root).expect("reopen Studio's decision history");
    reopened
        .use_decision_evidence(
            &old_evidence,
            studio_before.revision_seq,
            MEMBERSHIP,
            &old_key,
            Vec::new(),
        )
        .expect("old Suggested receipt verifies at its original revision");
    assert!(reopened
        .use_decision_evidence(
            &old_evidence,
            studio_after.revision_seq,
            MEMBERSHIP,
            &old_key,
            Vec::new()
        )
        .is_err());
    reopened
        .use_decision_evidence(
            &destination_evidence,
            studio_after.revision_seq,
            MEMBERSHIP,
            &destination_key,
            Vec::new(),
        )
        .expect("fresh Member evidence verifies at the destination");
    println!(
        "Studio revision {}: Member on {NEW} for song-a and song-b; the old membership targets ({OLD}) disappeared for both songs; the occurrence stayed Established.",
        studio_after.revision_seq
    );
    println!(
        "The Suggested receipt verifies only at its original Studio revision {}; fresh Member evidence verifies at revision {}.",
        studio_before.revision_seq, studio_after.revision_seq
    );
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [flag, root, packet] if flag == "--child" => child(Path::new(root), Path::new(packet)),
        [studio, scratch] => run(Path::new(studio), Path::new(scratch)),
        _ => {
            eprintln!("Usage: studio_transition_cutover STUDIO_ROOT NEW_DIR");
            std::process::exit(2);
        }
    }
}
