//! Decision gates on checked world transitions: allow, deny, inconclusive,
//! trigger scope, snapshot choice, policy pinning, and policy validation.

use super::{apply, init, preview, verify};
use crate::world::transition_preview::{
    current_base, AttrType, Base, DecisionGate, GateInput, GateReport, GateScalar, GateSnapshot,
    GateSource, GateTrigger, Preview, PreviewError, Relation, RowId, Rows, Rule, Schema, Violation,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-transition-gate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn root(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ALLOW_WHEN_ZERO: &str = "input open: Int\n\
propose allow() priority 1 when open == 0 = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

fn relation(attributes: &[(&str, AttrType)], arrows: &[(&str, &str)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attributes
            .iter()
            .map(|(a, ty)| (a.to_string(), *ty))
            .collect(),
        arrows: arrows
            .iter()
            .map(|(a, t)| (a.to_string(), t.to_string()))
            .collect(),
    }
}

fn gate_with(source: &str, snapshot: GateSnapshot, review: &str, ty: GateScalar) -> DecisionGate {
    DecisionGate {
        on: GateTrigger::Remove("motifs".into()),
        source: source.into(),
        inputs: BTreeMap::from([(
            "open".to_string(),
            GateInput {
                snapshot,
                source: GateSource::Fixed {
                    row: id("reviews", review),
                    field: "open".into(),
                },
                ty,
            },
        )]),
    }
}

fn schema_with(gate: DecisionGate) -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motifs".to_string(), relation(&[], &[])),
            ("uses".to_string(), relation(&[], &[("motif", "motifs")])),
            (
                "reviews".to_string(),
                relation(&[("open", AttrType::Int)], &[]),
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::from([("retire_requires_no_open_review".to_string(), gate)]),
    }
}

fn schema() -> Schema {
    schema_with(gate_with(
        ALLOW_WHEN_ZERO,
        GateSnapshot::Parent,
        "r1",
        GateScalar::Int,
    ))
}

fn id(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}

type Fields<'a> = &'a [(&'a str, &'a str)];

fn rows(entries: &[(&str, &str, Fields)]) -> Rows {
    entries
        .iter()
        .map(|(rel, key, fields)| {
            (
                id(rel, key),
                fields
                    .iter()
                    .map(|(f, v)| (f.to_string(), v.to_string()))
                    .collect(),
            )
        })
        .collect()
}

fn seed_rule(right: Rows) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right,
    }
}

fn removal(left: Rows) -> Rule {
    Rule {
        left,
        interface: Rows::new(),
        right: Rows::new(),
    }
}

/// Initialise a world and seed it. Returns the world dir guard and new base.
fn seeded(schema: &Schema, seed: Rows) -> (TestDir, Base) {
    let dir = TestDir::new();
    let empty = init(&dir.root(), "gate-test", schema).expect("init");
    let rule = seed_rule(seed);
    let digest = ready(&dir, empty, schema, &rule).0;
    apply(&dir.root(), empty, schema, &rule, "seed", digest).expect("seed");
    let base = current_base(&dir.root()).unwrap();
    (dir, base)
}

type Ready = (brix_canon::Digest, Vec<GateReport>);

fn ready(dir: &TestDir, base: Base, schema: &Schema, rule: &Rule) -> Ready {
    match preview(&dir.root(), base, schema, rule).expect("preview") {
        Preview::Ready {
            result_digest,
            gate_reports,
            ..
        } => (result_digest, gate_reports),
        other => panic!("expected Ready: {other:?}"),
    }
}

fn base_catalogue(open: &str) -> Rows {
    rows(&[("motifs", "m1", &[]), ("reviews", "r1", &[("open", open)])])
}

fn retire_m1() -> Rule {
    removal(rows(&[("motifs", "m1", &[])]))
}

#[test]
fn allow_when_no_open_review() {
    let schema = schema();
    let (dir, base) = seeded(&schema, base_catalogue("0"));
    let rule = retire_m1();
    let (digest, reports) = ready(&dir, base, &schema, &rule);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].gate, "retire_requires_no_open_review");
    assert!(reports[0].changed_inputs.is_empty());
    assert!(reports[0].audited.is_some());
    let receipt = apply(&dir.root(), base, &schema, &rule, "retire", digest).expect("apply");
    let verified = verify(
        &dir.root(),
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .expect("verify");
    assert_eq!(verified, digest);
}

#[test]
fn deny_when_review_open() {
    let schema = schema();
    let (dir, base) = seeded(&schema, base_catalogue("2"));
    let rule = retire_m1();
    match preview(&dir.root(), base, &schema, &rule).unwrap() {
        Preview::Blocked(Violation::GateDenied { gate, .. }) => {
            assert_eq!(gate, "retire_requires_no_open_review")
        }
        other => panic!("expected GateDenied: {other:?}"),
    }
    let err = apply(
        &dir.root(),
        base,
        &schema,
        &rule,
        "retire",
        brix_canon::Digest::from_bytes([0; 32]),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        PreviewError::Blocked(v) if matches!(*v, Violation::GateDenied { .. })
    ));
    assert_eq!(current_base(&dir.root()).unwrap(), base);
}

