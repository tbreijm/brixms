use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use brix_canon::{CanonWriter, Digest, Domain};
use brix_csets_oracle::decision_deps as oracle;
use brix_kb::world::decision_deps::{
    record_decision_deps, verify_decision_deps, DecisionDepError, DecisionDepRequest, DecisionDeps,
    DecisionReadExtent, DecisionReadMode, DecisionReadRow,
};
use brix_kb::world::transition_contract::{Meter, MeterLimits, Pin, Run};
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};

const PROGRAM: &str = r#"
rel input candidates: { id: Str, owner: Str, score: Int } key id
rel input blocked: { id: Str } key id
rel input weights: { id: Str, owner: Str, amount: Int } key id

rel derived totals = select { id: w.owner, n: count() }
    from w in weights group by w.owner
rel derived eligible = select { id: c.owner, score: c.score, n: t.n }
    from c in candidates, t in totals
    where c.owner == t.id && t.n > 0 && not exists b in blocked where b.id == c.owner

decide choose for p in eligible per id {
    propose preferred priority 1 when p.score > 0 = p.score
    propose fallback priority 2 when p.score == 0 = p.score
}
"#;

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "brix-decision-deps-oracle-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create test directory: {err}"),
            }
        }
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tuple(id: &str, value_name: &str, value: i64) -> brix_kb::world::WorldTuple {
    let mut row = TupleRecord::new();
    row.set_str("id", id);
    row.set_str("owner", "entity-1");
    row.set_str(value_name, &value.to_string());
    row.to_tuple()
}

fn candidate(id: &str, score: i64) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: "root::candidates".into(),
        key: WorldKey::from_str(id),
        tuple: tuple(id, "score", score),
    }
}

fn weight(id: &str, amount: i64) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: "root::weights".into(),
        key: WorldKey::from_str(id),
        tuple: tuple(id, "amount", amount),
    }
}

fn budget() -> Meter {
    Meter::new(MeterLimits {
        work: 5_000_000,
        bytes: 5_000_000,
        rows: 100_000,
        ..MeterLimits::default()
    })
}

fn request(world: &WorldSession, revision: u64) -> DecisionDepRequest {
    let pinned = world.pin_revision(revision).unwrap();
    DecisionDepRequest {
        pin: Pin {
            manifest_digest: world.manifest().digest(),
            revision_seq: revision,
            revision_digest: pinned.revision_digest(),
        },
        program: world.manifest().program_digest,
        exec_profile: pinned.revision.exec_profile_digest.unwrap().to_hex(),
        decide: "root::choose".into(),
        entity: "entity-1".into(),
    }
}

fn fixture() -> (TestDir, WorldSession, DecisionDepRequest) {
    let dir = TestDir::new();
    let sources = BTreeMap::from([("root".to_owned(), PROGRAM.to_owned())]);
    let mut world = WorldSession::from_program_with_sources(&dir.0, "root", &sources).unwrap();
    world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            vec![
                candidate("first", 10),
                candidate("second", 0),
                weight("first", 3),
                weight("second", 8),
            ],
        ))
        .unwrap();
    let expected = request(&world, 1);
    (dir, world, expected)
}

fn fixture_key(id: &str) -> Vec<u8> {
    // Independent encoding of the fixture's string primary key, using the
    // canonical string primitive rather than the production WorldKey helper.
    let mut writer = CanonWriter::new();
    writer.write_str(id);
    writer.finish()
}

fn fixture_decision_key(decide: &str, entity: &str) -> String {
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.world.decision-key@1");
    writer.write_str(decide);
    writer.write_str(entity);
    writer.finish().iter().map(|b| format!("{b:02x}")).collect()
}

fn independent_fixture_footprint() -> oracle::ReadFootprint {
    // Enumerated from the fixture's three declared base inputs and inserts.
    // `blocked` remains empty, but its anti-join scan is still a dependency.
    let inputs = BTreeMap::from([
        ("root::blocked".into(), Vec::<Vec<u8>>::new()),
        (
            "root::candidates".into(),
            vec![fixture_key("first"), fixture_key("second")],
        ),
        (
            "root::weights".into(),
            vec![fixture_key("first"), fixture_key("second")],
        ),
    ]);
    oracle::whole_base(
        &inputs,
        &[
            oracle::ReadMode::Positive,
            oracle::ReadMode::Negative,
            oracle::ReadMode::Aggregate,
        ],
    )
}

fn expected_record(dir: &Path, request: &DecisionDepRequest) -> DecisionDeps {
    let Run::Finished(record) = record_decision_deps(dir, request, &mut budget()).unwrap() else {
        panic!("fixture should fit the verifier budget")
    };
    record
}

