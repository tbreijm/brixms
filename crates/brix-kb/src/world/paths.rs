//! Filesystem layout paths for a `brix.world@1` directory (ADR-0046, P3).

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct WorldPaths {
    pub root: PathBuf,
}

impl WorldPaths {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub fn world_json(&self) -> PathBuf {
        self.root.join("world.json")
    }

    pub(in crate::world) fn transition_proof_policy_file(&self) -> PathBuf {
        self.root.join("transition-proof-policy.json")
    }

    pub fn program_file(&self) -> PathBuf {
        self.root.join("program.json")
    }

    pub fn archived_program_file(&self, digest: brix_canon::Digest) -> PathBuf {
        self.root
            .join("programs")
            .join(format!("{}.json", digest.to_hex()))
    }

    pub fn head(&self) -> PathBuf {
        self.root.join("HEAD")
    }

    pub fn head_tmp(&self) -> PathBuf {
        self.root.join(".HEAD.tmp")
    }

    pub fn lock(&self) -> PathBuf {
        self.root.join(".lock")
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.root.join("objects")
    }

    pub fn revisions_dir(&self) -> PathBuf {
        self.root.join("revisions")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.root.join("staging")
    }

    pub fn revision_file(&self, seq: u64) -> PathBuf {
        self.revisions_dir().join(format!("{seq}.json"))
    }

    pub fn revision_tmp_file(&self, seq: u64) -> PathBuf {
        self.revisions_dir().join(format!(".{seq}.tmp"))
    }

    /// Durable body of one revision's decision delta (ADR-0046 P6 G2/G3,
    /// decided 2026-10-04): the canonical encoding whose digest is the
    /// revision record's `decision_delta_digest`. Written and fsynced before
    /// the revision record itself (`WorldSession::apply_batch`).
    pub fn decision_delta_file(&self, seq: u64) -> PathBuf {
        self.revisions_dir().join(format!("{seq}.decisions"))
    }

    pub fn decision_delta_tmp_file(&self, seq: u64) -> PathBuf {
        self.revisions_dir().join(format!(".{seq}.decisions.tmp"))
    }

    pub fn staging_upload_dir(&self, upload_id: &str) -> PathBuf {
        self.staging_dir().join(upload_id)
    }

    /// Best-effort pointer to restorable network state for the HEAD revision
    /// (`brix.world.state-cache@1`, see `state_cache`).
    pub fn state_cache_file(&self) -> PathBuf {
        self.root.join("state-cache.json")
    }

    pub fn state_cache_tmp(&self) -> PathBuf {
        self.root.join(".state-cache.tmp")
    }

    /// Best-effort pointer to the idempotency index root (`brix.world.idempotency-index@1`,
    /// see `idempotency`).
    pub fn idempotency_file(&self) -> PathBuf {
        self.root.join("idempotency.json")
    }

    pub fn idempotency_tmp(&self) -> PathBuf {
        self.root.join(".idempotency.tmp")
    }

    /// Derived, self-verifying flat copy of every settlement at some revision
    /// (`brix.world.settlement-checkpoint@1`, see `settlement_checkpoint`).
    pub fn settlement_checkpoint_file(&self) -> PathBuf {
        self.root.join("settlements.ckpt")
    }

    /// Per-world secret that authenticates settlement checkpoints (see
    /// `settlement_checkpoint`); never part of any digest.
    pub fn checkpoint_key_file(&self) -> PathBuf {
        self.root.join("checkpoint.key")
    }

    /// Generation marker rewritten by every garbage collection (before it retires anything
    /// and again after); sessions compare it under the writer lock (see `gc`).
    pub fn gc_epoch_file(&self) -> PathBuf {
        self.objects_dir().join("GC_EPOCH")
    }

    pub fn gc_epoch_tmp(&self) -> PathBuf {
        self.objects_dir().join(".gc-epoch.tmp")
    }

    /// What `GC_EPOCH` says once more. Older versions neither read nor write it.
    pub fn given_up_copy_file(&self) -> PathBuf {
        self.root.join("given-up.copy")
    }

    pub fn given_up_copy_tmp(&self) -> PathBuf {
        self.root.join(".given-up.tmp")
    }

    pub fn pins_file(&self) -> PathBuf {
        self.root.join("pins.json")
    }

    /// The pins once more, with a checksum. Older versions neither read nor write it.
    pub fn pins_copy_file(&self) -> PathBuf {
        self.root.join("pins.copy")
    }

    pub fn pins_tmp_file(&self) -> PathBuf {
        self.root.join(".pins.tmp")
    }

    pub fn receipts_dir(&self) -> PathBuf {
        self.root.join("receipts")
    }

    pub fn receipt_file(&self, seq: u64) -> PathBuf {
        self.receipts_dir().join(format!("{seq}.json"))
    }

    pub fn receipt_tmp_file(&self, seq: u64) -> PathBuf {
        self.receipts_dir().join(format!(".{seq}.tmp"))
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.root)?;
        fs::create_dir_all(self.objects_dir())?;
        fs::create_dir_all(self.revisions_dir())?;
        fs::create_dir_all(self.staging_dir())?;
        fs::create_dir_all(self.receipts_dir())?;
        Ok(())
    }
}