#[test]
fn inconclusive_on_missing_row_and_bad_scalars_never_reach_the_gate() {
    let schema = schema();
    let zero = brix_canon::Digest::from_bytes([0; 32]);
    let rule = retire_m1();

    // With typed attributes a non-canonical Int is refused at admission,
    // before any row is written, so the gate can never read one.
    for bad in ["two", "+1", "01", " 0", ""] {
        let dir = TestDir::new();
        let empty = init(&dir.root(), "gate-test", &schema).expect("init");
        let seed = seed_rule(base_catalogue(bad));
        for result in [
            preview(&dir.root(), empty, &schema, &seed).map(|_| ()),
            apply(&dir.root(), empty, &schema, &seed, "seed", zero).map(|_| ()),
        ] {
            assert!(
                matches!(
                    &result,
                    Err(PreviewError::InvalidFragment(v)) if matches!(**v, Violation::AttributeType { .. })
                ),
                "{bad:?}: {result:?}"
            );
        }
        assert_eq!(current_base(&dir.root()).unwrap(), empty);
    }

    let (dir, base) = seeded(&schema, rows(&[("motifs", "m1", &[])]));
    assert!(matches!(
        preview(&dir.root(), base, &schema, &rule),
        Err(PreviewError::GateInconclusive { .. })
    ));
    assert!(matches!(
        apply(&dir.root(), base, &schema, &rule, "k", zero),
        Err(PreviewError::GateInconclusive { .. })
    ));
    assert_eq!(current_base(&dir.root()).unwrap(), base);
}

#[test]
fn gate_not_triggered_by_other_removals() {
    let schema = schema();
    let mut seed = base_catalogue("2");
    seed.extend(rows(&[("uses", "u1", &[("motif", "m1")])]));
    let (dir, base) = seeded(&schema, seed);
    let m1 = rows(&[("motifs", "m1", &[])]);
    let mut left = m1.clone();
    left.extend(rows(&[("uses", "u1", &[("motif", "m1")])]));
    let rule = Rule {
        left,
        interface: m1.clone(),
        right: m1,
    };
    let (digest, reports) = ready(&dir, base, &schema, &rule);
    assert!(reports.is_empty(), "{reports:?}");
    let receipt = apply(&dir.root(), base, &schema, &rule, "unuse", digest).unwrap();
    verify(
        &dir.root(),
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .unwrap();
}

#[test]
fn changed_gate_input_without_trigger_reports_unaudited() {
    let schema = schema();
    let (dir, base) = seeded(&schema, rows(&[("motifs", "m1", &[])]));
    // Adding the row the gate reads changes the observation but removes nothing.
    let rule = seed_rule(rows(&[("reviews", "r1", &[("open", "2")])]));
    let (digest, reports) = ready(&dir, base, &schema, &rule);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].changed_inputs, vec!["open".to_string()]);
    assert!(reports[0].audited.is_none());
    let receipt = apply(&dir.root(), base, &schema, &rule, "add-review", digest).unwrap();
    verify(
        &dir.root(),
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .unwrap();
}

#[test]
fn parent_snapshot_denies_self_approval() {
    let schema = schema();
    let (dir, base) = seeded(&schema, base_catalogue("2"));
    // Delete and recreate r1 with open=0 while retiring m1.
    let rule = Rule {
        left: rows(&[("motifs", "m1", &[]), ("reviews", "r1", &[("open", "2")])]),
        interface: Rows::new(),
        right: rows(&[("reviews", "r1", &[("open", "0")])]),
    };
    // Same-key recreation is refused structurally, before any gate runs.
    assert!(
        matches!(
            preview(&dir.root(), base, &schema, &rule),
            Err(PreviewError::KeyOccupied(_))
        ),
        "{:?}",
        preview(&dir.root(), base, &schema, &rule)
    );

    // Recreating under a fresh key: the Parent gate reads r1 (open=2) and denies.
    let rule = Rule {
        left: rows(&[("motifs", "m1", &[]), ("reviews", "r1", &[("open", "2")])]),
        interface: Rows::new(),
        right: rows(&[("reviews", "r2", &[("open", "0")])]),
    };
    assert!(matches!(
        preview(&dir.root(), base, &schema, &rule).unwrap(),
        Preview::Blocked(Violation::GateDenied { .. })
    ));
}

#[test]
fn result_snapshot_gate_refuses_evidence_created_by_the_transition() {
    // A Result-snapshot gate may not read a row the same transition creates:
    // that would let a transition supply its own approval evidence.
    let schema = schema_with(gate_with(
        ALLOW_WHEN_ZERO,
        GateSnapshot::Result,
        "r2",
        GateScalar::Int,
    ));
    let (dir, base) = seeded(&schema, base_catalogue("2"));
    let rule = Rule {
        left: rows(&[("motifs", "m1", &[])]),
        interface: Rows::new(),
        right: rows(&[("reviews", "r2", &[("open", "0")])]),
    };
    let zero = brix_canon::Digest::from_bytes([0; 32]);
    for result in [
        preview(&dir.root(), base, &schema, &rule).map(|_| ()),
        apply(&dir.root(), base, &schema, &rule, "self", zero).map(|_| ()),
    ] {
        match result {
            Err(PreviewError::GateInconclusive { reason, .. }) => {
                assert!(reason.contains("created by this transition"), "{reason}")
            }
            other => panic!("expected GateInconclusive: {other:?}"),
        }
    }
    assert_eq!(current_base(&dir.root()).unwrap(), base);

    // The same transition under a Parent gate on r2 cannot see r2: inconclusive.
    let parent = schema_with(gate_with(
        ALLOW_WHEN_ZERO,
        GateSnapshot::Parent,
        "r2",
        GateScalar::Int,
    ));
    let (dir, base) = seeded(&parent, base_catalogue("2"));
    assert!(matches!(
        preview(&dir.root(), base, &parent, &rule),
        Err(PreviewError::GateInconclusive { .. })
    ));

    // Evidence that already existed in the parent is fine at Result.
    let schema = schema_with(gate_with(
        ALLOW_WHEN_ZERO,
        GateSnapshot::Result,
        "r1",
        GateScalar::Int,
    ));
    let (dir, base) = seeded(&schema, base_catalogue("0"));
    let (_, reports) = ready(&dir, base, &schema, &retire_m1());
    assert!(reports[0].audited.is_some());
}

