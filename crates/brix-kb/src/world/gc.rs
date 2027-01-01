//! Garbage collection and compaction of a world's node store (`brix world gc`).
//!
//! The node store is append-only: every commit adds packs and nothing removes them, but most
//! of what a commit writes is superseded almost at once (the per-revision network-state tries
//! of earlier revisions, path-copied interior nodes of replaced tries). GC computes the set
//! of nodes still reachable from the *roots* below, re-writes exactly those into fresh packs
//! and then removes the old packs.
//!
//! # Roots and retention (decision, 2026-10-10)
//!
//! * Every revision that is retained contributes its `relation_roots`, `secondary_index_roots`
//!   and `decision_root`: those are what `pin_revision`, `explain --rev` / `historical_settlement`,
//!   `decision_delta` and the audit builders read from the store.
//! * The HEAD revision additionally contributes its `network_state_root` (the header and
//!   everything it reaches: operator indexes, frontier, decision sub-tries and interned
//!   derivations). Older revisions' network-state tries are **not** roots: open restores from
//!   HEAD only and a replay rebuilds any other revision's state, so they are the bulk of the
//!   garbage.
//! * The roots that `state-cache.json` and `idempotency.json` name are roots too, if everything
//!   they need is there. Both are caches that can be built again.
//! * Default policy keeps **every** revision that can still be read in full
//!   ([`GcOptions::keep_revisions`] `= None`), so `world verify`, audit bundles and historical
//!   reads behave exactly as before. With `Some(k)` only the newest `k` revisions plus the
//!   genesis, HEAD and checkpoint-pinned revisions are roots; the older revisions' records
//!   remain on disk but reading their tries fails with a missing-node error. Journal files
//!   (`revisions/`, `receipts/`, decision deltas) are never touched by GC.
//!
//! # Reachability
//!
//! The store holds trie nodes of several key/value types plus the network-state header and
//! interned derivation objects. Rather than a typed walk per kind, every object's bytes are
//! scanned for the canonical embedding of a digest (`write_bytes` of 32 bytes: the two bytes
//! `01 20` followed by the digest); a candidate is a reference iff that digest is present in
//! the store. This is **conservative**: a coincidental match only keeps an extra node, and
//! because every codec in the crate writes digests with `write_bytes`, a real reference is
//! never missed.
//!
//! That scan cannot notice a node that is *not* there, and everything only that node leads to
//! would look like garbage. So GC also reads what each node needs by its type (`links`).
//! If one of those nodes is missing or damaged, GC stops before any old pack is removed: what
//! was lost may still come back from a backup. "Present" is what the pack indexes say, so every
//! index is first compared with its pack. A missing revision record is an error too, unless
//! `compact_history` dropped it or `keep_revisions` does not ask for it.
//! [`GcOptions::verify_after`] re-checks the result.
//!
//! All of this starts from a few small files: HEAD, the pins, the revision records and the
//! marker below. One of them may be damaged, or come from a copy of the world that went on
//! differently, and then it must not make GC remove more. So GC and `compact_history` check
//! them first (`history`): HEAD has to name the digest of its record, no record may be more
//! than one revision ahead of it, and each record has to match its receipt and name the digest
//! of the one before it. What was given up on purpose and the pins are written twice, with a
//! checksum, and the former names a revision of the history it is about. And whatever they say,
//! only `keep_revisions` gives up a revision that can still be read in full.
//!
//! # Crash safety
//!
//! Live nodes are written to new packs, published atomically (idx fsynced, pack renamed,
//! directory fsynced). Only then are old packs unlinked, one by one. At every instant each
//! live node is in some published pack, so a crash leaves a store that holds the live set
//! (old packs, new packs, or both: a superset of the same content) and that opens and reads
//! identically. The next GC removes the leftovers (and any `.tmp` files). GC holds the world's
//! single-writer lock.
//!
//! # Sessions open across a GC (generation marker)
//!
//! A [`super::session::WorldSession`] open before a GC keeps caches that can vouch for nodes the
//! GC deletes (the decoded-node cache is taken as proof a node is stored, so an identical
//! node re-created by a later commit would never be written again). GC therefore rewrites the
//! marker `objects/GC_EPOCH` (atomically, a fresh nonce plus the history floor) **before** it
//! retires anything and again after; every session write path (`apply_batch`,
//! `refresh_state_cache`, `persist_idempotency_index`) re-reads it under the writer lock and,
//! when it changed or a pack is gone, reloads the pack set and clears every cache first. State
//! that no file names, because the session itself rebuilt it, is rebuilt then. A stale session thus
//! keeps working transparently instead of committing a HEAD whose nodes are gone. Read-only
//! use of a stale session can still see pre-GC cached nodes (harmless: they were valid) and
//! should reopen for a fresh view.
//!
//! # Compacted history
//!
//! The marker also says what was given up on purpose: a `floor`, and exactly the `records` that
//! are gone. Both only tell a loss from what is missing on purpose. `given-up.copy` says the same,
//! also after an older version wrote a marker of its own, which has no records.
//!
//! `keep_revisions` leaves the `floor`: revisions below it other than genesis and
//! checkpoint pins no longer have their tries, and `pin_revision` reports them as
//! [`WorldError::RevisionCompacted`] (status `revision-compacted`), distinct from damage
//! (`corrupt-state`) and from absent state (`missing-state`). In-memory reader pins
//! (`pin_reader`) live in one process and are invisible to a GC run from another: GC cannot
//! honour them (only the persisted checkpoint pins), so `--keep-revisions` must not run while
//! readers hold older revisions.

