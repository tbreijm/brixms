//! Read-only proof-gate checks against reconstructed managed-world transitions.
//!
//! The policy identity is supplied separately by the caller. A report is an
//! evaluation at one pinned base, not an authorization to publish a transition.
use super::{
    pinned_snapshot, publication, result_digest, stage_snapshot, Base, PreviewError, RowId, Rule,
    Schema, WorldSession, WorldSnapshot,
};
use brix_canon::Digest;
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::path::Path;

mod kernel;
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
    fn validate(&self, schema: &Schema) -> Result<(), PreviewError> {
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
    pub subject: RowId,
    pub incoming_rows: Vec<RowId>,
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
fn stage_cost(snapshot: &WorldSnapshot, schema: &Schema, rule: &Rule) -> usize {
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
    if !staged.before.contains_key(subject) || staged.after.contains_key(subject) {
        return Err(PreviewError::InvalidRecord);
    }
    let selected = match policy.role {
        ProofGateRole::Authorization => &staged.before,
        ProofGateRole::Integrity => &staged.after,
    };
    // Charge for every examined row before allocating the selected extent.
    let Some(steps) = steps.checked_sub(selected.len().saturating_add(1)) else {
        return Ok(None);
    };
    let incoming_rows = selected
        .iter()
        .filter(|(id, fields)| {
            id.relation == policy.incoming_relation
                && fields.get(&policy.incoming_arrow) == Some(&subject.key)
        })
        .map(|(id, _)| id.clone())
        .collect();
    let input = KernelGateInput {
        base,
        schema_digest,
        rule_digest,
        policy: expected_policy,
        role: policy.role,
        result_digest: result_digest(&staged.after, schema),
        subject: subject.clone(),
        incoming_rows,
    };
    Ok(Some((input, Budget::new(steps, budget.max_depth))))
}

/// Reconstruct the pinned candidate and produce evidence for this one scope.
/// A report is read-only and cannot authorize publication. Exhaustion returns
/// `None`; invalid inputs and non-applicable transitions return errors.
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
    let Some(proof) = kernel::prove(&input, remaining)? else {
        return Ok(None);
    };
    Ok(Some(ProofGateReport {
        role: input.role,
        base: input.base,
        policy: input.policy,
        rule_digest: input.rule_digest,
        result_digest: input.result_digest,
        subject: input.subject,
        incoming_rows: input.incoming_rows,
        proof,
    }))
}

/// Reconstruct all bindings independently and check the submitted proof.
/// The returned handle records only this check and is not publication authority.
/// Exhaustion returns `None`; a mismatch returns an error.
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
    if proposed.base != input.base
        || proposed.policy != input.policy
        || proposed.role != input.role
        || proposed.rule_digest != input.rule_digest
        || proposed.result_digest != input.result_digest
        || proposed.subject != input.subject
        || proposed.incoming_rows != input.incoming_rows
    {
        return Err(PreviewError::InvalidRecord);
    }
    let Some(()) = kernel::verify(&input, &proposed.proof, remaining)? else {
        return Ok(None);
    };
    Ok(Some(VerifiedProofGate {
        report: proposed.clone(),
    }))
}