#[test]
fn verify_rejects_changed_policy_and_init_rejects_type_mismatch() {
    let schema = schema();
    let (dir, base) = seeded(&schema, base_catalogue("0"));
    let rule = retire_m1();
    let (digest, _) = ready(&dir, base, &schema, &rule);
    let receipt = apply(&dir.root(), base, &schema, &rule, "retire", digest).unwrap();
    verify(
        &dir.root(),
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .unwrap();

    let flipped = ALLOW_WHEN_ZERO.replace("open == 0", "open == 2");
    let tampered = schema_with(gate_with(
        &flipped,
        GateSnapshot::Parent,
        "r1",
        GateScalar::Int,
    ));
    let result = verify(
        &dir.root(),
        &tampered,
        receipt.revision_seq,
        receipt.revision_digest,
    );
    assert!(
        matches!(result, Err(PreviewError::IncompleteCatalogue)),
        "{result:?}"
    );

    // Binding disagrees with the declared Int attribute: schema-time error.
    let mismatched = schema_with(gate_with(
        ALLOW_WHEN_ZERO,
        GateSnapshot::Parent,
        "r1",
        GateScalar::Str,
    ));
    let other = TestDir::new();
    assert!(matches!(
        init(&other.root(), "w", &mismatched),
        Err(PreviewError::InvalidSchema)
    ));

    // Binding matches the attribute but the policy declares another type.
    let policy_mismatch = schema_with(gate_with(
        &ALLOW_WHEN_ZERO.replace("input open: Int", "input open: Str"),
        GateSnapshot::Parent,
        "r1",
        GateScalar::Int,
    ));
    let third = TestDir::new();
    assert!(matches!(
        init(&third.root(), "w", &policy_mismatch),
        Err(PreviewError::GateInconclusive { .. })
    ));
}

#[test]
fn invalid_policies_are_rejected_at_init() {
    for source in [
        // zero commit pools
        "input open: Int\npropose allow() priority 1 when open == 0 = true\n",
        // two commit pools
        "input open: Int\n\
propose a() priority 1 when open == 0 = true\n\
propose b() priority 1 when open != 0 = false\n\
commit c from (a)\ncommit d from (b)\n",
    ] {
        let schema = schema_with(gate_with(
            source,
            GateSnapshot::Parent,
            "r1",
            GateScalar::Int,
        ));
        let dir = TestDir::new();
        let result = init(&dir.root(), "w", &schema);
        assert!(
            matches!(result, Err(PreviewError::GateInconclusive { .. })),
            "{source}: {result:?}"
        );
    }
}

#[test]
fn structural_blocking_precedes_gate_evaluation() {
    let schema = schema();
    // No review row: evaluating the gate would be inconclusive.
    let mut seed = rows(&[("motifs", "m1", &[])]);
    seed.extend(rows(&[("uses", "u1", &[("motif", "m1")])]));
    let (dir, base) = seeded(&schema, seed);
    match preview(&dir.root(), base, &schema, &retire_m1()).unwrap() {
        Preview::Blocked(Violation::Dangling { .. }) => {}
        other => panic!("expected Dangling before gate: {other:?}"),
    }
}

// ---- row-bound inputs -------------------------------------------------

const ALLOW_WHEN_UNUSED: &str = "input uses: Int\n\
propose allow() priority 1 when uses == 0 = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

const ALLOW_WHEN_ACTIVE: &str = "input active: Bool\n\
propose allow() priority 1 when active == true = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

const ALLOW_BY_NAME: &str = "input name: Str\n\
propose allow() priority 1 when name == \"m1\" = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

fn input(snapshot: GateSnapshot, source: GateSource, ty: GateScalar) -> GateInput {
    GateInput {
        snapshot,
        source,
        ty,
    }
}

fn bound_schema(source: &str, alias: &str, input: GateInput) -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                "owners".to_string(),
                relation(&[("active", AttrType::Bool)], &[]),
            ),
            ("motifs".to_string(), relation(&[], &[("owner", "owners")])),
            ("uses".to_string(), relation(&[], &[("motif", "motifs")])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::from([(
            "retire_policy".to_string(),
            DecisionGate {
                on: GateTrigger::Remove("motifs".into()),
                source: source.into(),
                inputs: BTreeMap::from([(alias.to_string(), input)]),
            },
        )]),
    }
}

fn unused_gate(snapshot: GateSnapshot) -> Schema {
    bound_schema(
        ALLOW_WHEN_UNUSED,
        "uses",
        input(
            snapshot,
            GateSource::IncomingCount {
                relation: "uses".into(),
                arrow: "motif".into(),
            },
            GateScalar::Int,
        ),
    )
}

fn catalogue() -> Rows {
    rows(&[
        ("owners", "o1", &[("active", "true")]),
        ("owners", "o2", &[("active", "false")]),
        ("motifs", "m1", &[("owner", "o1")]),
        ("motifs", "m2", &[("owner", "o2")]),
        ("motifs", "m3", &[("owner", "o1")]),
        ("uses", "u2", &[("motif", "m2")]),
    ])
}