// Membership tests and an order-insensitive final check only; GC output never depends on
// iteration order (nodes are content-addressed).
#![allow(clippy::disallowed_types)]

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use brix_canon::Digest;
use soc_core::store::{FileNodeStore, NodeStore, TrieMap};

use super::error::WorldError;
use super::idempotency::IdempotencySidecar;
use super::paths::WorldPaths;
use super::revision::WorldRevision;
use super::session::{WorldLockGuard, WorldSession};
use super::state_cache::StateCache;
use super::types::{WorldKey, WorldTuple};

mod history;
mod links;
use history::{damaged, read_record};
pub(crate) use history::{read_gc_epoch, read_gc_floor, read_pins, write_pins, GivenUp, History};
use links::{links, Kind};

/// Bytes of node data after which GC publishes a pack and starts the next one.
const PACK_TARGET_BYTES: u64 = 256 * 1024 * 1024;

/// Fault injection for the GC protocol (tests only; `None` in production).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcCrashPoint {
    /// After the first new pack was published, while more live nodes are still being copied.
    AfterFirstNewPack,
    /// All live nodes copied, the last pack not yet published (a `.tmp` pack is left).
    BeforeFinalFlush,
    /// Not a crash: the drive has damaged the last new pack by the time it is read back.
    DamagedCopy,
    /// New packs published, no old pack removed yet.
    AfterCopyBeforeRetire,
    /// The first old pack removed, the rest still present.
    MidRetire,
    /// All old packs removed, legacy loose objects not yet.
    AfterRetire,
}

#[derive(Clone, Debug)]
pub struct GcOptions {
    /// Compute and report only; the store is not modified (stale `.tmp` files are kept).
    pub dry_run: bool,
    /// `None`: keep every revision readable. `Some(k)`: see the module docs.
    pub keep_revisions: Option<u64>,
    /// Read the new packs back before an old one is removed. Afterwards reopen the store and
    /// the world, and check that every live node resolves.
    pub verify_after: bool,
    /// Override the pack size target (tests); `None` uses 256 MiB.
    pub pack_target_bytes: Option<u64>,
    pub crash: Option<GcCrashPoint>,
}

impl Default for GcOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            keep_revisions: None,
            verify_after: true,
            pack_target_bytes: None,
            crash: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub dry_run: bool,
    pub head_revision: u64,
    pub revisions_total: u64,
    pub revisions_retained: u64,
    pub roots: u64,
    pub live_nodes: u64,
    pub live_bytes: u64,
    /// Nodes in published packs and legacy loose objects before the run.
    pub nodes_before: u64,
    pub dead_nodes: u64,
    pub bytes_before: u64,
    /// Equals `bytes_before` for a dry run.
    pub bytes_after: u64,
    pub packs_before: u64,
    pub packs_after: u64,
    pub files_swept: u64,
    pub elapsed_ms: u64,
}

fn inject(opts: &GcOptions, at: GcCrashPoint) -> Result<(), WorldError> {
    if opts.crash == Some(at) {
        return Err(WorldError::Io(io::Error::other(format!(
            "injected gc crash: {at:?}"
        ))));
    }
    Ok(())
}

