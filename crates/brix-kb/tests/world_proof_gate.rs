use brix_kb::world::transition_preview::proof_gate::{
    record_proof_gate, verify_proof_gate, ProofGatePolarity, ProofGatePolicy, ProofGateReport,
    ProofGateRole,
};
use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, Base, Preview, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const CHILD_ROOT: &str = "BRIX_PROOF_GATE_CHILD_ROOT";
const CHILD_REPORT: &str = "BRIX_PROOF_GATE_CHILD_REPORT";
const CHILD_POLICY: &str = "BRIX_PROOF_GATE_CHILD_POLICY";

struct TestWorld(PathBuf);
impl TestWorld {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-world-proof-gate-{}-{}",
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
            row("use", "u3", &[("motif", "m1")]),
            row("use", "u4", &[("motif", "m1")]),
            row("use", "u2", &[("motif", "m2")]),
        ]),
    }
}

fn remove_m1_and_its_use() -> Rule {
    Rule {
        left: Rows::from([
            row("motif", "m1", &[]),
            row("use", "u1", &[("motif", "m1")]),
            row("use", "u3", &[("motif", "m1")]),
            row("use", "u4", &[("motif", "m1")]),
        ]),
        interface: Rows::new(),
        right: Rows::new(),
    }
}

fn remove_bare_m1() -> Rule {
    Rule {
        left: Rows::from([row("motif", "m1", &[])]),
        interface: Rows::new(),
        right: Rows::new(),
    }
}

