//! Typed attributes of checked world transitions are enforced at admission.

use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, AttrType, DecisionGate, GateInput, GateScalar,
    GateSnapshot, GateSource, GateTrigger, Preview, PreviewError, Relation, RowId, Rows, Rule,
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
            "brix-transition-types-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn schema_with(ty: AttrType) -> Schema {
    Schema {
        relations: BTreeMap::from([(
            "items".to_owned(),
            Relation {
                key_field: "id".into(),
                attributes: BTreeMap::from([("v".to_owned(), ty)]),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}

fn id(key: &str) -> RowId {
    RowId {
        relation: "items".into(),
        key: key.into(),
    }
}

fn add(key: &str, value: &str) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::from([(
            id(key),
            BTreeMap::from([("v".to_owned(), value.to_owned())]),
        )]),
    }
}

fn accepted(ty: AttrType, value: &str) -> bool {
    let dir = TestDir::new();
    let schema = schema_with(ty);
    let base = init(&dir.world(), "typed", &schema).unwrap();
    match preview(&dir.world(), base, &schema, &add("a", value)) {
        Ok(Preview::Ready { .. }) => true,
        Err(PreviewError::InvalidFragment(violation)) => match *violation {
            Violation::AttributeType {
                row,
                field,
                expected,
            } => {
                assert_eq!((row, field.as_str(), expected), (id("a"), "v", ty));
                false
            }
            other => panic!("unexpected outcome for {ty:?} {value:?}: {other:?}"),
        },
        other => panic!("unexpected outcome for {ty:?} {value:?}: {other:?}"),
    }
}

#[test]
fn int_requires_canonical_i64() {
    for ok in [
        "0",
        "7",
        "-7",
        "9223372036854775807",
        "-9223372036854775808",
    ] {
        assert!(accepted(AttrType::Int, ok), "{ok}");
    }
    for bad in [
        "",
        "01",
        "+1",
        "-0",
        "00",
        " 1",
        "1 ",
        "1.0",
        "1e3",
        "abc",
        "9223372036854775808",
    ] {
        assert!(!accepted(AttrType::Int, bad), "{bad:?}");
    }
}

#[test]
fn bool_requires_exact_literals() {
    assert!(accepted(AttrType::Bool, "true"));
    assert!(accepted(AttrType::Bool, "false"));
    for bad in ["True", "FALSE", "1", "0", "", "yes", " true"] {
        assert!(!accepted(AttrType::Bool, bad), "{bad:?}");
    }
}

#[test]
fn date_requires_canonical_real_calendar_day() {
    for ok in [
        "2027-02-28",
        "2028-02-29",
        "2000-02-29",
        "2027-12-31",
        "0001-01-01",
    ] {
        assert!(accepted(AttrType::Date, ok), "{ok}");
    }
    for bad in [
        "2027-02-30",
        "2027-02-29",
        "1900-02-29",
        "2027-2-01",
        "2027-02-1",
        "2027-13-01",
        "2027-00-10",
        "2027-04-31",
        "2027-01-00",
        "0000-01-01",
        "27-01-01",
        "2027/01/01",
        "2027-01-01T00:00",
        "+027-01-01",
        "",
    ] {
        assert!(!accepted(AttrType::Date, bad), "{bad:?}");
    }
}

#[test]
fn str_accepts_anything() {
    for ok in ["", "01", "True", "not a date"] {
        assert!(accepted(AttrType::Str, ok), "{ok:?}");
    }
}

#[test]
fn badly_typed_rule_is_rejected_before_any_write() {
    let dir = TestDir::new();
    let schema = schema_with(AttrType::Date);
    let base = init(&dir.world(), "typed", &schema).unwrap();
    let Preview::Ready { result_digest, .. } =
        preview(&dir.world(), base, &schema, &add("a", "2028-02-29")).unwrap()
    else {
        panic!("canonical date is admitted");
    };
    let bad = add("b", "2027-02-30");
    assert!(matches!(
        preview(&dir.world(), base, &schema, &bad),
        Err(PreviewError::InvalidFragment(v)) if matches!(*v, Violation::AttributeType { .. })
    ));
    assert!(matches!(
        apply(&dir.world(), base, &schema, &bad, "bad", result_digest),
        Err(PreviewError::InvalidFragment(v)) if matches!(*v, Violation::AttributeType { .. })
    ));
    assert_eq!(current_base(&dir.world()).unwrap(), base);

    let receipt = apply(
        &dir.world(),
        base,
        &schema,
        &add("a", "2028-02-29"),
        "good",
        result_digest,
    )
    .unwrap();
    assert_eq!(
        verify(
            &dir.world(),
            &schema,
            receipt.revision_seq,
            receipt.revision_digest
        )
        .unwrap(),
        result_digest
    );
}

#[test]
fn schema_digest_depends_on_attribute_type() {
    let digests: Vec<_> = [AttrType::Str, AttrType::Int, AttrType::Bool, AttrType::Date]
        .map(|ty| schema_with(ty).digest().unwrap())
        .into();
    for (i, left) in digests.iter().enumerate() {
        for right in &digests[i + 1..] {
            assert_ne!(left, right);
        }
    }
    // A world initialised under one typing refuses a schema with another.
    let dir = TestDir::new();
    let base = init(&dir.world(), "typed", &schema_with(AttrType::Str)).unwrap();
    assert!(matches!(
        preview(
            &dir.world(),
            base,
            &schema_with(AttrType::Int),
            &add("a", "1")
        ),
        Err(PreviewError::IncompleteCatalogue)
    ));
}

const POLICY: &str = "input stock: Int\n\
    propose allow() priority 10 when stock >= 1 = true\n\
    propose deny() priority 100 when true = false\n\
    commit gate from (allow, deny)\n";

fn gated(ty: AttrType, scalar: GateScalar) -> Schema {
    let mut schema = schema_with(ty);
    schema.gates.insert(
        "stock_gate".into(),
        DecisionGate {
            on: GateTrigger::Remove("items".into()),
            source: POLICY.into(),
            inputs: BTreeMap::from([(
                "stock".to_owned(),
                GateInput {
                    snapshot: GateSnapshot::Parent,
                    source: GateSource::Fixed {
                        row: id("a"),
                        field: "v".into(),
                    },
                    ty: scalar,
                },
            )]),
        },
    );
    schema
}

#[test]
fn gate_binding_must_match_declared_attribute_type_at_init() {
    use brix_kb::world::transition_preview::proof_gate::decision::{
        profile_ref, DecisionInput, DecisionRequirement,
    };
    use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
    use brix_kb::world::transition_preview::proof_publication::v2 as proof;

    for (ty, scalar) in [
        (AttrType::Str, GateScalar::Int),
        (AttrType::Int, GateScalar::Str),
        (AttrType::Int, GateScalar::Bool),
        (AttrType::Bool, GateScalar::Int),
        (AttrType::Date, GateScalar::Int),
    ] {
        let dir = TestDir::new();
        assert!(
            matches!(
                init(&dir.world(), "typed", &gated(ty, scalar)),
                Err(PreviewError::InvalidSchema)
            ),
            "{ty:?} vs {scalar:?}"
        );
    }
    let dir = TestDir::new();
    assert!(matches!(
        init(
            &dir.world(),
            "typed",
            &gated(AttrType::Int, GateScalar::Int)
        ),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));

    let policy = proof::ProofPolicyV2::new(
        schema_with(AttrType::Int),
        BTreeMap::from([(
            "items".into(),
            proof::RelationActions {
                add: proof::Grant::Permit,
                remove: proof::Grant::RequireProof,
                update: proof::Grant::Deny,
            },
        )]),
        BTreeMap::from([(
            "stock_gate".into(),
            proof::GateV2::decision(
                proof::GateOn::Row {
                    relation: "items".into(),
                    change: proof::Change::Remove,
                },
                ProofGateRole::Authorization,
                DecisionRequirement {
                    source: POLICY.into(),
                    inputs: BTreeMap::from([(
                        "stock".into(),
                        DecisionInput {
                            read: GateSource::Fixed {
                                row: id("a"),
                                field: "v".into(),
                            },
                            ty: AttrType::Int,
                        },
                    )]),
                    profile: profile_ref(),
                },
            ),
        )]),
        Vec::new(),
    );
    let managed = TestDir::new();
    proof::init(&managed.world(), "typed", &policy).unwrap();
}

#[test]
fn date_attribute_binds_to_a_date_decision_input_and_refuses_legacy_gated_init() {
    use brix_kb::world::transition_preview::proof_gate::decision::{
        profile_ref, DecisionInput, DecisionRequirement,
    };
    use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
    use brix_kb::world::transition_preview::proof_publication::v2 as proof;

    let mut schema = gated(AttrType::Date, GateScalar::Str);
    schema.gates.get_mut("stock_gate").unwrap().source = "input stock: Str\n\
         propose allow() priority 10 when true = true\n\
         commit gate from (allow)\n"
        .into();
    let dir = TestDir::new();
    assert!(matches!(
        init(&dir.world(), "typed", &schema),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));

    let policy = proof::ProofPolicyV2::new(
        schema_with(AttrType::Date),
        BTreeMap::from([(
            "items".into(),
            proof::RelationActions {
                add: proof::Grant::Permit,
                remove: proof::Grant::RequireProof,
                update: proof::Grant::Deny,
            },
        )]),
        BTreeMap::from([(
            "stock_gate".into(),
            proof::GateV2::decision(
                proof::GateOn::Row {
                    relation: "items".into(),
                    change: proof::Change::Remove,
                },
                ProofGateRole::Authorization,
                DecisionRequirement {
                    source: "input stock: Date\n\
                             propose allow() priority 10 when true = true\n\
                             commit gate from (allow)\n"
                        .into(),
                    inputs: BTreeMap::from([(
                        "stock".into(),
                        DecisionInput {
                            read: GateSource::Fixed {
                                row: id("a"),
                                field: "v".into(),
                            },
                            ty: AttrType::Date,
                        },
                    )]),
                    profile: profile_ref(),
                },
            ),
        )]),
        Vec::new(),
    );
    let managed = TestDir::new();
    proof::init(&managed.world(), "typed", &policy).unwrap();
}