/// Damage found while collecting is `CorruptState` (as everywhere else); only OS errors stay `Io`.
fn storage(e: soc_core::store::StorageError) -> WorldError {
    use soc_core::store::StorageError as S;
    match e {
        S::Io(m) => WorldError::Io(io::Error::other(format!("gc: {m}"))),
        S::MissingNode(_) => WorldError::MissingState(super::state_store::StateError::Storage(e)),
        e => WorldError::CorruptState(super::state_store::StateError::Storage(e)),
    }
}

/// Every digest-shaped reference in `bytes` that names a node present in `store`.
fn references(
    bytes: &[u8],
    store: &FileNodeStore,
    seen: &HashMap<Digest, u8>,
    out: &mut Vec<Digest>,
) -> Result<(), WorldError> {
    let mut i = 0;
    while i + 34 <= bytes.len() {
        if bytes[i] == 0x01 && bytes[i + 1] == 0x20 {
            let mut raw = [0u8; 32];
            raw.copy_from_slice(&bytes[i + 2..i + 34]);
            let d = Digest::from_bytes(raw);
            if !seen.contains_key(&d) && store.try_contains(&d)? {
                out.push(d);
            }
        }
        i += 1;
    }
    Ok(())
}

struct Roots {
    all: Vec<(Digest, Kind)>,
    /// Relation, secondary-index and decision roots of the retained revisions (trie roots
    /// that must decode), for `verify_after`.
    trie_roots: Vec<Digest>,
    total: u64,
    retained: u64,
    head: u64,
}

impl Roots {
    /// Every trie root of a retained revision can be read from `store`.
    fn resolve(&self, store: &FileNodeStore) -> Result<(), WorldError> {
        for d in &self.trie_roots {
            TrieMap::<WorldKey, WorldTuple>::from_root_digest(*d, 0)
                .get_with_store(&WorldKey::new(Vec::new()), store)
                .map_err(storage)?;
        }
        Ok(())
    }
}

/// The tries that reading revision `rev` needs.
fn roots_of(rev: &WorldRevision) -> impl Iterator<Item = (Digest, Kind)> + '_ {
    let rows = rev.relation_roots.values().map(|d| (*d, Kind::Rows));
    let indexes = rev.secondary_index_roots.values();
    rows.chain(indexes.map(|d| (*d, Kind::KeySets)))
        .chain(rev.decision_root.map(|d| (d, Kind::Rows)))
}

/// Which revisions can still be read in full. Neighbours share most of their nodes, so a part
/// that was found whole once is not read again, also if the rest of that revision was not.
struct Whole<'a> {
    store: &'a FileNodeStore,
    known: HashMap<Digest, u8>,
}

impl Whole<'_> {
    /// Whether everything is there that reading `rev` needs, and with `state` everything that
    /// HEAD needs.
    fn has(&mut self, rev: &WorldRevision, state: bool) -> Result<bool, WorldError> {
        let state = rev.network_state_root.filter(|_| state);
        self.below(roots_of(rev).chain(state.map(|d| (d, Kind::State))))
    }

    /// Whether everything that `roots` lead to is there.
    fn below(
        &mut self,
        roots: impl IntoIterator<Item = (Digest, Kind)>,
    ) -> Result<bool, WorldError> {
        let empty = super::state_store::SubRoot::empty().root;
        let roots = roots.into_iter();
        let mut stack: Vec<_> = roots.map(|(d, kind)| (d, kind, false)).collect();
        while let Some((d, kind, below_done)) = stack.pop() {
            if below_done {
                *self.known.entry(d).or_default() |= kind.bit();
                continue;
            }
            if d == empty || self.known.get(&d).is_some_and(|k| k & kind.bit() != 0) {
                continue;
            }
            let Some(bytes) = self.store.get_node(&d).map_err(storage)? else {
                return Ok(false);
            };
            stack.push((d, kind, true));
            let below = links(kind, &d, &bytes).map_err(storage)?;
            stack.extend(below.into_iter().map(|(d, kind)| (d, kind, false)));
        }
        Ok(true)
    }
}