fn retire(keys: &[&str]) -> Rule {
    // Fragments are closed under arrows, so the owners ride along as interface.
    let owners = rows(&[
        ("owners", "o1", &[("active", "true")]),
        ("owners", "o2", &[("active", "false")]),
    ]);
    let mut left = owners.clone();
    for key in keys {
        let owner = if *key == "m2" { "o2" } else { "o1" };
        left.extend(rows(&[("motifs", key, &[("owner", owner)])]));
        if *key == "m2" {
            // m2 is in use; its use is dropped in the same transition so the
            // result stays closed, while the parent still shows it as used.
            left.extend(rows(&[("uses", "u2", &[("motif", "m2")])]));
        }
    }
    Rule {
        left,
        interface: owners.clone(),
        right: owners,
    }
}

fn denied_row(preview: Preview) -> RowId {
    match preview {
        Preview::Blocked(Violation::GateDenied { row, gate, .. }) => {
            assert_eq!(gate, "retire_policy");
            row.expect("denied row is named")
        }
        other => panic!("expected GateDenied: {other:?}"),
    }
}

fn verified(dir: &TestDir, schema: &Schema, base: Base, rule: &Rule) -> Vec<GateReport> {
    let (digest, reports) = ready(dir, base, schema, rule);
    let receipt = apply(&dir.root(), base, schema, rule, "retire", digest).expect("apply");
    assert_eq!(
        verify(
            &dir.root(),
            schema,
            receipt.revision_seq,
            receipt.revision_digest
        )
        .expect("verify"),
        digest
    );
    reports
}

#[test]
fn source_json_shape_is_tagged_and_closed() {
    let json = r#"{"snapshot":"parent","source":{"kind":"incoming_count","relation":"uses","arrow":"motif"},"ty":"int"}"#;
    let parsed: GateInput = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
    let bad =
        r#"{"snapshot":"parent","source":{"kind":"subject","field":"id","extra":1},"ty":"str"}"#;
    assert!(serde_json::from_str::<GateInput>(bad).is_err());
}

#[test]
fn incoming_count_policy_is_per_removed_motif() {
    let schema = unused_gate(GateSnapshot::Parent);
    let (dir, base) = seeded(&schema, catalogue());
    // m1 has no uses: allowed, and the report names the row.
    let reports = verified(&dir, &schema, base, &retire(&["m1"]));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].row, Some(id("motifs", "m1")));
    assert!(reports[0].audited.is_some());

    // m2 is used by u2 at Parent, so retiring it is denied naming m2, in the
    // same world where m1 was allowed. (u2 being dropped in the same
    // transition does not matter: the count binds to the Parent snapshot.)
    let (dir, base) = seeded(&schema, catalogue());
    assert_eq!(
        denied_row(preview(&dir.root(), base, &schema, &retire(&["m2"])).unwrap()),
        id("motifs", "m2")
    );
}

/// Rule that removes only the use `u2` (keeping m2 and its owner as interface).
fn drop_use_u2() -> Rule {
    let kept = rows(&[
        ("owners", "o2", &[("active", "false")]),
        ("motifs", "m2", &[("owner", "o2")]),
    ]);
    let mut left = kept.clone();
    left.extend(rows(&[("uses", "u2", &[("motif", "m2")])]));
    Rule {
        left,
        interface: kept.clone(),
        right: kept,
    }
}

/// Rule that removes only m2 (no use remains in the parent).
fn retire_bare_m2() -> Rule {
    let owners = rows(&[("owners", "o2", &[("active", "false")])]);
    let mut left = owners.clone();
    left.extend(rows(&[("motifs", "m2", &[("owner", "o2")])]));
    Rule {
        left,
        interface: owners.clone(),
        right: owners,
    }
}

#[test]
fn deleting_last_use_cannot_supply_retirement_authority() {
    let schema = unused_gate(GateSnapshot::Parent);
    let (dir, base) = seeded(&schema, catalogue());

    // Deleting m2 and its last use together: the use count is judged at
    // Parent, where the use exists, so the transition cannot vouch for itself.
    let both = retire(&["m2"]);
    assert_eq!(
        denied_row(preview(&dir.root(), base, &schema, &both).unwrap()),
        id("motifs", "m2")
    );
    let zero = brix_canon::Digest::from_bytes([0; 32]);
    assert!(matches!(
        apply(&dir.root(), base, &schema, &both, "sneak", zero),
        Err(PreviewError::Blocked(v)) if matches!(
            *v,
            Violation::GateDenied { row: Some(ref row), .. } if *row == id("motifs", "m2")
        )
    ));
    assert_eq!(current_base(&dir.root()).unwrap(), base);

    // A Result-snapshot count is rejected at init, for both trigger kinds.
    for trigger in [
        GateTrigger::Remove("motifs".into()),
        GateTrigger::Add("motifs".into()),
    ] {
        let mut schema = unused_gate(GateSnapshot::Result);
        schema.gates.get_mut("retire_policy").unwrap().on = trigger;
        let fresh = TestDir::new();
        assert!(matches!(
            init(&fresh.root(), "w", &schema),
            Err(PreviewError::InvalidSchema)
        ));
    }

    // The legitimate flow: rewire (here, drop) the use first, then retire.
    let rule = drop_use_u2();
    let (digest, _) = ready(&dir, base, &schema, &rule);
    let first = apply(&dir.root(), base, &schema, &rule, "drop-use", digest).unwrap();
    verify(
        &dir.root(),
        &schema,
        first.revision_seq,
        first.revision_digest,
    )
    .unwrap();
    let base = current_base(&dir.root()).unwrap();
    let reports = verified(&dir, &schema, base, &retire_bare_m2());
    assert_eq!(reports[0].row, Some(id("motifs", "m2")));
    assert!(reports[0].audited.is_some());
}

