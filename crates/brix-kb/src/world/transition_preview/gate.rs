use super::{AttrType, PreviewError, RowId, Rows, Schema, Violation, MAX_PATH};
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
use std::collections::BTreeMap;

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
    pub source: GateSource,
    pub ty: GateScalar,
}

/// Where a gate input reads its value. Anything but `fixed` binds to the row
/// being removed, so the gate is evaluated once per removed row of `on_remove`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GateSource {
    /// A field of one fixed row.
    Fixed { row: RowId, field: String },
    /// A field (key, attribute or arrow) of the removed row itself.
    Removed { field: String },
    /// Follow outgoing arrows from the removed row, then read `field`.
    Path { arrows: Vec<String>, field: String },
    /// Int: rows of `relation` whose `arrow` points at the removed row.
    IncomingCount { relation: String, arrow: String },
}

impl GateSource {
    fn is_fixed(&self) -> bool {
        matches!(self, Self::Fixed { .. })
    }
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
    /// The removed row this evaluation was bound to; `None` for fixed gates.
    pub row: Option<RowId>,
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
            let expected = match &input.source {
                GateSource::Fixed { row, field } => field_type(schema, &row.relation, field)?,
                GateSource::Removed { field } => field_type(schema, &gate.on_remove, field)?,
                GateSource::Path { arrows, field } => {
                    if arrows.len() > MAX_PATH {
                        return Err(PreviewError::BudgetExceeded);
                    }
                    let mut current = gate.on_remove.as_str();
                    for arrow in arrows {
                        current = schema
                            .relations
                            .get(current)
                            .and_then(|relation| relation.arrows.get(arrow))
                            .ok_or(PreviewError::InvalidSchema)?;
                    }
                    field_type(schema, current, field)?
                }
                GateSource::IncomingCount { relation, arrow } => {
                    let targets_removed = schema
                        .relations
                        .get(relation)
                        .and_then(|relation| relation.arrows.get(arrow))
                        .is_some_and(|target| *target == gate.on_remove);
                    if !targets_removed {
                        return Err(PreviewError::InvalidSchema);
                    }
                    GateScalar::Int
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

fn field_type(schema: &Schema, relation: &str, field: &str) -> Result<GateScalar, PreviewError> {
    let relation = schema
        .relations
        .get(relation)
        .ok_or(PreviewError::InvalidSchema)?;
    if field == relation.key_field || relation.arrows.contains_key(field) {
        return Ok(GateScalar::Str);
    }
    match relation.attributes.get(field) {
        Some(AttrType::Str | AttrType::Date) => Ok(GateScalar::Str),
        Some(AttrType::Int) => Ok(GateScalar::Int),
        Some(AttrType::Bool) => Ok(GateScalar::Bool),
        None => Err(PreviewError::InvalidSchema),
    }
}

fn row_label(id: &RowId) -> String {
    format!("{}/{}", id.relation, id.key)
}

/// Read one field of an existing row; the key field is the row's key.
fn field_of(
    schema: &Schema,
    rows: &Rows,
    id: &RowId,
    field: &str,
    visited: &mut Vec<RowId>,
) -> Result<String, String> {
    let fields = rows
        .get(id)
        .ok_or_else(|| format!("row {} is absent from the snapshot", row_label(id)))?;
    visited.push(id.clone());
    if field == schema.relations[&id.relation].key_field {
        return Ok(id.key.clone());
    }
    fields
        .get(field)
        .cloned()
        .ok_or_else(|| format!("row {} has no field {field}", row_label(id)))
}

/// Raw value of an input in one snapshot, plus the rows it read.
fn read_raw(
    schema: &Schema,
    rows: &Rows,
    source: &GateSource,
    removed: Option<&RowId>,
) -> Result<(String, Vec<RowId>), String> {
    let mut visited = Vec::new();
    let bound = || removed.ok_or_else(|| "input is row-bound but no row is removed".to_owned());
    let value = match source {
        GateSource::Fixed { row, field } => field_of(schema, rows, row, field, &mut visited)?,
        GateSource::Removed { field } => field_of(schema, rows, bound()?, field, &mut visited)?,
        GateSource::Path { arrows, field } => {
            let mut current = bound()?.clone();
            for arrow in arrows {
                let key = field_of(schema, rows, &current, arrow, &mut visited)?;
                current = RowId {
                    relation: schema.relations[&current.relation].arrows[arrow].clone(),
                    key,
                };
            }
            field_of(schema, rows, &current, field, &mut visited)?
        }
        GateSource::IncomingCount { relation, arrow } => {
            let target = bound()?;
            rows.iter()
                .filter(|(id, fields)| {
                    id.relation == *relation && fields.get(arrow) == Some(&target.key)
                })
                .count()
                .to_string()
        }
    };
    Ok((value, visited))
}

/// Value the gate sees: the declared snapshot, refusing evidence that this
/// transition itself creates (present in the result, absent from the parent).
fn read_input(
    schema: &Schema,
    before: &Rows,
    after: &Rows,
    input: &GateInput,
    removed: Option<&RowId>,
) -> Result<String, String> {
    match input.snapshot {
        GateSnapshot::Parent => read_raw(schema, before, &input.source, removed).map(|r| r.0),
        GateSnapshot::Result => {
            if let (Some(id), GateSource::Removed { .. } | GateSource::Path { .. }) =
                (removed, &input.source)
            {
                if !after.contains_key(id) {
                    return Err(format!(
                        "removed row {} is absent from the result snapshot",
                        row_label(id)
                    ));
                }
            }
            let (value, visited) = read_raw(schema, after, &input.source, removed)?;
            if let Some(created) = visited
                .iter()
                .find(|id| after.contains_key(*id) && !before.contains_key(*id))
            {
                return Err(format!(
                    "evidence created by this transition: {}",
                    row_label(created)
                ));
            }
            Ok(value)
        }
    }
}

pub(super) fn check(
    schema: &Schema,
    before: &Rows,
    after: &Rows,
) -> Result<Vec<GateReport>, PreviewError> {
    let removed: Vec<&RowId> = before
        .keys()
        .filter(|id| !after.contains_key(*id))
        .collect();
    let mut reports = Vec::new();
    for (name, gate) in &schema.gates {
        let bound = gate.inputs.values().any(|input| !input.source.is_fixed());
        let targets: Vec<Option<&RowId>> = if bound {
            removed
                .iter()
                .filter(|id| id.relation == gate.on_remove)
                .map(|id| Some(*id))
                .collect()
        } else {
            vec![None]
        };
        for row in targets {
            let changed_inputs: Vec<_> = gate
                .inputs
                .iter()
                .filter(|(_, input)| {
                    read_raw(schema, before, &input.source, row)
                        .ok()
                        .map(|r| r.0)
                        != read_raw(schema, after, &input.source, row)
                            .ok()
                            .map(|r| r.0)
                })
                .map(|(alias, _)| alias.clone())
                .collect();
            let triggered = if bound {
                row.is_some()
            } else {
                removed.iter().any(|id| id.relation == gate.on_remove)
            };
            let audited = if triggered {
                Some(evaluate(schema, name, gate, before, after, row)?)
            } else {
                None
            };
            if audited.is_some() || !changed_inputs.is_empty() {
                reports.push(GateReport {
                    gate: name.clone(),
                    row: row.cloned(),
                    changed_inputs,
                    audited,
                });
            }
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
    schema: &Schema,
    name: &str,
    gate: &DecisionGate,
    before: &Rows,
    after: &Rows,
    row: Option<&RowId>,
) -> Result<AuditedGate, PreviewError> {
    let (module, plan) = compile(name, gate)?;
    let suffix = row
        .map(|id| format!(" (removed row {})", row_label(id)))
        .unwrap_or_default();
    let mut values = BTreeMap::new();
    for (alias, binding) in &gate.inputs {
        let raw = read_input(schema, before, after, binding, row)
            .map_err(|reason| unavailable(name, format!("{alias}: {reason}{suffix}")))?;
        let raw = raw.as_str();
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
        .ok_or_else(|| unavailable(name, format!("invalid scalar for {alias}{suffix}")))?;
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
            row: row.cloned(),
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