#[test]
fn footprint_matches_independent_fixture_enumeration_and_replays() {
    let (dir, mut world, target) = fixture();
    let record = expected_record(&dir.0, &target);
    let expected = independent_fixture_footprint();
    assert_eq!(
        record.scans,
        expected
            .scans
            .iter()
            .map(|scan| DecisionReadExtent {
                relation: scan.relation.clone(),
                mode: match scan.mode {
                    oracle::ReadMode::Positive => DecisionReadMode::Positive,
                    oracle::ReadMode::Negative => DecisionReadMode::Negative,
                    oracle::ReadMode::Aggregate => DecisionReadMode::Aggregate,
                },
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(
        record.rows,
        expected
            .rows
            .iter()
            .map(|row| DecisionReadRow {
                relation: row.relation.clone(),
                key_hex: row.key_hex.clone(),
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(record.decision_lookup.relation, "@decision-index");
    assert_eq!(
        record.decision_lookup.key_hex,
        fixture_decision_key("root::choose", "entity-1")
    );
    assert!(record
        .scans
        .iter()
        .any(|s| { s.relation == "root::blocked" && s.mode == DecisionReadMode::Negative }));
    assert!(record
        .scans
        .iter()
        .any(|s| { s.relation == "root::weights" && s.mode == DecisionReadMode::Aggregate }));
    assert_eq!(
        record
            .rows
            .iter()
            .filter(|r| r.relation == "root::candidates")
            .count(),
        2,
        "the losing candidate is part of the read set"
    );
    assert_eq!(record.outcome.as_ref().unwrap().candidate, "preferred");
    assert!(matches!(
        verify_decision_deps(&dir.0, &target, &record, &mut budget()).unwrap(),
        Run::Finished(_)
    ));
    world
        .apply_batch(WorldBatch::new(
            1,
            "remove-losing-candidate",
            vec![WorldBatchOp::Remove {
                relation: "root::candidates".into(),
                key: WorldKey::from_str("second"),
            }],
        ))
        .unwrap();
    let without_loser = expected_record(&dir.0, &request(&world, 2));
    assert_eq!(without_loser.outcome, record.outcome);
    assert_eq!(without_loser.rows.len() + 1, record.rows.len());
}

#[test]
fn missing_decision_retains_the_exact_attempted_lookup() {
    let (dir, _world, mut target) = fixture();
    target.entity = "absent".into();
    let record = expected_record(&dir.0, &target);
    assert_eq!(record.outcome, None);
    assert_eq!(
        record.decision_lookup.key_hex,
        fixture_decision_key("root::choose", "absent"),
    );
    assert!(matches!(
        verify_decision_deps(&dir.0, &target, &record, &mut budget()).unwrap(),
        Run::Finished(_)
    ));
    let mut altered = record;
    altered.decision_lookup.key_hex = fixture_decision_key("root::choose", "entity-1");
    assert!(matches!(
        verify_decision_deps(&dir.0, &target, &altered, &mut budget()),
        Err(DecisionDepError::Mismatch(_))
    ));
}

#[test]
fn omitting_any_scan_or_row_is_rejected_even_when_outcome_is_unchanged() {
    let (dir, _world, target) = fixture();
    let record = expected_record(&dir.0, &target);
    for i in 0..record.scans.len() {
        let mut altered = record.clone();
        altered.scans.remove(i);
        assert!(
            matches!(
                verify_decision_deps(&dir.0, &target, &altered, &mut budget()),
                Err(DecisionDepError::Mismatch(_))
            ),
            "omitted scan {i} must be detected"
        );
    }
    for i in 0..record.rows.len() {
        let mut altered = record.clone();
        altered.rows.remove(i);
        assert!(
            matches!(
                verify_decision_deps(&dir.0, &target, &altered, &mut budget()),
                Err(DecisionDepError::Mismatch(_))
            ),
            "omitted row {i} must be detected"
        );
    }
    // Rehashed plausible JSON is still just an untrusted proposal. The verifier
    // recomputes from the pinned snapshot rather than trusting its document ID.
    let mut altered = record;
    altered.outcome.as_mut().unwrap().value.push(0);
    let bytes = brix_kb::world::transition_contract::encode_doc(&altered).unwrap();
    let forged_ref = brix_kb::world::transition_contract::doc_ref(&altered).unwrap();
    assert!(!bytes.is_empty());
    assert_ne!(forged_ref.digest, Digest::of(Domain::Value, b"unrelated"));
    assert!(matches!(
        verify_decision_deps(&dir.0, &target, &altered, &mut budget()),
        Err(DecisionDepError::Mismatch(_))
    ));
}

#[test]
fn same_rows_at_a_different_full_revision_pin_do_not_reuse_the_footprint() {
    let (dir, mut world, first_target) = fixture();
    let first = expected_record(&dir.0, &first_target);
    world
        .apply_batch(WorldBatch::new(
            1,
            "temporary-edit",
            vec![candidate("first", 11)],
        ))
        .unwrap();
    world
        .apply_batch(WorldBatch::new(
            2,
            "restore-identical-rows",
            vec![candidate("first", 10)],
        ))
        .unwrap();
    let second_target = request(&world, 3);
    let second = expected_record(&dir.0, &second_target);
    assert_eq!(
        world.pin_revision(1).unwrap().revision.relation_roots,
        world.pin_revision(3).unwrap().revision.relation_roots,
    );
    assert_eq!(first.scans, second.scans);
    assert_eq!(first.rows, second.rows);
    assert_eq!(first.outcome, second.outcome);
    assert_ne!(
        first_target.pin.revision_digest,
        second_target.pin.revision_digest
    );
    assert!(
        matches!(
            verify_decision_deps(&dir.0, &first_target, &first, &mut budget()).unwrap(),
            Run::Finished(_)
        ),
        "historical pin remains verifiable after HEAD advances"
    );
    assert!(matches!(
        verify_decision_deps(&dir.0, &second_target, &first, &mut budget()),
        Err(DecisionDepError::Mismatch(_))
    ));
}

#[test]
fn insufficient_budget_stops_without_a_complete_footprint() {
    let (dir, _world, target) = fixture();
    let tiny = || {
        Meter::new(MeterLimits {
            work: 1,
            bytes: 1,
            rows: 1,
            ..MeterLimits::default()
        })
    };
    assert!(matches!(
        record_decision_deps(&dir.0, &target, &mut tiny()).unwrap(),
        Run::Unfinished(_)
    ));
    let record = expected_record(&dir.0, &target);
    assert!(matches!(
        verify_decision_deps(&dir.0, &target, &record, &mut tiny()).unwrap(),
        Run::Unfinished(_)
    ));
}
