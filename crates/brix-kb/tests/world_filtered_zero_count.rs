use brix_kb::world::{
    TupleRecord, Value, WorldBatch, WorldBatchOp, WorldKey, WorldNetwork, WorldSession,
};
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};
use std::collections::BTreeMap;

const SOURCE: &str = r#"
rel input takes: { id: Str } key id
rel input steps: { id: Str, take: Str, judged: Bool } key id
rel derived open_steps = select { id: t.id, count: count_or_zero() }
  from t in takes, s in steps
  where s.take == t.id && !s.judged
  group by t.id
"#;

fn network() -> WorldNetwork {
    let sources = BTreeMap::from([("root".to_string(), SOURCE.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let program = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    WorldNetwork::from_program(&program).unwrap()
}

fn take(id: &str) -> WorldBatchOp {
    let mut row = TupleRecord::new();
    row.set_str("id", id);
    WorldBatchOp::Upsert {
        relation: "root::takes".into(),
        key: WorldKey::from_str(id),
        tuple: row.to_tuple(),
    }
}

fn step(id: &str, take: &str, judged: bool) -> WorldBatchOp {
    let mut row = TupleRecord::new();
    row.set_str("id", id);
    row.set_str("take", take);
    row.set("judged", Value::Bool(judged).to_bytes());
    WorldBatchOp::Upsert {
        relation: "root::steps".into(),
        key: WorldKey::from_str(id),
        tuple: row.to_tuple(),
    }
}

fn counts(network: &WorldNetwork) -> BTreeMap<String, i64> {
    network
        .get_derived_tuples("root::open_steps")
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|row| {
            let id = row.get_str("id").unwrap().to_string();
            let count = Value::from_typed_bytes(
                row.get("count").unwrap(),
                &brix_syntax::ast::Ty::Named("Int".into()),
            )
            .unwrap()
            .as_int()
            .unwrap();
            (id, count)
        })
        .collect()
}

#[test]
fn filtered_zero_counts_keep_empty_parents_and_track_filter_transitions() {
    let mut net = network();
    net.apply_ops(&[
        take("take-1"),
        take("take-2"),
        step("s1", "take-1", true),
        step("s2", "take-1", false),
    ])
    .unwrap();
    assert_eq!(
        counts(&net),
        BTreeMap::from([("take-1".into(), 1), ("take-2".into(), 0)])
    );
    net.verify_differential_correctness().unwrap();

    // A child edit can switch the filtered support off without deleting its row.
    net.apply_ops(&[step("s2", "take-1", true)]).unwrap();
    assert_eq!(
        counts(&net),
        BTreeMap::from([("take-1".into(), 0), ("take-2".into(), 0)])
    );
    net.apply_ops(&[step("s1", "take-1", false), step("s3", "take-1", false)])
        .unwrap();
    assert_eq!(
        counts(&net),
        BTreeMap::from([("take-1".into(), 2), ("take-2".into(), 0)])
    );
    net.verify_differential_correctness().unwrap();

    // Last filtered child removal and parent removal both retract correctly.
    net.apply_ops(&[WorldBatchOp::Remove {
        relation: "root::steps".into(),
        key: WorldKey::from_str("s3"),
    }])
    .unwrap();
    assert_eq!(
        counts(&net),
        BTreeMap::from([("take-1".into(), 1), ("take-2".into(), 0)])
    );
    net.apply_ops(&[WorldBatchOp::Remove {
        relation: "root::takes".into(),
        key: WorldKey::from_str("take-1"),
    }])
    .unwrap();
    assert_eq!(counts(&net), BTreeMap::from([("take-2".into(), 0)]));
    net.verify_differential_correctness().unwrap();
}

#[test]
fn filtered_zero_count_refuses_non_child_local_filters_and_missing_correlation() {
    let cross_source = SOURCE.replace("!s.judged", "!s.judged && t.id == \"take-1\"");
    let sources = BTreeMap::from([("root".to_string(), cross_source)]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    assert!(WorldNetwork::from_program(&linked).is_err());

    let no_correlation = SOURCE.replace("s.take == t.id", "s.take > t.id");
    let sources = BTreeMap::from([("root".to_string(), no_correlation)]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    assert!(WorldNetwork::from_program(&linked).is_err());
}

#[test]
fn filtered_zero_count_reopens_and_tracks_child_reparenting() {
    let dir = std::env::temp_dir().join(format!("brix-filtered-count-cold-{}", std::process::id()));
    assert!(!dir.exists());
    let sources = BTreeMap::from([("root".into(), SOURCE.into())]);
    let mut world = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            vec![take("a"), take("b"), step("s", "a", false)],
        ))
        .unwrap();
    world.verify_oracle().unwrap();
    drop(world);
    let mut world = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    world
        .apply_batch(WorldBatch::new(1, "reparent", vec![step("s", "b", false)]))
        .unwrap();
    world.verify_oracle().unwrap();
    let values: BTreeMap<_, _> = world
        .get_derived("root::open_steps")
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|record| {
            let id = record.get_str("id").unwrap().to_string();
            let value = Value::from_typed_bytes(
                record.get("count").unwrap(),
                &brix_syntax::ast::Ty::Named("Int".into()),
            )
            .unwrap();
            (id, value.as_int().unwrap())
        })
        .collect();
    assert_eq!(values, BTreeMap::from([("a".into(), 0), ("b".into(), 1)]));
    world
        .apply_batch(WorldBatch::new(2, "judge", vec![step("s", "b", true)]))
        .unwrap();
    world.verify_oracle().unwrap();
    assert!(world
        .get_derived("root::open_steps")
        .unwrap()
        .unwrap()
        .iter()
        .all(|record| Value::from_typed_bytes(
            record.get("count").unwrap(),
            &brix_syntax::ast::Ty::Named("Int".into())
        )
        .unwrap()
            == Value::Int(0)));
    drop(world);
    std::fs::remove_dir_all(dir).unwrap();
}
