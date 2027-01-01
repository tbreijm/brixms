//! Beta 1 lane H: historical controls pinned at 5f4cb98.
//!
//! Part 1 holds CONTROLS: authority fixes (8a71fa7) that must stay enforced.
//! Part 2 holds KNOWN GAP reproductions: each asserts TODAY's behaviour, so a
//! later lane that fixes a gap must consciously flip the matching test.
//! Ids refer to the Astra findings in beta1-checkpoints (A-*, C-*, V-*).

use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Base, Preview, PreviewError, Relation, RowId, Rows,
    Rule, Schema,
};
use brix_kb::world::{WorldBatch, WorldError, WorldSession};
use brix_lower::{lower_finite_decision_plan, FiniteDecisionRuntime, FINITE_DECISION_PROFILE};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("beta1-h-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn id(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}

fn plain_schema(relation: &str, key_field: &str) -> Schema {
    Schema {
        relations: BTreeMap::from([(
            relation.into(),
            Relation {
                key_field: key_field.into(),
                attributes: BTreeMap::new(),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}

fn change(left: Rows, right: Rows) -> Rule {
    Rule {
        left,
        interface: Rows::new(),
        right,
    }
}

fn commit(root: &Path, base: Base, schema: &Schema, rule: &Rule, key: &str) -> Base {
    let Preview::Ready { result_digest, .. } = preview(root, base, schema, rule).unwrap() else {
        panic!("blocked {key}");
    };
    apply(root, base, schema, rule, key, result_digest).unwrap();
    current_base(root).unwrap()
}

// ---------------------------------------------------------------- controls

/// CONTROL A-2 (fixed in 8a71fa7): a Result-snapshot `incoming_count` gate
/// input lets a transition delete the witnesses that would deny it, so the
/// schema is rejected outright. Authority binds to the parent snapshot.
#[test]
fn control_a2_result_snapshot_incoming_count_is_invalid_schema() {
    let schema: Schema = serde_json::from_value(json!({
        "relations": {
            "motif": { "key_field": "id", "attributes": {}, "arrows": {} },
            "block": { "key_field": "id", "attributes": {}, "arrows": { "target": "motif" } }
        },
        "equations": [],
        "gates": { "retire_only_unblocked": {
            "on": { "remove": "motif" },
            "source": "input n: Int\npropose yes() priority 1 when n == 0 = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n",
            "inputs": { "n": { "snapshot": "result", "ty": "int",
                "source": { "kind": "incoming_count", "relation": "block", "arrow": "target" }
            }}
        }}
    }))
    .unwrap();
    let dir = Scratch::new("a2");
    assert!(matches!(
        init(&dir.world(), "a2", &schema),
        Err(PreviewError::InvalidSchema)
    ));
}

/// CONTROL A-4 (fixed in 8a71fa7): the managed writer only accepts the opaque
/// `CheckedTransition` built inside `apply` from the live parent. Through the
/// public API this shows as: a stale parent is refused with
/// `StaleBaseRevision`, a wrong result digest with `ResultMismatch`, and
/// neither moves the head. (That no raw-digest writer is reachable is a
/// compile-time property of `pub(in crate::world)` and is covered by the
/// unit tests in `session/managed_tests.rs`, not reproducible from here.)
#[test]
fn control_a4_managed_publication_refuses_stale_parent_and_forged_digest() {
    let schema = plain_schema("r", "id");
    let dir = Scratch::new("a4");
    let root = dir.world();
    let base0 = init(&root, "a4", &schema).unwrap();
    let row = |k: &str| Rows::from([(id("r", k), BTreeMap::new())]);
    let insert_a = change(Rows::new(), row("a"));
    let insert_b = change(Rows::new(), row("b"));
    let Preview::Ready {
        result_digest: stale_digest,
        ..
    } = preview(&root, base0, &schema, &insert_b).unwrap()
    else {
        panic!("blocked")
    };
    let head = commit(&root, base0, &schema, &insert_a, "a");
    assert_eq!(head.revision_seq, 1);

    let stale = apply(&root, base0, &schema, &insert_b, "b", stale_digest);
    assert!(matches!(
        stale,
        Err(PreviewError::World(WorldError::StaleBaseRevision {
            expected: 0,
            current: 1
        }))
    ));
    let Preview::Ready { result_digest, .. } = preview(&root, head, &schema, &insert_b).unwrap()
    else {
        panic!("blocked")
    };
    // A digest that is not the recomputed result digest of this rule is refused.
    assert!(matches!(
        apply(&root, head, &schema, &insert_b, "b2", stale_digest),
        Err(PreviewError::ResultMismatch)
    ));
    assert_eq!(current_base(&root).unwrap(), head);
    // The honest path still publishes and verifies.
    let receipt = apply(&root, head, &schema, &insert_b, "b3", result_digest).unwrap();
    verify(
        &root,
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .unwrap();
}

// ------------------------------------------------------------ known gaps

const SONGS: &str = r#"
rel input songs: { id: Str, n: Int } key id
rel input notes: { id: Str } key id
decide total for s in songs per id { propose count priority 1 when true = s.n }
"#;

fn world_batch(base: u64, operations: Value) -> WorldBatch {
    WorldBatch::from_json(&json!({
        "schema":"brix.world.batch@1", "expected_base_revision":base,
        "idempotency_key":format!("batch-{base}"), "operations":operations
    }))
    .unwrap()
}

/// KNOWN GAP A-3: a decision value is stable across a disjoint delta, yet the
/// receipt pinned at the old revision no longer verifies at the new pin. There
/// is no separate `value_impact` / `receipt_valid_at` answer today.
#[test]
fn known_gap_a3_stable_value_with_expired_receipt() {
    let dir = Scratch::new("a3");
    let sources = BTreeMap::from([("root".into(), SONGS.into())]);
    let mut world = WorldSession::from_program_with_sources(&dir.0, "root", &sources).unwrap();
    world
        .apply_batch(world_batch(
            0,
            json!([
                {"op":"upsert","relation":"root::songs","key":"s","tuple":{"id":"s","n":1}}
            ]),
        ))
        .unwrap();
    let receipt = world
        .request_decision_evidence(1, "root::total", "s", vec![], true)
        .unwrap();
    world
        .use_decision_evidence(&receipt, 1, "root::total", "s", vec![])
        .unwrap();
    world
        .apply_batch(world_batch(
            1,
            json!([
                {"op":"upsert","relation":"root::notes","key":"n","tuple":{"id":"n"}}
            ]),
        ))
        .unwrap();
    let later = world
        .decision_target(2, "root::total", "s", vec![])
        .unwrap();
    // The decision value and candidate are unchanged...
    assert_eq!(later.value_digest, receipt.target.value_digest);
    assert_eq!(later.candidate, receipt.target.candidate);
    // ...but the revision binding moved, and the old receipt is refused at q.
    assert_ne!(later.revision_digest, receipt.target.revision_digest);
    assert!(world
        .use_decision_evidence(&receipt, 2, "root::total", "s", vec![])
        .is_err());
    // It stays valid at its own pin.
    world
        .use_decision_evidence(&receipt, 1, "root::total", "s", vec![])
        .unwrap();
}

/// KNOWN GAP C-13 (Str half): Str ordering in finite decisions. `<` is
/// rejected at lowering; `<=`, `>` and `>=` lower but fault at run time with an
/// `OperandShape` ordering fault. The Date half of C-13 is closed by native
/// Date (lane D, see `control_c13_native_date_orders_chronologically`); Str
/// bytewise order (owner D-CMP-1) is still to be built, so this stays pinned.
#[test]
fn known_gap_c13_str_ordering_unsupported_in_finite_decisions() {
    let source = |op: &str| {
        format!(
            "rule r() = \"2024-01-01\" {op} \"2024-02-01\"\n\
             propose p(r) priority 1 when r == true = true\ncommit c from (p)\n"
        )
    };
    let module = brix_syntax::parse(&source("<")).unwrap();
    let err = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap_err();
    assert_eq!(
        format!("{err:?}"),
        "UnsupportedStringOperator { operator: \"<\" }"
    );
    for op in ["<=", ">", ">="] {
        let module = brix_syntax::parse(&source(op)).unwrap();
        let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
        let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
        assert!(!run.is_selected(), "{op}");
        let fault = format!("{:?}", run.first_fault().expect("ordering faults"));
        assert!(
            fault.contains("ordering requires operands of the same numeric type"),
            "{op}: {fault}"
        );
    }
}

/// CONTROL C-13 (Date half; was part of the known gap above): the same two
/// ISO dates, written as native `date("...")` literals, order chronologically
/// for all six relations with no fault and no change to the `<` admission.
#[test]
fn control_c13_native_date_orders_chronologically() {
    for (op, expected) in [
        ("<", true),
        ("<=", true),
        (">", false),
        (">=", false),
        ("==", false),
        ("!=", true),
    ] {
        let source = format!(
            "rule r() = date(\"2024-01-01\") {op} date(\"2024-02-01\")\n\
             propose p(r) priority 1 when r == true = true\ncommit c from (p)\n"
        );
        let module = brix_syntax::parse(&source).unwrap();
        let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE)
            .unwrap_or_else(|e| panic!("{op}: {e:?}"));
        let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
        assert!(run.first_fault().is_none(), "{op}: {:?}", run.first_fault());
        assert_eq!(run.is_selected(), expected, "{op}");
    }
}

/// CONTROL C-9 (was a KNOWN GAP; closed by Astra X1-7, commit 0072a01): the
/// encoded scan footprint (key-field name in every tuple) is charged at
/// preview, so a child the verifier could not replay is never published.
#[test]
fn control_c9_checked_child_cannot_exceed_verifier_scan_budget() {
    let schema = plain_schema("r", &"i".repeat(8192));
    let dir = Scratch::new("c9");
    let root = dir.world();
    let base = init(&root, "c9", &schema).unwrap();
    let right = (0..1024)
        .map(|k| (id("r", &k.to_string()), BTreeMap::new()))
        .collect();
    let rule = change(Rows::new(), right);
    assert!(matches!(
        preview(&root, base, &schema, &rule),
        Err(PreviewError::BudgetExceeded)
    ));
    assert_eq!(current_base(&root).unwrap(), base);
}

/// KNOWN GAP A-1: delete-then-reinsert of one key is accepted sequentially
/// (G -> H frees k, H -> J recreates it) although the two rules are disjoint
/// in the S1-S3 sense and the swapped order fails `KeyOccupied` at G.
#[test]
fn known_gap_a1_sequential_key_reuse_swap() {
    let schema = plain_schema("r", "id");
    let key = id("r", "k");
    let singleton = Rows::from([(key.clone(), BTreeMap::new())]);
    let insert = change(Rows::new(), singleton.clone());
    let delete = change(singleton, Rows::new());
    let dir = Scratch::new("a1");
    let root = dir.world();
    let empty = init(&root, "a1", &schema).unwrap();
    let g = commit(&root, empty, &schema, &insert, "seed");
    assert!(matches!(
        preview(&root, g, &schema, &insert),
        Err(PreviewError::KeyOccupied(row)) if row == key
    ));
    let h = commit(&root, g, &schema, &delete, "free");
    let j = commit(&root, h, &schema, &insert, "reuse");
    assert_eq!(j.revision_seq, g.revision_seq + 2);
}

/// V-17 (migrated to managed ProofPolicyV2; legacy gated schemas are refused):
/// two removals whose authorization gates each read the other row at the unit
/// parent snapshot publish together as one managed unit (single rule or two-step
/// unit), whereas splitting across two published revisions blocks the second unit
/// as `GateInconclusive`.
#[test]
fn known_gap_v17_mutually_guarded_removals_only_publish_jointly() {
    use brix_kb::world::transition_preview::proof_gate::decision::{
        profile_ref, DecisionInput, DecisionRequirement,
    };
    use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
    use brix_kb::world::transition_preview::proof_publication::{self, v2 as proof};
    use brix_kb::world::transition_preview::{AttrType, GateSource};
    use brix_kernel::Budget;

    let legacy_gate = |remove: &str, required: &str| {
        json!({
            "on": {"remove": remove},
            "source": "input ok: Bool\npropose yes() priority 1 when ok = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n",
            "inputs": {"ok": {"snapshot": "parent", "ty": "bool", "source": {
                "kind": "fixed", "row": {"relation": required, "key": "k"}, "field": "ok"
            }}}
        })
    };
    let rel = json!({"key_field": "id", "attributes": {"ok": "bool"}, "arrows": {}});
    let legacy_schema: Schema = serde_json::from_value(json!({
        "relations": {"a": rel, "b": rel}, "equations": [],
        "gates": {"remove_a": legacy_gate("a", "b"), "remove_b": legacy_gate("b", "a")}
    }))
    .unwrap();
    let dir = Scratch::new("v17");
    assert!(matches!(
        init(&dir.0.join("legacy"), "legacy", &legacy_schema),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));

    let mut plain = legacy_schema;
    plain.gates.clear();
    let make_gate = |remove: &str, required: &str| {
        proof::GateV2::decision(
            proof::GateOn::Row {
                relation: remove.into(),
                change: proof::Change::Remove,
            },
            ProofGateRole::Authorization,
            DecisionRequirement {
                source: "input ok: Bool\npropose yes() priority 1 when ok = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n".into(),
                inputs: BTreeMap::from([(
                    "ok".into(),
                    DecisionInput {
                        read: GateSource::Fixed {
                            row: id(required, "k"),
                            field: "ok".into(),
                        },
                        ty: AttrType::Bool,
                    },
                )]),
                profile: profile_ref(),
            },
        )
    };
    let actions = BTreeMap::from([
        (
            "a".into(),
            proof::RelationActions {
                add: proof::Grant::Permit,
                remove: proof::Grant::RequireProof,
                update: proof::Grant::Deny,
            },
        ),
        (
            "b".into(),
            proof::RelationActions {
                add: proof::Grant::Permit,
                remove: proof::Grant::RequireProof,
                update: proof::Grant::Deny,
            },
        ),
    ]);
    let policy = proof::ProofPolicyV2::new(
        plain,
        actions,
        BTreeMap::from([
            ("remove_a".into(), make_gate("a", "b")),
            ("remove_b".into(), make_gate("b", "a")),
        ]),
        Vec::new(),
    )
    .with_preconditions(vec!["a".into(), "b".into()]);
    let rows = |names: &[&str]| -> Rows {
        names
            .iter()
            .map(|n| (id(n, "k"), BTreeMap::from([("ok".into(), "true".into())])))
            .collect()
    };
    let publish = |root: &Path, base: Base, steps: Vec<Rule>, key: &str| -> Base {
        let req = proof::preview_unit(
            root,
            base,
            steps,
            key,
            proof::Purpose::Direct,
            Budget::new(5_000_000, 64),
        )
        .unwrap();
        let receipt = proof::apply_unit(root, &req, Budget::new(5_000_000, 64)).unwrap();
        proof_publication::verify(root, &receipt, Budget::new(5_000_000, 64)).unwrap();
        receipt.child
    };
    for (world, first) in [("joint", ""), ("a-first", "a"), ("b-first", "b")] {
        let root = dir.0.join(world);
        let base = proof::init(&root, world, &policy).unwrap();
        let parent = publish(
            &root,
            base,
            vec![change(Rows::new(), rows(&["a", "b"]))],
            "seed",
        );
        if world == "joint" {
            let child = publish(
                &root,
                parent,
                vec![
                    change(rows(&["a"]), Rows::new()),
                    change(rows(&["b"]), Rows::new()),
                ],
                "remove-both",
            );
            assert_eq!(child.revision_seq, 2);
            continue;
        }
        let second = if first == "a" { "b" } else { "a" };
        let child = publish(
            &root,
            parent,
            vec![change(rows(&[first]), Rows::new())],
            "first",
        );
        let blocked = proof::preview_unit(
            &root,
            child,
            vec![change(rows(&[second]), Rows::new())],
            "second",
            proof::Purpose::Direct,
            Budget::new(5_000_000, 64),
        );
        assert!(matches!(
            blocked,
            Err(PreviewError::GateInconclusive { gate, .. }) if gate == format!("remove_{second}")
        ));
        assert_eq!(current_base(&root).unwrap(), child);
    }
}
