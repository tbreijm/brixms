pub mod proof;

use super::{
    gate, pinned_snapshot, plan, record, require_ungated_legacy_schema,
    require_unmanaged_legacy_world, result_digest, scan, validate_rule, Base, GateReport, Preview,
    PreviewError, Rule, Schema,
};
use crate::strict_json::{parse_document, MAX_KB_JSON_BYTES};
use crate::world::session::transition_record_digest;
use crate::world::{RelationDecl, RevisionReceipt, WorldBatch, WorldBatchOp, WorldError, WorldKey};
use crate::world::{WorldManifest, WorldSession};
use brix_canon::{CanonWriter, Digest, Domain};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

const REQUEST_TAG: &str = "brix.world.transition.request@1";
const MAX_REQUEST_KEY: usize = 256;

/// The exact intent that apply checks and binds into the published revision.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionRequest {
    pub base: Base,
    pub request_key: String,
    #[serde(with = "digest_json")]
    pub expected_result_digest: Digest,
    pub rule: Rule,
}

impl TransitionRequest {
    pub fn new(
        base: Base,
        rule: Rule,
        request_key: &str,
        expected_result_digest: Digest,
    ) -> Result<Self, PreviewError> {
        if request_key.is_empty() || request_key.len() > MAX_REQUEST_KEY {
            return Err(PreviewError::InvalidRequestKey);
        }
        let request = Self {
            base,
            request_key: request_key.to_owned(),
            expected_result_digest,
            rule,
        };
        request.digest()?;
        Ok(request)
    }

    pub fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(REQUEST_TAG, self)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        decode_document(bytes)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TransitionRecord {
    request: TransitionRequest,
    gate_reports: Vec<GateReport>,
}

/// Unforgeable proof that a transition passed every check in [`apply`]: the
/// parent it was planned against, the canonical batch, and the exact retained
/// record bytes with their digest. Fields are private and the only
/// constructor lives in this module, so the managed writer cannot be handed a
/// caller-built batch plus a digest of arbitrary bytes.
#[must_use]
pub(in crate::world) struct CheckedTransition {
    parent_seq: u64,
    parent_digest: Digest,
    batch: WorldBatch,
    record_bytes: Vec<u8>,
    record_digest: Digest,
}

pub(in crate::world) struct CheckedParts {
    pub parent_seq: u64,
    pub parent_digest: Digest,
    pub batch: WorldBatch,
    pub record_bytes: Vec<u8>,
    pub record_digest: Digest,
}

impl CheckedTransition {
    fn new(
        parent_seq: u64,
        parent_digest: Digest,
        batch: WorldBatch,
        record_bytes: Vec<u8>,
    ) -> Self {
        let record_digest = transition_record_digest(&record_bytes);
        Self {
            parent_seq,
            parent_digest,
            batch,
            record_bytes,
            record_digest,
        }
    }

    pub(in crate::world) fn into_parts(self) -> CheckedParts {
        CheckedParts {
            parent_seq: self.parent_seq,
            parent_digest: self.parent_digest,
            batch: self.batch,
            record_bytes: self.record_bytes,
            record_digest: self.record_digest,
        }
    }

