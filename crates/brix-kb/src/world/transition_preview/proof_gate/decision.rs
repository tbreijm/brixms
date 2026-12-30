//! `Requirement::DecisionAllows`: a finite-decision gate replayed from its
//! audit bundle. The checker result is reported as "DecisionAllows / audit
//! bundle verified"; no lattice grade is assigned, and a decision that is not
//! an audited `allowed = true` can never satisfy a positive requirement.
use super::prop::AdmitCtx;
use super::wire::{DecisionBlobs, DecisionProof, GateBinding, Locus, Reads};
use super::{instantiate, ProofGateRole};
use crate::world::transition_contract::Ref;
use crate::world::transition_preview::gate::{
    compile, field_type, read_raw, unavailable, GateInput, GateScalar, GateSnapshot, GateSource,
    GateTrigger,
};
use crate::world::transition_preview::{result_digest, AttrType, DecisionGate, PreviewError, Rows};
use brix_canon::{CanonWriter, Digest, Domain};
use brix_kernel::Budget;
use brix_lower::audit_bundle::check_finite_decision_audit_input_bundle_from_module_with_inputs_v1;
use brix_lower::finite_decision::{
    produce_finite_decision_audit_input_bundle_v1, FiniteDecisionRuntime, FINITE_DECISION_PROFILE,
};
use brix_lower::input::InputSnapshot;
use brix_lower::l3::PlanLimitsV1;
use brix_lower::l3_v2::L3ValueV2;
use serde::{Deserialize, Serialize};
use soc_core::audit_bundle::{decode_audit_input_bundle_v1, AuditDecodeLimits};
use std::collections::BTreeMap;

pub const INPUTS_FORMAT: &str = "brix.world.gate-input-shard@1";
pub const BUNDLE_FORMAT: &str = "brix.world.gate-audit-bundle@1";
pub const PROFILE_FORMAT: &str = "brix.world.finite-decision-profile@1";
const MAX_RULES: u64 = 256;
const MAX_SOURCE_BYTES: usize = 32 * 1024;
const MAX_INPUTS: usize = 32;

/// F4 `Input`: the role fixes the snapshot, so there is no snapshot field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionInput {
    pub read: GateSource,
    pub ty: AttrType,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRequirement {
    pub source: String,
    pub inputs: BTreeMap<String, DecisionInput>,
    pub profile: Ref,
}

pub fn profile_ref() -> Ref {
    Ref {
        format: PROFILE_FORMAT.into(),
        digest: Digest::of(Domain::Value, FINITE_DECISION_PROFILE.as_bytes()),
    }
}

fn scalar(ty: AttrType) -> GateScalar {
    match ty {
        AttrType::Str => GateScalar::Str,
        AttrType::Date => GateScalar::Date,
        AttrType::Int => GateScalar::Int,
        AttrType::Bool => GateScalar::Bool,
    }
}

fn as_gate(req: &DecisionRequirement, relation: &str) -> DecisionGate {
    DecisionGate {
        on: GateTrigger::Remove(relation.to_owned()),
        source: req.source.clone(),
        inputs: req
            .inputs
            .iter()
            .map(|(alias, input)| {
                (
                    alias.clone(),
                    GateInput {
                        snapshot: GateSnapshot::Parent,
                        source: input.read.clone(),
                        ty: scalar(input.ty),
                    },
                )
            })
            .collect(),
    }
}