#[test]
fn path_input_reads_through_the_removed_rows_arrows() {
    let schema = bound_schema(
        ALLOW_WHEN_ACTIVE,
        "active",
        input(
            GateSnapshot::Parent,
            GateSource::Path {
                arrows: vec!["owner".into()],
                field: "active".into(),
            },
            GateScalar::Bool,
        ),
    );
    let (dir, base) = seeded(&schema, catalogue());
    let reports = verified(&dir, &schema, base, &retire(&["m1"]));
    assert_eq!(reports[0].row, Some(id("motifs", "m1")));
    // m3 shares active owner o1 but m2's owner o2 is inactive: denied.
    let (dir, base) = seeded(&schema, catalogue());
    assert_eq!(
        denied_row(preview(&dir.root(), base, &schema, &retire(&["m2"])).unwrap()),
        id("motifs", "m2")
    );
}

#[test]
fn removed_field_input_reads_the_removed_row() {
    let schema = bound_schema(
        ALLOW_BY_NAME,
        "name",
        input(
            GateSnapshot::Parent,
            GateSource::Subject { field: "id".into() },
            GateScalar::Str,
        ),
    );
    let (dir, base) = seeded(&schema, catalogue());
    verified(&dir, &schema, base, &retire(&["m1"]));
    let (dir, base) = seeded(&schema, catalogue());
    assert_eq!(
        denied_row(preview(&dir.root(), base, &schema, &retire(&["m3"])).unwrap()),
        id("motifs", "m3")
    );
}

#[test]
fn one_denied_row_blocks_the_whole_transition() {
    let schema = unused_gate(GateSnapshot::Parent);
    let (dir, base) = seeded(&schema, catalogue());
    let rule = retire(&["m1", "m2", "m3"]);
    assert_eq!(
        denied_row(preview(&dir.root(), base, &schema, &rule).unwrap()),
        id("motifs", "m2")
    );
    let zero = brix_canon::Digest::from_bytes([0; 32]);
    assert!(matches!(
        apply(&dir.root(), base, &schema, &rule, "all", zero),
        Err(PreviewError::Blocked(v)) if matches!(*v, Violation::GateDenied { row: Some(_), .. })
    ));
    assert_eq!(current_base(&dir.root()).unwrap(), base);

    // The allowed pair passes with one audited report per removed row.
    let reports = verified(&dir, &schema, base, &retire(&["m1", "m3"]));
    let rows: Vec<_> = reports.iter().map(|r| r.row.clone().unwrap()).collect();
    assert_eq!(rows, vec![id("motifs", "m1"), id("motifs", "m3")]);
    assert!(reports.iter().all(|r| r.audited.is_some()));
}

#[test]
fn result_snapshot_of_a_removed_row_is_inconclusive() {
    for source in [
        GateSource::Subject { field: "id".into() },
        GateSource::Path {
            arrows: vec!["owner".into()],
            field: "id".into(),
        },
    ] {
        let schema = bound_schema(
            ALLOW_BY_NAME,
            "name",
            input(GateSnapshot::Result, source, GateScalar::Str),
        );
        let (dir, base) = seeded(&schema, catalogue());
        match preview(&dir.root(), base, &schema, &retire(&["m1"])) {
            Err(PreviewError::GateInconclusive { reason, .. }) => {
                assert!(reason.contains("absent from the result"), "{reason}");
                assert!(reason.contains("motifs/m1"), "{reason}");
            }
            other => panic!("expected GateInconclusive: {other:?}"),
        }
    }
}

#[test]
fn row_bound_schema_errors_are_rejected_at_init() {
    let bad = |source: GateSource, ty: GateScalar| {
        let schema = bound_schema(
            ALLOW_WHEN_UNUSED,
            "uses",
            input(GateSnapshot::Parent, source, ty),
        );
        let dir = TestDir::new();
        init(&dir.root(), "w", &schema)
    };
    // Unknown arrow in a path.
    assert!(matches!(
        bad(
            GateSource::Path {
                arrows: vec!["nope".into()],
                field: "active".into()
            },
            GateScalar::Bool
        ),
        Err(PreviewError::InvalidSchema)
    ));
    // Path too long.
    assert!(matches!(
        bad(
            GateSource::Path {
                arrows: vec!["owner".into(); 17],
                field: "active".into()
            },
            GateScalar::Bool
        ),
        Err(PreviewError::BudgetExceeded)
    ));
    // incoming_count arrow does not target the trigger relation (uses.motif targets motifs;
    // motifs.owner targets owners).
    assert!(matches!(
        bad(
            GateSource::IncomingCount {
                relation: "motifs".into(),
                arrow: "owner".into()
            },
            GateScalar::Int
        ),
        Err(PreviewError::InvalidSchema)
    ));
    // Type mismatches: incoming_count is Int; path field is Bool; removed id is Str.
    assert!(matches!(
        bad(
            GateSource::IncomingCount {
                relation: "uses".into(),
                arrow: "motif".into()
            },
            GateScalar::Str
        ),
        Err(PreviewError::InvalidSchema)
    ));
    assert!(matches!(
        bad(
            GateSource::Path {
                arrows: vec!["owner".into()],
                field: "active".into()
            },
            GateScalar::Int
        ),
        Err(PreviewError::InvalidSchema)
    ));
    assert!(matches!(
        bad(GateSource::Subject { field: "id".into() }, GateScalar::Int),
        Err(PreviewError::InvalidSchema)
    ));
}

