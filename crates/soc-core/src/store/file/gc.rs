//! Pack-level primitives for garbage collection and integrity audits.
//!
//! GC itself (what is live) is policy of the caller; this module only offers the physical
//! operations it needs: which packs are published, durable removal of a set of packs
//! (dropping every in-memory table derived from them), cleanup of unpublished leftovers, and
//! a full scan that re-checks every pack body against its recorded checksum.
//!
//! Crash model for a compaction built from these pieces: live nodes are first re-written to
//! fresh packs (published atomically by `flush`), and only then are the old packs unlinked one
//! by one. At every instant each live node is present in some published pack, so a store
//! opened after a crash holds a superset of the live set (old packs, new packs, or both).

use super::*;

/// What [`FileNodeStore::verify_store`] checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreVerifyReport {
    pub packs: usize,
    pub nodes: u64,
    pub body_bytes: u64,
    pub legacy_nodes: u64,
}

impl FileNodeStore {
    /// Paths of the currently published packs (flushed, indexed), oldest name first.
    pub fn published_packs(&self) -> io::Result<Vec<PathBuf>> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        let mut packs = self.each_pack(&mut state, |pack| {
            fs::metadata(&*pack.path).map(|_| pack.path.to_path_buf())
        })?;
        packs.sort();
        Ok(packs)
    }

    /// Whether a new handle would still see every published pack, and every folder of legacy
    /// loose objects, that this one saw since it was opened or last reloaded. If not, another
    /// handle collected or merged them, or was cut off while it did.
    pub fn nothing_removed(&self) -> io::Result<bool> {
        let (packs, shards) = self.list_packs()?;
        let state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        let mut known = (state.unopened_packs.iter()).chain(state.live_packs().map(|p| &*p.path));
        let mut legacy = self.legacy_shards.iter().zip(0..=u8::MAX);
        Ok(!state.packs_vanished
            && known.all(|path| packs.binary_search(path).is_ok())
            && legacy.all(|(had, n)| !had.load(Ordering::Relaxed) || shards.contains(&n)))
    }

    /// Bytes buffered or written to the pending (unpublished) pack.
    pub fn pending_bytes(&self) -> u64 {
        self.state
            .lock()
            .ok()
            .and_then(|s| {
                s.pending
                    .as_ref()
                    .map(|p| p.end + p.current_block.len() as u64)
            })
            .unwrap_or(0)
    }

    /// Delete unpublished leftovers (`*.tmp` packs and idx files) and `*.idx` files whose pack
    /// is gone. The caller must hold the world's writer lock: a concurrent writer's pending
    /// pack is itself a `.tmp` file. Returns the number of files removed.
    pub fn sweep_unpublished(&self) -> io::Result<usize> {
        let own_pending = {
            let state = self
                .state
                .lock()
                .map_err(|_| invalid("poisoned pack index"))?;
            state.pending.as_ref().map(|p| p.path.clone())
        };
        let mut removed = 0;
        for item in fs::read_dir(&self.objects_dir)? {
            let path = item?.path();
            if !path.is_file() {
                continue;
            }
            let ext = path.extension().and_then(|s| s.to_str());
            let stale = match ext {
                Some("tmp") => own_pending.as_ref() != Some(&path),
                Some("idx") => !path.with_extension("pack").exists(),
                _ => false,
            };
            if stale {
                fs::remove_file(&path)?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Durably remove `packs` (which must be published and flushed) and everything derived from
    /// them: their Bloom filters, sparse tables, open handles, the `known` set and the node
    /// cache. `after_each(i)` runs after the `i`-th pack (and its idx) is unlinked; an error
    /// from it aborts, leaving the remaining packs in place (used for crash injection).
    /// Returns the bytes freed. The caller must have re-written every live node elsewhere.
    pub fn retire_packs(
        &self,
        packs: &[PathBuf],
        after_each: &mut dyn FnMut(usize) -> io::Result<()>,
    ) -> io::Result<u64> {
        let left;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| invalid("poisoned pack index"))?;
            self.check()?;
            let gone: std::collections::BTreeSet<&PathBuf> = packs.iter().collect();
            let kept = std::mem::take(&mut state.packs)
                .into_iter()
                .filter(|p| !p.retired && !gone.contains(&*p.path))
                .collect();
            state.set_packs(kept);
            left = state
                .live_packs()
                .map(|p| (*p.path).clone())
                .collect::<Vec<_>>();
            state.pack_files.retain(|(p, _)| !gone.contains(&**p));
            state.known.clear();
            state.node_cache.clear();
            state.cache_lru.clear();
            state.cached_bytes = 0;
            state.clear_block_cache();
            // A decoded-cache hit is taken as proof a node is stored (trie persistence), which
            // no longer holds for nodes that lived only in the retired packs.
            self.decoded.clear();
        }
        let freed = self.unlink_packs(packs, &left, after_each)?;
        File::open(&self.objects_dir)?.sync_all()?;
        Ok(freed)
    }

    /// Re-read the set of published packs from disk and drop every table and cache derived
    /// from the old view (Bloom filters, sparse tables, idx handles, the `known` set, the raw
    /// and decoded node caches). For a handle that outlived a compaction done by another
    /// handle or process: afterwards no cache can vouch for a node the compaction removed.
    /// A pending (unflushed) pack is kept. A latched failure that was *damage* (checksum or
    /// format, not an OS error) is cleared: damage is re-detected by the next read of the
    /// damaged node, so nothing is hidden, but one unreadable cache node need not poison the
    /// handle for good. An I/O latch (possibly a torn write) is kept.
    pub fn reload_from_disk(&self) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        state.writer_format = read_writer_format(&self.objects_dir)?;
        let (packs, shards) = self.list_packs()?;
        let mut fresh = Vec::with_capacity(packs.len());
        for path in packs {
            fresh.push(self.open_pack(&path)?);
        }
        for (i, flag) in self.legacy_shards.iter().enumerate() {
            flag.store(shards.contains(&(i as u8)), Ordering::Relaxed);
        }
        state.set_packs(fresh);
        state.unopened_packs.clear();
        state.packs_vanished = false;
        state.merging_failed = false;
        state.pack_files.clear();
        state.known.clear();
        state.node_cache.clear();
        state.cache_lru.clear();
        state.cached_bytes = 0;
        state.clear_block_cache();
        self.decoded.clear();
        self.clear_corruption_latch();
        Ok(())
    }

    /// Forget a latched failure that was *damage* (checksum or format), keeping an I/O latch.
    /// For callers that treat the unreadable node as a cache miss: damage is re-detected by
    /// the next read of the damaged node, so nothing is hidden, but one unreadable cache node
    /// no longer poisons every other read of the handle.
    pub fn clear_corruption_latch(&self) {
        if self.corrupt.load(Ordering::SeqCst) {
            self.corrupt.store(false, Ordering::SeqCst);
            self.failed.store(false, Ordering::SeqCst);
        }
    }

    /// Number of distinct digests across the published packs (a k-way merge of the sorted idx
    /// files, constant memory) plus legacy loose objects. [`Self::node_count`] counts entries,
    /// so a node re-written by several commits counts once per pack there.
    pub fn unique_node_count(&self) -> io::Result<u64> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        // Open files stay readable when another process removes their packs.
        let idx_files = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| invalid("poisoned pack index"))?;
            self.each_pack(&mut state, |p| {
                Ok((File::open(&p.idx_path)?, p.count, p.format.idx_record_len()))
            })?
        };
        struct Cursor {
            reader: BufReader<File>,
            left: u64,
            record_len: usize,
        }
        fn next(c: &mut Cursor) -> io::Result<Option<Digest>> {
            if c.left == 0 {
                return Ok(None);
            }
            let mut rec = vec![0u8; c.record_len];
            c.reader.read_exact(&mut rec)?;
            c.left -= 1;
            Ok(Some(digest_at(&rec, 0)))
        }
        let mut cursors = Vec::with_capacity(idx_files.len());
        let mut heap = BinaryHeap::new();
        for (i, (mut file, count, record_len)) in idx_files.into_iter().enumerate() {
            file.seek(SeekFrom::Start(IDX_HEADER))?;
            let mut c = Cursor {
                reader: BufReader::with_capacity(64 * 1024, file),
                left: count,
                record_len: record_len as usize,
            };
            if let Some(d) = next(&mut c)? {
                heap.push(Reverse((d, i)));
            }
            cursors.push(c);
        }
        let mut unique = 0u64;
        let mut last: Option<Digest> = None;
        while let Some(Reverse((d, i))) = heap.pop() {
            if last != Some(d) {
                unique += 1;
                last = Some(d);
            }
            if let Some(n) = next(&mut cursors[i])? {
                heap.push(Reverse((n, i)));
            }
        }
        // Loose legacy objects: counted as stored (rare, and they may repeat packed nodes).
        Ok(unique + self.loose_count()? as u64)
    }

    /// Delete every legacy loose object (`objects/xx/*.bin`). Only for GC, after the live ones
    /// were re-written into packs. Returns the bytes freed.
    pub fn retire_legacy_objects(&self) -> io::Result<u64> {
        let mut freed = 0;
        for item in fs::read_dir(&self.objects_dir)? {
            let path = item?.path();
            let name_ok = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.len() == 2 && u8::from_str_radix(n, 16).is_ok());
            if path.is_dir() && name_ok {
                for f in fs::read_dir(&path)? {
                    freed += f?.metadata()?.len();
                }
                fs::remove_dir_all(&path)?;
            }
        }
        File::open(&self.objects_dir)?.sync_all()?;
        Ok(freed)
    }

    /// Whether any legacy loose object may exist.
    pub fn has_legacy_objects(&self) -> bool {
        self.legacy_shards.iter().any(|f| f.load(Ordering::Relaxed))
    }

    /// Full audit of the physical store: every published pack's framing and index chain, the
    /// sorted idx against its pack, and every body against its recorded checksum
    /// (O(total bytes)). Damage is `InvalidData`. Does not decode nodes, so it cannot tell a
    /// wrongly addressed node from a right one; the Merkle digest is checked on trie reads.
    pub fn verify_store(&self) -> io::Result<StoreVerifyReport> {
        self.require_writable()?;
        // Another process may merge packs meanwhile. One that is gone was copied, body checks
        // included, into one that the next listing shows.
        let mut checked: BTreeMap<PathBuf, (u64, u64)> = BTreeMap::new();
        let packs = loop {
            let (packs, _) = self.list_packs()?;
            let mut gone = false;
            for path in &packs {
                if checked.contains_key(path) {
                    continue;
                }
                match self.audit_pack(path) {
                    Ok(found) => {
                        checked.insert(path.clone(), found);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound && !path.exists() => gone = true,
                    Err(e) => return Err(e),
                }
            }
            if !gone {
                break packs;
            }
        };
        let mut report = StoreVerifyReport {
            packs: packs.len(),
            ..Default::default()
        };
        for path in &packs {
            report.nodes += checked[path].0;
            report.body_bytes += checked[path].1;
        }
        for item in fs::read_dir(&self.objects_dir)? {
            let path = item?.path();
            if path.is_dir() {
                report.legacy_nodes += fs::read_dir(&path)?
                    .flatten()
                    .filter(|f| f.path().extension().and_then(|s| s.to_str()) == Some("bin"))
                    .count() as u64;
            }
        }
        Ok(report)
    }

    /// Audit `packs` as [`Self::verify_store`] does. Returns how many nodes they hold.
    pub fn verify_packs(&self, packs: &[PathBuf]) -> io::Result<u64> {
        packs.iter().try_fold(0, |nodes, path| {
            let (count, _) = self.audit_pack(path)?;
            Ok(nodes + count)
        })
    }

    /// Check one pack's framing, chain, idx and bodies. Its nodes and their bytes.
    fn audit_pack(&self, path: &Path) -> io::Result<(u64, u64)> {
        self.verify_index(path)?;
        let (entries, _, format, blocks) = self.scan_pack(path)?;
        let file = File::open(path)?;
        let (mut block, mut bytes) = (None, 0);
        for (_, entry) in &entries {
            self.read_entry_for_audit(&file, path, format, &blocks, entry, &mut block)?;
            bytes += entry.length;
        }
        Ok((entries.len() as u64, bytes))
    }
}
