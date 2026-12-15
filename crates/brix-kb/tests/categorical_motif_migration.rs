use brix_canon::{CanonWriter, Domain};
use brix_kb::world::categorical::chase::{ReadOnlyEvent, ReadOnlyLog};
use brix_kb::world::categorical::migration::{
    execute_next, plan_next, record_origin, verify_completion, verify_unit, MigrationBlocker,
    MigrationCompletion, MigrationGoal, MigrationPlan, MigrationStatus, MigrationUnitKind,
};
use brix_kb::world::transition_contract::{doc_ref, encode_doc, Meter, MeterLimits, Run};
use brix_kb::world::transition_preview::proof_gate::{ProofGatePolicy, ProofGateRole};
use brix_kb::world::transition_preview::proof_publication::{
    self as proof, ProofActions, ProofPublicationReceipt, ProofWorldPolicy, RemovePolicy,
};
use brix_kb::world::transition_preview::{current_base, Base, Relation, RowId, Rows, Rule, Schema};
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const REPLAY_ROOT: &str = "BRIX_MIGRATION_REPLAY_ROOT";
const REPLAY_PACKET: &str = "BRIX_MIGRATION_REPLAY_PACKET";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "brix-motif-migration-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create fixture: {error}"),
            }
        }
    }

    fn root(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn row(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}

fn use_fields(motif: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("motif".into(), motif.into()),
        ("song".into(), "one".into()),
    ])
}

