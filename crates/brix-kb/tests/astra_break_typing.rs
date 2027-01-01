use brix_kb::world::{WorldBatch, WorldKey, WorldSession};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs};

const SOURCE: &str = r#"
rel input songs: { id: Str, n: Int } key id
rel input plays: { id: Str, song: Str } key id
rel input notes: { id: Str } key id
rel derived totals = select { id: s.id, n: count_or_zero() }
  from s in songs, p in plays where p.song == s.id group by s.id
rel derived silent = select { id: s.id } from s in songs
  where not exists p in plays where p.song == s.id
decide total for t in totals per id { propose count priority 1 when true = t.n }
decide quiet for t in silent per id { propose yes priority 1 when true = true }
"#;

fn batch(base: u64, operations: Value) -> WorldBatch {
    WorldBatch::from_json(&json!({
        "schema":"brix.world.batch@1", "expected_base_revision":base,
        "idempotency_key":format!("batch-{base}"), "operations":operations
    }))
    .unwrap()
}

// Receipts remain pinned to their revision when a disjoint edit preserves the value.
#[test]
fn disjoint_delta_preserves_value_but_invalidates_receipt() {
    let dir = std::env::temp_dir().join(format!("astra-break-deps-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let sources = BTreeMap::from([("root".into(), SOURCE.into())]);
    let mut world = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    world
        .apply_batch(batch(
            0,
            json!([
                {"op":"upsert","relation":"root::songs","key":"s","tuple":{"id":"s","n":1}}
            ]),
        ))
        .unwrap();
    let receipt = world
        .request_decision_evidence(1, "root::total", "s", vec![], true)
        .unwrap();
    world
        .use_decision_evidence(&receipt, 1, "root::total", "s", vec![])
        .unwrap();
    world
        .apply_batch(batch(
            1,
            json!([
                {"op":"upsert","relation":"root::notes","key":"n","tuple":{"id":"n"}}
            ]),
        ))
        .unwrap();
    let other_pin = world
        .decision_target(2, "root::total", "s", vec![])
        .unwrap();
    assert_eq!(other_pin.value_digest, receipt.target.value_digest);
    assert_eq!(other_pin.candidate, receipt.target.candidate);
    assert_ne!(other_pin.revision_digest, receipt.target.revision_digest);
    assert!(world
        .use_decision_evidence(&receipt, 2, "root::total", "s", vec![])
        .is_err());
    let quiet = world
        .explain_decision_for("root::quiet", "s")
        .unwrap()
        .unwrap();
    assert!(quiet.winning_candidate.is_some());
    assert!(quiet
        .contributing_facts
        .iter()
        .all(|(r, _)| r != "root::plays"));
    world
        .apply_batch(batch(
            2,
            json!([
                {"op":"upsert","relation":"root::plays","key":"p","tuple":{"id":"p","song":"s"}}
            ]),
        ))
        .unwrap();
    assert!(world
        .historical_settlement(3, Some("root::quiet"), "s")
        .unwrap()
        .is_none());
    let group = world
        .explain_decision_for("root::total", "s")
        .unwrap()
        .unwrap();
    assert!(group
        .contributing_facts
        .contains(&("root::plays".into(), WorldKey::from_str("p"))));
    let counted = world
        .decision_target(3, "root::total", "s", vec![])
        .unwrap();
    assert_ne!(counted.value_digest, other_pin.value_digest);
    drop(world);
    fs::remove_dir_all(&dir).unwrap();
}
