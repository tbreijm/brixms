use brix_kb::world::transition_preview::proof_gate::{ProofGatePolicy, ProofGateRole};
use brix_kb::world::transition_preview::proof_publication::{
    self as proof, ProofActions, ProofPublicationReceipt, ProofWorldPolicy, RemovePolicy,
};
use brix_kb::world::transition_preview::{
    apply as legacy_apply, current_base, Base, PreviewError, Relation, RowId, Rows, Rule, Schema,
    TransitionRequest,
};
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const CHILD_ROOT: &str = "BRIX_PROOF_PUBLICATION_CHILD_ROOT";
const CHILD_RECEIPT: &str = "BRIX_PROOF_PUBLICATION_CHILD_RECEIPT";

struct TestWorld(PathBuf);
impl TestWorld {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-world-proof-publication-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn root(&self) -> PathBuf {
        self.0.join("world")
    }
}
impl Drop for TestWorld {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                "motif".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::new(),
                },
            ),
            (
                "use".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::from([("motif".into(), "motif".into())]),
                },
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}

fn policy() -> ProofWorldPolicy {
    let gate = |name: &str, role| ProofGatePolicy {
        name: name.into(),
        trigger_relation: "motif".into(),
        role,
        incoming_relation: "use".into(),
        incoming_arrow: "motif".into(),
    };
    ProofWorldPolicy {
        schema: schema(),
        actions: BTreeMap::from([
            (
                "motif".into(),
                ProofActions {
                    add: true,
                    remove: RemovePolicy::RequireProof,
                },
            ),
            (
                "use".into(),
                ProofActions {
                    add: true,
                    remove: RemovePolicy::Permit,
                },
            ),
        ]),
        gates: BTreeMap::from([
            (
                "authorization".into(),
                gate("authorization", ProofGateRole::Authorization),
            ),
            (
                "integrity".into(),
                gate("integrity", ProofGateRole::Integrity),
            ),
        ]),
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
            .map(|(field, value)| ((*field).to_owned(), (*value).to_owned()))
            .collect(),
    )
}

fn seed_rule() -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::from([
            row("motif", "m1", &[]),
            row("motif", "m2", &[]),
            row("use", "u1", &[("motif", "m1")]),
            row("use", "u2", &[("motif", "m2")]),
        ]),
    }
}

fn delete_m1_and_use() -> Rule {
    Rule {
        left: Rows::from([
            row("motif", "m1", &[]),
            row("use", "u1", &[("motif", "m1")]),
        ]),
        interface: Rows::new(),
        right: Rows::new(),
    }
}

fn rewire_to_m2() -> Rule {
    let m1 = row("motif", "m1", &[]);
    let m2 = row("motif", "m2", &[]);
    let u1 = row("use", "u1", &[("motif", "m1")]);
    let u2 = row("use", "u2", &[("motif", "m2")]);
    Rule {
        left: Rows::from([m1.clone(), m2.clone(), u1, u2.clone()]),
        interface: Rows::from([m1.clone(), m2.clone(), u2.clone()]),
        right: Rows::from([m1, m2, u2, row("use", "u3", &[("motif", "m2")])]),
    }
}

fn retire_m1() -> Rule {
    Rule {
        left: Rows::from([row("motif", "m1", &[])]),
        interface: Rows::new(),
        right: Rows::new(),
    }
}

fn remove_u1() -> Rule {
    let m1 = row("motif", "m1", &[]);
    Rule {
        left: Rows::from([m1.clone(), row("use", "u1", &[("motif", "m1")])]),
        interface: Rows::from([m1.clone()]),
        right: Rows::from([m1]),
    }
}

fn add_u1() -> Rule {
    let m1 = row("motif", "m1", &[]);
    Rule {
        left: Rows::from([m1.clone()]),
        interface: Rows::from([m1.clone()]),
        right: Rows::from([m1, row("use", "u1", &[("motif", "m1")])]),
    }
}

fn add_motif(key: &str) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::from([row("motif", key, &[])]),
    }
}

fn budget() -> Budget {
    Budget::new(1_000_000, 128)
}

