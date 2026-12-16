//! Read-only proof-gate checks against reconstructed managed-world transitions.
//!
//! The policy identity is supplied separately by the caller. A report is an
//! evaluation at one pinned base, not an authorization to publish a transition.
use super::{
    pinned_snapshot, publication, result_digest, stage_snapshot, Base, PreviewError, RowId, Rows,
    Rule, Schema, WorldSession, WorldSnapshot,
};
use brix_canon::Digest;
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub mod decision;
pub mod instantiate;
mod kernel;
pub mod prop;
pub mod wire;
pub use kernel::{GateKernelEvidence, ProofGatePolarity};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofGateRole {
    Authorization,
    Integrity,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofGatePolicy {
    pub name: String,
    pub trigger_relation: String,
    pub role: ProofGateRole,
    pub incoming_relation: String,
    pub incoming_arrow: String,
}
impl ProofGatePolicy {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        publication::decode_document(bytes)
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        publication::document_digest("brix.world.proof-gate-policy@1", self)
    }
    pub(super) fn validate(&self, schema: &Schema) -> Result<(), PreviewError> {
        if self.name.is_empty()
            || self.trigger_relation.is_empty()
            || self.incoming_relation.is_empty()
            || self.incoming_arrow.is_empty()
        {
            return Err(PreviewError::InvalidSchema);
        }
        if !schema.relations.contains_key(&self.trigger_relation) {
            return Err(PreviewError::InvalidSchema);
        }
        let incoming = schema
            .relations
            .get(&self.incoming_relation)
            .ok_or(PreviewError::InvalidSchema)?;
        if incoming.arrows.get(&self.incoming_arrow) != Some(&self.trigger_relation) {
            return Err(PreviewError::InvalidSchema);
        }
        Ok(())
    }
}

/// The kernel receives only values independently reconstructed at this call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KernelGateInput {
    pub base: Base,
    pub schema_digest: Digest,
    pub rule_digest: Digest,
    pub policy: Digest,
    pub role: ProofGateRole,
    pub result_digest: Digest,
    pub publication_request: Option<Digest>,
    pub subject: RowId,
    pub incoming_rows: Vec<RowId>,
}

impl KernelGateInput {
    fn prove(self, budget: Budget) -> Result<Option<ProofGateReport>, PreviewError> {
        Ok(kernel::prove(&self, budget)?.map(|proof| ProofGateReport {
            role: self.role,
            base: self.base,
            policy: self.policy,
            rule_digest: self.rule_digest,
            result_digest: self.result_digest,
            subject: self.subject,
            incoming_rows: self.incoming_rows,
            proof,
        }))
    }

    fn verify(
        &self,
        budget: Budget,
        proposed: &ProofGateReport,
    ) -> Result<Option<()>, PreviewError> {
        if proposed.base != self.base
            || proposed.policy != self.policy
            || proposed.role != self.role
            || proposed.rule_digest != self.rule_digest
            || proposed.result_digest != self.result_digest
            || proposed.subject != self.subject
            || proposed.incoming_rows != self.incoming_rows
        {
            return Err(PreviewError::InvalidRecord);
        }
        kernel::verify(self, &proposed.proof, budget)
    }
}

/// Rows and context independently derived from one concrete, staged rule.
/// The publication request gives a report its exact intent within that profile.
pub(super) struct StagedGateBinding<'a> {
    pub base: Base,
    pub schema_digest: Digest,
    pub rule_digest: Digest,
    pub result_digest: Digest,
    pub publication_request: Option<Digest>,
    pub before: &'a Rows,
    pub after: &'a Rows,
}

