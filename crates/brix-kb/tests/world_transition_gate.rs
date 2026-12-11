//! Decision gates on checked world transitions: allow, deny, inconclusive,
//! trigger scope, snapshot choice, policy pinning, and policy validation.

use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, AttrType, Base, DecisionGate, GateInput,
    GateReport, GateScalar, GateSnapshot, Preview, PreviewError, Relation, RowId, Rows, Rule,
    Schema, Violation,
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
        on_remove: "motifs".into(),
        source: source.into(),
        inputs: BTreeMap::from([(
            "open".to_string(),
            GateInput {
                snapshot,
                row: id("reviews", review),
                field: "open".into(),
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
        PreviewError::Blocked(Violation::GateDenied { .. })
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
                    result,
                    Err(PreviewError::InvalidFragment(
                        Violation::AttributeType { .. }
                    ))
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
fn result_snapshot_gate_can_be_self_approved() {
    // FOOTGUN: a Result-snapshot gate reads rows the same transition creates,
    // so a transition may supply its own approval evidence.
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
    let (digest, reports) = ready(&dir, base, &schema, &rule);
    assert!(reports[0].audited.is_some());
    let receipt = apply(&dir.root(), base, &schema, &rule, "self", digest).unwrap();
    verify(
        &dir.root(),
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .unwrap();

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