fn policy() -> ProofWorldPolicy {
    let relation = |arrows: &[(&str, &str)]| Relation {
        key_field: "id".into(),
        attributes: BTreeMap::new(),
        arrows: arrows
            .iter()
            .map(|(field, target)| ((*field).into(), (*target).into()))
            .collect(),
    };
    let gate = |name: &str, role| ProofGatePolicy {
        name: name.into(),
        trigger_relation: "motif".into(),
        role,
        incoming_relation: "use".into(),
        incoming_arrow: "motif".into(),
    };
    ProofWorldPolicy {
        schema: Schema {
            relations: BTreeMap::from([
                ("motif".into(), relation(&[])),
                ("song".into(), relation(&[])),
                (
                    "use".into(),
                    relation(&[("motif", "motif"), ("song", "song")]),
                ),
            ]),
            equations: Vec::new(),
            gates: BTreeMap::new(),
        },
        actions: BTreeMap::from([
            (
                "motif".into(),
                ProofActions {
                    add: true,
                    remove: RemovePolicy::RequireProof,
                },
            ),
            (
                "song".into(),
                ProofActions {
                    add: true,
                    remove: RemovePolicy::Deny,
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

fn meter(multiplier: u64) -> Meter {
    Meter::new(MeterLimits {
        work: 100_000 * multiplier,
        bytes: 1_000_000 * multiplier,
        firings: 128 * multiplier,
        unions: 128 * multiplier,
        rows: 1_000 * multiplier,
        nulls: 128 * multiplier,
        depth: 32,
        matches: 10_000 * multiplier,
        attempts: 100_000 * multiplier,
    })
}

const BUDGET: Budget = Budget {
    max_steps: 100_000,
    max_depth: 32,
};

fn finished<T>(run: Run<T>) -> T {
    let Run::Finished(value) = run else {
        panic!("work unexpectedly unfinished")
    };
    value
}

fn commit(root: &Path, base: Base, rule: &Rule, key: &str) -> ProofPublicationReceipt {
    let proposal = proof::preview(root, base, rule, key, BUDGET).unwrap();
    proof::apply(root, &proposal, BUDGET).unwrap()
}

fn seeded(with_uses: bool) -> (Fixture, MigrationGoal, ReadOnlyLog) {
    let fixture = Fixture::new();
    let root = fixture.root();
    let genesis = proof::init(&root, "motif-migration", &policy()).unwrap();
    let mut rows = Rows::from([
        (row("motif", "draft"), BTreeMap::new()),
        (row("motif", "canonical"), BTreeMap::new()),
        (row("motif", "alternate"), BTreeMap::new()),
        (row("song", "one"), BTreeMap::new()),
        (row("use", "unrelated"), use_fields("canonical")),
    ]);
    if with_uses {
        rows.insert(row("use", "old-a"), use_fields("draft"));
        rows.insert(row("use", "old-b"), use_fields("draft"));
    }
    let seed = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows,
    };
    let goal = MigrationGoal {
        origin: commit(&root, genesis, &seed, "seed").child,
        incoming_relation: "use".into(),
        incoming_arrow: "motif".into(),
        retire: row("motif", "draft"),
        replacement_target: row("motif", "canonical"),
    };
    let log = finished(record_origin(&root, &goal, &mut meter(1)).unwrap());
    (fixture, goal, log)
}

fn ready(root: &Path, goal: &MigrationGoal, now: Base, log: &ReadOnlyLog) -> MigrationPlan {
    let status = finished(plan_next(root, goal, now, log, &mut meter(1), BUDGET).unwrap());
    let MigrationStatus::Ready(plan) = status else {
        panic!("expected a unit, got {status:?}")
    };
    plan
}

fn execute(
    root: &Path,
    goal: &MigrationGoal,
    log: &ReadOnlyLog,
    plan: &MigrationPlan,
) -> ProofPublicationReceipt {
    finished(execute_next(root, goal, plan.target, log, plan, &mut meter(1), BUDGET).unwrap())
}

fn known_successor(goal: &MigrationGoal, old: &str) -> RowId {
    let mut bytes = CanonWriter::new();
    bytes.write_tag("brix.world.migration.rewire-key@1");
    bytes.write_bytes(goal.origin.manifest_digest.as_bytes());
    for field in ["use", old, "motif", "motif", "draft", "motif", "canonical"] {
        bytes.write_str(field);
    }
    row(
        "use",
        &format!("rewire/{}", bytes.digest(Domain::Value).to_hex()),
    )
}

#[derive(Serialize, Deserialize)]
struct ReplayPacket {
    goal: MigrationGoal,
    log: ReadOnlyLog,
    units: [(MigrationPlan, ProofPublicationReceipt); 2],
    completion: MigrationCompletion,
}

#[test]
fn replay_migration_in_child_process() {
    let (Ok(root), Ok(packet)) = (std::env::var(REPLAY_ROOT), std::env::var(REPLAY_PACKET)) else {
        return;
    };
    let root = Path::new(&root);
    let packet: ReplayPacket = serde_json::from_slice(&fs::read(packet).unwrap()).unwrap();
    // The second unit must begin at the physical child of the first receipt.
    let mut parent = packet.goal.origin;
    for (plan, receipt) in &packet.units {
        finished(
            verify_unit(
                root,
                &packet.goal,
                parent,
                &packet.log,
                plan,
                receipt,
                &mut meter(1),
                BUDGET,
            )
            .unwrap(),
        );
        parent = receipt.child;
    }
    assert_eq!(current_base(root).unwrap(), parent);
    finished(
        verify_completion(
            root,
            &packet.goal,
            parent,
            &packet.log,
            &packet.completion,
            &mut meter(1),
        )
        .unwrap(),
    );
    println!("verified both migration receipts and published completion");
}

#[test]
fn pinned_chase_rewires_both_uses_then_retires_and_replays_from_disk() {
    let (fixture, goal, log) = seeded(true);
    let root = fixture.root();
    assert_eq!(
        log.events
            .iter()
            .filter(|event| matches!(event, ReadOnlyEvent::Fire { .. }))
            .count(),
        2
    );
    let first = ready(&root, &goal, goal.origin, &log);
    let MigrationStatus::Ready(again) = finished(
        plan_next(
            &root,
            &goal,
            goal.origin,
            &log,
            &mut meter(2),
            Budget::new(200_000, 32),
        )
        .unwrap(),
    ) else {
        panic!("expected rewire")
    };
    assert_eq!(encode_doc(&first).unwrap(), encode_doc(&again).unwrap());
    assert_eq!(first.kind, MigrationUnitKind::Rewire);
    let left = &first.request.rule.left;
    let right = &first.request.rule.right;
    for old in ["old-a", "old-b"] {
        assert_eq!(left.get(&row("use", old)), Some(&use_fields("draft")));
        assert_eq!(
            right.get(&known_successor(&goal, old)),
            Some(&use_fields("canonical"))
        );
    }
    assert_eq!(right.keys().filter(|id| id.relation == "use").count(), 2);
    assert!(!left.contains_key(&row("use", "unrelated")));
    let rewired = execute(&root, &goal, &log, &first);
    let second = ready(&root, &goal, rewired.child, &log);
    assert_eq!(second.kind, MigrationUnitKind::Retire);
    assert_eq!(
        second.request.rule.left.keys().collect::<Vec<_>>(),
        [&goal.retire]
    );
    let retired = execute(&root, &goal, &log, &second);
    let MigrationStatus::Satisfied(completion) =
        finished(plan_next(&root, &goal, retired.child, &log, &mut meter(1), BUDGET).unwrap())
    else {
        panic!("expected a completed goal")
    };
    let retry = execute(&root, &goal, &log, &first);
    assert!(retry.is_idempotent_replay);
    assert_eq!(retry.child, rewired.child);
    assert_eq!(current_base(&root).unwrap(), retired.child);

    let packet = ReplayPacket {
        goal,
        log,
        units: [(first, rewired), (second, retired)],
        completion,
    };
    let path = fixture.0.join("replay.json");
    fs::write(&path, serde_json::to_vec(&packet).unwrap()).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "replay_migration_in_child_process",
            "--nocapture",
        ])
        .env(REPLAY_ROOT, &root)
        .env(REPLAY_PACKET, path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains("verified both migration receipts and published completion"));
}

#[test]
fn foreign_use_blocks_retirement_and_stale_plan_cannot_publish() {
    let (fixture, goal, log) = seeded(true);
    let root = fixture.root();
    let first = ready(&root, &goal, goal.origin, &log);
    let rewired = execute(&root, &goal, &log, &first);
    let old_plan = ready(&root, &goal, rewired.child, &log);
    let context = Rows::from([
        (goal.retire.clone(), BTreeMap::new()),
        (row("song", "one"), BTreeMap::new()),
    ]);
    let added = row("use", "foreign");
    let mut right = context.clone();
    right.insert(added.clone(), use_fields("draft"));
    let foreign = Rule {
        left: context.clone(),
        interface: context,
        right,
    };
    let latest = commit(&root, rewired.child, &foreign, "foreign").child;
    let head = fs::read(root.join("HEAD")).unwrap();
    assert!(execute_next(
        &root,
        &goal,
        rewired.child,
        &log,
        &old_plan,
        &mut meter(1),
        BUDGET
    )
    .is_err());
    let state = finished(plan_next(&root, &goal, latest, &log, &mut meter(1), BUDGET).unwrap());
    assert!(
        matches!(state, MigrationStatus::Remaining(blockers) if blockers == [MigrationBlocker::ForeignReference { source: added, arrow: "motif".into(), target: goal.retire.clone() }])
    );
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
}

#[test]
fn missing_origin_use_is_still_an_obligation_and_forged_evidence_fails() {
    let (fixture, goal, log) = seeded(true);
    let root = fixture.root();
    let plan = ready(&root, &goal, goal.origin, &log);
    let mut truncated = log.clone();
    truncated.events.pop().unwrap();
    assert!(execute_next(
        &root,
        &goal,
        goal.origin,
        &truncated,
        &plan,
        &mut meter(1),
        BUDGET
    )
    .is_err());
    let mut forged = plan.clone();
    forged.request.request_key.push('x');
    assert!(execute_next(
        &root,
        &goal,
        goal.origin,
        &log,
        &forged,
        &mut meter(1),
        BUDGET
    )
    .is_err());
    assert!(
        matches!(plan_next(&root, &goal, goal.origin, &log, &mut meter(0), BUDGET).unwrap(), Run::Unfinished(stop) if !stop.unsearched.is_empty())
    );
    assert_eq!(current_base(&root).unwrap(), goal.origin);

    let context = Rows::from([
        (goal.retire.clone(), BTreeMap::new()),
        (row("song", "one"), BTreeMap::new()),
    ]);
    let source = row("use", "old-a");
    let mut left = context.clone();
    left.insert(source.clone(), use_fields("draft"));
    let deletion = Rule {
        left,
        interface: context.clone(),
        right: context,
    };
    let now = commit(&root, goal.origin, &deletion, "disappearing-source").child;
    let state = finished(plan_next(&root, &goal, now, &log, &mut meter(1), BUDGET).unwrap());
    assert!(
        matches!(state, MigrationStatus::Remaining(blockers) if blockers.contains(&MigrationBlocker::MissingSuccessor { source, successor: known_successor(&goal, "old-a") }))
    );
    let forged_completion = MigrationCompletion {
        goal: doc_ref(&goal).unwrap(),
        origin: goal.origin,
        target: now,
        origin_log: doc_ref(&log).unwrap(),
    };
    assert!(verify_completion(&root, &goal, now, &log, &forged_completion, &mut meter(1)).is_err());
}

#[test]
fn empty_origin_use_log_still_binds_the_selected_replacement() {
    let (fixture, mut goal, log) = seeded(false);
    let root = fixture.root();
    assert_eq!(
        ready(&root, &goal, goal.origin, &log).kind,
        MigrationUnitKind::Retire
    );
    goal.replacement_target = row("motif", "alternate");
    assert!(plan_next(&root, &goal, goal.origin, &log, &mut meter(1), BUDGET).is_err());
}
