use super::{AttrType, PreviewError, RowId, Rows, Schema, Violation};
use brix_lower::audit_bundle::check_finite_decision_audit_input_bundle_from_module_with_inputs_v1;
use brix_lower::finite_decision::{
    lower_finite_decision_plan, produce_finite_decision_audit_input_bundle_v1, FiniteDecisionPlan,
    FiniteDecisionRuntime, L3ValueType, FINITE_DECISION_PROFILE,
};
use brix_lower::input::{InputSnapshot, InputValue};
use brix_lower::l3::PlanLimitsV1;
use brix_lower::l3_v2::L3ValueV2;
use brix_syntax::ast::Module;
use serde::{Deserialize, Serialize};
use soc_core::audit_bundle::AuditDecodeLimits;
use std::collections::{BTreeMap, BTreeSet};

const MAX_GATES: usize = 8;
const MAX_INPUTS: usize = 32;
const MAX_RULES: u64 = 256;
const MAX_SOURCE_BYTES: usize = 32 * 1024;

/// A world-pinned policy for removing any row from the named relation.
/// The source declares one Bool-valued finite-decision commit pool.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionGate {
    pub on_remove: String,
    pub source: String,
    pub inputs: BTreeMap<String, GateInput>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateInput {
    pub snapshot: GateSnapshot,
    pub row: RowId,
    pub field: String,
    pub ty: GateScalar,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateSnapshot {
    Parent,
    Result,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateScalar {
    Str,
    Int,
    Bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GateReport {
    pub gate: String,
    /// Aliases whose selected rows or field values differ in the result.
    pub changed_inputs: Vec<String>,
    /// Present when the transition requires this gate and replay verified it.
    pub audited: Option<AuditedGate>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AuditedGate {
    pub candidate: String,
    pub program_digest: String,
    pub context_digest: String,
    pub bundle_digest: String,
    pub receipt_digest: String,
}

type Observations = BTreeMap<String, BTreeMap<String, Option<String>>>;

pub(super) fn validate(schema: &Schema) -> Result<(), PreviewError> {
    if schema.gates.len() > MAX_GATES {
        return Err(PreviewError::BudgetExceeded);
    }
    for (name, gate) in &schema.gates {
        if gate.inputs.len() > MAX_INPUTS || gate.source.len() > MAX_SOURCE_BYTES {
            return Err(PreviewError::BudgetExceeded);
        }
        if name.is_empty() || !schema.relations.contains_key(&gate.on_remove) {
            return Err(PreviewError::InvalidSchema);
        }
        for input in gate.inputs.values() {
            let relation = schema
                .relations
                .get(&input.row.relation)
                .ok_or(PreviewError::InvalidSchema)?;
            let expected = if input.field == relation.key_field
                || relation.arrows.contains_key(&input.field)
            {
                GateScalar::Str
            } else {
                match relation.attributes.get(&input.field) {
                    Some(AttrType::Str | AttrType::Date) => GateScalar::Str,
                    Some(AttrType::Int) => GateScalar::Int,
                    Some(AttrType::Bool) => GateScalar::Bool,
                    None => return Err(PreviewError::InvalidSchema),
                }
            };
            if std::mem::discriminant(&expected) != std::mem::discriminant(&input.ty) {
                return Err(PreviewError::InvalidSchema);
            }
        }
        compile(name, gate)?;
    }
    Ok(())
}

pub(super) fn observations(schema: &Schema, rows: &Rows) -> Observations {
    schema
        .gates
        .iter()
        .map(|(name, gate)| {
            let inputs = gate
                .inputs
                .iter()
                .map(|(alias, input)| {
                    let value = rows.get(&input.row).and_then(|fields| {
                        if input.field == schema.relations[&input.row.relation].key_field {
                            Some(input.row.key.clone())
                        } else {
                            fields.get(&input.field).cloned()
                        }
                    });
                    (alias.clone(), value)
                })
                .collect();
            (name.clone(), inputs)
        })
        .collect()
}

pub(super) fn check(
    schema: &Schema,
    before: &Observations,
    after: &Rows,
    removed_relations: &BTreeSet<&str>,
) -> Result<Vec<GateReport>, PreviewError> {
    let after = observations(schema, after);
    let mut reports = Vec::new();
    for (name, gate) in &schema.gates {
        let parent_inputs = &before[name];
        let result_inputs = &after[name];
        let changed_inputs: Vec<_> = gate
            .inputs
            .keys()
            .filter(|alias| parent_inputs[*alias] != result_inputs[*alias])
            .cloned()
            .collect();
        let audited = if removed_relations.contains(gate.on_remove.as_str()) {
            Some(evaluate(name, gate, parent_inputs, result_inputs)?)
        } else {
            None
        };
        if audited.is_some() || !changed_inputs.is_empty() {
            reports.push(GateReport {
                gate: name.clone(),
                changed_inputs,
                audited,
            });
        }
    }
    Ok(reports)
}

fn unavailable(gate: &str, reason: impl Into<String>) -> PreviewError {
    PreviewError::GateInconclusive {
        gate: gate.into(),
        reason: reason.into(),
    }
}

fn compile(name: &str, gate: &DecisionGate) -> Result<(Module, FiniteDecisionPlan), PreviewError> {
    let module = brix_syntax::parse_bounded(&gate.source, brix_syntax::ParseLimits::strict())
        .map_err(|error| unavailable(name, error.to_string()))?;
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE)
        .map_err(|error| unavailable(name, error.to_string()))?;
    if plan.rules.len() as u64 > MAX_RULES {
        return Err(PreviewError::BudgetExceeded);
    }
    if plan.commits.len() != 1 || !plan.decides.is_empty() || !plan.shows.is_empty() {
        return Err(unavailable(name, "expected exactly one commit pool"));
    }
    if plan.inputs.len() != gate.inputs.len()
        || !plan.inputs.iter().all(|input| {
            gate.inputs.get(&input.name).is_some_and(|binding| {
                input.ty
                    == match binding.ty {
                        GateScalar::Bool => L3ValueType::Bool,
                        GateScalar::Int => L3ValueType::Int,
                        GateScalar::Str => L3ValueType::Str,
                    }
            })
        })
    {
        return Err(unavailable(
            name,
            "policy input declarations do not match the bindings",
        ));
    }
    Ok((module, plan))
}

fn evaluate(
    name: &str,
    gate: &DecisionGate,
    parent: &BTreeMap<String, Option<String>>,
    result: &BTreeMap<String, Option<String>>,
) -> Result<AuditedGate, PreviewError> {
    let (module, plan) = compile(name, gate)?;
    let mut values = BTreeMap::new();
    for (alias, binding) in &gate.inputs {
        let snapshot = match binding.snapshot {
            GateSnapshot::Parent => parent,
            GateSnapshot::Result => result,
        };
        let raw = snapshot[alias].as_deref().ok_or_else(|| {
            unavailable(
                name,
                format!("missing {alias} at {:?}.{}", binding.row, binding.field),
            )
        })?;
        let value = match binding.ty {
            GateScalar::Str => Some(InputValue::Str(raw.to_owned())),
            GateScalar::Int => raw
                .parse::<i64>()
                .ok()
                .filter(|value| value.to_string() == raw)
                .map(InputValue::Int),
            GateScalar::Bool => match raw {
                "true" => Some(InputValue::Bool(true)),
                "false" => Some(InputValue::Bool(false)),
                _ => None,
            },
        }
        .ok_or_else(|| unavailable(name, format!("invalid scalar for {alias}")))?;
        values.insert(alias.clone(), value);
    }
    let inputs = InputSnapshot::from_values(values);
    let runtime = FiniteDecisionRuntime::build_with_inputs(&plan, &inputs)
        .map_err(|error| unavailable(name, format!("{error:?}")))?;
    let run = runtime.run();
    if let Some(reason) = run.first_fault() {
        return Err(unavailable(name, format!("{reason:?}")));
    }
    let decision = run
        .decision
        .as_ref()
        .ok_or_else(|| unavailable(name, "no candidate settled"))?;
    let L3ValueV2::Bool(allowed) = decision.value else {
        return Err(unavailable(name, "expected a Bool decision"));
    };
    let bundle = produce_finite_decision_audit_input_bundle_v1(&runtime, &run)
        .map_err(|error| unavailable(name, error.to_string()))?;
    let checked = check_finite_decision_audit_input_bundle_from_module_with_inputs_v1(
        &module,
        run.program,
        &PlanLimitsV1 {
            max_selected_rules: MAX_RULES,
            ..PlanLimitsV1::generous()
        },
        &bundle,
        &AuditDecodeLimits::strict(),
        &inputs,
    )
    .map_err(|error| unavailable(name, error.to_string()))?;
    let [receipt] = checked.receipt_ids.as_slice() else {
        return Err(unavailable(name, "expected one checked settlement receipt"));
    };
    let context_digest = checked.context.digest().to_hex();
    if !allowed {
        return Err(PreviewError::Blocked(Box::new(Violation::GateDenied {
            gate: name.into(),
            candidate: decision.candidate.clone(),
            context_digest,
        })));
    }
    Ok(AuditedGate {
        candidate: decision.candidate.clone(),
        program_digest: checked.program.digest().to_hex(),
        context_digest,
        bundle_digest: checked.bundle_id.digest().to_hex(),
        receipt_digest: receipt.digest().to_hex(),
    })
}
