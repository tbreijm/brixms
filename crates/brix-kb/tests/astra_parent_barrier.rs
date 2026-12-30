use brix_kb::world::transition_preview::proof_gate::decision::{
    profile_ref, DecisionInput, DecisionRequirement,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::{self, v2 as proof};
use brix_kb::world::transition_preview::{
    current_base, init, AttrType, Base, GateSource, PreviewError, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn gate(remove: &str, required: &str) -> proof::GateV2 {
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
                        row: RowId {
                            relation: required.into(),
                            key: "k".into(),
                        },
                        field: "ok".into(),
                    },
                    ty: AttrType::Bool,
                },
            )]),
            profile: profile_ref(),
        },
    )
}

fn rows(relations: &[&str]) -> Rows {
    relations
        .iter()
        .map(|name| {
            (
                RowId {
                    relation: (*name).into(),
                    key: "k".into(),
                },
                BTreeMap::from([("ok".into(), "true".into())]),
            )
        })
        .collect()
}

fn change(left: Rows, right: Rows) -> Rule {
    Rule {
        left,
        interface: Rows::new(),
        right,
    }
}

fn commit(root: &Path, base: Base, steps: Vec<Rule>, key: &str) -> Base {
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
    let child = current_base(root).unwrap();
    assert_eq!(child.revision_digest, receipt.child.revision_digest);
    child
}

// V-17 on managed ProofPolicyV2 (legacy gated init is refused): multi-step
// unit joint removal succeeds because authorization binds to the unit parent,
// while splitting across revisions fails after the first removal.
#[test]
fn mutually_guarded_removals_replay_together_and_fail_after_either_split() {
    let rel = json!({"key_field": "id", "attributes": {"ok": "bool"}, "arrows": {}});
    let legacy_gated: Schema = serde_json::from_value(json!({
        "relations": {"a": rel, "b": rel}, "equations": [],
        "gates": {"remove_a": {
            "on": {"remove": "a"},
            "source": "input ok: Bool\npropose yes() priority 1 when ok = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n",
            "inputs": {"ok": {"snapshot": "parent", "ty": "bool", "source": {
                "kind": "fixed", "row": {"relation": "b", "key": "k"}, "field": "ok"
            }}}
        }}
    }))
    .unwrap();
    let dir =
        Scratch(std::env::temp_dir().join(format!("astra-parent-barrier-{}", std::process::id())));
    std::fs::create_dir(&dir.0).unwrap();
    assert!(matches!(
        init(&dir.0.join("legacy"), "legacy", &legacy_gated),
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));

    let mut schema = legacy_gated;
    schema.gates.clear();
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
        schema,
        actions,
        BTreeMap::from([
            ("remove_a".into(), gate("a", "b")),
            ("remove_b".into(), gate("b", "a")),
        ]),
        Vec::new(),
    )
    .with_preconditions(vec!["a".into(), "b".into()]);
    for (world, first, second) in [
        ("joint", "a", "b"),
        ("a-first", "a", "b"),
        ("b-first", "b", "a"),
    ] {
        let root = dir.0.join(world);
        let base = proof::init(&root, world, &policy).unwrap();
        let parent = commit(
            &root,
            base,
            vec![change(Rows::new(), rows(&["a", "b"]))],
            "seed",
        );
        if world == "joint" {
            commit(
                &root,
                parent,
                vec![
                    change(rows(&["a"]), Rows::new()),
                    change(rows(&["b"]), Rows::new()),
                ],
                "remove-both",
            );
            continue;
        }
        let child = commit(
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
        assert!(
            matches!(blocked, Err(PreviewError::GateInconclusive { gate, .. }) if gate == format!("remove_{second}"))
        );
        assert_eq!(current_base(&root).unwrap(), child);
    }
}
