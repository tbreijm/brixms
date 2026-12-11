//! Managed storage-only sessions and their authenticated publication metadata.

use super::*;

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

    pub(in crate::world) fn apply_transition_locked(
        &mut self,
        batch: WorldBatch,
        transition_digest: Digest,
    ) -> Result<RevisionReceipt, WorldError> {
        if self.transition_writer_lock.is_none() {
            return Err(WorldError::TransitionWriteRequired);
        }
        self.apply_batch_locked(batch, None, Some(transition_digest))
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
