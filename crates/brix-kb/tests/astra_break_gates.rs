//! Regression controls for gate authorization and checked publication limits.
use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, PreviewError, RowId, Rows, Rule, Schema,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TestWorld(PathBuf);

impl TestWorld {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "astra-break-gates-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        Self(path)
    }
}

impl Drop for TestWorld {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    let id = RowId {
        relation: relation.into(),
        key: key.into(),
    };
    (
        id,
        fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

fn change(left: Rows, right: Rows) -> Rule {
    Rule {
        left,
        interface: Rows::new(),
        right,
    }
}

/// CONTROL A-2 (closed in 8a71fa7). This used to publish: removing the blocker
/// made the Result-snapshot count zero, authorizing its own removal. A
/// Result-snapshot `incoming_count` input is now an invalid schema.
#[test]
fn removing_the_blocker_can_no_longer_authorize_its_own_removal() {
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
    })).unwrap();
    let w = TestWorld::new();
    assert!(matches!(
        init(&w.0, "test", &schema),
        Err(PreviewError::InvalidSchema)
    ));
}

// CONTROL C-9 (closed by Astra X1-7, commit 0072a01): preview charges the
// verifier's scan footprint, so a child the verifier could not replay is
// refused before publication and HEAD stays at the empty world.
#[test]
fn checked_publication_cannot_exceed_the_verifiers_scan_budget() {
    let schema: Schema = serde_json::from_value(json!({
        "relations": { "r": { "key_field": "k".repeat(65536), "attributes": {}, "arrows": {} } },
        "equations": []
    }))
    .unwrap();
    let w = TestWorld::new();
    let empty = init(&w.0, "test", &schema).unwrap();
    let rows = (0..128)
        .map(|key| row("r", &key.to_string(), &[]))
        .collect();
    assert!(matches!(
        preview(&w.0, empty, &schema, &change(Rows::new(), rows)),
        Err(PreviewError::BudgetExceeded)
    ));
    assert_eq!(current_base(&w.0).unwrap(), empty);
}