impl DecisionRequirement {
    /// Typecheck every read against the catalogue and compile the source.
    pub fn admit(&self, name: &str, ctx: &AdmitCtx<'_>) -> Result<(), PreviewError> {
        if self.profile != profile_ref()
            || self.inputs.len() > MAX_INPUTS
            || self.source.len() > MAX_SOURCE_BYTES
        {
            return Err(PreviewError::InvalidSchema);
        }
        let schema = ctx.schema;
        let subject = ctx.subject;
        for input in self.inputs.values() {
            let expected = match &input.read {
                GateSource::Fixed { row, field } => field_type(schema, &row.relation, field)?,
                GateSource::Subject { field } => {
                    let rel = subject.ok_or(PreviewError::InvalidSchema)?;
                    self.add_rule(ctx, &[], field, rel)?;
                    field_type(schema, rel, field)?
                }
                GateSource::Path { arrows, field } => {
                    let rel = subject.ok_or(PreviewError::InvalidSchema)?;
                    self.add_rule(ctx, arrows, field, rel)?;
                    let mut current = rel;
                    for arrow in arrows {
                        current = schema
                            .relations
                            .get(current)
                            .and_then(|r| r.arrows.get(arrow))
                            .ok_or(PreviewError::InvalidSchema)?;
                    }
                    field_type(schema, current, field)?
                }
                GateSource::IncomingCount { relation, arrow } => {
                    let rel = subject.ok_or(PreviewError::InvalidSchema)?;
                    let ok = schema
                        .relations
                        .get(relation)
                        .and_then(|r| r.arrows.get(arrow))
                        .is_some_and(|t| t == rel);
                    if !ok {
                        return Err(PreviewError::InvalidSchema);
                    }
                    GateScalar::Int
                }
            };
            let declared = scalar(input.ty);
            if std::mem::discriminant(&expected) != std::mem::discriminant(&declared) {
                return Err(PreviewError::InvalidSchema);
            }
        }
        let relation = subject
            .or_else(|| schema.relations.keys().next().map(String::as_str))
            .ok_or(PreviewError::InvalidSchema)?;
        let gate = as_gate(self, relation);
        compile(name, &gate).map(|_| ())
    }

    /// A proposed field or path of a newly created row is integrity, never authority.
    fn add_rule(
        &self,
        ctx: &AdmitCtx<'_>,
        arrows: &[String],
        field: &str,
        rel: &str,
    ) -> Result<(), PreviewError> {
        if ctx.role == ProofGateRole::Authorization && ctx.add {
            let key = &ctx.schema.relations[rel].key_field;
            if !arrows.is_empty() || field != key {
                return Err(PreviewError::InvalidSchema);
            }
        }
        Ok(())
    }
}

pub struct DecisionJudged {
    pub proof: DecisionProof,
    pub blobs: DecisionBlobs,
    pub locus: Locus,
    pub reads: Reads,
}

pub struct DecisionInputs<'a> {
    pub schema: &'a crate::world::transition_preview::Schema,
    pub binding: &'a GateBinding,
    pub requirement: &'a DecisionRequirement,
    /// The world the role selects: parent for Authorization, result for Integrity.
    pub rows: &'a Rows,
}

fn shard_bytes(values: &BTreeMap<String, String>) -> Vec<u8> {
    serde_json::to_vec(values).unwrap_or_default()
}

pub(in crate::world) fn judgment_cost(requirement: &DecisionRequirement, rows: &Rows) -> usize {
    rows.len()
        .saturating_add(requirement.inputs.len())
        .saturating_add(64)
}

