use brix_canon::{Digest, Domain};
use brix_kb::world::{
    RelationDecl, TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldManifest, WorldSession,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

const SOURCE: &str = r#"
rel input rows: { row_key: Str, id: Str, group: Str } key row_key
rel derived projected = select { id: r.id, group: r.group } from r in rows
rel derived selected = select { id: r.id } from r in projected where r.group == "g"
rel derived all_projected = select { id: r.id } from r in projected
rel derived no_matches = select { id: r.id } from r in rows where r.group == "not-g"
"#;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("brix_cost_profile_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn commit_profile_maps_work_and_observation_does_not_mutate_revision_identity() {
    let dir = TestDir::new();
    let manifest = WorldManifest::new(
        "cost-profile-test",
        "2026-11-28T00:00:00Z",
        Digest::of(Domain::Value, b"cost-profile-test"),
        vec![RelationDecl::new(
            "root::rows",
            vec!["id".into()],
            vec![],
            vec![],
        )],
    );
    let mut session = WorldSession::create(&dir.0, manifest).unwrap();
    session
        .save_program_closure("root", &BTreeMap::from([("root".into(), SOURCE.into())]))
        .unwrap();

    let make_row = |row_key: &str| {
        let mut row = TupleRecord::new();
        row.set_str("row_key", row_key);
        row.set_str("id", "same-id");
        row.set_str("group", "g");
        WorldBatchOp::Upsert {
            relation: "root::rows".into(),
            key: WorldKey::from_str(row_key),
            tuple: row.to_tuple(),
        }
    };
    let batch = WorldBatch::new(
        session.current_revision(),
        "cost-profile-1",
        vec![make_row("a"), make_row("b")],
    );
    let receipt = session.apply_batch(batch.clone()).unwrap();
    let current_digest = session.current_revision_digest().unwrap();
    assert_eq!(receipt.revision_digest, current_digest);

    let profile = session
        .last_commit_profile
        .as_ref()
        .and_then(|commit| commit.cost_profile.as_ref())
        .expect("network-backed commit exposes cost attribution");
    assert_eq!(profile.schema, "brix.world.cost-profile@1");
    assert!(profile.attribution_unavailable_reason.is_none());
    assert!(profile
        .operators
        .iter()
        .any(|operator| operator.direct_work > 0));
    let direct_work: u64 = profile
        .operators
        .iter()
        .map(|operator| operator.direct_work)
        .sum();
    assert_eq!(
        direct_work,
        session.last_commit_profile.as_ref().unwrap().operator_work,
        "operator-exclusive work reconciles with the existing aggregate counter"
    );
    assert_eq!(
        profile.matches,
        session.last_commit_profile.as_ref().unwrap().matches
    );
    assert!(profile.relations.iter().any(|relation| {
        relation.relation == "root::projected"
            && relation.producer.is_some()
            && relation.delta_count > 0
            && relation.inclusive_work.is_some()
            && relation.current_output_rows == Some(1)
            && relation.current_support_count.is_none()
    }));
    assert!(profile.relations.iter().any(|relation| {
        relation.relation == "root::no_matches"
            && relation.producer.is_some()
            && relation.delta_count == 0
            && relation.inclusive_work.is_some_and(|work| work > 0)
            && relation.current_output_rows == Some(0)
    }));
    let shared_views: Vec<_> = profile
        .relations
        .iter()
        .filter(|relation| !relation.shared_operators.is_empty())
        .collect();
    assert!(
        shared_views.len() >= 2,
        "shared producer work is explicit per view"
    );

    let json = profile.to_json();
    assert_eq!(json["schema"], "brix.world.cost-profile@1");
    assert!(json["relations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|relation| {
            relation["relation"] == "root::projected" && relation["current_output_rows"] == 1
        }));
    let network = session.network.as_ref().unwrap();
    let producer = match network
        .derived_relations
        .get("root::projected")
        .expect("projected output")
    {
        brix_kb::world::network::DerivedRel::DistinctOutput(operator) => *operator,
        other => panic!("expected distinct projection output, got {other:?}"),
    };
    let state = network.current_state().unwrap();
    let support_count: usize = state.distinct_supports[&producer]
        .values()
        .map(std::collections::BTreeSet::len)
        .sum();
    assert_eq!(support_count, 2, "two input rows support one output tuple");
    assert_eq!(
        session.current_revision_digest().unwrap(),
        receipt.revision_digest
    );
    let cost_profile = profile.clone();

    let replay = session.apply_batch(batch).unwrap();
    assert!(replay.is_idempotent_replay);
    assert_eq!(
        session.current_revision_digest().unwrap(),
        receipt.revision_digest
    );
    assert_eq!(
        session.last_commit_profile.as_ref().unwrap().cost_profile,
        Some(cost_profile)
    );
}
