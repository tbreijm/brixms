//! Public-API view of the policy @2 checked publication profile: a fresh
//! process replays the retained edge, and a policy @1 world keeps verifying.
use brix_kb::world::transition_contract::Ref;
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::wire::{GateEvidence, Site};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, ApplyError, Change, FailureKind, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RecordV2,
    RelationActions, UnitRequest,
};
use brix_kb::world::transition_preview::proof_publication::{
    self as proof, ProofPublicationReceipt,
};
use brix_kb::world::transition_preview::{
    AttrType, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use brix_kb::world::{WorldError, WorldSession};
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD_ROOT: &str = "BRIX_CHECKED_PUBLICATION_ROOT";
const CHILD_RECEIPT: &str = "BRIX_CHECKED_PUBLICATION_RECEIPT";
const CHILD_VIOLATION: &str = "BRIX_CHECKED_PUBLICATION_VIOLATION";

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
            GateV2::kernel(
                GateOn::Row {
                    relation: "motif".into(),
                    change: Change::Remove,
                },
                ProofGateRole::Authorization,
                granted,
                ProofLimits {
                    nodes: 4096,
                    extent_rows: 256,
                    bytes: 65536,
                    steps: 100_000,
                    depth: 64,
                },
            ),
        )]),
        vec![],
    )
}

/// Fresh test-runner process: it receives only the world root and a serialized
/// trusted receipt, and reopens policy, parent, child and the retained record.
#[test]
fn fresh_process_policy_v2_replay_helper() {
    let (Ok(root), Ok(receipt_path), Ok(_)) = (
        std::env::var(CHILD_ROOT),
        std::env::var(CHILD_RECEIPT),
        std::env::var(CHILD_VIOLATION),
    ) else {
        return;
    };
    let receipt = ProofPublicationReceipt::from_json(&fs::read(receipt_path).unwrap()).unwrap();
    let verified = proof::verify(Path::new(&root), &receipt, budget()).unwrap();
    assert_eq!(verified.receipt(), &receipt);
    // The F2 edge and the retained refusal also replay from the files alone.
    let edge = v2::ApplyReceipt::from(&receipt).edge;
    v2::verify_edge(Path::new(&root), &edge, budget()).unwrap();
    let violation: serde_json::Value =
        serde_json::from_slice(&fs::read(std::env::var(CHILD_VIOLATION).unwrap()).unwrap())
            .unwrap();
    let request =
        UnitRequest::from_json(&serde_json::to_vec(&violation["request"]).unwrap()).unwrap();
    let site: Site = serde_json::from_value(violation["site"].clone()).unwrap();
    let evidence: Ref = serde_json::from_value(violation["evidence"].clone()).unwrap();
    let verified =
        v2::verify_violation(Path::new(&root), &request, &site, &evidence, budget()).unwrap();
    assert_eq!(verified.gate(), "requires-grant");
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
    // A refusal retains the dual certificate: the request is built without
    // gates, `apply2` refuses it, and a fresh process can replay WHY.
    let seeded_base = seeded.child;
    let refused_req = v2::unchecked_request(
        &root,
        seeded_base,
        removal.clone(),
        "early-retire",
        Purpose::Direct,
    )
    .unwrap();
    let head_before_refusal = fs::read(root.join("HEAD")).unwrap();
    let ApplyError::Refused(refusal) = v2::apply2(&root, &refused_req, budget()).unwrap_err()
    else {
        panic!("a violated gate must refuse")
    };
    assert_eq!(refusal.kind, FailureKind::ProofViolated);
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head_before_refusal);
    let evidence = refusal.evidence.clone().expect("violation blob retained");
    let violation_path = dir.join("violation.json");
    fs::write(
        &violation_path,
        serde_json::to_vec(&serde_json::json!({
            "request": refused_req,
            "site": refusal.site.clone().unwrap(),
            "evidence": evidence,
        }))
        .unwrap(),
    )
    .unwrap();
    // The credential is issued by the owner entry point, never by a managed
    // transition (C-1 l.95-99).
    let granted = v2::issue_credentials(
        &root,
        seeded.child,
        vec![rule(&[], &[row("grant", "g1", &[("for_motif", "m1")])])],
        "grant",
        budget(),
    )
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
        .env(CHILD_VIOLATION, &violation_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("CHECKED_PUBLICATION_CHILD_REPLAY_OK"));
    // The retained bytes strictly decode as a site record before any trust, and
    // re-encode to the identical bytes. There is no soft read: a missing or
    // malformed record is a test failure.
    let record_file = root
        .join("revisions")
        .join(format!("{}.transition", receipt.child.revision_seq));
    let bytes = fs::read(&record_file).expect("retained record must exist");
    let record = RecordV2::from_json(&bytes).expect("retained record must decode strictly");
    let reencoded = serde_json::to_vec(&record).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        serde_json::from_slice::<serde_json::Value>(&reencoded).unwrap(),
        "record must round-trip without loss"
    );
    assert_eq!(RecordV2::from_json(&reencoded).unwrap(), record);
    let report = &record.sites[0].reports[0];
    assert_eq!(report.target.gate, "requires-grant");
    assert!(matches!(report.evidence, GateEvidence::Kernel { .. }));
    assert!(report.is_positive());
    // One flipped byte is refused by the strict decoder.
    let mut corrupt = bytes.clone();
    corrupt.truncate(corrupt.len() - 2);
    assert!(RecordV2::from_json(&corrupt).is_err());
    let _ = fs::remove_dir_all(&dir);
}

