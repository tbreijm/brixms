use std::collections::BTreeMap;
use std::fs;

use brix_canon::{Digest, Domain};
use brix_kb::world::network::NetworkLimits;
use brix_kb::world::{
    RelationDecl, TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldManifest, WorldNetwork,
    WorldSession, WorldTuple,
};
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};

const LIMIT_SOURCE: &str = r#"
config Confirmation = ConfirmedRun(Str) | NoConfirmation
fn has_confirmation(c: Confirmation): Bool = match c {
  ConfirmedRun(_) => true
  NoConfirmation => false
}
rel input subjects: { id: Str } key id
rel input runs: { id: Str, subject: Str, run: Str } key id
rel derived status = select { id: s.id, confirmation: ConfirmedRun(r.run) }
  from s in subjects optional r in runs on s.id == r.subject
  otherwise { id: s.id, confirmation: NoConfirmation }
decide availability for s in status per id {
  propose missing priority 1 when !has_confirmation(s.confirmation) = "missing"
  propose present priority 2 when has_confirmation(s.confirmation) = "present"
}
"#;

const SELF_JOIN_SOURCE: &str = r#"
rel input nodes: { row: Str, id: Str, parent: Str } key row
rel derived peers = select { left: l.row, right: r.row }
  from l in nodes optional r in nodes on l.parent == r.id
  otherwise { left: l.row, right: "-" }
"#;

fn network(source: &str) -> WorldNetwork {
    let sources = BTreeMap::from([("root".to_string(), source.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .expect("load program")
        .link()
        .expect("link program");
    WorldNetwork::from_program(&linked).expect("compile world network")
}

fn row(fields: &[(&str, &str)]) -> WorldTuple {
    let mut record = TupleRecord::new();
    for (name, value) in fields {
        record.set_str(*name, value);
    }
    record.to_tuple()
}

fn input(relation: &str, key: &str, fields: &[(&str, &str)]) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str(key),
        tuple: row(fields),
    }
}

fn remove(relation: &str, key: &str) -> WorldBatchOp {
    WorldBatchOp::Remove {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str(key),
    }
}

fn peer_rows(network: &WorldNetwork) -> Vec<(String, String)> {
    let mut rows = network
        .get_derived_tuples("root::peers")
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.get_str("left").unwrap().to_owned(),
                row.get_str("right").unwrap().to_owned(),
            )
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

#[test]
fn bounded_optional_match_refusal_is_atomic_and_retryable() {
    let root = std::env::temp_dir().join(format!("brix_a10_optional_limit_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let manifest = WorldManifest::new(
        "a10-optional-limit",
        "2026-11-28T00:00:00Z",
        Digest::of(Domain::Value, b"a10 optional limit"),
        vec![
            RelationDecl::new("root::subjects", vec!["id".into()], vec![], vec![]),
            RelationDecl::new(
                "root::runs",
                vec!["id".into()],
                vec!["subject".into(), "run".into()],
                vec![],
            ),
        ],
    );
    let sources = BTreeMap::from([("root".to_string(), LIMIT_SOURCE.to_string())]);
    let mut session = WorldSession::create(&root, manifest).expect("create session");
    session
        .save_program_closure("root", &sources)
        .expect("bind program");
    session
        .apply_batch(WorldBatch::new(
            0,
            "seed subject",
            vec![input("subjects", "s1", &[("id", "s1")])],
        ))
        .expect("seed");
    let head_before = session.current_revision_digest().unwrap();
    let derived_before = session.get_derived("root::status").unwrap().unwrap();
    let decision_before = session.all_settlements().unwrap()["root::availability"]["s1"].clone();
    assert_eq!(decision_before.candidate_name, "missing");

    let batch = WorldBatch::new(
        1,
        "match plus unrelated write",
        vec![
            input(
                "runs",
                "r1",
                &[("id", "r1"), ("subject", "s1"), ("run", "confirmed")],
            ),
            input("subjects", "s2", &[("id", "s2")]),
        ],
    );
    let limits = NetworkLimits {
        max_matches: Some(0),
        ..NetworkLimits::default()
    };
    assert!(matches!(
        session.apply_batch_bounded(batch.clone(), Some(&limits)),
        Err(brix_kb::world::WorldError::BudgetExhausted)
    ));
    assert_eq!(session.current_revision(), 1);
    assert_eq!(session.current_revision_digest().unwrap(), head_before);
    assert!(session
        .get("root::runs", &WorldKey::from_str("r1"))
        .unwrap()
        .is_none());
    assert!(session
        .get("root::subjects", &WorldKey::from_str("s2"))
        .unwrap()
        .is_none());
    assert_eq!(
        session.get_derived("root::status").unwrap().unwrap(),
        derived_before
    );
    assert_eq!(
        session.all_settlements().unwrap()["root::availability"]["s1"],
        decision_before
    );
    session
        .verify_oracle()
        .expect("oracle unchanged after refusal");

    session
        .apply_batch(batch)
        .expect("unbounded retry succeeds");
    assert_eq!(session.current_revision(), 2);
    assert!(session
        .get("root::runs", &WorldKey::from_str("r1"))
        .unwrap()
        .is_some());
    assert!(session
        .get("root::subjects", &WorldKey::from_str("s2"))
        .unwrap()
        .is_some());
    assert_eq!(
        session.all_settlements().unwrap()["root::availability"]["s1"].candidate_name,
        "present"
    );
    session.verify_oracle().expect("oracle after retry");
    drop(session);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn optional_self_join_keeps_aliases_and_matches_hand_calculated_transitions() {
    let mut network = network(SELF_JOIN_SOURCE);
    let sources = BTreeMap::from([("root".to_string(), SELF_JOIN_SOURCE.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    let reference = brix_kb::world::reference::from_program(&linked).unwrap();
    let apply = |network: &mut WorldNetwork, revision, ops| {
        network
            .apply_batch(&WorldBatch::new(revision, format!("self-{revision}"), ops))
            .expect("self join batch");
        network
            .verify_differential_correctness()
            .expect("fresh-network recomputation agrees");
        let actual = network.current_state().unwrap();
        let expected = brix_kb::world::reference::evaluate(&reference, &actual.base_relations)
            .expect("independent self-join evaluation");
        assert_eq!(actual.derived_relations, expected.derived_relations);
    };

    apply(
        &mut network,
        0,
        vec![input(
            "nodes",
            "root",
            &[("row", "root"), ("id", "root"), ("parent", "target")],
        )],
    );
    assert_eq!(peer_rows(&network), [("root".into(), "-".into())]);

    apply(
        &mut network,
        1,
        vec![input(
            "nodes",
            "a",
            &[("row", "a"), ("id", "target"), ("parent", "missing")],
        )],
    );
    assert_eq!(
        peer_rows(&network),
        [("a".into(), "-".into()), ("root".into(), "a".into())]
    );

    apply(
        &mut network,
        2,
        vec![input(
            "nodes",
            "b",
            &[("row", "b"), ("id", "target"), ("parent", "missing")],
        )],
    );
    assert_eq!(
        peer_rows(&network),
        [
            ("a".into(), "-".into()),
            ("b".into(), "-".into()),
            ("root".into(), "a".into()),
            ("root".into(), "b".into()),
        ]
    );

    apply(&mut network, 3, vec![remove("nodes", "a")]);
    assert_eq!(
        peer_rows(&network),
        [("b".into(), "-".into()), ("root".into(), "b".into())]
    );
    apply(&mut network, 4, vec![remove("nodes", "b")]);
    assert_eq!(peer_rows(&network), [("root".into(), "-".into())]);
}