fn collect_roots(
    paths: &WorldPaths,
    store: &FileNodeStore,
    keep: Option<u64>,
    history: &History,
    given_up: &mut GivenUp,
) -> Result<Roots, WorldError> {
    let head = history.head.seq;
    let mut whole = Whole {
        store,
        known: HashMap::new(),
    };
    // The floor only says where something missing is no loss. If it is too high, the revisions
    // just below it are whole.
    for seq in (1..given_up.floor.min(head + 1)).rev() {
        match read_record(paths, seq) {
            Ok(rev) if whole.has(&rev, false)? => given_up.floor = seq,
            Err(WorldError::RevisionNotFound(_)) if given_up.records.contains(&seq) => {}
            Ok(_) | Err(WorldError::RevisionNotFound(_)) => break,
            Err(e) => return Err(e),
        }
    }
    let mut all = Vec::new();
    let mut trie_roots = Vec::new();
    let (mut total, mut retained) = (0, 0);
    let mut before: Option<WorldRevision> = None;
    for seq in 0..=head {
        let always = seq == 0 || seq == head || history.pins.contains(&seq);
        let wanted = keep.is_none_or(|k| head - seq < k);
        // What an earlier `keep_revisions` dropped does not come back.
        let below = !always && seq < given_up.floor;
        if !paths.revision_file(seq).try_exists()? {
            if always || (wanted && !given_up.records.contains(&seq)) {
                return Err(WorldError::RevisionNotFound(seq));
            }
            given_up.records.insert(seq);
            continue;
        }
        total += 1;
        if !(always || wanted) {
            continue;
        }
        let rev = read_record(paths, seq)?;
        // One below the floor that is whole all the same was pinned until now, or shares its
        // rows with a newer one. Only `keep` gives up what can still be read.
        if below && !whole.has(&rev, false)? {
            continue;
        }
        if let Some(before) = before {
            // The next one also tells when it is not kept itself.
            let next = match before.seq + 1 {
                n if n == seq => rev.previous_revision_digest,
                n => read_record(paths, n)
                    .ok()
                    .and_then(|next| next.previous_revision_digest),
            };
            let gap = before.seq + 1 != seq && next.is_none();
            if !gap && next != Some(before.revision_digest) {
                return Err(damaged(format!(
                    "the record of revision {} does not follow the one before it",
                    before.seq + 1
                )));
            }
        }
        retained += 1;
        all.extend(roots_of(&rev));
        trie_roots.extend(roots_of(&rev).map(|(d, _)| d));
        before = Some(rev);
    }
    all.extend(history.head.network_state_root.map(|d| (d, Kind::State)));
    // A commit that was cut off just before it moved HEAD looks the same as a HEAD that is one
    // revision behind. So what such a record needs stays, if it is there.
    match read_record(paths, head + 1) {
        Ok(next)
            if next.previous_revision_digest == Some(history.head.revision_digest)
                && whole.has(&next, true)? =>
        {
            all.extend(roots_of(&next));
            all.extend(next.network_state_root.map(|d| (d, Kind::State)));
        }
        Err(e @ WorldError::Io(_)) => return Err(e),
        _ => {}
    }
    // Two caches have their nodes in the store: the state of an older world's HEAD, and the
    // idempotency index, without which every open reads all receipts. They can be built again,
    // so one that names something that is not there is no reason to stop.
    let state = StateCache::read(&paths.state_cache_file());
    let state = state.map(|c| (c.network_state_root, Kind::State));
    let index = IdempotencySidecar::read(&paths.idempotency_file()).map(|c| (c.root, Kind::Rows));
    for root in [state, index].into_iter().flatten() {
        if all.contains(&root) || whole.below([root])? {
            all.push(root);
        }
    }
    let empty = super::state_store::SubRoot::empty().root;
    all.retain(|(d, _)| *d != empty);
    Ok(Roots {
        all,
        trie_roots,
        total,
        retained,
        head,
    })
}

/// Set for a node that was copied and counted, beside the [`Kind::bit`]s it was seen as.
const DONE: u8 = 1 << 7;