    /// Test-only constructor, confined to this module's family: the managed
    /// writer's crash-point tests must drive a session they configured
    /// themselves, which the public `apply` path (it opens its own writer)
    /// cannot do. Not compiled outside `cfg(test)`.
    #[cfg(test)]
    pub(in crate::world) fn for_managed_tests(
        parent_seq: u64,
        parent_digest: Digest,
        batch: WorldBatch,
        record_bytes: &[u8],
    ) -> Self {
        Self::new(parent_seq, parent_digest, batch, record_bytes.to_vec())
    }
}

/// Initialize an empty, managed world. Its first populated revision is itself
/// a checked transition with an empty left fragment and interface.
pub fn init(root: &Path, world_id: &str, schema: &Schema) -> Result<Base, PreviewError> {
    schema.validate()?;
    require_ungated_legacy_schema(schema)?;
    init_validated(root, world_id, schema)
}

fn init_validated(root: &Path, world_id: &str, schema: &Schema) -> Result<Base, PreviewError> {
    if world_id.is_empty() || world_id.len() > MAX_REQUEST_KEY {
        return Err(PreviewError::InvalidSchema);
    }
    let relations = schema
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
    let manifest = WorldManifest::new(world_id, "genesis", schema.digest()?, relations);
    WorldSession::create_transition(root, manifest)?;
    current_base(root)
}

pub fn current_base(root: &Path) -> Result<Base, PreviewError> {
    head_base(&WorldSession::open_transition_for_views(root)?)
}

fn head_base(world: &WorldSession) -> Result<Base, PreviewError> {
    Ok(Base {
        manifest_digest: world.manifest().digest(),
        revision_seq: world.current_revision(),
        revision_digest: world
            .current_revision_digest()
            .ok_or(PreviewError::PinMismatch)?,
    })
}

pub fn apply(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    request_key: &str,
    expected_result_digest: Digest,
) -> Result<RevisionReceipt, PreviewError> {
    schema.validate()?;
    require_ungated_legacy_schema(schema)?;
    apply_validated(
        root,
        base,
        schema,
        rule,
        request_key,
        expected_result_digest,
    )
}

fn apply_validated(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    request_key: &str,
    expected_result_digest: Digest,
) -> Result<RevisionReceipt, PreviewError> {
    let request = TransitionRequest::new(base, rule.clone(), request_key, expected_result_digest)?;

    WorldSession::with_transition_writer(root, |world| {
        require_unmanaged_legacy_world(world)?;
        if schema.digest()? != world.manifest().program_digest {
            return Err(PreviewError::IncompleteCatalogue);
        }
        if let Some(revision) = world.transition_lookup(request_key)? {
            let committed = load_record(world, &revision)?;
            if committed.request.digest()? != request.digest()? {
                return Err(WorldError::IdempotencyConflict {
                    key: request_key.to_owned(),
                    reason: "idempotency key reused with different transition intent".into(),
                }
                .into());
            }
            verify_committed(world, schema, revision.seq, revision.revision_digest)?;
            return Ok(RevisionReceipt {
                revision_seq: revision.seq,
                revision_digest: revision.revision_digest,
                idempotency_key: request_key.into(),
                is_idempotent_replay: true,
                changed_keys_count: 0,
                objects_written: 0,
            });
        }
        let current = head_base(world)?;
        if base.revision_seq != current.revision_seq {
            return Err(WorldError::StaleBaseRevision {
                expected: base.revision_seq,
                current: current.revision_seq,
            }
            .into());
        }
        if base != current {
            return Err(PreviewError::PinMismatch);
        }
        let (operations, gate_reports) = match plan(world, base, schema, rule)? {
            Preview::Blocked(violation) => return Err(PreviewError::Blocked(Box::new(violation))),
            Preview::Ready {
                result_digest,
                operations,
                gate_reports,
                ..
            } => {
                if result_digest != expected_result_digest {
                    return Err(PreviewError::ResultMismatch);
                }
                (operations, gate_reports)
            }
        };
        let bytes = encode_document(&TransitionRecord {
            request,
            gate_reports,
        })?;
        let batch = WorldBatch::new(base.revision_seq, request_key, operations);
        let checked =
            CheckedTransition::new(current.revision_seq, current.revision_digest, batch, bytes);
        Ok(world.publish_checked_transition(checked)?)
    })
}

/// Verify a retained transition using a caller-supplied published revision digest.
/// Result construction and the delta are recomputed by set difference and row
/// comparison independently of the planner's mutation loop.
pub fn verify(
    root: &Path,
    schema: &Schema,
    revision_seq: u64,
    expected_revision_digest: Digest,
) -> Result<Digest, PreviewError> {
    schema.validate()?;
    require_ungated_legacy_schema(schema)?;
    verify_validated(root, schema, revision_seq, expected_revision_digest)
}

fn verify_validated(
    root: &Path,
    schema: &Schema,
    revision_seq: u64,
    expected_revision_digest: Digest,
) -> Result<Digest, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    verify_committed(&world, schema, revision_seq, expected_revision_digest)
}