fn init_seeded() -> (TestWorld, ProofWorldPolicy, Base) {
    let world = TestWorld::new();
    let policy = policy();
    let base = proof::init(&world.root(), "proof-publication", &policy).unwrap();
    let request = proof::preview(&world.root(), base, &seed_rule(), "seed", budget()).unwrap();
    let receipt = proof::apply(&world.root(), &request, budget()).unwrap();
    proof::verify(&world.root(), &receipt, budget()).unwrap();
    (world, policy, receipt.child)
}

fn preview(world: &TestWorld, base: Base, rule: &Rule, key: &str) -> TransitionRequest {
    proof::preview(&world.root(), base, rule, key, budget()).unwrap()
}

fn publish(world: &TestWorld, request: &TransitionRequest) -> ProofPublicationReceipt {
    proof::apply(&world.root(), request, budget()).unwrap()
}

/// Fresh test-runner process: it receives only the world root and a serialized
/// trusted receipt. Verification reopens policy, parent, child and record.
#[test]
fn fresh_process_receipt_replay_helper() {
    let (Ok(root), Ok(receipt_path)) = (std::env::var(CHILD_ROOT), std::env::var(CHILD_RECEIPT))
    else {
        return;
    };
    let receipt = ProofPublicationReceipt::from_json(&fs::read(receipt_path).unwrap()).unwrap();
    let verified = proof::verify(Path::new(&root), &receipt, budget()).unwrap();
    assert_eq!(verified.receipt(), &receipt);
    println!("PROOF_PUBLICATION_CHILD_REPLAY_OK");
}

#[test]
fn disk_publication_denies_self_authorization_then_succeeds_after_rewire() {
    let (world, _policy, base) = init_seeded();
    let head_path = world.root().join("HEAD");
    let before_head = fs::read(&head_path).unwrap();

    let combined = preview(&world, base, &delete_m1_and_use(), "combined-delete");
    assert!(matches!(
        proof::apply(&world.root(), &combined, budget()),
        Err(PreviewError::ProofViolated { .. })
    ));
    assert_eq!(fs::read(&head_path).unwrap(), before_head);

    // The old schema-only publisher cannot use its digest to open this policy
    // world, even with the structural request's exact expected result.
    assert!(legacy_apply(
        &world.root(),
        combined.base,
        &policy().schema,
        &combined.rule,
        &combined.request_key,
        combined.expected_result_digest,
    )
    .is_err());
    assert_eq!(fs::read(&head_path).unwrap(), before_head);

    let rewired = publish(&world, &preview(&world, base, &rewire_to_m2(), "rewire"));
    proof::verify(&world.root(), &rewired, budget()).unwrap();
    let retire_request = preview(&world, rewired.child, &retire_m1(), "retire-m1");
    let retired = publish(&world, &retire_request);
    assert!(!retired.is_idempotent_replay);
    proof::verify(&world.root(), &retired, budget()).unwrap();
    assert_eq!(retired.parent, rewired.child);
}

#[test]
fn same_rows_at_new_pin_make_old_request_stale_and_retry_keeps_exact_edge() {
    let (world, _policy, base) = init_seeded();
    let stale = preview(&world, base, &remove_u1(), "stale-at-old-pin");

    let removed = publish(
        &world,
        &preview(&world, base, &remove_u1(), "temporary-remove"),
    );
    let restored = publish(
        &world,
        &preview(&world, removed.child, &add_u1(), "restore-use"),
    );
    assert_ne!(base, restored.child);
    assert_ne!(base.revision_digest, restored.child.revision_digest);
    let before_stale_head = fs::read(world.root().join("HEAD")).unwrap();
    assert!(proof::apply(&world.root(), &stale, budget()).is_err());
    assert_eq!(
        fs::read(world.root().join("HEAD")).unwrap(),
        before_stale_head
    );

    // Publish a complete authorized edge, then advance HEAD before retrying it.
    let rewired = publish(
        &world,
        &preview(&world, restored.child, &rewire_to_m2(), "rewire"),
    );
    let retire_request = preview(&world, rewired.child, &retire_m1(), "stable-retire-key");
    let original = publish(&world, &retire_request);
    let advanced = publish(
        &world,
        &preview(&world, original.child, &add_motif("m3"), "advance-head"),
    );
    assert!(advanced.child.revision_seq > original.child.revision_seq);

    let replay = proof::apply(&world.root(), &retire_request, budget()).unwrap();
    assert!(replay.is_idempotent_replay);
    assert_eq!(replay.parent, original.parent);
    assert_eq!(replay.child, original.child);
    assert_eq!(replay.request_digest, original.request_digest);
    assert_eq!(replay.record_digest, original.record_digest);

    let different_intent = preview(
        &world,
        advanced.child,
        &add_motif("m4"),
        "stable-retire-key",
    );
    assert!(proof::apply(&world.root(), &different_intent, budget()).is_err());
    assert_eq!(current_base(&world.root()).unwrap(), advanced.child);
}