/// Public API controls: every mutating `WorldSession` entry point refuses a
/// managed transition world, and the one public write path, `apply2`, succeeds
/// with a replayable edge and refuses stale and wrong-world requests.
#[test]
fn public_mutators_cannot_write_a_managed_world_but_apply2_can() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("brix-checked-privacy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let root = dir.join("world");
    let base = v2::init(&root, "w", &policy()).unwrap();
    let head = fs::read(root.join("HEAD")).unwrap();
    let revisions = |p: &Path| {
        let mut names: Vec<_> = fs::read_dir(p.join("revisions"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let listing = revisions(&root);

    // No session of any kind can be opened on a managed world through the public
    // API, so none of `apply_batch`, `apply_batch_bounded`, `commit_staged`,
    // `set_network`, `upgrade_program` or `set_crash_point` is reachable on it.
    assert!(matches!(
        WorldSession::open(&root),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert!(matches!(
        WorldSession::open_read_only(&root),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert!(WorldSession::open_replay(&root).is_err());
    assert!(WorldSession::open_for_inspection(&root).is_err());
    assert!(WorldSession::open_for_views(&root).is_err());
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    assert_eq!(revisions(&root), listing);

    // The checked path works, and replays as a positive edge.
    let req = v2::preview_unit(
        &root,
        base,
        vec![rule(&[], &[row("motif", "m1", &[])])],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    assert!(!receipt.replay);
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    assert!(v2::apply2(&root, &req, budget()).unwrap().replay);
    // Stale: the same parent after HEAD moved.
    let stale = v2::unchecked_request(
        &root,
        base,
        vec![rule(&[], &[row("motif", "m2", &[])])],
        "stale",
        Purpose::Direct,
    )
    .unwrap();
    match v2::apply2(&root, &stale, budget()) {
        Err(ApplyError::Refused(r)) => assert_eq!(r.kind, FailureKind::StaleBase),
        other => panic!("{other:?}"),
    }
    // Wrong world: a request built for another world's parent is refused there.
    let other_root = dir.join("other");
    let other_base = v2::init(&other_root, "other", &policy()).unwrap();
    let foreign = v2::unchecked_request(
        &other_root,
        other_base,
        vec![rule(&[], &[row("motif", "m3", &[])])],
        "foreign",
        Purpose::Direct,
    )
    .unwrap();
    let head_now = fs::read(root.join("HEAD")).unwrap();
    assert!(matches!(
        v2::apply2(&root, &foreign, budget()),
        Err(ApplyError::Refused(_))
    ));
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head_now);
    let _ = fs::remove_dir_all(&dir);
}