/// Find every node the roots lead to, writing each into a new pack as soon as it is read.
/// Fails on the first node that is needed and cannot be read.
fn copy_live(
    store: &mut FileNodeStore,
    roots: &Roots,
    old: &[PathBuf],
    opts: &GcOptions,
    report: &mut GcReport,
) -> Result<HashMap<Digest, u8>, WorldError> {
    let target = opts.pack_target_bytes.unwrap_or(PACK_TARGET_BYTES);
    let mut live: HashMap<Digest, u8> = HashMap::new();
    let mut stack = Vec::new();
    // A node is read once for each kind of thing it is, which is nearly always once.
    let see = |live: &mut HashMap<Digest, u8>, stack: &mut Vec<_>, d: Digest, kind: Kind| {
        let seen = live.entry(d).or_default();
        let new = *seen & kind.bit() == 0;
        *seen |= kind.bit();
        if new {
            stack.push((d, kind));
        }
    };
    for (d, kind) in &roots.all {
        see(&mut live, &mut stack, *d, *kind);
    }
    report.roots = live.len() as u64;
    let mut new_packs = 0u32;
    let mut found = Vec::new();
    while let Some((d, kind)) = stack.pop() {
        let bytes = store
            .get_node(&d)
            .and_then(|b| b.ok_or(soc_core::store::StorageError::MissingNode(d)))
            .map_err(storage)?;
        for (needed, kind) in links(kind, &d, &bytes).map_err(storage)? {
            see(&mut live, &mut stack, needed, kind);
        }
        let state = live.entry(d).or_default();
        if *state & DONE != 0 {
            continue;
        }
        *state |= DONE;
        report.live_bytes += bytes.len() as u64;
        found.clear();
        references(&bytes, store, &live, &mut found)?;
        for r in found.drain(..) {
            see(&mut live, &mut stack, r, Kind::Unknown);
        }
        if !opts.dry_run {
            store.put_new_node(d, bytes);
            if store.pending_bytes() >= target {
                store.flush()?;
                new_packs += 1;
                if new_packs == 1 {
                    inject(opts, GcCrashPoint::AfterFirstNewPack)?;
                }
            }
        }
    }
    report.live_nodes = live.len() as u64;
    if !opts.dry_run {
        inject(opts, GcCrashPoint::BeforeFinalFlush)?;
        store.flush()?;
        if opts.verify_after {
            let mut new = store.published_packs()?;
            new.retain(|p| !old.contains(p));
            if let (Some(GcCrashPoint::DamagedCopy), Some(last)) = (opts.crash, new.last()) {
                let mut bytes = std::fs::read(last)?;
                let middle = bytes.len() / 2;
                bytes[middle] ^= 1;
                std::fs::write(last, bytes)?;
            }
            if store.verify_packs(&new).map_err(map_pack_error)? != report.live_nodes {
                return Err(WorldError::Io(io::Error::other(
                    "gc: the new packs do not hold every live node",
                )));
            }
        }
    }
    Ok(live)
}

/// Remove what a run wrote before it had to stop. All of it is still in the `old` packs.
fn discard_copies(root: &Path, old: &[PathBuf]) -> io::Result<()> {
    let store = FileNodeStore::new(root)?;
    store.sweep_unpublished()?;
    let mut copies = store.published_packs()?;
    copies.retain(|p| !old.contains(p));
    store.retire_packs(&copies, &mut |_| Ok(()))?;
    Ok(())
}

