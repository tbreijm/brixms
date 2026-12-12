//! Managed storage-only sessions and their authenticated publication metadata.

use super::*;
use crate::world::transition_preview::CheckedTransition;

pub(super) fn read_managed_json(path: &Path) -> Result<serde_json::Value, WorldError> {
    use crate::strict_json::{parse_document, MAX_KB_JSON_BYTES};
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((MAX_KB_JSON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    parse_document(&bytes).map_err(|error| WorldError::Json(error.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|error| WorldError::Json(error.to_string()))
}

pub(super) fn check_managed_metadata_size(bytes: &[u8]) -> Result<(), WorldError> {
    if bytes.len() > crate::strict_json::MAX_KB_JSON_BYTES {
        return Err(WorldError::BudgetExhausted);
    }
    Ok(())
}

pub(in crate::world) fn transition_record_digest(bytes: &[u8]) -> Digest {
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.world.transition.record@1");
    writer.write_bytes(bytes);
    writer.digest(Domain::Value)
}

pub(super) fn require_transition_record(
    paths: &WorldPaths,
    seq: u64,
    digest: Digest,
) -> Result<(), WorldError> {
    let path = paths.revisions_dir().join(format!("{seq}.transition"));
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((crate::strict_json::MAX_KB_JSON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    check_managed_metadata_size(&bytes)?;
    if transition_record_digest(&bytes) != digest {
        return Err(WorldError::InvalidSchema(
            "retained transition record digest mismatch".into(),
        ));
    }
    Ok(())
}

pub(super) fn read_revision_file(
    paths: &WorldPaths,
    seq: u64,
    manifest: &WorldManifest,
) -> Result<WorldRevision, WorldError> {
    let path = paths.revision_file(seq);
    if !path.exists() {
        return Err(WorldError::RevisionNotFound(seq));
    }
    if manifest.schema == TRANSITION_WORLD_SCHEMA {
        let revision = WorldRevision::from_transition_json(&read_managed_json(&path)?)?;
        if revision.transition_manifest_digest != Some(manifest.digest())
            || (seq != 0 && revision.relation_roots.keys().ne(manifest.relations.keys()))
        {
            return Err(WorldError::InvalidSchema(
                "revision is not bound to the managed world catalogue".into(),
            ));
        }
        Ok(revision)
    } else {
        let bytes = fs::read(&path)?;
        let value =
            serde_json::from_slice(&bytes).map_err(|error| WorldError::Json(error.to_string()))?;
        WorldRevision::from_json(&value)
    }
}

impl WorldSession {
    pub(in crate::world) fn open_transition_for_views(root: &Path) -> Result<Self, WorldError> {
        Self::open_with_options(
            root,
            OpenPolicy {
                force_replay: false,
                refresh_after_replay: false,
            },
            SessionAccess::TransitionViews,
            None,
        )
    }

    pub(in crate::world) fn with_transition_writer<T, E: From<WorldError>>(
        root: &Path,
        callback: impl FnOnce(&mut Self) -> Result<T, E>,
    ) -> Result<T, E> {
        // Check before creating the lock file and again when opening under the lock.
        WorldManifest::from_transition_json(&read_managed_json(
            &WorldPaths::new(root).world_json(),
        )?)?;
        let lock = WorldLockGuard::acquire_wait(root, COMMIT_LOCK_WAIT)?;
        let mut session = Self::open_with_options(
            root,
            OpenPolicy {
                force_replay: false,
                refresh_after_replay: false,
            },
            SessionAccess::TransitionWriter,
            None,
        )?;
        session.transition_writer_lock = Some((root.to_path_buf(), lock));
        callback(&mut session)
    }

    /// The only managed publication entry point. It consumes a
    /// `CheckedTransition`, which only `transition_preview::apply` can build.
    /// Under the held lock the token's parent must equal HEAD (a key already in the
    /// journal is answered idempotently or refused as a conflict), the retained record is written from the
    /// token's bytes, and the batch is published bound to their digest.
    pub(in crate::world) fn publish_checked_transition(
        &mut self,
        checked: CheckedTransition,
    ) -> Result<RevisionReceipt, WorldError> {
        if self.transition_writer_lock.is_none() {
            return Err(WorldError::TransitionWriteRequired);
        }
        let parts = checked.into_parts();
        // A key already in the journal is an idempotent retry or a conflicting
        // reuse; `apply_batch_locked` decides which against the retained record.
        let known = self
            .transition_lookup(&parts.batch.idempotency_key)?
            .is_some();
        if !known {
            if parts.parent_seq != self.current_revision {
                return Err(WorldError::StaleBaseRevision {
                    expected: parts.parent_seq,
                    current: self.current_revision,
                });
            }
            if self.current_revision_digest != Some(parts.parent_digest) {
                return Err(WorldError::InvalidSchema(
                    "checked transition parent differs from locked HEAD".into(),
                ));
            }
            // A crash before HEAD leaves an orphan at the unpublished
            // sequence; it is replaced under the same writer lock.
            atomic_write(
                &self
                    .paths
                    .revisions_dir()
                    .join(format!("{}.transition", parts.parent_seq + 1)),
                &parts.record_bytes,
            )?;
        }
        self.apply_batch_locked(parts.batch, None, Some(parts.record_digest))
    }

    /// The ordinary idempotency index is a cache. Managed writes walk the
    /// authoritative journal against the pinned HEAD before accepting any retry.
    pub(in crate::world) fn transition_lookup(
        &self,
        key: &str,
    ) -> Result<Option<WorldRevision>, WorldError> {
        if self.manifest.schema != TRANSITION_WORLD_SCHEMA {
            return Err(WorldError::TransitionWriteRequired);
        }
        let mut expected = self.current_revision_digest;
        let mut keys = BTreeSet::new();
        let mut found = None;
        for seq in (0..=self.current_revision).rev() {
            let record = read_revision_file(&self.paths, seq, &self.manifest)?;
            if record.seq != seq || Some(record.revision_digest) != expected {
                return Err(WorldError::InvalidSchema(format!(
                    "managed journal link mismatch at revision {seq}"
                )));
            }
            expected = record.previous_revision_digest;
            if seq != 0 {
                if !keys.insert(record.idempotency_key.clone()) {
                    return Err(WorldError::InvalidSchema(format!(
                        "duplicate transition request key at revision {seq}"
                    )));
                }
                if record.idempotency_key == key {
                    found = Some(record);
                }
            }
        }
        Ok(found)
    }
}
