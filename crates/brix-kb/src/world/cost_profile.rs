//! Bounded, observational attribution of one incremental world commit.
//!
//! Direct operator counters are exclusive to that operator. Per-relation
//! inclusive work sums the direct work of its producer and dependencies; a
//! shared dependency can therefore appear in multiple relation totals. Such
//! shared work is listed explicitly and must not be summed as exclusive work.
//! Shared IDs describe structural overlap among reported outputs, including
//! idle consumers; they do not prove that each consumer executed this commit.
//! This profile intentionally does not walk retained tuples or persistent
//! nodes. Current output cardinality comes from existing constant-time support
//! index lengths; total derivation support cardinality remains unavailable.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use brix_lower::relation_dag::{OperatorId, OperatorNode, RelationDag};
use serde_json::{json, Value as JsonValue};

use super::network::{DerivedRel, NetworkDiagnostics, OperatorState, WorldNetwork};

pub const COST_PROFILE_SCHEMA_V1: &str = "brix.world.cost-profile@1";
/// Above this program size, per-operator attribution is reported unavailable.
pub const MAX_COST_PROFILE_OPERATORS: usize = 4_096;
/// Above this output count, relation attribution is marked unavailable.
pub const MAX_COST_PROFILE_RELATIONS: usize = 4_096;
/// Total ancestor-edge visits allowed across all reported relations.
pub const MAX_COST_ATTRIBUTION_WALK_STEPS: usize = 100_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorCostV1 {
    pub operator_id: OperatorId,
    pub kind: &'static str,
    /// Work charged directly to this operator; exclusive across operators.
    pub direct_work: u64,
    pub join_fanout: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationCostV1 {
    pub relation: String,
    pub producer: Option<OperatorId>,
    /// Number of relation delta records reported for this commit. This may
    /// include support deltas and is not necessarily a final distinct row count.
    pub delta_count: u64,
    /// Inclusive work for the terminal producer and its dependencies.
    pub inclusive_work: Option<u64>,
    /// Operator work in this relation's dependency closure also used by another
    /// reported output. It is included in `inclusive_work` and overlaps views.
    pub shared_work: Option<u64>,
    pub shared_operators: Vec<OperatorId>,
    /// Current support-index key count; unavailable for non-derived outputs.
    pub current_output_rows: Option<u64>,
    /// Total derivation count is not exposed by the bounded runtime API.
    pub current_support_count: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitCostProfileV1 {
    pub schema: &'static str,
    pub work_units: u64,
    pub matches: u64,
    pub expressions_evaluated: u64,
    pub operators: Vec<OperatorCostV1>,
    pub relations: Vec<RelationCostV1>,
    /// Present when a configured metadata walk bound prevented full attribution.
    pub attribution_unavailable_reason: Option<String>,
}

impl CommitCostProfileV1 {
    /// Build from already-collected counters. This never reads relation contents
    /// or persistent state and never fails the underlying world commit.
    pub fn from_dag_and_diagnostics(dag: &RelationDag, diagnostics: &NetworkDiagnostics) -> Self {
        let too_many_operators = dag.nodes.len() > MAX_COST_PROFILE_OPERATORS;
        let operators = if too_many_operators {
            Vec::new()
        } else {
            dag.nodes
                .iter()
                .enumerate()
                .map(|(index, node)| {
                    let id = OperatorId(index);
                    OperatorCostV1 {
                        operator_id: id,
                        kind: operator_kind(node),
                        direct_work: diagnostics.operator_work.get(&id).copied().unwrap_or(0),
                        join_fanout: diagnostics.join_fanout.get(&id).copied().unwrap_or(0),
                    }
                })
                .collect()
        };

        // Report every named producer, even when it emitted no delta, plus any
        // runtime delta name missing from the DAG map. Stop at the cap instead
        // of first allocating an unbounded union.
        let mut relation_names = BTreeSet::new();
        let mut too_many_relations = false;
        for relation in dag.relation_outputs.keys() {
            relation_names.insert(relation.clone());
            if relation_names.len() > MAX_COST_PROFILE_RELATIONS {
                too_many_relations = true;
                break;
            }
        }
        if !too_many_relations {
            for relation in diagnostics.relation_deltas.keys() {
                relation_names.insert(relation.clone());
                if relation_names.len() > MAX_COST_PROFILE_RELATIONS {
                    too_many_relations = true;
                    break;
                }
            }
        }
        let changed: Vec<_> = if too_many_relations {
            Vec::new()
        } else {
            relation_names
                .into_iter()
                .map(|relation| {
                    let producer = dag.relation_outputs.get(&relation).copied();
                    let delta_count = diagnostics
                        .relation_deltas
                        .get(&relation)
                        .copied()
                        .unwrap_or(0);
                    (relation, producer, delta_count)
                })
                .collect()
        };

        let mut ancestry_by_relation = BTreeMap::new();
        let mut steps = 0usize;
        let mut limit_hit = too_many_operators || too_many_relations;
        if !limit_hit {
            for (relation, producer, _) in &changed {
                let Some(producer) = producer else { continue };
                match ancestors_bounded(dag, *producer, &mut steps) {
                    Some(ancestors) => {
                        ancestry_by_relation.insert(relation.clone(), ancestors);
                    }
                    None => {
                        limit_hit = true;
                        break;
                    }
                }
            }
        }

        let mut relation_users: BTreeMap<OperatorId, usize> = BTreeMap::new();
        if !limit_hit {
            for ancestors in ancestry_by_relation.values() {
                for operator in ancestors {
                    *relation_users.entry(*operator).or_default() += 1;
                }
            }
        }

        let relations = changed
            .into_iter()
            .map(|(relation, producer, delta_count)| {
                let ancestry = if limit_hit {
                    None
                } else {
                    ancestry_by_relation.get(&relation)
                };
                let inclusive_work = ancestry.map(|operators| {
                    operators.iter().fold(0u64, |total, id| {
                        total
                            .saturating_add(diagnostics.operator_work.get(id).copied().unwrap_or(0))
                    })
                });
                let shared_operators: Vec<_> = ancestry
                    .into_iter()
                    .flat_map(|operators| operators.iter())
                    .filter(|id| relation_users.get(id).copied().unwrap_or(0) > 1)
                    .copied()
                    .collect();
                let shared_work = ancestry.map(|_| {
                    shared_operators.iter().fold(0u64, |total, id| {
                        total
                            .saturating_add(diagnostics.operator_work.get(id).copied().unwrap_or(0))
                    })
                });
                RelationCostV1 {
                    relation,
                    producer,
                    delta_count,
                    inclusive_work,
                    shared_work,
                    shared_operators,
                    current_output_rows: None,
                    current_support_count: None,
                }
            })
            .collect();

        Self {
            schema: COST_PROFILE_SCHEMA_V1,
            work_units: diagnostics.work_units,
            matches: diagnostics.matches,
            expressions_evaluated: diagnostics.expressions_evaluated,
            operators,
            relations,
            attribution_unavailable_reason: if limit_hit {
                Some(if too_many_operators {
                    format!(
                        "DAG has {} operators; profile limit is {}",
                        dag.nodes.len(),
                        MAX_COST_PROFILE_OPERATORS
                    )
                } else if too_many_relations {
                    format!(
                        "program reports more than {} output relations",
                        MAX_COST_PROFILE_RELATIONS
                    )
                } else {
                    format!(
                        "relation ancestry walk exceeded {} edge visits",
                        MAX_COST_ATTRIBUTION_WALK_STEPS
                    )
                })
            } else {
                None
            },
        }
    }

    /// Collect constant-time maintained output cardinalities for reported
    /// relations. This counts output keys, not derivation supports.
    pub fn from_network_and_diagnostics(
        network: &WorldNetwork,
        diagnostics: &NetworkDiagnostics,
    ) -> Self {
        let mut profile = Self::from_dag_and_diagnostics(&network.dag, diagnostics);
        for relation in &mut profile.relations {
            relation.current_output_rows = match network.derived_relations.get(&relation.relation) {
                Some(DerivedRel::Counted(supports)) => Some(supports.len() as u64),
                Some(DerivedRel::DistinctOutput(operator)) => {
                    match network.operator_states.get(&operator.0) {
                        Some(
                            OperatorState::Distinct { supports, .. }
                            | OperatorState::UnionDistinct { supports, .. },
                        ) => Some(supports.len() as u64),
                        _ => None,
                    }
                }
                None => None,
            };
        }
        profile
    }

    /// Stable machine-readable shape for CLI and host integrations.
    pub fn to_json(&self) -> JsonValue {
        json!({
            "schema": self.schema,
            "work_units": self.work_units,
            "matches": self.matches,
            "expressions_evaluated": self.expressions_evaluated,
            "operators": self.operators.iter().map(|op| json!({
                "id": op.operator_id.0,
                "kind": op.kind,
                "direct_work": op.direct_work,
                "join_fanout": op.join_fanout,
            })).collect::<Vec<_>>(),
            "relations": self.relations.iter().map(|rel| json!({
                "relation": rel.relation,
                "producer": rel.producer.map(|id| id.0),
                "delta_count": rel.delta_count,
                "inclusive_work": rel.inclusive_work,
                "shared_work": rel.shared_work,
                "shared_operators": rel.shared_operators.iter().map(|id| id.0).collect::<Vec<_>>(),
                "current_output_rows": rel.current_output_rows,
                "current_support_count": rel.current_support_count,
            })).collect::<Vec<_>>(),
            "attribution_unavailable_reason": self.attribution_unavailable_reason,
        })
    }
}

fn ancestors_bounded(
    dag: &RelationDag,
    producer: OperatorId,
    steps: &mut usize,
) -> Option<BTreeSet<OperatorId>> {
    let mut ancestors = BTreeSet::new();
    let mut pending = VecDeque::from([producer]);
    while let Some(id) = pending.pop_front() {
        if !ancestors.insert(id) {
            continue;
        }
        let node = dag.nodes.get(id.0)?;
        if matches!(node, OperatorNode::UnionDistinct { sources }
            if sources.len() > MAX_COST_ATTRIBUTION_WALK_STEPS.saturating_sub(*steps))
        {
            return None;
        }
        for parent in node_inputs(node) {
            *steps = steps.checked_add(1)?;
            if *steps > MAX_COST_ATTRIBUTION_WALK_STEPS {
                return None;
            }
            pending.push_back(parent);
        }
    }
    Some(ancestors)
}

fn node_inputs(node: &OperatorNode) -> Vec<OperatorId> {
    match node {
        OperatorNode::Scan { .. } | OperatorNode::DecisionRows { .. } => Vec::new(),
        OperatorNode::Bind { input, .. }
        | OperatorNode::Filter { input, .. }
        | OperatorNode::Project { input, .. }
        | OperatorNode::Distinct { input } => vec![*input],
        OperatorNode::EquiJoin { left, right, .. }
        | OperatorNode::AntiJoin { left, right, .. }
        | OperatorNode::ParentCount { left, right, .. }
        | OperatorNode::DisjointUnion { left, right, .. } => vec![*left, *right],
        OperatorNode::UnionDistinct { sources } => sources.clone(),
        OperatorNode::GroupedCount { input, .. } | OperatorNode::Reachability { input, .. } => {
            vec![*input]
        }
    }
}

fn operator_kind(node: &OperatorNode) -> &'static str {
    match node {
        OperatorNode::Scan { .. } => "scan",
        OperatorNode::DecisionRows { .. } => "decision_rows",
        OperatorNode::Bind { .. } => "bind",
        OperatorNode::Filter { .. } => "filter",
        OperatorNode::Project { .. } => "project",
        OperatorNode::EquiJoin { .. } => "equi_join",
        OperatorNode::AntiJoin { .. } => "anti_join",
        OperatorNode::ParentCount { .. } => "parent_count",
        OperatorNode::DisjointUnion { .. } => "disjoint_union",
        OperatorNode::UnionDistinct { .. } => "union_distinct",
        OperatorNode::Distinct { .. } => "distinct",
        OperatorNode::GroupedCount { .. } => "grouped_count",
        OperatorNode::Reachability { .. } => "reachability",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestry_cap_marks_every_relation_unavailable_instead_of_partial() {
        let scan = |relation: &str| OperatorNode::Scan {
            relation: relation.into(),
            schema: brix_syntax::ast::Ty::Named("Str".into()),
            key_fields: vec!["id".into()],
        };
        let dag = RelationDag {
            nodes: vec![
                scan("root::first_input"),
                scan("root::second_input"),
                OperatorNode::UnionDistinct {
                    sources: vec![OperatorId(1); MAX_COST_ATTRIBUTION_WALK_STEPS + 1],
                },
            ],
            relation_outputs: BTreeMap::from([
                ("root::first_view".into(), OperatorId(0)),
                ("root::second_view".into(), OperatorId(2)),
            ]),
            ..RelationDag::default()
        };
        let diagnostics = NetworkDiagnostics {
            operator_work: BTreeMap::from([
                (OperatorId(0), 4),
                (OperatorId(1), 5),
                (OperatorId(2), 6),
            ]),
            relation_deltas: BTreeMap::from([
                ("root::first_view".into(), 1),
                ("root::second_view".into(), 1),
            ]),
            ..NetworkDiagnostics::default()
        };

        let profile = CommitCostProfileV1::from_dag_and_diagnostics(&dag, &diagnostics);
        assert!(profile
            .attribution_unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("ancestry walk exceeded")));
        assert_eq!(
            profile.operators.len(),
            3,
            "direct operator counters remain complete"
        );
        assert!(profile.relations.iter().all(|relation| {
            relation.inclusive_work.is_none()
                && relation.shared_work.is_none()
                && relation.shared_operators.is_empty()
        }));
    }
}
