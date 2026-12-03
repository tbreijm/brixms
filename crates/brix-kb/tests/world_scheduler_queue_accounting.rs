use brix_kb::world::network::{NetworkLimits, WorldNetwork};
use brix_kb::world::{TupleRecord, Value, WorldBatchOp, WorldError, WorldKey};
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};
use std::collections::BTreeMap;

const SOURCE: &str = r#"
rel input lefts: { id: Str, key: Str } key id
rel input rights: { id: Str, key: Str } key id
rel derived raw_pairs = select { left: l.id, right: r.id }
  from l in lefts, r in rights where l.key == r.key
rel derived published = select { left: p.left, right: p.right }
  from p in raw_pairs
decide selected for p in published per left {
  propose matched priority 1 when true = "matched"
}
"#;

fn program_network() -> WorldNetwork {
    let sources = BTreeMap::from([("root".to_string(), SOURCE.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let program = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    WorldNetwork::from_program(&program)
        .unwrap()
        .with_scheduling_quantum(16)
}

fn input(relation: &str, id: &str, join_key: &str) -> WorldBatchOp {
    let mut tuple = TupleRecord::new();
    tuple.set_str("id", id);
    tuple.set_str("key", join_key);
    WorldBatchOp::Upsert {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str(id),
        tuple: tuple.to_tuple(),
    }
}

fn populated_network() -> WorldNetwork {
    let mut network = program_network();
    let rights: Vec<_> = (0..280)
        .map(|index| input("rights", &format!("right-{index}"), "shared"))
        .collect();
    network.apply_ops(&rights).unwrap();
    network
}

fn assert_completed_join(
    network: &WorldNetwork,
    report: &brix_kb::world::network::NetworkDeltaReport,
) {
    let rows = network
        .get_derived_tuples("root::published")
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 280);
    assert!(report.diagnostics.peak_queue_size > 256);
    assert_eq!(
        report.diagnostics.relation_deltas.get("root::raw_pairs"),
        Some(&280)
    );
    assert_eq!(
        report.diagnostics.relation_deltas.get("root::published"),
        Some(&280)
    );
    assert!(report.derived_tuples_inserted >= 560);
    assert_eq!(network.decision_count(), 1);
    let explanation = network
        .explain_decision_for("root::selected", "left-1")
        .unwrap()
        .unwrap();
    assert_eq!(explanation.winning_candidate.as_deref(), Some("matched"));
    assert_eq!(explanation.value, Some(Value::Str("matched".into())));
    assert!(explanation
        .contributing_facts
        .iter()
        .any(|(relation, _)| relation == "root::rights"));
}

#[test]
fn weighted_queue_counter_preserves_continuations_limits_outputs_and_decisions() {
    let left = input("lefts", "left-1", "shared");

    // First observe the precise peak on an unrestricted execution. With 280
    // matches and a 256-entry join page, this necessarily exercises a weighted
    // continuation as well as the downstream queued deltas.
    let mut unrestricted = populated_network();
    let report = unrestricted.apply_ops(std::slice::from_ref(&left)).unwrap();
    assert_completed_join(&unrestricted, &report);
    let peak = report.diagnostics.peak_queue_size;
    assert_eq!(peak, 280, "weighted continuation remains fully charged");

    // The exact prior peak remains admitted, and observable outputs, decision
    // root, and evidence agree with the unrestricted run.
    let mut at_limit = populated_network();
    let at_limit_report = at_limit
        .apply_ops_bounded(
            std::slice::from_ref(&left),
            Some(&NetworkLimits {
                max_queued_deltas: Some(peak),
                ..NetworkLimits::default()
            }),
        )
        .unwrap();
    assert_completed_join(&at_limit, &at_limit_report);
    assert_eq!(at_limit.decision_root(), unrestricted.decision_root());
    assert_eq!(at_limit_report.diagnostics.peak_queue_size, peak);

    // One below the observed peak is refused atomically at the same scheduler
    // checkpoint, leaving the seeded world and decision root untouched.
    let mut below_limit = populated_network();
    let root_before = below_limit.decision_root();
    assert!(matches!(
        below_limit.apply_ops_bounded(
            &[left],
            Some(&NetworkLimits {
                max_queued_deltas: Some(peak - 1),
                ..NetworkLimits::default()
            }),
        ),
        Err(WorldError::BudgetExhausted)
    ));
    assert_eq!(below_limit.decision_root(), root_before);
    assert_eq!(
        below_limit.get_derived_tuples("root::published").unwrap(),
        Some(Vec::new())
    );
}