#[test]
fn tampered_gate_reports_fail_verification() {
    let schema = unused_gate(GateSnapshot::Parent);
    let (dir, base) = seeded(&schema, catalogue());
    let rule = retire(&["m1"]);
    let (digest, _) = ready(&dir, base, &schema, &rule);
    let receipt = apply(&dir.root(), base, &schema, &rule, "retire", digest).unwrap();
    // The record is bound to the revision by digest, so editing the stored
    // gate report (here: the row it claims to have audited) is detected.
    let name = format!("{}.transition", receipt.revision_seq);
    let record = walk(&dir.root())
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| *n == *name))
        .expect("transition record on disk");
    let text = std::fs::read_to_string(&record).unwrap();
    let report_row =
        r#""gate_reports":[{"gate":"retire_policy","row":{"relation":"motifs","key":"m1"}"#;
    assert!(text.contains(report_row), "{text}");
    let forged = text.replace(report_row, &report_row.replace("m1", "m3"));
    std::fs::write(&record, forged).unwrap();
    let result = verify(
        &dir.root(),
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    );
    assert!(
        matches!(result, Err(PreviewError::InvalidRecord)),
        "{result:?}"
    );
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

// ---- add-gates: routing-switch scenario -----------------------------------

const ALLOW_WHEN_LIVE: &str = "input ready: Bool\n\
input live_from: Int\n\
input today: Int\n\
propose allow() priority 1 when ready && live_from <= today = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

const ALLOW_WHEN_LIVE_STR: &str = "input live_from: Str\n\
input today: Str\n\
propose allow() priority 1 when live_from <= today = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

fn routing_schema(live_attr: AttrType, gate: DecisionGate) -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                "endpoints".to_string(),
                relation(&[("ready", AttrType::Bool), ("live_from", live_attr)], &[]),
            ),
            ("consumers".to_string(), relation(&[], &[])),
            ("clock".to_string(), relation(&[("today", live_attr)], &[])),
            (
                "bindings".to_string(),
                relation(&[], &[("endpoint", "endpoints"), ("consumer", "consumers")]),
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::from([("switch_requires_live_endpoint".to_string(), gate)]),
    }
}

fn add_gate(source: &str, inputs: Vec<(&str, GateInput)>) -> DecisionGate {
    DecisionGate {
        on: GateTrigger::Add("bindings".into()),
        source: source.into(),
        inputs: inputs
            .into_iter()
            .map(|(alias, input)| (alias.to_string(), input))
            .collect(),
    }
}

fn endpoint_path(field: &str) -> GateSource {
    GateSource::Path {
        arrows: vec!["endpoint".into()],
        field: field.into(),
    }
}

fn today_fixed() -> GateSource {
    GateSource::Fixed {
        row: id("clock", "now"),
        field: "today".into(),
    }
}

fn live_gate() -> DecisionGate {
    add_gate(
        ALLOW_WHEN_LIVE,
        vec![
            (
                "ready",
                input(
                    GateSnapshot::Result,
                    endpoint_path("ready"),
                    GateScalar::Bool,
                ),
            ),
            (
                "live_from",
                input(
                    GateSnapshot::Result,
                    endpoint_path("live_from"),
                    GateScalar::Int,
                ),
            ),
            (
                "today",
                input(GateSnapshot::Parent, today_fixed(), GateScalar::Int),
            ),
        ],
    )
}

fn routing_world() -> Rows {
    rows(&[
        ("consumers", "c1", &[]),
        ("clock", "now", &[("today", "20261211")]),
        (
            "endpoints",
            "e_live",
            &[("ready", "true"), ("live_from", "20261201")],
        ),
        (
            "endpoints",
            "e_cold",
            &[("ready", "false"), ("live_from", "20261201")],
        ),
        (
            "endpoints",
            "e_future",
            &[("ready", "true"), ("live_from", "20270101")],
        ),
    ])
}

/// Add bindings (key, endpoint) for consumer c1; endpoints ride along as
/// interface because fragments are closed under arrows.
fn bind(pairs: &[(&str, &str)]) -> Rule {
    let world = routing_world();
    let mut interface = rows(&[("consumers", "c1", &[])]);
    let mut right_extra = Rows::new();
    for (key, endpoint) in pairs {
        interface.insert(
            id("endpoints", endpoint),
            world[&id("endpoints", endpoint)].clone(),
        );
        right_extra.extend(rows(&[(
            "bindings",
            key,
            &[("endpoint", endpoint), ("consumer", "c1")],
        )]));
    }
    let mut right = interface.clone();
    right.extend(right_extra);
    Rule {
        left: interface.clone(),
        interface,
        right,
    }
}

fn routing_denied(preview: Preview) -> RowId {
    match preview {
        Preview::Blocked(Violation::GateDenied { row, gate, .. }) => {
            assert_eq!(gate, "switch_requires_live_endpoint");
            row.expect("denied row is named")
        }
        other => panic!("expected GateDenied: {other:?}"),
    }
}

fn routing_seeded() -> (Schema, TestDir, Base) {
    let schema = routing_schema(AttrType::Int, live_gate());
    let (dir, base) = seeded(&schema, routing_world());
    (schema, dir, base)
}