/// Run the finite decision on inputs read from the judged rows, produce its
/// audit bundle, and have the independent checker accept it.
pub fn judge(i: &DecisionInputs<'_>, meter: &mut Budget) -> Result<DecisionJudged, PreviewError> {
    let name = i.binding.gate.as_str();
    let subject = i.binding.subject.as_ref();
    let relation = subject
        .map(|s| s.relation.as_str())
        .or_else(|| i.schema.relations.keys().next().map(String::as_str))
        .ok_or(PreviewError::InvalidSchema)?;
    let gate = as_gate(i.requirement, relation);
    let cost = judgment_cost(i.requirement, i.rows);
    meter.max_steps = meter
        .max_steps
        .checked_sub(cost)
        .ok_or(PreviewError::BudgetExceeded)?;

    let (module, plan) = compile(name, &gate)?;
    let mut values = BTreeMap::new();
    let mut shard = BTreeMap::new();
    let mut footprint = CanonWriter::new();
    footprint.write_tag("brix.world.gate-reads@1");
    let mut lookups = 0u64;
    let mut extents = 0u64;
    for (alias, input) in &i.requirement.inputs {
        let (raw, visited) = read_raw(i.schema, i.rows, &input.read, subject)
            .map_err(|why| unavailable(name, format!("{alias}: {why}")))?;
        lookups += 1 + visited.len() as u64;
        footprint.write_str(alias);
        footprint.write_str(&raw);
        for row in &visited {
            footprint.write_str(&row.relation);
            footprint.write_str(&row.key);
        }
        if let GateSource::IncomingCount { relation, arrow } = &input.read {
            let target = subject.ok_or(PreviewError::InvalidSchema)?;
            extents += 1;
            footprint.write_tag("incoming");
            footprint.write_str(relation);
            footprint.write_str(arrow);
            footprint.write_str(&target.relation);
            footprint.write_str(&target.key);
        }
        let value = scalar(input.ty)
            .parse(&raw)
            .ok_or_else(|| unavailable(name, format!("invalid scalar for {alias}")))?;
        shard.insert(alias.clone(), format!("{:?}:{raw}", input.ty));
        values.insert(alias.clone(), value);
    }
    let snapshot = InputSnapshot::from_values(values);
    let runtime = FiniteDecisionRuntime::build_with_inputs(&plan, &snapshot)
        .map_err(|e| unavailable(name, format!("{e:?}")))?;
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
        .map_err(|e| unavailable(name, e.to_string()))?;
    let limits = AuditDecodeLimits::strict();
    let bundle_bytes = bundle
        .encode(&limits)
        .map_err(|e| unavailable(name, format!("{e:?}")))?;
    // Check the retained bytes, not the in-memory bundle.
    let decoded = decode_audit_input_bundle_v1(&bundle_bytes, &limits)
        .map_err(|e| unavailable(name, format!("{e:?}")))?;
    let checked = check_finite_decision_audit_input_bundle_from_module_with_inputs_v1(
        &module,
        run.program,
        &PlanLimitsV1 {
            max_selected_rules: MAX_RULES,
            ..PlanLimitsV1::generous()
        },
        &decoded,
        &limits,
        &snapshot,
    )
    .map_err(|e| unavailable(name, e.to_string()))?;
    let [receipt] = checked.receipt_ids.as_slice() else {
        return Err(unavailable(name, "expected one checked settlement receipt"));
    };
    let shard_bytes = shard_bytes(&shard);
    Ok(DecisionJudged {
        proof: DecisionProof {
            binding: instantiate::binding_digest(i.binding),
            expected_program: checked.program.digest(),
            inputs: Ref {
                format: INPUTS_FORMAT.into(),
                digest: Digest::of(Domain::Value, &shard_bytes),
            },
            bundle: Ref {
                format: BUNDLE_FORMAT.into(),
                digest: checked.bundle_id.digest(),
            },
            decision_context: checked.context.digest(),
            candidate: decision.candidate.clone(),
            allowed,
            receipt: receipt.digest(),
        },
        blobs: DecisionBlobs {
            inputs_hex: crate::world::WorldKey::new(shard_bytes).to_hex(),
            bundle_hex: crate::world::WorldKey::new(bundle_bytes).to_hex(),
        },
        locus: Locus {
            side: instantiate::side_of(i.binding.role),
            parent: i.binding.parent,
            rows: result_digest(i.rows, i.schema),
        },
        reads: Reads {
            footprint: footprint.digest(Domain::Value),
            extents,
            lookups,
        },
    })
}

pub fn verify(
    i: &DecisionInputs<'_>,
    proposed: &DecisionProof,
    blobs: &DecisionBlobs,
    locus: &Locus,
    reads: &Reads,
    meter: &mut Budget,
) -> Result<(), PreviewError> {
    let expected = judge(i, meter)?;
    if expected.proof != *proposed
        || expected.blobs != *blobs
        || expected.locus != *locus
        || expected.reads != *reads
    {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(())
}
