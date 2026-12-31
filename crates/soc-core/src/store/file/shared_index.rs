//! One in-memory table over many small packs, so a lookup need not ask each pack in turn.
//!
//! Every commit publishes a pack, so a world that is never collected holds thousands. The table
//! maps the first 8 digest bytes to the packs whose sorted idx has a record starting with them.
//! It is derived data: it only says which packs to ask, newest first as without it, and the
//! pack's own idx still decides whether the node is there. Packs it does not list are asked
//! directly. Large packs stay out, and so does everything past the memory cap: there are few
//! large packs, and their own filters answer faster than a table of all their records.

use super::*;

/// Packs waiting to be listed before the table is built or extended.
pub(super) const LIST_AFTER_PACKS: usize = 32;
/// Only packs with at most this many records are listed.
const MAX_LISTED_PACK: u64 = 1 << 17;
/// Records in the table, at 12 bytes each.
const MAX_LISTED_RECORDS: usize = 8 << 20;

#[derive(Debug, Default)]
pub(super) struct SharedIndex {
    /// Sorted by (digest prefix, pack number); two columns so a record takes 12 bytes.
    prefixes: Vec<u64>,
    packs: Vec<u32>,
    /// Pack numbers the table does not list, ascending.
    unlisted: Vec<usize>,
    /// Packs added since the last extension that are small enough to list.
    waiting: usize,
    listed: usize,
}

impl SharedIndex {
    /// The packs that may hold a digest with this prefix, one at a time, newest first.
    fn candidates(&self, prefix: u64) -> Candidates {
        let from = self.prefixes.partition_point(|p| *p < prefix);
        let len = self.prefixes[from..].partition_point(|p| *p == prefix);
        Candidates {
            from,
            to: from + len,
            unlisted: self.unlisted.len(),
        }
    }

    fn due(&self) -> bool {
        // Extending copies the table, so wait for a share of it to keep that cost linear.
        self.waiting >= LIST_AFTER_PACKS.max(self.listed / 4)
    }
}

struct Candidates {
    from: usize,
    to: usize,
    unlisted: usize,
}

impl Candidates {
    fn next(&mut self, index: &SharedIndex) -> Option<usize> {
        let listed = (self.from < self.to).then(|| index.packs[self.to - 1] as usize);
        let unlisted = self.unlisted.checked_sub(1).map(|i| index.unlisted[i]);
        let newest = listed.max(unlisted)?;
        if listed == Some(newest) {
            self.to -= 1;
        } else {
            self.unlisted -= 1;
        }
        Some(newest)
    }
}

impl State {
    /// Every pack enters the store's view here, so the table knows which it does not list.
    pub(super) fn add_pack(&mut self, pack: PackRef) {
        if pack.count <= MAX_LISTED_PACK {
            self.shared.waiting += 1;
        }
        self.shared.unlisted.push(self.packs.len());
        self.packs.push(pack);
    }

    /// Replace the packs in view. Pack numbers change, so the table starts again.
    pub(super) fn set_packs(&mut self, packs: Vec<PackRef>) {
        self.shared = SharedIndex::default();
        self.packs = Vec::with_capacity(packs.len());
        for pack in packs {
            self.add_pack(pack);
        }
        self.idx_files.clear();
    }

    /// Locate a published node in the packs numbered `start_index` and up, newest first.
    pub(super) fn find(
        &mut self,
        digest: &Digest,
        start_index: usize,
        io: &Counters,
    ) -> io::Result<Option<LocatedPackEntry>> {
        if self.shared.due() {
            self.extend_shared_index(io)?;
        }
        let mut candidates = self.shared.candidates(digest_prefix(digest));
        while let Some(n) = candidates.next(&self.shared) {
            if n < start_index {
                break;
            }
            if let Some(found) = self.find_in_pack(n, digest)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn extend_shared_index(&mut self, io: &Counters) -> io::Result<()> {
        let mut added: Vec<(u64, u32)> = Vec::new();
        let mut unlisted = Vec::new();
        let mut listed = self.shared.listed;
        for &n in &self.shared.unlisted {
            let pack = &self.packs[n];
            if pack.retired {
                continue; // Its files are gone.
            }
            let total = self.shared.prefixes.len() + added.len() + pack.count as usize;
            if pack.count > MAX_LISTED_PACK || total > MAX_LISTED_RECORDS {
                unlisted.push(n);
                continue;
            }
            // Its size was checked against the record count when the pack was opened.
            let bytes = fs::read(&pack.idx_path)?;
            io.bytes_read
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            let len = pack.format.idx_record_len() as usize;
            let records = bytes
                .get(IDX_HEADER as usize..IDX_HEADER as usize + pack.count as usize * len)
                .ok_or_else(|| invalid("idx size mismatch"))?;
            added.extend(
                records
                    .chunks_exact(len)
                    .map(|record| (digest_prefix(&digest_at(record, 0)), n as u32)),
            );
            listed += 1;
        }
        added.sort_unstable();
        let old = &self.shared;
        let total = old.prefixes.len() + added.len();
        let (mut prefixes, mut packs) = (Vec::with_capacity(total), Vec::with_capacity(total));
        let mut added = added.into_iter().peekable();
        for (&prefix, &pack) in old.prefixes.iter().zip(&old.packs) {
            while let Some((p, n)) = added.next_if(|a| *a < (prefix, pack)) {
                prefixes.push(p);
                packs.push(n);
            }
            prefixes.push(prefix);
            packs.push(pack);
        }
        for (p, n) in added {
            prefixes.push(p);
            packs.push(n);
        }
        self.shared = SharedIndex {
            prefixes,
            packs,
            unlisted,
            waiting: 0,
            listed,
        };
        Ok(())
    }
}
