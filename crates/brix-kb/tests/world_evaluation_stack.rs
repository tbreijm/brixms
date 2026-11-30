//! World batches reuse the existing guarded evaluator stack across all chunks.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};

use brix_kb::world::chunk_policy::{ChunkDecision, ChunkInput, ChunkPolicy};
use brix_kb::world::network::NetworkLimits;
use brix_kb::world::{WorldBatch, WorldError, WorldSession};
use serde_json::json;

#[derive(Debug)]
struct ObserveStack {
    threads: Arc<Mutex<Vec<(ThreadId, ThreadId)>>>,
}

impl ChunkPolicy for ObserveStack {
    fn chunk_plan(&self, _input: &ChunkInput) -> ChunkDecision {
        let current = thread::current().id();
        let evaluator = brix_lower::l3_v2::with_eval_stack(|| thread::current().id()).unwrap();
        self.threads.lock().unwrap().push((current, evaluator));
        ChunkDecision {
            ops: 1,
            flush_pack: false,
        }
    }
}

#[test]
fn one_guarded_stack_covers_all_chunks_without_changing_budget_refusal() {
    let dir = std::env::temp_dir().join(format!("brix-world-eval-stack-{}", std::process::id()));
    assert!(!dir.exists());
    let source = r#"
fn count_down(n: Int): Int = match n == 0 { true => 0 false => 1 + count_down(n - 1) }
rel input rows: { id: Str, n: Int } key id
rel derived answers = select { id: r.id, n: count_down(r.n) } from r in rows
decide answer for r in answers per id { propose only priority 1 when true = r.n }
"#;
    let mut session = WorldSession::from_program_with_sources(
        &dir,
        "root",
        &BTreeMap::from([("root".into(), source.into())]),
    )
    .unwrap();
    let threads = Arc::new(Mutex::new(Vec::new()));
    session.chunk_policy = Arc::new(ObserveStack {
        threads: threads.clone(),
    });
    let batch = WorldBatch::from_json(&json!({
        "schema": "brix.world.batch@1", "expected_base_revision": 0,
        "idempotency_key": "seed",
        "operations": (0..3).map(|n| json!({
            "op":"upsert", "relation":"root::rows", "key":format!("r{n}"),
            "tuple":{"id":format!("r{n}"),"n":16}
        })).collect::<Vec<_>>()
    }))
    .unwrap();
    let before = session.current_revision_digest;
    assert!(matches!(
        session.apply_batch_bounded(
            batch.clone(),
            Some(&NetworkLimits {
                max_expressions: Some(0),
                ..NetworkLimits::default()
            })
        ),
        Err(WorldError::BudgetExhausted)
    ));
    assert_eq!(session.current_revision(), 0);
    assert_eq!(session.current_revision_digest, before);
    assert!(session
        .get_derived("root::answers")
        .unwrap()
        .unwrap()
        .is_empty());

    session.apply_batch(batch).unwrap();
    let seen = threads.lock().unwrap();
    assert_eq!(seen.len(), 3, "one-op chunks must all consult the policy");
    let worker = seen[0].0;
    assert_ne!(worker, thread::current().id());
    assert!(
        seen.iter()
            .all(|&(current, evaluator)| current == worker && evaluator == worker),
        "all chunks must already be running on the same guarded evaluator thread"
    );
    drop(seen);
    let answers = session.get_derived("root::answers").unwrap().unwrap();
    assert_eq!(answers.len(), 3);
    assert!(answers.iter().all(|row| row.get_str("n") == Some("16")));
    session.verify_oracle().unwrap();
    drop(session);
    let restored = WorldSession::open(&dir).unwrap();
    assert_eq!(
        restored.get_derived("root::answers").unwrap().unwrap(),
        answers
    );
    restored.verify_oracle().unwrap();
    drop(restored);
    std::fs::remove_dir_all(dir).unwrap();
}