#[test]
fn no_op_and_tiny_budget_do_not_publish() {
    let (world, _policy, base) = init_seeded();
    let before = fs::read(world.root().join("HEAD")).unwrap();
    let noop = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    assert!(proof::preview(&world.root(), base, &noop, "noop", budget()).is_err());
    assert!(proof::preview(
        &world.root(),
        base,
        &add_motif("m3"),
        "tiny-budget",
        Budget::new(1, 1),
    )
    .is_err());
    assert_eq!(fs::read(world.root().join("HEAD")).unwrap(), before);
}

#[test]
fn retained_reports_and_manifest_policy_are_authenticated() {
    let (world, _policy, base) = init_seeded();
    let rewired = publish(&world, &preview(&world, base, &rewire_to_m2(), "rewire"));
    let retired = publish(
        &world,
        &preview(&world, rewired.child, &retire_m1(), "retire"),
    );
    proof::verify(&world.root(), &retired, budget()).unwrap();

    let record_path = world
        .root()
        .join("revisions")
        .join(format!("{}.transition", retired.child.revision_seq));
    let retained = fs::read(&record_path).unwrap();
    let mut missing: serde_json::Value = serde_json::from_slice(&retained).unwrap();
    missing["reports"] = serde_json::json!([]);
    fs::write(&record_path, serde_json::to_vec(&missing).unwrap()).unwrap();
    assert!(proof::verify(&world.root(), &retired, budget()).is_err());
    fs::write(&record_path, &retained).unwrap();

    let mut forged: serde_json::Value = serde_json::from_slice(&retained).unwrap();
    forged["reports"][0]["proof"]["term_hex"] = "00".into();
    fs::write(&record_path, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert!(proof::verify(&world.root(), &retired, budget()).is_err());
    fs::write(&record_path, &retained).unwrap();
    proof::verify(&world.root(), &retired, budget()).unwrap();

    let policy_path = world.root().join("transition-proof-policy.json");
    let saved_policy = fs::read(&policy_path).unwrap();
    let mut altered_policy: serde_json::Value = serde_json::from_slice(&saved_policy).unwrap();
    altered_policy["actions"]["motif"]["add"] = false.into();
    fs::write(&policy_path, serde_json::to_vec(&altered_policy).unwrap()).unwrap();
    assert!(proof::verify(&world.root(), &retired, budget()).is_err());
    fs::write(&policy_path, saved_policy).unwrap();
    proof::verify(&world.root(), &retired, budget()).unwrap();
}

#[test]
fn receipt_replays_from_an_independent_process_without_proposal_files() {
    let (world, _policy, base) = init_seeded();
    let rewired = publish(&world, &preview(&world, base, &rewire_to_m2(), "rewire"));
    let receipt = publish(
        &world,
        &preview(&world, rewired.child, &retire_m1(), "retire"),
    );
    let receipt_path = world.0.join("trusted-receipt.json");
    fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("fresh_process_receipt_replay_helper")
        .arg("--nocapture")
        .env(CHILD_ROOT, world.root())
        .env(CHILD_RECEIPT, receipt_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child replay failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("PROOF_PUBLICATION_CHILD_REPLAY_OK"));
}

#[test]
fn review2_legacy_receipt_cannot_be_v2() {
    let (world, _, base) = init_seeded();
    let req = preview(&world, base, &add_motif("m3"), "legacy");
    let receipt = publish(&world, &req);
    proof::verify(&world.root(), &receipt, budget()).unwrap();
    let edge = proof::v2::ApplyReceipt::from(&receipt).edge;
    assert!(proof::v2::verify_edge(&world.root(), &edge, budget()).is_err());
    assert_eq!(current_base(&world.root()).unwrap(), receipt.child);
}
