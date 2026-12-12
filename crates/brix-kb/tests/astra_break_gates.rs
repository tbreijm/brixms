//! Pass A witnesses, updated to 5f4cb98. The A-2 witness is now a control;
//! the other two document still-open gaps (see beta1_baseline_controls.rs).
use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Base, GateReport, Preview, PreviewError, RowId,
    Rows, Rule, Schema,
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

    fn publish(
        &self,
        base: Base,
        schema: &Schema,
        rule: &Rule,
        key: &str,
    ) -> (Base, Vec<GateReport>) {
        let Preview::Ready {
            result_digest,
            gate_reports,
            ..
        } = preview(&self.0, base, schema, rule).unwrap()
        else {
            panic!("expected preview to accept")
        };
        let receipt = apply(&self.0, base, schema, rule, key, result_digest).unwrap();
        let next = current_base(&self.0).unwrap();
        assert_eq!(next.revision_digest, receipt.revision_digest);
        (next, gate_reports)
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

// Documents current behaviour: a combined migration is refused, but the same
// evidence split across two units is accepted (no named finding id).
#[test]
fn splitting_one_migration_lets_its_own_approval_count_as_preexisting() {
    let schema: Schema = serde_json::from_value(json!({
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
    let w = TestWorld::new();
    let empty = init(&w.0, "test", &schema).unwrap();
    let approval = row("approval", "a", &[("issued", "true")]);
    let release = row("release", "r", &[]);
    let combined = change(Rows::new(), Rows::from([approval.clone(), release.clone()]));
    assert!(matches!(preview(&w.0, empty, &schema, &combined),
        Err(PreviewError::GateInconclusive { reason, .. }) if reason.contains("evidence created")));
    assert_eq!(current_base(&w.0).unwrap(), empty);
    let (parent, _) = w.publish(
        empty,
        &schema,
        &change(Rows::new(), Rows::from([approval])),
        "unit-0",
    );
    verify(&w.0, &schema, parent.revision_seq, parent.revision_digest).unwrap();
    let (child, reports) = w.publish(
        parent,
        &schema,
        &change(Rows::new(), Rows::from([release])),
        "unit-1",
    );
    assert!(reports[0].audited.is_some());
    verify(&w.0, &schema, child.revision_seq, child.revision_digest).unwrap();
}
