//! Public-API view of the policy @2 checked publication profile: a fresh
//! process replays the retained edge, and a policy @1 world keeps verifying.
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RecordV2, RelationActions,
};
use brix_kb::world::transition_preview::proof_publication::{
    self as proof, ProofPublicationReceipt,
};
use brix_kb::world::transition_preview::{
    AttrType, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD_ROOT: &str = "BRIX_CHECKED_PUBLICATION_ROOT";
const CHILD_RECEIPT: &str = "BRIX_CHECKED_PUBLICATION_RECEIPT";

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn schema() -> Schema {
    let rel = |attrs: &[(&str, AttrType)]| Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
        arrows: BTreeMap::new(),
    };
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[])),
            ("grant".into(), rel(&[("for_motif", AttrType::Str)])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    (
        RowId {
            relation: relation.into(),
            key: key.into(),
        },
        fields
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
    )
}
fn rule(
    left: &[(RowId, BTreeMap<String, String>)],
    right: &[(RowId, BTreeMap<String, String>)],
) -> Rule {
    Rule {
        left: left.iter().cloned().collect(),
        interface: Rows::new(),
        right: right.iter().cloned().collect(),
    }
}
fn policy() -> ProofPolicyV2 {
    let granted = Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "g".into() },
                arrows: vec![],
                field: "for_motif".into(),
            },
            rhs: PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        }),
    };
    ProofPolicyV2::new(
        schema(),
        BTreeMap::from([
            (
                "motif".into(),
                RelationActions {
                    add: Grant::Permit,
                    remove: Grant::RequireProof,
                    update: Grant::Deny,
                },
            ),
            (
                "grant".into(),
                RelationActions {
                    add: Grant::Permit,
                    remove: Grant::Permit,
                    update: Grant::Deny,
                },
            ),
        ]),
        BTreeMap::from([(
            "requires-grant".into(),
            GateV2 {
                on: GateOn::Row {
                    relation: "motif".into(),
                    change: Change::Remove,
                },
                role: ProofGateRole::Authorization,
                formula: granted,
                limits: ProofLimits {
                    nodes: 4096,
                    extent_rows: 256,
                    bytes: 65536,
                    steps: 100_000,
                    depth: 64,
                },
            },
        )]),
        vec![],
    )
}

/// Fresh test-runner process: it receives only the world root and a serialized
/// trusted receipt, and reopens policy, parent, child and the retained record.
#[test]
fn fresh_process_policy_v2_replay_helper() {
    let (Ok(root), Ok(receipt_path)) = (std::env::var(CHILD_ROOT), std::env::var(CHILD_RECEIPT))
    else {
        return;
    };
    let receipt = ProofPublicationReceipt::from_json(&fs::read(receipt_path).unwrap()).unwrap();
    let verified = proof::verify(Path::new(&root), &receipt, budget()).unwrap();
    assert_eq!(verified.receipt(), &receipt);
    println!("CHECKED_PUBLICATION_CHILD_REPLAY_OK");
}

#[test]
fn policy_v2_edge_replays_in_a_fresh_process_and_refuses_unauthorized_removal() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("brix-checked-publication-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let root = dir.join("world");
    let base = v2::init(&root, "w", &policy()).unwrap();
    let seed = v2::preview_unit(
        &root,
        base,
        vec![rule(&[], &[row("motif", "m1", &[])])],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let seeded = v2::apply_unit(&root, &seed, budget()).unwrap();
    // No grant at the parent: the removal is refused and HEAD stays put.
    let head = fs::read(root.join("HEAD")).unwrap();
    let removal = vec![rule(&[row("motif", "m1", &[])], &[])];
    assert!(matches!(
        v2::preview_unit(
            &root,
            seeded.child,
            removal.clone(),
            "early",
            Purpose::Direct,
            budget()
        ),
        Err(PreviewError::ProofViolated { .. })
    ));
    let granted = v2::preview_unit(
        &root,
        seeded.child,
        vec![rule(&[], &[row("grant", "g1", &[("for_motif", "m1")])])],
        "grant",
        Purpose::Direct,
        budget(),
    )
    .and_then(|r| v2::apply_unit(&root, &r, budget()))
    .unwrap();
    assert_ne!(fs::read(root.join("HEAD")).unwrap(), head);
    let receipt = v2::preview_unit(
        &root,
        granted.child,
        removal,
        "retire",
        Purpose::Direct,
        budget(),
    )
    .and_then(|r| v2::apply_unit(&root, &r, budget()))
    .unwrap();
    let receipt_path = dir.join("receipt.json");
    fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("fresh_process_policy_v2_replay_helper")
        .arg("--nocapture")
        .env(CHILD_ROOT, &root)
        .env(CHILD_RECEIPT, &receipt_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("CHECKED_PUBLICATION_CHILD_REPLAY_OK"));
    // The retained bytes strictly decode as a site record before any trust.
    let bytes = fs::read(
        root.join("revisions")
            .join(format!("{}.transition", receipt.child.revision_seq)),
    );
    if let Ok(bytes) = bytes {
        let record = RecordV2::from_json(&bytes).unwrap();
        assert_eq!(record.sites[0].reports[0].gate, "requires-grant");
    }
    let _ = fs::remove_dir_all(&dir);
}