#[test]
fn trigger_json_shape_is_tagged_and_closed() {
    for json in [r#"{"remove":"motifs"}"#, r#"{"add":"bindings"}"#] {
        let parsed: GateTrigger = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
    }
    assert!(serde_json::from_str::<GateTrigger>(r#"{"update":"x"}"#).is_err());
    assert!(serde_json::from_str::<GateTrigger>(r#"{"remove":"a","add":"b"}"#).is_err());
    assert!(serde_json::from_str::<GateTrigger>(r#""remove""#).is_err());
}

#[test]
fn add_gate_allows_a_live_ready_endpoint_and_verifies() {
    let (schema, dir, base) = routing_seeded();
    let reports = verified(&dir, &schema, base, &bind(&[("b1", "e_live")]));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].gate, "switch_requires_live_endpoint");
    assert_eq!(reports[0].row, Some(id("bindings", "b1")));
    assert!(reports[0].audited.is_some());
}

#[test]
fn add_gate_denies_unready_or_not_yet_live_endpoint_naming_the_binding() {
    let (schema, dir, base) = routing_seeded();
    for (binding, endpoint) in [("b2", "e_cold"), ("b3", "e_future")] {
        assert_eq!(
            routing_denied(
                preview(&dir.root(), base, &schema, &bind(&[(binding, endpoint)])).unwrap()
            ),
            id("bindings", binding)
        );
    }
    // One denied binding blocks the transition and apply refuses it.
    let rule = bind(&[("b1", "e_live"), ("b2", "e_cold")]);
    assert_eq!(
        routing_denied(preview(&dir.root(), base, &schema, &rule).unwrap()),
        id("bindings", "b2")
    );
    let zero = brix_canon::Digest::from_bytes([0; 32]);
    assert!(matches!(
        apply(&dir.root(), base, &schema, &rule, "x", zero),
        Err(PreviewError::Blocked(_))
    ));
    assert_eq!(current_base(&dir.root()).unwrap(), base);
}

#[test]
fn add_gate_reports_each_added_row_in_canonical_order() {
    let (schema, dir, base) = routing_seeded();
    let reports = verified(
        &dir,
        &schema,
        base,
        &bind(&[("b9", "e_live"), ("b1", "e_live")]),
    );
    let order: Vec<_> = reports.iter().map(|r| r.row.clone().unwrap()).collect();
    assert_eq!(order, vec![id("bindings", "b1"), id("bindings", "b9")]);
    assert!(reports.iter().all(|r| r.audited.is_some()));
}

#[test]
fn add_gate_refuses_an_endpoint_created_with_its_own_binding() {
    let (schema, dir, base) = routing_seeded();
    let fresh = rows(&[(
        "endpoints",
        "e_new",
        &[("ready", "true"), ("live_from", "20200101")],
    )]);
    let consumers = rows(&[("consumers", "c1", &[])]);
    let mut right = consumers.clone();
    right.extend(fresh);
    right.extend(rows(&[(
        "bindings",
        "b_new",
        &[("endpoint", "e_new"), ("consumer", "c1")],
    )]));
    let rule = Rule {
        left: consumers.clone(),
        interface: consumers,
        right,
    };
    match preview(&dir.root(), base, &schema, &rule) {
        Err(PreviewError::GateInconclusive { reason, .. }) => {
            assert!(
                reason.contains("evidence created by this transition"),
                "{reason}"
            );
            assert!(reason.contains("endpoints/e_new"), "{reason}");
            assert!(reason.contains("added row bindings/b_new"), "{reason}");
        }
        other => panic!("expected GateInconclusive: {other:?}"),
    }
}

#[test]
fn add_gate_reading_the_subject_at_parent_is_inconclusive() {
    for source in [
        GateSource::Subject { field: "id".into() },
        endpoint_path("id"),
    ] {
        let schema = routing_schema(
            AttrType::Int,
            add_gate(
                ALLOW_BY_NAME,
                vec![("name", input(GateSnapshot::Parent, source, GateScalar::Str))],
            ),
        );
        let (dir, base) = seeded(&schema, routing_world());
        match preview(&dir.root(), base, &schema, &bind(&[("b1", "e_live")])) {
            Err(PreviewError::GateInconclusive { reason, .. }) => {
                assert!(reason.contains("absent from the parent"), "{reason}");
                assert!(reason.contains("bindings/b1"), "{reason}");
            }
            other => panic!("expected GateInconclusive: {other:?}"),
        }
    }
}

#[test]
fn add_gate_may_read_the_subject_itself_at_result() {
    const ALLOW_B1: &str = "input name: Str\n\
propose allow() priority 1 when name == \"b1\" = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";
    let schema = routing_schema(
        AttrType::Int,
        add_gate(
            ALLOW_B1,
            vec![(
                "name",
                input(
                    GateSnapshot::Result,
                    GateSource::Subject { field: "id".into() },
                    GateScalar::Str,
                ),
            )],
        ),
    );
    let (dir, base) = seeded(&schema, routing_world());
    verified(&dir, &schema, base, &bind(&[("b1", "e_live")]));
    let (dir, base) = seeded(&schema, routing_world());
    assert_eq!(
        routing_denied(preview(&dir.root(), base, &schema, &bind(&[("b2", "e_live")])).unwrap()),
        id("bindings", "b2")
    );
}

#[test]
fn fixed_only_add_gate_triggers_once_if_any_row_is_added() {
    let schema = routing_schema(
        AttrType::Int,
        add_gate(
            ALLOW_WHEN_ZERO,
            vec![(
                "open",
                input(
                    GateSnapshot::Parent,
                    GateSource::Fixed {
                        row: id("clock", "now"),
                        field: "today".into(),
                    },
                    GateScalar::Int,
                ),
            )],
        ),
    );
    // today is 20261211, so the fixed policy denies once, with no row named.
    let (dir, base) = seeded(&schema, routing_world());
    match preview(
        &dir.root(),
        base,
        &schema,
        &bind(&[("b1", "e_live"), ("b2", "e_live")]),
    ) {
        Ok(Preview::Blocked(Violation::GateDenied { row, .. })) => assert_eq!(row, None),
        other => panic!("expected GateDenied: {other:?}"),
    }
    // With today == 0 it is audited exactly once for two added rows.
    let mut world = routing_world();
    world.insert(
        id("clock", "now"),
        BTreeMap::from([("today".into(), "0".into())]),
    );
    let (dir, base) = seeded(&schema, world);
    let reports = verified(
        &dir,
        &schema,
        base,
        &bind(&[("b1", "e_live"), ("b2", "e_live")]),
    );
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].row, None);
    assert!(reports[0].audited.is_some());
}

#[test]
fn add_gate_does_not_fire_without_an_addition_of_its_relation() {
    let (schema, dir, base) = routing_seeded();
    // Adding only a consumer must not trigger the bindings add-gate.
    let rule = seed_rule(rows(&[("consumers", "c2", &[])]));
    let (_, reports) = ready(&dir, base, &schema, &rule);
    assert!(reports.is_empty(), "{reports:?}");
    // Nor does removing a binding.
    let (digest, _) = ready(&dir, base, &schema, &bind(&[("b1", "e_live")]));
    apply(
        &dir.root(),
        base,
        &schema,
        &bind(&[("b1", "e_live")]),
        "bind",
        digest,
    )
    .unwrap();
    let base = current_base(&dir.root()).unwrap();
    let mut left = bind(&[("b1", "e_live")]).right;
    let interface: Rows = left
        .iter()
        .filter(|(id, _)| id.relation != "bindings")
        .map(|(id, f)| (id.clone(), f.clone()))
        .collect();
    left.retain(|_, _| true);
    let unbind = Rule {
        left,
        interface: interface.clone(),
        right: interface,
    };
    let (_, reports) = ready(&dir, base, &schema, &unbind);
    assert!(reports.is_empty(), "{reports:?}");
}

#[test]
fn string_ordering_is_unsupported_so_dates_gate_as_int() {
    // Date attributes surface as Str inputs, and the finite-decision language
    // orders only numeric types: `<=` on Str is a fault, i.e. inconclusive.
    let schema = routing_schema(
        AttrType::Date,
        add_gate(
            ALLOW_WHEN_LIVE_STR,
            vec![
                (
                    "live_from",
                    input(
                        GateSnapshot::Result,
                        endpoint_path("live_from"),
                        GateScalar::Str,
                    ),
                ),
                (
                    "today",
                    input(GateSnapshot::Parent, today_fixed(), GateScalar::Str),
                ),
            ],
        ),
    );
    let iso = |rows: Rows| -> Rows {
        rows.into_iter()
            .map(|(id, mut fields)| {
                for value in fields.values_mut() {
                    if value.len() == 8 && value.chars().all(|c| c.is_ascii_digit()) {
                        *value = format!("{}-{}-{}", &value[..4], &value[4..6], &value[6..]);
                    }
                }
                (id, fields)
            })
            .collect()
    };
    let world = iso(routing_world());
    let mut rule = bind(&[("b1", "e_live")]);
    rule.left = iso(rule.left);
    rule.interface = iso(rule.interface);
    rule.right = iso(rule.right);
    let (dir, base) = seeded(&schema, world);
    let result = preview(&dir.root(), base, &schema, &rule);
    assert!(
        matches!(result, Err(PreviewError::GateInconclusive { .. })),
        "{result:?}"
    );
}

#[test]
fn add_gate_schema_errors_are_rejected_at_init() {
    let reject = |trigger: GateTrigger, source: GateSource, ty: GateScalar| {
        let mut gate = add_gate(
            ALLOW_WHEN_ZERO,
            vec![("open", input(GateSnapshot::Parent, source, ty))],
        );
        gate.on = trigger;
        let schema = routing_schema(AttrType::Int, gate);
        let dir = TestDir::new();
        init(&dir.root(), "w", &schema)
    };
    let count = |relation: &str, arrow: &str| GateSource::IncomingCount {
        relation: relation.into(),
        arrow: arrow.into(),
    };
    // Unknown trigger relation, for both trigger kinds.
    for trigger in [
        GateTrigger::Add("nope".into()),
        GateTrigger::Remove("nope".into()),
    ] {
        assert!(matches!(
            reject(trigger, today_fixed(), GateScalar::Int),
            Err(PreviewError::InvalidSchema)
        ));
    }
    // IncomingCount arrow must target the trigger relation (bindings.endpoint
    // targets endpoints, not bindings).
    assert!(matches!(
        reject(
            GateTrigger::Add("bindings".into()),
            count("bindings", "endpoint"),
            GateScalar::Int
        ),
        Err(PreviewError::InvalidSchema)
    ));
    // The same arrow is valid when endpoints is the trigger relation.
    assert!(reject(
        GateTrigger::Add("endpoints".into()),
        count("bindings", "endpoint"),
        GateScalar::Int
    )
    .is_ok());
    // Subject fields are checked against the trigger relation.
    assert!(matches!(
        reject(
            GateTrigger::Add("bindings".into()),
            GateSource::Subject {
                field: "ready".into()
            },
            GateScalar::Bool
        ),
        Err(PreviewError::InvalidSchema)
    ));
}