/// Collect garbage in the node store of the world at `dir` (see the module docs).
pub fn gc_world(dir: impl AsRef<Path>, opts: &GcOptions) -> Result<GcReport, WorldError> {
    let started = Instant::now();
    let root = dir.as_ref();
    let paths = WorldPaths::new(root);
    if !paths.world_json().exists() {
        return Err(WorldError::ManifestNotFound);
    }
    super::manifest::require_legacy_manifest(&paths.world_json())?;
    let _lock = WorldLockGuard::acquire(root)?;
    super::manifest::require_legacy_manifest(&paths.world_json())?;
    let history = History::read(&paths)?;
    let mut given_up = match GivenUp::read(&paths, &history.head) {
        // The caller says how much to keep, so nothing has to rely on what the marker said.
        Err(WorldError::CorruptState(_)) if opts.keep_revisions.is_some() => GivenUp::default(),
        given_up => given_up?,
    };

    let mut store = FileNodeStore::new(root)?;
    let mut report = GcReport {
        dry_run: opts.dry_run,
        ..Default::default()
    };
    if !opts.dry_run {
        report.files_swept = store.sweep_unpublished()? as u64 + sweep_checkpoint_tmp(root);
    }
    // Marking takes "not in any index" for "not stored", so a damaged index has to be found
    // now. After the old packs are gone it is too late to repair it.
    store.verify_indexes().map_err(map_pack_error)?;
    let roots = collect_roots(&paths, &store, opts.keep_revisions, &history, &mut given_up)?;
    report.head_revision = roots.head;
    report.revisions_total = roots.total;
    report.revisions_retained = roots.retained;
    let old_packs = store.published_packs()?;
    report.packs_before = old_packs.len() as u64;
    report.bytes_before = store.total_bytes();
    // Distinct digests: a node re-written by several commits sits in several packs.
    report.nodes_before = store.unique_node_count()?;

    let live = match copy_live(&mut store, &roots, &old_packs, opts, &mut report) {
        Ok(live) => live,
        Err(e) => {
            drop(store);
            let goes_on = matches!(opts.crash, None | Some(GcCrashPoint::DamagedCopy));
            if !opts.dry_run && goes_on {
                // Harmless if it fails: the next run removes the copies.
                let _ = discard_copies(root, &old_packs);
            }
            return Err(e);
        }
    };
    report.dead_nodes = report.nodes_before.saturating_sub(report.live_nodes);
    if opts.dry_run {
        report.bytes_after = report.bytes_before;
        report.packs_after = report.packs_before;
        report.elapsed_ms = started.elapsed().as_millis() as u64;
        return Ok(report);
    }

    inject(opts, GcCrashPoint::AfterCopyBeforeRetire)?;
    // Generation marker, durable BEFORE anything is retired: a session open across this GC
    // must notice even if we crash half way through the retirement.
    given_up.floor = match opts.keep_revisions {
        None => given_up.floor,
        Some(k) => given_up.floor.max(if k == 0 {
            roots.head
        } else {
            roots.head.saturating_sub(k - 1)
        }),
    };
    // One that is back, from a backup say, counts as any other from now on.
    given_up
        .records
        .retain(|seq| !paths.revision_file(*seq).exists());
    given_up.write(&paths, &history.head)?;
    let mut crash_mid = |i: usize| -> io::Result<()> {
        if i == 0 && opts.crash == Some(GcCrashPoint::MidRetire) {
            return Err(io::Error::other("injected gc crash: MidRetire"));
        }
        Ok(())
    };
    store.retire_packs(&old_packs, &mut crash_mid)?;
    inject(opts, GcCrashPoint::AfterRetire)?;
    if store.has_legacy_objects() {
        store.retire_legacy_objects()?;
    }
    given_up.write(&paths, &history.head)?;
    report.packs_after = store.published_packs()?.len() as u64;
    report.bytes_after = store.total_bytes();
    drop(store);

    if opts.verify_after {
        verify_reachability(root, &roots, &live)?;
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(report)
}

/// Leftover `settlements.tmp.<pid>` files of readers that died while writing a checkpoint.
/// Only files untouched for a minute are removed (a live reader may be mid-write).
fn sweep_checkpoint_tmp(root: &Path) -> u64 {
    let mut removed = 0;
    let Ok(items) = std::fs::read_dir(root) else {
        return 0;
    };
    for item in items.flatten() {
        let name = item.file_name();
        if !name.to_string_lossy().starts_with("settlements.tmp.") {
            continue;
        }
        let old = item
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() >= 60);
        if old && std::fs::remove_file(item.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// After a real run: reopen the store (every live node present), then reopen the
/// world and prove what a reader needs is reachable: the restored network equals a replay
/// (`verify_state`), the idempotency trie reads end to end, and every retained revision's
/// relation, secondary-index and decision roots resolve through the store.
fn verify_reachability(
    root: &Path,
    roots: &Roots,
    live: &HashMap<Digest, u8>,
) -> Result<(), WorldError> {
    let reopened = FileNodeStore::new(root)?;
    for d in live.keys() {
        if !reopened.try_contains(d)? {
            return Err(WorldError::State(super::state_store::StateError::Storage(
                soc_core::store::StorageError::MissingNode(*d),
            )));
        }
    }
    roots.resolve(&reopened)?;
    drop(reopened);
    // Never writes: the lock is already ours and caches are not refreshed by a check.
    let session = WorldSession::open_for_inspection(root)?;
    session.verify_state()?;
    session.idempotency.walk(&session.node_store)?;
    Ok(())
}

/// Result of [`verify_store`].
pub use soc_core::store::StoreVerifyReport;

/// Audit every pack of the world at `dir` (framing, index chains, every body checksum).
/// Read-only; O(total bytes). Pack damage is `CorruptState`.
pub fn verify_store(dir: impl AsRef<Path>) -> Result<StoreVerifyReport, WorldError> {
    let store = FileNodeStore::new(dir.as_ref()).map_err(map_pack_error)?;
    store.verify_store().map_err(map_pack_error)
}

fn map_pack_error(e: io::Error) -> WorldError {
    if e.kind() == io::ErrorKind::InvalidData {
        WorldError::CorruptState(super::state_store::StateError::Io(e.to_string()))
    } else {
        WorldError::Io(e)
    }
}