fn verify_committed(
    world: &WorldSession,
    schema: &Schema,
    revision_seq: u64,
    expected_revision_digest: Digest,
) -> Result<Digest, PreviewError> {
    schema.validate()?;
    require_unmanaged_legacy_world(world)?;
    let successor = Base {
        manifest_digest: world.manifest().digest(),
        revision_seq,
        revision_digest: expected_revision_digest,
    };
    let child = pinned_snapshot(world, successor, schema)?;
    let revision = &child.revision;
    let TransitionRecord {
        request,
        gate_reports,
    } = load_record(world, revision)?;
    if request.base.revision_seq.checked_add(1) != Some(revision_seq)
        || revision.expected_base_revision != request.base.revision_seq
        || revision.previous_revision_digest != Some(request.base.revision_digest)
        || revision.idempotency_key != request.request_key
    {
        return Err(PreviewError::InvalidRecord);
    }
    validate_rule(schema, &request.rule)?;
    let parent = pinned_snapshot(world, request.base, schema)?;
    let before = scan(&parent, schema)?;
    schema
        .validate_rows(&before)
        .map_err(PreviewError::InvalidSnapshot)?;

    let Rule {
        left,
        interface,
        right,
    } = &request.rule;
    if left
        .iter()
        .any(|(id, fields)| before.get(id) != Some(fields))
        || right
            .keys()
            .any(|id| before.contains_key(id) && !interface.contains_key(id))
    {
        return Err(PreviewError::InvalidRecord);
    }
    let complement = before
        .iter()
        .filter(|(id, _)| !left.contains_key(*id) || interface.contains_key(*id))
        .map(|(id, fields)| (id.clone(), fields.clone()))
        .collect();
    schema
        .validate_rows(&complement)
        .map_err(PreviewError::Blocked)?;

    let after = scan(&child, schema)?;
    schema
        .validate_rows(&after)
        .map_err(PreviewError::InvalidSnapshot)?;
    // The verified complement and R intersect on K. Check both inclusions
    // and cardinality to exclude unrecorded rows in the published result.
    let added = right.len() - interface.len();
    if after.len() != complement.len() + added
        || complement
            .iter()
            .chain(right)
            .any(|(id, fields)| after.get(id) != Some(fields))
    {
        return Err(PreviewError::ResultMismatch);
    }
    let digest = result_digest(&after, schema);
    if digest != request.expected_result_digest {
        return Err(PreviewError::ResultMismatch);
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
    let replayed = gate::check(schema, &before, &after)?;
    if replayed != gate_reports {
        return Err(PreviewError::InvalidRecord);
    }
    let operations: Vec<_> = ops.into_values().collect();
    let mut changed_keys = BTreeMap::<_, Vec<_>>::new();
    for op in &operations {
        changed_keys
            .entry(op.relation().to_owned())
            .or_default()
            .push(op.key().clone());
    }
    let batch = WorldBatch::new(request.base.revision_seq, request.request_key, operations);
    if revision.batch_digest != Some(batch.digest()) || revision.changed_keys != changed_keys {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(digest)
}

fn load_record(
    world: &WorldSession,
    revision: &crate::world::WorldRevision,
) -> Result<TransitionRecord, PreviewError> {
    let digest = revision
        .transition_digest
        .ok_or(PreviewError::InvalidRecord)?;
    let bytes = read_document(&record_path(world, revision.seq))?;
    if transition_record_digest(&bytes) != digest {
        return Err(PreviewError::InvalidRecord);
    }
    decode_document(&bytes)
}

fn record_path(world: &WorldSession, revision_seq: u64) -> PathBuf {
    world
        .paths
        .revisions_dir()
        .join(format!("{revision_seq}.transition"))
}

fn read_document(path: &Path) -> Result<Vec<u8>, PreviewError> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(WorldError::from)?
        .take(MAX_KB_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(WorldError::from)?;
    if bytes.len() > MAX_KB_JSON_BYTES {
        return Err(PreviewError::BudgetExceeded);
    }
    Ok(bytes)
}

pub(super) fn decode_document<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> Result<T, PreviewError> {
    parse_document(bytes).map_err(|error| PreviewError::Document(error.to_string()))?;
    serde_json::from_slice(bytes).map_err(|error| PreviewError::Document(error.to_string()))
}

fn encode_document(value: &impl Serialize) -> Result<Vec<u8>, PreviewError> {
    let bytes =
        serde_json::to_vec(value).map_err(|error| PreviewError::Document(error.to_string()))?;
    if bytes.len() > MAX_KB_JSON_BYTES {
        return Err(PreviewError::BudgetExceeded);
    }
    Ok(bytes)
}

pub(super) fn document_digest(tag: &str, value: &impl Serialize) -> Result<Digest, PreviewError> {
    Ok(digest_bytes(tag, &encode_document(value)?))
}

fn digest_bytes(tag: &str, bytes: &[u8]) -> Digest {
    let mut writer = CanonWriter::new();
    writer.write_tag(tag);
    writer.write_bytes(bytes);
    writer.digest(Domain::Value)
}

pub(super) mod digest_json {
    use brix_canon::Digest;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(digest: &Digest, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&digest.to_hex())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Digest, D::Error> {
        let hex = String::deserialize(deserializer)?;
        if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(serde::de::Error::custom("expected a 64-digit hex digest"));
        }
        let bytes = crate::world::WorldKey::from_hex(&hex).map_err(serde::de::Error::custom)?;
        let digest = <[u8; 32]>::try_from(bytes.0)
            .map_err(|_| serde::de::Error::custom("expected a 32-byte digest"))?;
        Ok(Digest::from_bytes(digest))
    }
}

// The historical decision-gate fixtures exercise the pre-Beta record codec,
// gate evaluation, and tamper detection. Only tests can construct a gated
// fixture. Public admission rejects these documents before opening a writer.
#[cfg(test)]
mod historical;