fn rewire_m1_to_m2() -> Rule {
    let m1 = row("motif", "m1", &[]);
    let m2 = row("motif", "m2", &[]);
    let u1 = row("use", "u1", &[("motif", "m1")]);
    let u2 = row("use", "u2", &[("motif", "m2")]);
    let u3 = row("use", "u3", &[("motif", "m1")]);
    let u4 = row("use", "u4", &[("motif", "m1")]);
    Rule {
        left: Rows::from([m1.clone(), m2.clone(), u1, u2.clone(), u3, u4]),
        interface: Rows::from([m1.clone(), m2.clone(), u2.clone()]),
        right: Rows::from([
            m1,
            m2,
            u2,
            row("use", "u5", &[("motif", "m2")]),
            row("use", "u6", &[("motif", "m2")]),
            row("use", "u7", &[("motif", "m2")]),
        ]),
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

fn policy(role: ProofGateRole) -> ProofGatePolicy {
    ProofGatePolicy {
        name: "no_incoming_use".into(),
        trigger_relation: "motif".into(),
        role,
        incoming_relation: "use".into(),
        incoming_arrow: "motif".into(),
    }
}

fn subject() -> RowId {
    RowId {
        relation: "motif".into(),
        key: "m1".into(),
    }
}

fn budget() -> Budget {
    Budget::new(200_000, 128)
}

fn commit(root: &Path, base: Base, schema: &Schema, rule: &Rule, key: &str) -> Base {
    let Preview::Ready { result_digest, .. } = preview(root, base, schema, rule).unwrap() else {
        panic!("expected a valid fixture transition")
    };
    apply(root, base, schema, rule, key, result_digest).unwrap();
    current_base(root).unwrap()
}

fn seeded() -> (TestWorld, Schema, Base) {
    let world = TestWorld::new();
    let schema = schema();
    let base = init(&world.root(), "motif-use-proof-gate", &schema).unwrap();
    let seeded = commit(&world.root(), base, &schema, &seed_rule(), "seed");
    (world, schema, seeded)
}

fn record(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    policy: &ProofGatePolicy,
) -> ProofGateReport {
    record_proof_gate(
        root,
        base,
        schema,
        rule,
        policy.digest().unwrap(),
        policy,
        &subject(),
        budget(),
    )
    .unwrap()
    .expect("sufficient budget should produce a proof")
}

fn verify(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    policy: &ProofGatePolicy,
    report: &ProofGateReport,
) -> bool {
    verify_proof_gate(
        root,
        base,
        schema,
        rule,
        policy.digest().unwrap(),
        policy,
        &subject(),
        budget(),
        report,
    )
    .unwrap()
    .is_some()
}

/// Invoked by the parent test in a fresh test-runner process. It only opens
/// the serialized report and immutable world data; it does not share memory.
#[test]
fn fresh_process_replay_helper() {
    let (Ok(root), Ok(report_path), Ok(policy_path)) = (
        std::env::var(CHILD_ROOT),
        std::env::var(CHILD_REPORT),
        std::env::var(CHILD_POLICY),
    ) else {
        return;
    };
    let report = ProofGateReport::from_json(&fs::read(report_path).unwrap()).unwrap();
    let schema = schema();
    let retained_policy = ProofGatePolicy::from_json(&fs::read(policy_path).unwrap()).unwrap();
    let expected_policy = policy(ProofGateRole::Integrity);
    assert_eq!(retained_policy, expected_policy);
    let expected_base = current_base(Path::new(&root)).unwrap();
    assert_eq!(report.role, ProofGateRole::Integrity);
    assert_eq!(report.base, expected_base);
    assert!(verify(
        Path::new(&root),
        expected_base,
        &schema,
        &remove_m1_and_its_use(),
        &retained_policy,
        &report,
    ));
    println!("PROOF_GATE_CHILD_REPLAY_OK");
}

#[test]
fn authorization_uses_parent_and_integrity_uses_candidate_with_independent_counts() {
    let (world, schema, base) = seeded();
    let rule = remove_m1_and_its_use();
    let auth = record(
        &world.root(),
        base,
        &schema,
        &rule,
        &policy(ProofGateRole::Authorization),
    );
    let integrity = record(
        &world.root(),
        base,
        &schema,
        &rule,
        &policy(ProofGateRole::Integrity),
    );

    // Independent fixture calculation: u1 points to m1 at Parent; both m1 and
    // u1 are removed by this rule, so the candidate has no incoming witness.
    let parent_incoming: Vec<_> = [("u1", "m1"), ("u2", "m2"), ("u3", "m1"), ("u4", "m1")]
        .into_iter()
        .filter(|(_, target)| *target == subject().key)
        .map(|(key, _)| RowId {
            relation: "use".into(),
            key: key.into(),
        })
        .collect();
    assert_eq!(
        parent_incoming,
        ["u1", "u3", "u4"].map(|key| RowId {
            relation: "use".into(),
            key: key.into(),
        })
    );
    assert_eq!(auth.incoming_rows, parent_incoming);
    assert!(integrity.incoming_rows.is_empty());
    assert_eq!(auth.proof.polarity, ProofGatePolarity::DualHolds);
    assert_eq!(integrity.proof.polarity, ProofGatePolarity::Holds);
    assert_eq!(
        rule.left.keys().filter(|id| id.relation == "use").count(),
        3
    );
    let surviving_parent_uses: Vec<_> = [("u1", "m1"), ("u2", "m2"), ("u3", "m1"), ("u4", "m1")]
        .into_iter()
        .filter(|(key, _)| {
            !rule.left.contains_key(&RowId {
                relation: "use".into(),
                key: (*key).into(),
            })
        })
        .collect();
    assert_eq!(surviving_parent_uses, [("u2", "m2")]);
    assert!(verify(
        &world.root(),
        base,
        &schema,
        &rule,
        &policy(ProofGateRole::Authorization),
        &auth
    ));
    assert!(verify(
        &world.root(),
        base,
        &schema,
        &rule,
        &policy(ProofGateRole::Integrity),
        &integrity
    ));
    assert_eq!(
        current_base(&world.root()).unwrap(),
        base,
        "record and verify are read-only"
    );

    let report_file = world.0.join("proof-report.json");
    fs::write(&report_file, serde_json::to_vec(&integrity).unwrap()).unwrap();
    let policy_file = world.0.join("proof-policy.json");
    fs::write(
        &policy_file,
        serde_json::to_vec(&policy(ProofGateRole::Integrity)).unwrap(),
    )
    .unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("fresh_process_replay_helper")
        .arg("--nocapture")
        .env(CHILD_ROOT, world.root())
        .env(CHILD_REPORT, report_file)
        .env(CHILD_POLICY, policy_file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fresh process failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("PROOF_GATE_CHILD_REPLAY_OK"),
        "fresh process did not execute the verifier: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn policy_role_rule_pin_witness_and_term_mutations_are_rejected() {
    let (world, schema, base) = seeded();
    let rule = remove_m1_and_its_use();
    let auth_policy = policy(ProofGateRole::Authorization);
    let report = record(&world.root(), base, &schema, &rule, &auth_policy);
    let integrity_report = record(
        &world.root(),
        base,
        &schema,
        &rule,
        &policy(ProofGateRole::Integrity),
    );

    let mut changed_role = report.clone();
    changed_role.role = ProofGateRole::Integrity;
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &changed_role,
    )
    .is_err());
    let mut cross_role_proof = report.clone();
    cross_role_proof.proof = integrity_report.proof;
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &cross_role_proof,
    )
    .is_err());
    let mut dropped_witness = report.clone();
    dropped_witness.incoming_rows.clear();
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &dropped_witness,
    )
    .is_err());
    let mut reordered_witnesses = report.clone();
    reordered_witnesses.incoming_rows.reverse();
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &reordered_witnesses,
    )
    .is_err());
    let mut forged_term = report.clone();
    forged_term.proof.term_hex = "00".into();
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &forged_term,
    )
    .is_err());

    let mut wrong_policy = auth_policy.clone();
    wrong_policy.role = ProofGateRole::Integrity;
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &wrong_policy,
        &subject(),
        budget(),
        &report,
    )
    .is_err());

    // Adding an unchanged m2 context row changes the rule bytes but leaves the
    // candidate world and result digest unchanged.
    let mut same_result_different_rule = rule.clone();
    let m2 = row("motif", "m2", &[]);
    same_result_different_rule.left.extend([m2.clone()]);
    same_result_different_rule.interface.extend([m2.clone()]);
    same_result_different_rule.right.extend([m2]);
    let alternate = record(
        &world.root(),
        base,
        &schema,
        &same_result_different_rule,
        &auth_policy,
    );
    assert_eq!(alternate.result_digest, report.result_digest);
    assert_ne!(alternate.rule_digest, report.rule_digest);
    assert!(verify_proof_gate(
        &world.root(),
        base,
        &schema,
        &same_result_different_rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &report,
    )
    .is_err());

    // Rewire away and back to reproduce identical rows at a distinct full pin.
    let next = commit(&world.root(), base, &schema, &remove_u1(), "remove-u1");
    let revisited = commit(&world.root(), next, &schema, &add_u1(), "restore-u1");
    assert_ne!(base, revisited);
    let same_rows_later = record(&world.root(), revisited, &schema, &rule, &auth_policy);
    assert_eq!(same_rows_later.incoming_rows, report.incoming_rows);
    assert_eq!(same_rows_later.result_digest, report.result_digest);
    assert_ne!(same_rows_later.proof.context_id, report.proof.context_id);
    assert!(verify_proof_gate(
        &world.root(),
        revisited,
        &schema,
        &rule,
        auth_policy.digest().unwrap(),
        &auth_policy,
        &subject(),
        budget(),
        &report,
    )
    .is_err());
    assert!(
        verify_proof_gate(
            &world.root(),
            base,
            &schema,
            &rule,
            auth_policy.digest().unwrap(),
            &auth_policy,
            &subject(),
            budget(),
            &report,
        )
        .is_ok(),
        "a real historical pin remains verifiable after HEAD advances"
    );
}

#[test]
fn rewire_then_remove_is_authorized_at_later_pin_and_tiny_budget_is_inconclusive() {
    let (world, schema, base) = seeded();
    let rewired = commit(&world.root(), base, &schema, &rewire_m1_to_m2(), "rewire");
    let rule = remove_bare_m1();
    let auth_policy = policy(ProofGateRole::Authorization);
    let report = record(&world.root(), rewired, &schema, &rule, &auth_policy);
    assert!(report.incoming_rows.is_empty());
    assert_eq!(report.proof.polarity, ProofGatePolarity::Holds);
    assert!(verify(
        &world.root(),
        rewired,
        &schema,
        &rule,
        &auth_policy,
        &report
    ));

    let expected = auth_policy.digest().unwrap();
    assert!(record_proof_gate(
        &world.root(),
        rewired,
        &schema,
        &rule,
        expected,
        &auth_policy,
        &subject(),
        Budget::new(1, 1),
    )
    .unwrap()
    .is_none());
}