impl StagedGateBinding<'_> {
    fn input(
        &self,
        policy: &ProofGatePolicy,
        policy_digest: Digest,
        subject: &RowId,
        budget: &mut Budget,
    ) -> Result<KernelGateInput, PreviewError> {
        if subject.relation != policy.trigger_relation
            || !self.before.contains_key(subject)
            || self.after.contains_key(subject)
        {
            return Err(PreviewError::InvalidRecord);
        }
        let selected = match policy.role {
            ProofGateRole::Authorization => self.before,
            ProofGateRole::Integrity => self.after,
        };
        charge(budget, selected.len().saturating_add(1))?;
        let incoming_rows = selected
            .iter()
            .filter(|(id, fields)| {
                id.relation == policy.incoming_relation
                    && fields.get(&policy.incoming_arrow) == Some(&subject.key)
            })
            .map(|(id, _)| id.clone())
            .collect();
        Ok(KernelGateInput {
            base: self.base,
            schema_digest: self.schema_digest,
            rule_digest: self.rule_digest,
            policy: policy_digest,
            role: policy.role,
            result_digest: self.result_digest,
            publication_request: self.publication_request,
            subject: subject.clone(),
            incoming_rows,
        })
    }

    pub(super) fn check(
        &self,
        policy: &ProofGatePolicy,
        subject: &RowId,
        budget: &mut Budget,
        proposed: Option<&ProofGateReport>,
    ) -> Result<ProofGateReport, PreviewError> {
        let input = self.input(policy, policy.digest()?, subject, budget)?;
        let available = *budget;
        charge(budget, kernel::proof_steps(input.incoming_rows.len()))?;
        if let Some(report) = proposed {
            input
                .verify(available, report)?
                .ok_or(PreviewError::BudgetExceeded)?;
            Ok(report.clone())
        } else {
            input.prove(available)?.ok_or(PreviewError::BudgetExceeded)
        }
    }
}

fn charge(budget: &mut Budget, steps: usize) -> Result<(), PreviewError> {
    budget.max_steps = budget
        .max_steps
        .checked_sub(steps)
        .ok_or(PreviewError::BudgetExceeded)?;
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofGateReport {
    pub role: ProofGateRole,
    pub base: Base,
    #[serde(with = "publication::digest_json")]
    pub policy: Digest,
    #[serde(with = "publication::digest_json")]
    pub rule_digest: Digest,
    #[serde(with = "publication::digest_json")]
    pub result_digest: Digest,
    pub subject: RowId,
    /// All selected incoming rows in canonical relation/key order.
    pub incoming_rows: Vec<RowId>,
    pub proof: GateKernelEvidence,
}
impl ProofGateReport {
    /// Strictly decode a retained report; decoding alone does not verify it.
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        publication::decode_document(bytes)
    }
}

/// Issued only after the actual pin, candidate, scope and proof are rechecked.
#[derive(Clone, Debug)]
pub struct VerifiedProofGate {
    report: ProofGateReport,
}
impl VerifiedProofGate {
    pub fn report(&self) -> &ProofGateReport {
        &self.report
    }
}

/// Deterministic stage-cost estimate charged before rows are materialized.
/// World opening, document hashing, and all internal validation steps are not
/// individually metered; this is not a proportional end-to-end work bound.
pub(super) fn stage_cost(snapshot: &WorldSnapshot, schema: &Schema, rule: &Rule) -> usize {
    let rows = schema.relations.keys().fold(0usize, |n, name| {
        n.saturating_add(
            snapshot
                .revision
                .relation_cardinalities
                .get(name)
                .copied()
                .unwrap_or(0),
        )
    });
    stage_cost_for_rows(rows, schema, rule)
}

/// Apply the same estimate to a staged candidate with rows already counted.
pub(super) fn stage_cost_for_rows(rows: usize, schema: &Schema, rule: &Rule) -> usize {
    let rules = [&rule.left, &rule.interface, &rule.right]
        .into_iter()
        .fold(0usize, |n, fragment| n.saturating_add(fragment.len()));
    let size = rows.saturating_add(rules).saturating_add(1);
    let fields = schema
        .relations
        .values()
        .map(|r| r.attributes.len().saturating_add(r.arrows.len()))
        .max()
        .unwrap_or(0);
    let equations = schema
        .equations
        .iter()
        .map(|e| e.left.len().saturating_add(e.right.len()).saturating_add(2))
        .sum::<usize>();
    let per = size.saturating_mul(
        16usize
            .saturating_add(fields.saturating_mul(4))
            .saturating_add(equations.saturating_mul(4)),
    );
    per.saturating_add(schema.relations.len()).saturating_add(1)
}

