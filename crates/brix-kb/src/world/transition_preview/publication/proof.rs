//! One-step managed publication under a manifest-bound proof policy.
//!
//! Policy, pinned parent, complete required reports and child are rechecked
//! before and after the checked writer boundary. No raw batch is authorized.
use super::super::{
    pinned_snapshot_with_program,
    proof_gate::{
        self, ProofGatePolarity, ProofGatePolicy, ProofGateReport, ProofGateRole, StagedGateBinding,
    },
    record, result_digest, scan, stage_snapshot, validate_rule, Base, PreviewError, RowId, Rows,
    Rule, Schema,
};
use super::{
    decode_document, digest_json, document_digest, encode_document, head_base, read_document,
    record_path, CheckedTransition, TransitionRequest, MAX_REQUEST_KEY,
};
use crate::world::session::transition_record_digest;
use crate::world::{
    RelationDecl, WorldBatch, WorldBatchOp, WorldError, WorldKey, WorldManifest, WorldRevision,
    WorldSession,
};
use brix_canon::Digest;
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[cfg(test)]
mod disk_tests;
pub mod v2;
pub(in crate::world) use v2::{load_any, AnyPolicy};

const POLICY_TAG: &str = "brix.world.proof-world-policy@1";
const RECORD_FORMAT: &str = "brix.world.proof-transition-record@1";
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovePolicy {
    Deny,
    Permit,
    RequireProof,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofActions {
    pub add: bool,
    pub remove: RemovePolicy,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofWorldPolicy {
    pub schema: Schema,
    pub actions: BTreeMap<String, ProofActions>,
    pub gates: BTreeMap<String, ProofGatePolicy>,
}
impl ProofWorldPolicy {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        decode_document(bytes)
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(POLICY_TAG, self)
    }
    fn validate(&self) -> Result<(), PreviewError> {
        self.schema.validate()?;
        if !self.schema.gates.is_empty() || self.actions.keys().ne(self.schema.relations.keys()) {
            return Err(PreviewError::InvalidSchema);
        }
        for (name, gate) in &self.gates {
            if name != &gate.name {
                return Err(PreviewError::InvalidSchema);
            }
            gate.validate(&self.schema)?;
            if self
                .actions
                .get(&gate.trigger_relation)
                .is_none_or(|a| a.remove != RemovePolicy::RequireProof)
            {
                return Err(PreviewError::InvalidSchema);
            }
        }
        for (rel, action) in &self.actions {
            if action.remove == RemovePolicy::RequireProof
                && !self
                    .gates
                    .values()
                    .any(|g| g.trigger_relation == *rel && g.role == ProofGateRole::Authorization)
            {
                return Err(PreviewError::InvalidSchema);
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProofTransitionRecord {
    format: String,
    request: TransitionRequest,
    reports: Vec<ProofGateReport>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofPublicationReceipt {
    pub parent: Base,
    pub child: Base,
    #[serde(with = "digest_json")]
    pub request_digest: Digest,
    #[serde(with = "digest_json")]
    pub record_digest: Digest,
    #[serde(with = "digest_json")]
    pub result_digest: Digest,
    pub request_key: String,
    /// Delivery status for this call. Verification authenticates the edge fields.
    pub is_idempotent_replay: bool,
}
impl ProofPublicationReceipt {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        decode_document(bytes)
    }
}
/// Private constructor; this handle certifies the retained edge replay only.
#[derive(Clone, Debug)]
pub struct VerifiedProofPublication {
    receipt: ProofPublicationReceipt,
}
impl VerifiedProofPublication {
    pub fn receipt(&self) -> &ProofPublicationReceipt {
        &self.receipt
    }
}

/// Pin a distinct policy envelope in a new managed world.
pub fn init(root: &Path, world_id: &str, policy: &ProofWorldPolicy) -> Result<Base, PreviewError> {
    policy.validate()?;
    if world_id.is_empty() || world_id.len() > MAX_REQUEST_KEY {
        return Err(PreviewError::InvalidSchema);
    }
    let bytes = encode_document(policy)?;
    let relations = policy
        .schema
        .relations
        .iter()
        .map(|(name, relation)| {
            RelationDecl::new(
                name,
                vec![relation.key_field.clone()],
                relation.value_fields().into_iter().cloned().collect(),
                Vec::new(),
            )
        })
        .collect();
    let manifest = WorldManifest::new(world_id, "genesis", policy.digest()?, relations);
    WorldSession::create_proof_transition(root, manifest, &bytes)?;
    head_base(&WorldSession::open_transition_for_views(root)?)
}
pub(in crate::world) fn load_policy(
    world: &WorldSession,
) -> Result<ProofWorldPolicy, PreviewError> {
    let bytes = read_document(&world.paths.transition_proof_policy_file())?;
    let policy: ProofWorldPolicy = decode_document(&bytes)?;
    if encode_document(&policy)? != bytes || policy.digest()? != world.manifest().program_digest {
        return Err(PreviewError::IncompleteCatalogue);
    }
    policy.validate()?;
    Ok(policy)
}
fn spend(budget: &mut Budget, cost: usize) -> Result<(), PreviewError> {
    budget.max_steps = budget
        .max_steps
        .checked_sub(cost)
        .ok_or(PreviewError::BudgetExceeded)?;
    if budget.max_depth == 0 {
        return Err(PreviewError::BudgetExceeded);
    }
    Ok(())
}
fn snapshot(
    world: &WorldSession,
    base: Base,
    policy: &ProofWorldPolicy,
) -> Result<crate::world::WorldSnapshot, PreviewError> {
    pinned_snapshot_with_program(world, base, &policy.schema, policy.digest()?)
}

/// Independently check the two inclusions of complement + right, and derive
/// the exact net delta from the before/result maps (not a proposed batch).
fn check_delta(
    schema: &Schema,
    rule: &Rule,
    before: &Rows,
    after: &Rows,
) -> Result<Vec<WorldBatchOp>, PreviewError> {
    validate_rule(schema, rule)?;
    schema
        .validate_rows(before)
        .map_err(PreviewError::InvalidSnapshot)?;
    schema
        .validate_rows(after)
        .map_err(PreviewError::InvalidSnapshot)?;
    if rule
        .left
        .iter()
        .any(|(id, fields)| before.get(id) != Some(fields))
        || rule
            .right
            .keys()
            .any(|id| before.contains_key(id) && !rule.interface.contains_key(id))
    {
        return Err(PreviewError::InvalidRecord);
    }
    let complement: Rows = before
        .iter()
        .filter(|(id, _)| !rule.left.contains_key(*id) || rule.interface.contains_key(*id))
        .map(|(id, fields)| (id.clone(), fields.clone()))
        .collect();
    schema
        .validate_rows(&complement)
        .map_err(PreviewError::Blocked)?;
    let added = rule
        .right
        .len()
        .checked_sub(rule.interface.len())
        .ok_or(PreviewError::InvalidRecord)?;
    if after.len() != complement.len().saturating_add(added)
        || complement
            .iter()
            .chain(&rule.right)
            .any(|(id, fields)| after.get(id) != Some(fields))
    {
        return Err(PreviewError::ResultMismatch);
    }
    // This first profile has no same-key updates.
    if before
        .iter()
        .any(|(id, fields)| after.get(id).is_some_and(|other| other != fields))
    {
        return Err(PreviewError::InvalidRecord);
    }
    let mut ops = BTreeMap::new();
    for id in before.keys().filter(|id| !after.contains_key(*id)) {
        ops.insert(
            id,
            WorldBatchOp::Remove {
                relation: id.relation.clone(),
                key: WorldKey::from_str(&id.key),
            },
        );
    }
    for (id, fields) in after.iter().filter(|(id, _)| !before.contains_key(*id)) {
        ops.insert(
            id,
            WorldBatchOp::Upsert {
                relation: id.relation.clone(),
                key: WorldKey::from_str(&id.key),
                tuple: record(id, fields, &schema.relations[&id.relation]).to_tuple(),
            },
        );
    }
    if ops.is_empty() {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(ops.into_values().collect())
}
fn stage(
    world: &WorldSession,
    policy: &ProofWorldPolicy,
    request: &TransitionRequest,
    budget: &mut Budget,
) -> Result<(Rows, Rows, Vec<WorldBatchOp>), PreviewError> {
    let snap = snapshot(world, request.base, policy)?;
    spend(
        budget,
        proof_gate::stage_cost(&snap, &policy.schema, &request.rule),
    )?;
    let staged = stage_snapshot(&snap, &policy.schema, &request.rule)?;
    if result_digest(&staged.after, &policy.schema) != request.expected_result_digest {
        return Err(PreviewError::ResultMismatch);
    }
    let ops = check_delta(&policy.schema, &request.rule, &staged.before, &staged.after)?;
    if staged.operations != ops {
        return Err(PreviewError::InvalidRecord);
    }
    Ok((staged.before, staged.after, ops))
}
fn required<'a>(
    policy: &'a ProofWorldPolicy,
    before: &'a Rows,
    after: &Rows,
    budget: &mut Budget,
) -> Result<Vec<(&'a ProofGatePolicy, &'a RowId)>, PreviewError> {
    let mut by_relation: BTreeMap<&str, Vec<&ProofGatePolicy>> = BTreeMap::new();
    for gate in policy.gates.values() {
        spend(budget, 1)?;
        by_relation
            .entry(&gate.trigger_relation)
            .or_default()
            .push(gate);
    }
    let mut out = Vec::new();
    // Every retained report carries at least one 64-byte hex digest. Refuse
    // before allocating a fanout that cannot fit a replayable record.
    let max_reports = super::MAX_KB_JSON_BYTES / 64;
    for id in before.keys() {
        spend(budget, 1)?;
        if after.contains_key(id) {
            continue;
        }
        match policy.actions[&id.relation].remove {
            RemovePolicy::Deny => {
                return Err(PreviewError::PolicyDenied {
                    subject: id.clone(),
                    change: "remove",
                })
            }
            RemovePolicy::Permit => {}
            RemovePolicy::RequireProof => {
                for gate in by_relation.get(id.relation.as_str()).into_iter().flatten() {
                    spend(budget, 1)?;
                    if out.len() >= max_reports {
                        return Err(PreviewError::BudgetExceeded);
                    }
                    out.push((*gate, id));
                }
            }
        }
    }
    for id in after.keys() {
        spend(budget, 1)?;
        if !before.contains_key(id) && !policy.actions[&id.relation].add {
            return Err(PreviewError::PolicyDenied {
                subject: id.clone(),
                change: "add",
            });
        }
    }
    out.sort_by(|(a, x), (b, y)| a.name.cmp(&b.name).then_with(|| x.cmp(y)));
    Ok(out)
}

// Replay discovers requirements gate-first from the independently checked
// before/result difference. It does not trust the producer's relation index or
// a supplied report's name, role, or subject.
fn required_replay<'a>(
    policy: &'a ProofWorldPolicy,
    before: &'a Rows,
    after: &Rows,
    budget: &mut Budget,
) -> Result<Vec<(&'a ProofGatePolicy, &'a RowId)>, PreviewError> {
    for id in before.keys() {
        spend(budget, 1)?;
        if !after.contains_key(id) && policy.actions[&id.relation].remove == RemovePolicy::Deny {
            return Err(PreviewError::PolicyDenied {
                subject: id.clone(),
                change: "remove",
            });
        }
    }
    for id in after.keys() {
        spend(budget, 1)?;
        if !before.contains_key(id) && !policy.actions[&id.relation].add {
            return Err(PreviewError::PolicyDenied {
                subject: id.clone(),
                change: "add",
            });
        }
    }
    let mut out = Vec::new();
    let max_reports = super::MAX_KB_JSON_BYTES / 64;
    for gate in policy.gates.values() {
        spend(budget, 1)?;
        for id in before.keys() {
            spend(budget, 1)?;
            if id.relation == gate.trigger_relation && !after.contains_key(id) {
                if policy.actions[&id.relation].remove != RemovePolicy::RequireProof {
                    return Err(PreviewError::InvalidSchema);
                }
                if out.len() >= max_reports {
                    return Err(PreviewError::BudgetExceeded);
                }
                out.push((gate, id));
            }
        }
    }
    Ok(out)
}
fn reports(
    policy: &ProofWorldPolicy,
    request: &TransitionRequest,
    before: &Rows,
    after: &Rows,
    budget: &mut Budget,
    proposed: Option<&[ProofGateReport]>,
) -> Result<Vec<ProofGateReport>, PreviewError> {
    let required = if proposed.is_some() {
        required_replay(policy, before, after, budget)?
    } else {
        required(policy, before, after, budget)?
    };
    if proposed.is_some_and(|p| p.len() != required.len()) {
        return Err(PreviewError::InvalidRecord);
    }
    let schema_digest = policy.schema.digest()?;
    let rule_digest = document_digest("brix.world.transition.rule@1", &request.rule)?;
    let binding = StagedGateBinding {
        base: request.base,
        schema_digest,
        rule_digest,
        result_digest: request.expected_result_digest,
        publication_request: Some(request.digest()?),
        before,
        after,
    };
    let mut out = Vec::new();
    let mut report_bytes = 0usize;
    for (i, (gate, subject)) in required.iter().enumerate() {
        let report = binding.check(gate, subject, budget, proposed.map(|p| &p[i]))?;
        if report.proof.polarity != ProofGatePolarity::Holds {
            return Err(PreviewError::ProofViolated {
                gate: gate.name.clone(),
                subject: (*subject).clone(),
            });
        }
        let len = encode_document(&report)?.len();
        report_bytes = report_bytes
            .checked_add(len)
            .ok_or(PreviewError::BudgetExceeded)?;
        if report_bytes > super::MAX_KB_JSON_BYTES {
            return Err(PreviewError::BudgetExceeded);
        }
        spend(budget, len)?;
        out.push(report);
    }
    Ok(out)
}
fn strict_record(bytes: &[u8]) -> Result<ProofTransitionRecord, PreviewError> {
    let record: ProofTransitionRecord = decode_document(bytes)?;
    if record.format != RECORD_FORMAT || encode_document(&record)? != bytes {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(record)
}
fn retained_record(
    world: &WorldSession,
    revision: &WorldRevision,
) -> Result<(ProofTransitionRecord, Digest), PreviewError> {
    let digest = revision
        .transition_digest
        .ok_or(PreviewError::InvalidRecord)?;
    let bytes = read_document(&record_path(world, revision.seq))?;
    if transition_record_digest(&bytes) != digest {
        return Err(PreviewError::InvalidRecord);
    }
    Ok((strict_record(&bytes)?, digest))
}
fn changed_keys(operations: &[WorldBatchOp]) -> BTreeMap<String, Vec<WorldKey>> {
    let mut changed = BTreeMap::<String, Vec<WorldKey>>::new();
    for op in operations {
        changed
            .entry(op.relation().into())
            .or_default()
            .push(op.key().clone());
    }
    changed
}

/// Construct an exact one-step request at a pinned parent without publishing.
pub fn preview(
    root: &Path,
    base: Base,
    rule: &Rule,
    request_key: &str,
    mut budget: Budget,
) -> Result<TransitionRequest, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_policy(&world)?;
    let snap = snapshot(&world, base, &policy)?;
    spend(
        &mut budget,
        proof_gate::stage_cost(&snap, &policy.schema, rule),
    )?;
    let staged = stage_snapshot(&snap, &policy.schema, rule)?;
    let ops = check_delta(&policy.schema, rule, &staged.before, &staged.after)?;
    if ops != staged.operations {
        return Err(PreviewError::InvalidRecord);
    }
    TransitionRequest::new(
        base,
        rule.clone(),
        request_key,
        result_digest(&staged.after, &policy.schema),
    )
}

/// Independently replay both actual endpoint maps, scope, complete reports,
/// journal intent, and exact canonical net batch before accepting an edge.
fn verify_committed(
    world: &WorldSession,
    policy: &ProofWorldPolicy,
    expected: &ProofPublicationReceipt,
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    if expected.parent.manifest_digest != world.manifest().digest()
        || expected.child.manifest_digest != expected.parent.manifest_digest
    {
        return Err(PreviewError::PinMismatch);
    }
    let child = snapshot(world, expected.child, policy)?;
    let revision = &child.revision;
    let (record, record_digest) = retained_record(world, revision)?;
    spend(budget, encode_document(&record)?.len())?;
    TransitionRequest::new(
        record.request.base,
        record.request.rule.clone(),
        &record.request.request_key,
        record.request.expected_result_digest,
    )?;
    if record_digest != expected.record_digest
        || record.request.digest()? != expected.request_digest
        || record.request.base != expected.parent
        || record.request.request_key != expected.request_key
        || record.request.expected_result_digest != expected.result_digest
    {
        return Err(PreviewError::InvalidRecord);
    }
    if expected.parent.revision_seq.checked_add(1) != Some(expected.child.revision_seq)
        || revision.expected_base_revision != expected.parent.revision_seq
        || revision.previous_revision_digest != Some(expected.parent.revision_digest)
        || revision.idempotency_key != expected.request_key
    {
        return Err(PreviewError::InvalidRecord);
    }
    let journal = world
        .transition_lookup(&expected.request_key)?
        .ok_or(PreviewError::InvalidRecord)?;
    if journal.seq != revision.seq || journal.revision_digest != revision.revision_digest {
        return Err(PreviewError::InvalidRecord);
    }
    let parent = snapshot(world, expected.parent, policy)?;
    spend(
        budget,
        proof_gate::stage_cost(&parent, &policy.schema, &record.request.rule),
    )?;
    spend(
        budget,
        proof_gate::stage_cost(&child, &policy.schema, &record.request.rule),
    )?;
    let before = scan(&parent, &policy.schema)?;
    let after = scan(&child, &policy.schema)?;
    let ops = check_delta(&policy.schema, &record.request.rule, &before, &after)?;
    if result_digest(&after, &policy.schema) != expected.result_digest {
        return Err(PreviewError::ResultMismatch);
    }
    let checked = reports(
        policy,
        &record.request,
        &before,
        &after,
        budget,
        Some(&record.reports),
    )?;
    if checked != record.reports {
        return Err(PreviewError::InvalidRecord);
    }
    let changed = changed_keys(&ops);
    let batch = WorldBatch::new(expected.parent.revision_seq, &expected.request_key, ops);
    if revision.batch_digest != Some(batch.digest()) || revision.changed_keys != changed {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(())
}

/// Check and publish one concrete effective DPO step under the held writer lock.
pub fn apply(
    root: &Path,
    request: &TransitionRequest,
    budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    WorldSession::with_transition_writer(root, |world| apply_locked(world, request, budget))
}

/// Caller must hold the managed-world writer lock. Kept private so only the
/// checked path can mint a transition token.
fn apply_locked(
    world: &mut WorldSession,
    request: &TransitionRequest,
    mut budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    let request = TransitionRequest::new(
        request.base,
        request.rule.clone(),
        &request.request_key,
        request.expected_result_digest,
    )?;
    let request_digest = request.digest()?;

    let policy = load_policy(world)?;
    if let Some(revision) = world.transition_lookup(&request.request_key)? {
        let (retained, record_digest) = retained_record(world, &revision)?;
        if retained.request.digest()? != request_digest {
            return Err(WorldError::IdempotencyConflict {
                key: request.request_key.clone(),
                reason: "idempotency key reused with different transition intent".into(),
            }
            .into());
        }
        let receipt = ProofPublicationReceipt {
            parent: request.base,
            child: Base {
                manifest_digest: world.manifest().digest(),
                revision_seq: revision.seq,
                revision_digest: revision.revision_digest,
            },
            request_digest,
            record_digest,
            result_digest: request.expected_result_digest,
            request_key: request.request_key.clone(),
            is_idempotent_replay: true,
        };
        verify_committed(world, &policy, &receipt, &mut budget)?;
        // A prior publish may have renamed HEAD but failed to fsync its
        // directory. Complete that durability boundary before acknowledging
        // an exact journal retry.
        if std::fs::File::open(&world.root)
            .and_then(|dir| dir.sync_all())
            .is_err()
        {
            return Err(PreviewError::DeliveryIndeterminate {
                base: Box::new(request.base),
                request_key: request.request_key.clone(),
                request_digest,
            });
        }
        return Ok(receipt);
    }
    let current = head_base(world)?;
    if current.revision_seq != request.base.revision_seq {
        return Err(WorldError::StaleBaseRevision {
            expected: request.base.revision_seq,
            current: current.revision_seq,
        }
        .into());
    }
    if current != request.base {
        return Err(PreviewError::PinMismatch);
    }
    let (before, after, ops) = stage(world, &policy, &request, &mut budget)?;
    // Reserve the independent child-scan cost that retained-edge verification
    // will need, so a successful fresh apply has enough replay allowance.
    spend(
        &mut budget,
        proof_gate::stage_cost_for_rows(after.len(), &policy.schema, &request.rule),
    )?;
    let generated = reports(&policy, &request, &before, &after, &mut budget, None)?;
    let record = ProofTransitionRecord {
        format: RECORD_FORMAT.into(),
        request: request.clone(),
        reports: generated,
    };
    let bytes = encode_document(&record)?;
    let decoded = strict_record(&bytes)?;
    // Separate structural and report replay on the staged maps before minting
    // the checked token. Every mandatory report must be present in exact order.
    spend(
        &mut budget,
        before
            .len()
            .saturating_add(after.len())
            .saturating_add(bytes.len()),
    )?;
    let replay_ops = check_delta(&policy.schema, &decoded.request.rule, &before, &after)?;
    if ops != replay_ops
        || result_digest(&after, &policy.schema) != decoded.request.expected_result_digest
    {
        return Err(PreviewError::InvalidRecord);
    }
    let checked = reports(
        &policy,
        &decoded.request,
        &before,
        &after,
        &mut budget,
        Some(&decoded.reports),
    )?;
    if checked != decoded.reports {
        return Err(PreviewError::InvalidRecord);
    }
    let record_digest = transition_record_digest(&bytes);
    let batch = WorldBatch::new(request.base.revision_seq, &request.request_key, ops);
    let token = CheckedTransition::new(current.revision_seq, current.revision_digest, batch, bytes);
    let applied = match world.publish_checked_transition(token) {
        Ok(v) => v,
        Err(WorldError::Io(_) | WorldError::InjectedCrash(_) | WorldError::State(_)) => {
            return Err(PreviewError::DeliveryIndeterminate {
                base: Box::new(request.base),
                request_key: request.request_key.clone(),
                request_digest,
            })
        }
        Err(e) => return Err(e.into()),
    };
    Ok(ProofPublicationReceipt {
        parent: request.base,
        child: Base {
            manifest_digest: world.manifest().digest(),
            revision_seq: applied.revision_seq,
            revision_digest: applied.revision_digest,
        },
        request_digest,
        record_digest,
        result_digest: request.expected_result_digest,
        request_key: request.request_key.clone(),
        is_idempotent_replay: false,
    })
}
/// Verify a retained receipt against its actual historical edge and full policy.
pub fn verify(
    root: &Path,
    expected: &ProofPublicationReceipt,
    mut budget: Budget,
) -> Result<VerifiedProofPublication, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    match load_any(&world)? {
        AnyPolicy::V1(policy) => verify_committed(&world, &policy, expected, &mut budget)?,
        AnyPolicy::V2(policy) => v2::verify_committed(&world, &policy, expected, &mut budget)?,
    }
    Ok(VerifiedProofPublication {
        receipt: expected.clone(),
    })
}

#[cfg(test)]
mod report_tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> (ProofWorldPolicy, TransitionRequest, Rows, Rows) {
        let schema:Schema=serde_json::from_value(json!({"relations":{"motif":{"key_field":"id","attributes":{},"arrows":{}},"use":{"key_field":"id","attributes":{},"arrows":{"motif":"motif"}}},"equations":[]})).unwrap();
        let gate = |name: &str| ProofGatePolicy {
            name: name.into(),
            trigger_relation: "motif".into(),
            role: ProofGateRole::Authorization,
            incoming_relation: "use".into(),
            incoming_arrow: "motif".into(),
        };
        let policy = ProofWorldPolicy {
            schema,
            actions: BTreeMap::from([
                (
                    "motif".into(),
                    ProofActions {
                        add: true,
                        remove: RemovePolicy::RequireProof,
                    },
                ),
                (
                    "use".into(),
                    ProofActions {
                        add: true,
                        remove: RemovePolicy::Permit,
                    },
                ),
            ]),
            gates: BTreeMap::from([
                ("first".into(), gate("first")),
                ("second".into(), gate("second")),
            ]),
        };
        policy.validate().unwrap();
        let subject = RowId {
            relation: "motif".into(),
            key: "m".into(),
        };
        let before = Rows::from([(subject, BTreeMap::new())]);
        let after = Rows::new();
        let d = Digest::from_bytes([1; 32]);
        let base = Base {
            manifest_digest: d,
            revision_seq: 1,
            revision_digest: d,
        };
        let rule = Rule {
            left: before.clone(),
            interface: Rows::new(),
            right: Rows::new(),
        };
        let request =
            TransitionRequest::new(base, rule, "key", result_digest(&after, &policy.schema))
                .unwrap();
        (policy, request, before, after)
    }
    fn budget() -> Budget {
        Budget::new(1_000_000, 256)
    }
    #[test]
    fn rejects_missing_duplicate_reordered_and_transplanted_reports_without_hash_fence() {
        let (policy, request, before, after) = fixture();
        let original = reports(&policy, &request, &before, &after, &mut budget(), None).unwrap();
        assert_eq!(original.len(), 2);
        assert!(reports(
            &policy,
            &request,
            &before,
            &after,
            &mut budget(),
            Some(&original)
        )
        .is_ok());
        assert!(reports(
            &policy,
            &request,
            &before,
            &after,
            &mut budget(),
            Some(&original[1..])
        )
        .is_err());
        let mut duplicate = original.clone();
        duplicate[1] = duplicate[0].clone();
        assert!(reports(
            &policy,
            &request,
            &before,
            &after,
            &mut budget(),
            Some(&duplicate)
        )
        .is_err());
        let mut reversed = original.clone();
        reversed.reverse();
        assert!(reports(
            &policy,
            &request,
            &before,
            &after,
            &mut budget(),
            Some(&reversed)
        )
        .is_err());
        let other = TransitionRequest::new(
            request.base,
            request.rule.clone(),
            "other",
            request.expected_result_digest,
        )
        .unwrap();
        assert!(reports(
            &policy,
            &other,
            &before,
            &after,
            &mut budget(),
            Some(&original)
        )
        .is_err());
    }
}