// Closed: legacy gated schemas are refused outright (requiring a managed
// proof-policy world), and on the managed writer neither a combined unit nor a
// two-revision split can manufacture its own approval credential.
#[test]
fn splitting_a_migration_cannot_manufacture_approval() {
    use brix_kb::world::transition_preview::proof_gate::decision::{
        profile_ref, DecisionInput, DecisionRequirement,
    };
    use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
    use brix_kb::world::transition_preview::proof_publication::{self, v2 as proof};
    use brix_kb::world::transition_preview::{AttrType, GateSource};
    use brix_kernel::Budget;

    let legacy_schema: Schema = serde_json::from_value(json!({
        "relations": {
            "release": { "key_field": "id", "attributes": {}, "arrows": {} },
            "approval": { "key_field": "id", "attributes": { "issued": "bool" }, "arrows": {} }
        },
        "equations": [],
        "gates": { "require_issued_approval": {
            "on": { "add": "release" },
            "source": "input issued: Bool\npropose yes() priority 1 when issued = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n",
            "inputs": { "issued": { "snapshot": "result", "ty": "bool",
                "source": { "kind": "fixed", "row": {"relation":"approval", "key":"a"}, "field":"issued" }
            }}
        }}
    })).unwrap();
    let legacy_world = TestWorld::new();
    assert!(matches!(
        init(&legacy_world.0, "test", &legacy_schema),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));

    // Even if an ungated world was created first, preview/apply with a gated
    // legacy schema is refused without advancing HEAD.
    let mut ungated = legacy_schema.clone();
    ungated.gates.clear();
    let ungated_world = TestWorld::new();
    let ungated_base = init(&ungated_world.0, "test", &ungated).unwrap();
    let approval = row("approval", "a", &[("issued", "true")]);
    let release = row("release", "r", &[]);
    assert!(matches!(
        preview(
            &ungated_world.0,
            ungated_base,
            &legacy_schema,
            &change(Rows::new(), Rows::from([approval.clone()]))
        ),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));
    assert!(matches!(
        apply(
            &ungated_world.0,
            ungated_base,
            &legacy_schema,
            &change(Rows::new(), Rows::from([approval.clone()])),
            "unit-0",
            ungated_base.revision_digest
        ),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));
    assert_eq!(current_base(&ungated_world.0).unwrap(), ungated_base);

    // Managed ProofPolicyV2 world: neither combined nor split ordinary units
    // can self-issue `approval`; only owner credential issuance can.
    let actions = BTreeMap::from([
        (
            "approval".to_string(),
            proof::RelationActions {
                add: proof::Grant::Permit,
                remove: proof::Grant::Deny,
                update: proof::Grant::Deny,
            },
        ),
        (
            "release".to_string(),
            proof::RelationActions {
                add: proof::Grant::RequireProof,
                remove: proof::Grant::Deny,
                update: proof::Grant::Deny,
            },
        ),
    ]);
    let gate = proof::GateV2::decision(
        proof::GateOn::Row {
            relation: "release".into(),
            change: proof::Change::Add,
        },
        ProofGateRole::Authorization,
        DecisionRequirement {
            source: "input issued: Bool\npropose yes() priority 1 when issued = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n".into(),
            inputs: BTreeMap::from([(
                "issued".into(),
                DecisionInput {
                    read: GateSource::Fixed {
                        row: RowId {
                            relation: "approval".into(),
                            key: "a".into(),
                        },
                        field: "issued".into(),
                    },
                    ty: AttrType::Bool,
                },
            )]),
            profile: profile_ref(),
        },
    );
    let policy = proof::ProofPolicyV2::new(
        ungated.clone(),
        actions,
        BTreeMap::from([("require_issued_approval".into(), gate)]),
        Vec::new(),
    )
    .with_credentials(vec!["approval".into()]);
    let managed = TestWorld::new();
    let empty = proof::init(&managed.0, "managed", &policy).unwrap();

    // Legacy writer is also refused against a proof-managed world directory.
    assert!(matches!(
        apply(
            &managed.0,
            empty,
            &ungated,
            &change(Rows::new(), Rows::from([approval.clone()])),
            "legacy-bypass",
            empty.revision_digest
        ),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));

    // Combined self-approval + release is refused.
    let combined = change(Rows::new(), Rows::from([approval.clone(), release.clone()]));
    assert!(matches!(
        proof::preview_unit(
            &managed.0,
            empty,
            vec![combined],
            "combined",
            proof::Purpose::Direct,
            Budget::new(5_000_000, 64),
        ),
        Err(PreviewError::PolicyDenied { subject, .. }) if subject.relation == "approval"
    ));

    // Split step 1 (ordinary writer trying to manufacture `approval`) is also refused.
    let self_issue = proof::unchecked_request(
        &managed.0,
        empty,
        vec![change(Rows::new(), Rows::from([approval.clone()]))],
        "unit-0",
        proof::Purpose::Direct,
    )
    .unwrap();
    assert!(matches!(
        proof::apply_unit(&managed.0, &self_issue, Budget::new(5_000_000, 64)),
        Err(PreviewError::PolicyDenied { subject, .. }) if subject.relation == "approval"
    ));
    assert_eq!(current_base(&managed.0).unwrap(), empty);

    // Owner credential issuance succeeds, after which the authorized release commits and verifies.
    let issued = proof::issue_credentials(
        &managed.0,
        empty,
        vec![change(Rows::new(), Rows::from([approval]))],
        "owner-approval",
        Budget::new(5_000_000, 64),
    )
    .unwrap();
    proof_publication::verify(&managed.0, &issued, Budget::new(5_000_000, 64)).unwrap();
    let req = proof::preview_unit(
        &managed.0,
        issued.child,
        vec![change(Rows::new(), Rows::from([release]))],
        "unit-1",
        proof::Purpose::Direct,
        Budget::new(5_000_000, 64),
    )
    .unwrap();
    let published = proof::apply_unit(&managed.0, &req, Budget::new(5_000_000, 64)).unwrap();
    proof_publication::verify(&managed.0, &published, Budget::new(5_000_000, 64)).unwrap();
}