#[expect(
    clippy::too_many_arguments,
    reason = "expected authority, snapshot and subject are separate from claimed evidence"
)]
fn reconstruct(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    expected_policy: Digest,
    policy: &ProofGatePolicy,
    subject: &RowId,
    budget: Budget,
) -> Result<Option<(KernelGateInput, Budget)>, PreviewError> {
    if budget.max_steps == 0 || budget.max_depth == 0 {
        return Ok(None);
    }
    let actual_policy = match policy.digest() {
        Ok(v) => v,
        Err(PreviewError::BudgetExceeded) => return Ok(None),
        Err(e) => return Err(e),
    };
    if actual_policy != expected_policy {
        return Err(PreviewError::InvalidRecord);
    }
    policy.validate(schema)?;
    if subject.relation != policy.trigger_relation
        || !rule.left.contains_key(subject)
        || rule.interface.contains_key(subject)
    {
        return Err(PreviewError::InvalidRecord);
    }
    let schema_digest = match schema.digest() {
        Ok(v) => v,
        Err(PreviewError::BudgetExceeded) => return Ok(None),
        Err(e) => return Err(e),
    };
    let rule_digest = match publication::document_digest("brix.world.transition.rule@1", rule) {
        Ok(v) => v,
        Err(PreviewError::BudgetExceeded) => return Ok(None),
        Err(e) => return Err(e),
    };
    let world = WorldSession::open_transition_for_views(root)?;
    let snapshot = match pinned_snapshot(&world, base, schema) {
        Ok(v) => v,
        Err(PreviewError::BudgetExceeded) => return Ok(None),
        Err(e) => return Err(e),
    };
    let used = stage_cost(&snapshot, schema, rule);
    let Some(steps) = budget.max_steps.checked_sub(used) else {
        return Ok(None);
    };
    let staged = match stage_snapshot(&snapshot, schema, rule) {
        Ok(v) => v,
        Err(PreviewError::BudgetExceeded) => return Ok(None),
        Err(e) => return Err(e),
    };
    let binding = StagedGateBinding {
        base,
        schema_digest,
        rule_digest,
        result_digest: result_digest(&staged.after, schema),
        publication_request: None,
        before: &staged.before,
        after: &staged.after,
    };
    let mut remaining = Budget::new(steps, budget.max_depth);
    match binding.input(policy, expected_policy, subject, &mut remaining) {
        Ok(input) => Ok(Some((input, remaining))),
        Err(PreviewError::BudgetExceeded) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Reconstruct the pinned candidate and produce evidence for this one scope.
/// A report is read-only and cannot authorize publication. Exhaustion returns
/// `None`; invalid inputs and non-applicable transitions return errors.
#[expect(
    clippy::too_many_arguments,
    reason = "pin, rule, role, subject and proof budget are explicit at the gate boundary"
)]
pub fn record_proof_gate(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    expected_policy: Digest,
    proposed_policy: &ProofGatePolicy,
    subject: &RowId,
    budget: Budget,
) -> Result<Option<ProofGateReport>, PreviewError> {
    let Some((input, remaining)) = reconstruct(
        root,
        base,
        schema,
        rule,
        expected_policy,
        proposed_policy,
        subject,
        budget,
    )?
    else {
        return Ok(None);
    };
    input.prove(remaining)
}

/// Reconstruct all bindings independently and check the submitted proof.
/// The returned handle records only this check and is not publication authority.
/// Exhaustion returns `None`; a mismatch returns an error.
#[expect(
    clippy::too_many_arguments,
    reason = "the expected authority inputs are independent of the retained record"
)]
pub fn verify_proof_gate(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    expected_policy: Digest,
    proposed_policy: &ProofGatePolicy,
    subject: &RowId,
    budget: Budget,
    proposed: &ProofGateReport,
) -> Result<Option<VerifiedProofGate>, PreviewError> {
    let Some((input, remaining)) = reconstruct(
        root,
        base,
        schema,
        rule,
        expected_policy,
        proposed_policy,
        subject,
        budget,
    )?
    else {
        return Ok(None);
    };
    let Some(()) = input.verify(remaining, proposed)? else {
        return Ok(None);
    };
    Ok(Some(VerifiedProofGate {
        report: proposed.clone(),
    }))
}
