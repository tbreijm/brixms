//! Physical pack framing only; semantic node bytes and Merkle roots are unchanged.
//!
//! v1: 8-byte magic, concatenated bodies, 80-byte index records in body order
//! (digest[32], offset u64 BE, length u64 BE, body checksum[32]), then a 56-byte
//! footer (index start u64 BE, record count u64 BE, index chain checksum[32],
//! end magic[8]). The chain starts at H("brix:pack:index:v1") and folds each
//! record as H(previous || record), using Digest/Domain::Value. Body checksums
//! likewise use Digest/Domain::Value; these are separate from semantic Merkle IDs.
//! Every offset must be contiguous, each body <=64 MiB, count <=2^32, pack <=2^48
//! bytes. The checksummed index and exact file-length equation reject incomplete
//! published packs. Body checksums are checked on every read; trie decoding also
//! verifies the semantic Merkle ID. Unpublished .tmp files are never indexed.
//!
//! Sorted sidecar index (`<pack>.idx`, derived data, pack format unchanged):
//! magic `BRIXIDX1`, record count u64 BE, the pack's footer chain checksum[32],
//! a 256-entry cumulative fanout table (u32 BE, by first digest byte), then
//! `count` 80-byte records in the same layout as the pack index but sorted by
//! digest, then a 32-byte chain checksum over those sorted records. The idx is
//! bound to its pack by count and chain checksum. Cold open reads the 56-byte
//! footer and the 1072-byte idx header of every pack (O(packs), independent of
//! node count); a missing, stale, or structurally damaged idx is rebuilt once
//! from the (fully validated) pack. Lookup consults the in-memory fanout, then
//! binary-searches the records with positional reads through a bounded cache
//! of open idx files; every hit is bounds-checked and bodies stay checksummed.
//! `verify_indexes` fully re-derives each idx from its pack for audits.
//! Index files are fsynced before the pack is renamed into place, but that
//! sync is not counted in `files_synced` (it is derived data).
//! Body buffering is fixed at 64 KiB, with one requested
//! body allocated per read. Clones share the index and pending writer.
//! Identical digests in several packs are tolerated (content-addressed).
//! Opt-in v2 packs contain checksummed raw/LZ4 blocks and 76-byte inline records;
//! their sorted sidecar stores 36-byte digest/slot records. v1 remains the default.

use super::{DecodedNodeCache, NodeStore, StorageError};
use brix_canon::{Digest, Domain};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const MAGIC: &[u8; 8] = b"BRIXPK01";
const END: &[u8; 8] = b"BRIXEND1";
const RECORD: u64 = 80;
const V2_MAGIC: &[u8; 8] = b"BRIXPK02";
const V2_END: &[u8; 8] = b"BRIXEND2";
const V2_PACK_RECORD: u64 = 76;
const V2_IDX_MAGIC: &[u8; 8] = b"BRIXIDX2";
const V2_IDX_RECORD: u64 = 36;
const V2_BLOCK_HEADER: u64 = 44;
const V2_BLOCK_BYTES: usize = 64 * 1024;
const BLOCK_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_V2_BLOCKS: usize = 1 << 20;
const FORMAT_MARKER: &str = "PACK_FORMAT";
const FOOTER: u64 = 56;
const MAX_BODY: u64 = 64 * 1024 * 1024;
const MAX_COUNT: u64 = 1 << 32;
const MAX_PACK: u64 = 1 << 48;
const IDX_MAGIC: &[u8; 8] = b"BRIXIDX1";
const IDX_HEADER: u64 = 8 + 8 + 32 + 256 * 4;
const IDX_CACHE_FILES: usize = 64;
const PACK_CACHE_FILES: usize = 32;
const BUCKET_READ: u64 = 256;
const KNOWN_CAP: usize = 1 << 18;

mod block_codec;
mod merge;
mod shared_index;
pub use merge::{MergePoint, PackMerge, MERGE_PACKS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PackFormat {
    V1,
    V2,
}

type LocatedPackEntry = (Arc<PathBuf>, Entry, PackFormat, Arc<Vec<BlockEntry>>);
type ScannedPack = (Vec<(Digest, Entry)>, Digest, PackFormat, Vec<BlockEntry>);

impl PackFormat {
    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::V1 => MAGIC,
            Self::V2 => V2_MAGIC,
        }
    }

    fn end_magic(self) -> &'static [u8; 8] {
        match self {
            Self::V1 => END,
            Self::V2 => V2_END,
        }
    }

    fn pack_record_len(self) -> u64 {
        match self {
            Self::V1 => RECORD,
            Self::V2 => V2_PACK_RECORD,
        }
    }

    fn idx_magic(self) -> &'static [u8; 8] {
        match self {
            Self::V1 => IDX_MAGIC,
            Self::V2 => V2_IDX_MAGIC,
        }
    }

    fn idx_record_len(self) -> u64 {
        match self {
            Self::V1 => RECORD,
            Self::V2 => V2_IDX_RECORD,
        }
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(not(unix))]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}
static NONCE: AtomicU64 = AtomicU64::new(0);

/// Actual filesystem work, shared by cloned handles to one store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreIoStats {
    /// Node read attempts (including legacy misses).
    pub reads: u64,
    /// Physical payload and metadata bytes read. Cache hits and logical slices of a decoded
    /// V2 block do not add bytes because they cause no additional filesystem read.
    pub bytes_read: u64,
    /// Newly appended node records (the historical objects-written counter).
    pub writes: u64,
    /// Bytes actually written, including physical pack framing and indexes.
    pub bytes_written: u64,
    /// Successful underlying file write calls, after bounded buffering.
    pub physical_writes: u64,
    pub files_synced: u64,
    pub directories_synced: u64,
    /// In-memory node cache hits.
    pub cache_hits: u64,
    /// In-memory node cache misses requiring disk reads.
    pub cache_misses: u64,
    /// Nodes evicted from in-memory cache to bound memory.
    pub evictions: u64,
}

#[derive(Debug, Default)]
struct Counters {
    reads: AtomicU64,
    bytes_read: AtomicU64,
    writes: AtomicU64,
    bytes_written: AtomicU64,
    physical_writes: AtomicU64,
    files_synced: AtomicU64,
    directories_synced: AtomicU64,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    evictions: AtomicU64,
}

#[derive(Debug)]
struct CountedFile {
    file: File,
    io: Arc<Counters>,
}
impl Write for CountedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.file.write(bytes)?;
        self.io.physical_writes.fetch_add(1, Ordering::Relaxed);
        self.io.bytes_written.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Clone, Debug)]
struct Entry {
    /// Physical byte offset in v1; logical `(block ordinal << 32 | offset)` in v2.
    offset: u64,
    length: u64,
    checksum: Digest,
}
#[derive(Clone, Debug)]
struct BlockEntry {
    raw_len: u32,
    stored_len: u32,
    codec: u8,
    checksum: Digest,
    payload_offset: u64,
}
/// One published pack: metadata only; records live in the sorted idx file.
#[derive(Debug)]
struct PackRef {
    path: Arc<PathBuf>,
    idx_path: PathBuf,
    /// Offset of the pack's own index region (upper bound for bodies).
    start: u64,
    count: u64,
    format: PackFormat,
    blocks: Arc<Vec<BlockEntry>>,
    fanout: Box<[u32; 256]>,
    /// In-memory membership filter over this pack's digests (no false negatives).
    /// Built for free at flush; for packs found at open it is built lazily once
    /// the pack has been probed `FILTER_AFTER_PROBES` times.
    filter: Option<Bloom>,
    /// In-memory sparse sample of the sorted idx (same lifetime as `filter`): lets a lookup
    /// read one small window of records instead of bisecting the idx with several reads.
    sparse: Option<Sparse>,
    probes: u32,
    /// Merged into another pack: its number stays used, but it is never read again.
    retired: bool,
}

/// Records between two samples of a [`Sparse`] table.
const SPARSE_STRIDE: u64 = 32;

/// The first 8 digest bytes (big-endian) of every `SPARSE_STRIDE`-th record of a pack's sorted
/// idx. Derived data only: it bounds where a digest can be, never whether it is present, so a
/// stale or damaged table can at worst miss a node (and the idx itself stays authoritative).
#[derive(Debug, Default)]
struct Sparse {
    prefixes: Vec<u64>,
}

fn digest_prefix(digest: &Digest) -> u64 {
    u64::from_be_bytes(digest.as_bytes()[..8].try_into().expect("32-byte digest"))
}

impl Sparse {
    /// Record indexes `[lo, hi)` (within `[lo0, hi0)`) that can hold `digest` in a pack of
    /// `count` sorted records.
    fn window(&self, digest: &Digest, count: u64, lo0: u64, hi0: u64) -> (u64, u64) {
        let target = digest_prefix(digest);
        // Samples strictly below the target prefix: the last of them is a record below the
        // digest, so the digest lies after it. The first sample above the target prefix is a
        // record above the digest, so the digest lies before it.
        let below = self.prefixes.partition_point(|&p| p < target) as u64;
        let at_or_below = self.prefixes.partition_point(|&p| p <= target) as u64;
        let lo = if below == 0 {
            0
        } else {
            (below - 1) * SPARSE_STRIDE + 1
        };
        let hi = if at_or_below as usize >= self.prefixes.len() {
            count
        } else {
            at_or_below * SPARSE_STRIDE
        };
        (lo.max(lo0), hi.min(hi0))
    }
}

/// Probes of an opened pack (via binary search) before its filter is built.
const FILTER_AFTER_PROBES: u32 = 256;

/// Plain Bloom filter keyed directly on (already uniform) digest bytes.
#[derive(Debug)]
struct Bloom {
    bits: Vec<u64>,
    mask: u64,
}

impl Bloom {
    const K: u32 = 5;

    fn with_capacity(count: u64) -> Self {
        // 16 bits per entry, rounded up to a power of two (>= 64 bits).
        let nbits = (count.max(1) * 16).next_power_of_two().max(64);
        Self {
            bits: vec![0; (nbits / 64) as usize],
            mask: nbits - 1,
        }
    }

    fn hashes(digest: &Digest) -> (u64, u64) {
        let b = digest.as_bytes();
        let h1 = u64::from_le_bytes(b[8..16].try_into().expect("32-byte digest"));
        let h2 = u64::from_le_bytes(b[16..24].try_into().expect("32-byte digest")) | 1;
        (h1, h2)
    }

    fn insert(&mut self, digest: &Digest) {
        let (h1, h2) = Self::hashes(digest);
        for i in 0..Self::K {
            let bit = h1.wrapping_add(u64::from(i).wrapping_mul(h2)) & self.mask;
            self.bits[(bit >> 6) as usize] |= 1 << (bit & 63);
        }
    }

    fn may_contain(&self, digest: &Digest) -> bool {
        let (h1, h2) = Self::hashes(digest);
        (0..Self::K).all(|i| {
            let bit = h1.wrapping_add(u64::from(i).wrapping_mul(h2)) & self.mask;
            self.bits[(bit >> 6) as usize] & (1 << (bit & 63)) != 0
        })
    }
}

/// Read every digest of an idx file (sequential) into a filter and a sparse sample table.
fn build_filter(idx_path: &Path, count: u64, format: PackFormat) -> io::Result<(Bloom, Sparse)> {
    let mut file = File::open(idx_path)?;
    file.seek(SeekFrom::Start(IDX_HEADER))?;
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    let mut bloom = Bloom::with_capacity(count);
    let mut sparse = Sparse::default();
    let mut record = vec![0; format.idx_record_len() as usize];
    for i in 0..count {
        reader.read_exact(&mut record)?;
        let digest = digest_at(&record, 0);
        bloom.insert(&digest);
        if i % SPARSE_STRIDE == 0 {
            sparse.prefixes.push(digest_prefix(&digest));
        }
    }
    Ok((bloom, sparse))
}
#[derive(Debug)]
struct Pending {
    path: PathBuf,
    writer: BufWriter<CountedFile>,
    entries: Vec<(Digest, Entry)>,
    lookup: BTreeMap<Digest, usize>,
    end: u64,
    format: PackFormat,
    blocks: Arc<Vec<BlockEntry>>,
    current_block: Vec<u8>,
    /// Read handle on the temporary pack, opened on the first read of a pending node and
    /// kept (the descriptor stays valid across the publish rename).
    reader: Option<Arc<File>>,
    /// Bytes of the pack known to have reached the file (`BufWriter` flushed up to here).
    flushed_end: u64,
}

impl Pending {
    fn write_v2_block(&mut self, raw: &[u8]) -> io::Result<u32> {
        if raw.is_empty() || raw.len() as u64 > MAX_BODY || self.blocks.len() >= MAX_V2_BLOCKS {
            return Err(invalid("v2 block exceeds format bounds"));
        }
        let compressed = block_codec::compress(raw);
        let (codec, stored) = if compressed.len() < raw.len() {
            (1u8, compressed.as_slice())
        } else {
            (0u8, raw)
        };
        let ordinal =
            u32::try_from(self.blocks.len()).map_err(|_| invalid("v2 block ordinal overflow"))?;
        let stored_len =
            u32::try_from(stored.len()).map_err(|_| invalid("v2 encoded block overflow"))?;
        let payload_offset = self
            .end
            .checked_add(V2_BLOCK_HEADER)
            .ok_or_else(|| invalid("v2 pack length overflow"))?;
        self.end = payload_offset
            .checked_add(u64::from(stored_len))
            .ok_or_else(|| invalid("v2 pack length overflow"))?;
        let checksum = Digest::of(Domain::Value, stored);
        self.writer.write_all(&(raw.len() as u32).to_be_bytes())?;
        self.writer.write_all(&stored_len.to_be_bytes())?;
        self.writer.write_all(&[codec, 0, 0, 0])?;
        self.writer.write_all(checksum.as_bytes())?;
        self.writer.write_all(stored)?;
        Arc::make_mut(&mut self.blocks).push(BlockEntry {
            raw_len: raw.len() as u32,
            stored_len,
            codec,
            checksum,
            payload_offset,
        });
        Ok(ordinal)
    }

    fn flush_current_block(&mut self) -> io::Result<()> {
        if !self.current_block.is_empty() {
            let block = std::mem::take(&mut self.current_block);
            self.write_v2_block(&block)?;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct State {
    packs: Vec<PackRef>,
    /// Which small packs may hold a digest; derived from their idx files.
    shared: shared_index::SharedIndex,
    unopened_packs: Vec<PathBuf>,
    /// A pack in view was gone when the directory was listed again. Whatever was remembered of
    /// its nodes outside this state may be wrong until the next `reload_from_disk`.
    packs_vanished: bool,
    /// A merge failed on this handle, which then leaves the packs as they are.
    merging_failed: bool,
    /// Bounded LRU of open idx files, most recent last: (pack number, file).
    idx_files: Vec<(usize, File)>,
    /// Bounded cache of open pack files (positional reads, no shared offset).
    pack_files: Vec<(Arc<PathBuf>, Arc<File>)>,
    /// Digests recently confirmed present in a published pack (bounded; cleared when
    /// full). Packs are immutable and never removed while open, so a positive entry
    /// cannot go stale; it only saves repeated index lookups of shared subtrees.
    // Membership tests only (never iterated).
    #[allow(clippy::disallowed_types)]
    known: std::collections::HashSet<Digest>,
    pending: Option<Pending>,
    writer_format: PackFormat,
    root_synced: bool,
    // Point lookups and FIFO eviction only (never iterated).
    #[allow(clippy::disallowed_types)]
    node_cache: std::collections::HashMap<Digest, Vec<u8>>,
    cache_lru: std::collections::VecDeque<Digest>,
    max_cached_nodes: usize,
    /// Accounted bytes of `node_cache` (payload plus [`RAW_ENTRY_OVERHEAD`] per entry).
    cached_bytes: usize,
    max_cached_bytes: usize,
    /// Bounded LRU of decoded v2 blocks, shared with cloned store handles.
    block_cache: std::collections::VecDeque<(PathBuf, u32, Arc<Vec<u8>>)>,
    block_cache_bytes: usize,
}

/// Accounted per-entry overhead of the raw node cache (map slot, queue slot, `Vec` header
/// and allocator rounding).
const RAW_ENTRY_OVERHEAD: usize = 128;

impl State {
    fn cached_block(&mut self, path: &Path, ordinal: u32) -> Option<Arc<Vec<u8>>> {
        let index = self
            .block_cache
            .iter()
            .position(|(cached_path, cached_ordinal, _)| {
                cached_path == path && *cached_ordinal == ordinal
            })?;
        let block = self.block_cache.remove(index)?;
        let bytes = block.2.clone();
        self.block_cache.push_back(block);
        Some(bytes)
    }

    fn cache_block(&mut self, path: &Path, ordinal: u32, bytes: Arc<Vec<u8>>) {
        if bytes.len() > BLOCK_CACHE_BYTES {
            return;
        }
        if let Some(index) = self
            .block_cache
            .iter()
            .position(|(cached_path, cached_ordinal, _)| {
                cached_path == path && *cached_ordinal == ordinal
            })
        {
            if let Some(old) = self.block_cache.remove(index) {
                self.block_cache_bytes = self.block_cache_bytes.saturating_sub(old.2.len());
            }
        }
        self.block_cache_bytes += bytes.len();
        self.block_cache
            .push_back((path.to_path_buf(), ordinal, bytes));
        while self.block_cache_bytes > BLOCK_CACHE_BYTES {
            let Some((_, _, evicted)) = self.block_cache.pop_front() else {
                break;
            };
            self.block_cache_bytes = self.block_cache_bytes.saturating_sub(evicted.len());
        }
    }

    fn clear_block_cache(&mut self) {
        self.block_cache.clear();
        self.block_cache_bytes = 0;
    }

    fn cache_insert(&mut self, digest: Digest, bytes: Vec<u8>, io: &Counters) {
        let cost = bytes.len() + RAW_ENTRY_OVERHEAD;
        if cost > self.max_cached_bytes {
            return;
        }
        match self.node_cache.insert(digest, bytes) {
            None => self.cache_lru.push_back(digest),
            Some(old) => self.cached_bytes -= old.len() + RAW_ENTRY_OVERHEAD,
        }
        self.cached_bytes += cost;
        self.cache_evict(io);
    }

    fn cache_evict(&mut self, io: &Counters) {
        while self.node_cache.len() > self.max_cached_nodes
            || self.cached_bytes > self.max_cached_bytes
        {
            let Some(old) = self.cache_lru.pop_front() else {
                break;
            };
            if let Some(b) = self.node_cache.remove(&old) {
                self.cached_bytes -= b.len() + RAW_ENTRY_OVERHEAD;
                io.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Shared open handle for a published pack (bounded cache, most recent last).
    fn pack_file(&mut self, path: &Arc<PathBuf>) -> io::Result<Arc<File>> {
        if let Some(i) = self
            .pack_files
            .iter()
            .position(|(p, _)| Arc::ptr_eq(p, path))
        {
            let item = self.pack_files.remove(i);
            let file = item.1.clone();
            self.pack_files.push(item);
            return Ok(file);
        }
        let file = Arc::new(File::open(path.as_ref())?);
        if self.pack_files.len() >= PACK_CACHE_FILES {
            self.pack_files.remove(0);
        }
        self.pack_files.push((path.clone(), file.clone()));
        Ok(file)
    }

    /// Locate a node in pack `n`: fanout range, then binary search by positional
    /// reads. Every hit is bounds-checked against the owning pack.
    fn find_in_pack(&mut self, n: usize, digest: &Digest) -> io::Result<Option<LocatedPackEntry>> {
        let first = digest.as_bytes()[0] as usize;
        let pack = &self.packs[n];
        if pack.retired {
            return Ok(None);
        }
        let lo = if first == 0 {
            0
        } else {
            u64::from(pack.fanout[first - 1])
        };
        let hi = u64::from(pack.fanout[first]);
        if lo >= hi {
            return Ok(None);
        }
        let (path, start, idx_path, format, blocks) = (
            pack.path.clone(),
            pack.start,
            pack.idx_path.clone(),
            pack.format,
            pack.blocks.clone(),
        );
        let idx_record_len = format.idx_record_len();
        if self.packs[n].filter.is_none() {
            let pack = &mut self.packs[n];
            pack.probes = pack.probes.saturating_add(1);
            if pack.probes > FILTER_AFTER_PROBES {
                let (filter, sparse) = build_filter(&pack.idx_path, pack.count, pack.format)?;
                pack.filter = Some(filter);
                pack.sparse = Some(sparse);
            }
        }
        if let Some(filter) = &self.packs[n].filter {
            if !filter.may_contain(digest) {
                return Ok(None);
            }
        }
        let slot = match self.idx_files.iter().position(|(id, _)| *id == n) {
            Some(i) => i,
            None => {
                if self.idx_files.len() >= IDX_CACHE_FILES {
                    self.idx_files.remove(0);
                }
                self.idx_files.push((n, File::open(&idx_path)?));
                self.idx_files.len() - 1
            }
        };
        let last = self.idx_files.len() - 1;
        self.idx_files.swap(slot, last);
        let file = &self.idx_files[last].1;
        let (mut lo, mut hi) = (lo, hi);
        if let Some(sparse) = &self.packs[n].sparse {
            (lo, hi) = sparse.window(digest, self.packs[n].count, lo, hi);
            if lo >= hi {
                return Ok(None);
            }
        }
        // Narrow large buckets with single-record positional reads, then read
        // the remaining (at most BUCKET_READ) records in one syscall.
        while hi - lo > BUCKET_READ {
            let mid = lo + (hi - lo) / 2;
            let mut digest_bytes = [0u8; 32];
            read_exact_at(file, &mut digest_bytes, IDX_HEADER + mid * idx_record_len)?;
            match Digest::from_bytes(digest_bytes).cmp(digest) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    lo = mid;
                    hi = mid + 1;
                }
            }
        }
        let mut bucket = vec![0u8; ((hi - lo) * idx_record_len) as usize];
        read_exact_at(file, &mut bucket, IDX_HEADER + lo * idx_record_len)?;
        let base = lo;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let at = ((mid - base) * idx_record_len) as usize;
            let record = &bucket[at..at + idx_record_len as usize];
            let found = digest_at(record, 0);
            match found.cmp(digest) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let entry = match format {
                        PackFormat::V1 => Entry {
                            offset: u64_at(record, 32),
                            length: u64_at(record, 40),
                            checksum: digest_at(record, 48),
                        },
                        PackFormat::V2 => {
                            let ordinal = u64::from(u32::from_be_bytes(
                                record[32..36].try_into().expect("fixed framing"),
                            ));
                            if ordinal >= self.packs[n].count {
                                return Err(invalid("v2 idx slot out of bounds"));
                            }
                            let pack_file = self.pack_file(&path)?;
                            let mut inline = [0u8; V2_PACK_RECORD as usize];
                            read_exact_at(
                                &pack_file,
                                &mut inline,
                                start + ordinal * V2_PACK_RECORD,
                            )?;
                            if digest_at(&inline, 0) != *digest {
                                return Err(invalid("v2 idx digest does not match pack record"));
                            }
                            Entry {
                                offset: u64_at(&inline, 32),
                                length: u64::from(u32::from_be_bytes(
                                    inline[40..44].try_into().expect("fixed framing"),
                                )),
                                checksum: digest_at(&inline, 44),
                            }
                        }
                    };
                    validate_entry(format, &entry, start, &blocks)?;
                    return Ok(Some((path, entry, format, blocks)));
                }
            }
        }
        Ok(None)
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            packs: Vec::new(),
            shared: Default::default(),
            unopened_packs: Vec::new(),
            packs_vanished: false,
            merging_failed: false,
            idx_files: Vec::new(),
            pack_files: Vec::new(),
            #[allow(clippy::disallowed_types)]
            known: std::collections::HashSet::new(),
            pending: None,
            writer_format: PackFormat::V1,
            root_synced: false,
            #[allow(clippy::disallowed_types)]
            node_cache: std::collections::HashMap::new(),
            cache_lru: std::collections::VecDeque::new(),
            max_cached_nodes: 65_536,
            cached_bytes: 0,
            max_cached_bytes: usize::MAX,
            block_cache: std::collections::VecDeque::new(),
            block_cache_bytes: 0,
        }
    }
}

/// Durable, content-addressed node packs with legacy `objects/xx/*.bin` reads.
/// Call `flush` before publishing any root referencing new nodes. One successful
/// nonempty flush uses one file sync and one directory sync (plus the root
/// directory on the handle's first flush). Failed I/O permanently poisons the
/// shared handle. Reopen to recover; abandoned temporary packs are ignored.
/// Independent writers must be serialized by the caller (WorldSession's lock).
#[derive(Clone, Debug)]
pub struct FileNodeStore {
    objects_dir: PathBuf,
    read_only: bool,
    state: Arc<Mutex<State>>,
    failed: Arc<AtomicBool>,
    /// Set when the latched failure was damage (checksum/format), not an OS I/O error.
    corrupt: Arc<AtomicBool>,
    io: Arc<Counters>,
    /// Legacy `objects/xx/` shard directories that existed at open (legacy files are
    /// read-only history; shards created after open are not consulted until reopen).
    legacy_shards: Arc<Vec<AtomicBool>>,
    /// Decoded-node cache for store-aware trie reads made directly through this handle
    /// (the base relations). Shared by clones; capacity 0 (disabled) until
    /// [`FileNodeStore::set_decoded_cache_capacity`].
    decoded: Arc<DecodedNodeCache>,
}

mod gc;
pub use gc::StoreVerifyReport;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn read_writer_format(objects_dir: &Path) -> io::Result<PackFormat> {
    let marker = objects_dir.join(FORMAT_MARKER);
    let metadata = match fs::metadata(&marker) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(PackFormat::V1),
        Err(error) => return Err(error),
    };
    if metadata.len() != b"BRIXPACK2\n".len() as u64 {
        return Err(invalid("invalid pack format marker"));
    }
    match fs::read(marker) {
        Ok(bytes) if bytes == b"BRIXPACK2\n" => Ok(PackFormat::V2),
        Ok(bytes) if bytes == b"BRIXPACK1\n" => Ok(PackFormat::V1),
        Ok(_) => Err(invalid("invalid pack format marker")),
        Err(error) => Err(error),
    }
}
fn chain_start() -> Digest {
    Digest::of(Domain::Value, b"brix:pack:index:v1")
}
fn chain_next(previous: Digest, record: &[u8; 80]) -> Digest {
    let mut bytes = [0; 112];
    bytes[..32].copy_from_slice(previous.as_bytes());
    bytes[32..].copy_from_slice(record);
    Digest::of(Domain::Value, &bytes)
}
fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(bytes[offset..offset + 8].try_into().expect("fixed framing"))
}
fn digest_at(bytes: &[u8], offset: usize) -> Digest {
    Digest::from_bytes(
        bytes[offset..offset + 32]
            .try_into()
            .expect("fixed framing"),
    )
}
fn chain_start_v2() -> Digest {
    Digest::of(Domain::Value, b"brix:pack:index:v2")
}
fn chain_next_v2(previous: Digest, record: &[u8]) -> Digest {
    debug_assert!(record.len() <= V2_PACK_RECORD as usize);
    let mut bytes = [0u8; 32 + V2_PACK_RECORD as usize];
    bytes[..32].copy_from_slice(previous.as_bytes());
    bytes[32..32 + record.len()].copy_from_slice(record);
    Digest::of(Domain::Value, &bytes[..32 + record.len()])
}
fn idx_chain_start_v2() -> Digest {
    Digest::of(Domain::Value, b"brix:pack:idx:v2")
}
fn validate_entry(
    format: PackFormat,
    entry: &Entry,
    index_start: u64,
    blocks: &[BlockEntry],
) -> io::Result<()> {
    match format {
        PackFormat::V1 => {
            if entry.offset < 8
                || entry.length == 0
                || entry.length > MAX_BODY
                || entry
                    .offset
                    .checked_add(entry.length)
                    .is_none_or(|end| end > index_start)
            {
                return Err(invalid("idx record out of pack bounds"));
            }
        }
        PackFormat::V2 => {
            let ordinal = (entry.offset >> 32) as usize;
            let offset = entry.offset as u32 as u64;
            let block = blocks
                .get(ordinal)
                .ok_or_else(|| invalid("v2 entry block ordinal out of bounds"))?;
            if entry.length == 0
                || entry.length > MAX_BODY
                || offset
                    .checked_add(entry.length)
                    .is_none_or(|end| end > u64::from(block.raw_len))
            {
                return Err(invalid("v2 entry out of decoded block bounds"));
            }
        }
    }
    Ok(())
}

fn encode_v2_pack_entry(digest: &Digest, entry: &Entry) -> [u8; V2_PACK_RECORD as usize] {
    let mut bytes = [0; V2_PACK_RECORD as usize];
    bytes[..32].copy_from_slice(digest.as_bytes());
    bytes[32..40].copy_from_slice(&entry.offset.to_be_bytes());
    bytes[40..44].copy_from_slice(&(entry.length as u32).to_be_bytes());
    bytes[44..].copy_from_slice(entry.checksum.as_bytes());
    bytes
}
fn encode_entry(digest: &Digest, entry: &Entry) -> [u8; 80] {
    let mut bytes = [0; 80];
    bytes[..32].copy_from_slice(digest.as_bytes());
    bytes[32..40].copy_from_slice(&entry.offset.to_be_bytes());
    bytes[40..48].copy_from_slice(&entry.length.to_be_bytes());
    bytes[48..].copy_from_slice(entry.checksum.as_bytes());
    bytes
}

impl FileNodeStore {
    pub fn new(root_dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::open(root_dir.as_ref(), false)
    }

    /// Open an existing store with deferred pack/index validation. This handle
    /// does not repair indexes or write packs.
    pub fn open_read_only_lazy(root_dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::open(root_dir.as_ref(), true)
    }

    fn open(root_dir: &Path, read_only: bool) -> io::Result<Self> {
        let objects_dir = root_dir.join("objects");
        if !read_only {
            fs::create_dir_all(&objects_dir)?;
        }
        let writer_format = read_writer_format(&objects_dir)?;
        let store = Self {
            objects_dir,
            read_only,
            state: Arc::new(Mutex::new(State::default())),
            failed: Arc::new(AtomicBool::new(false)),
            corrupt: Arc::new(AtomicBool::new(false)),
            io: Arc::new(Counters::default()),
            legacy_shards: Arc::new((0..256).map(|_| AtomicBool::new(false)).collect()),
            decoded: Arc::new(DecodedNodeCache::new(0)),
        };
        store
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?
            .writer_format = writer_format;
        let mut state = store
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        let (packs, shards) = store.list_packs()?;
        for shard in shards {
            store.legacy_shards[shard as usize].store(true, Ordering::Relaxed);
        }
        if read_only {
            state.unopened_packs = packs;
        } else {
            for path in packs {
                match store.open_pack(&path) {
                    Ok(pack) => state.add_pack(pack),
                    // Merged into another pack since it was listed.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        store.relist(&mut state)?;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        drop(state);
        Ok(store)
    }

    fn find_published(
        &self,
        state: &mut State,
        digest: &Digest,
    ) -> io::Result<Option<LocatedPackEntry>> {
        self.relisting(state, |state| self.search_packs(state, digest))
    }

    fn search_packs(
        &self,
        state: &mut State,
        digest: &Digest,
    ) -> io::Result<Option<LocatedPackEntry>> {
        if let Some(entry) = state.find(digest, 0, &self.io)? {
            return Ok(Some(entry));
        }
        while !state.unopened_packs.is_empty() {
            let index = state.packs.len();
            // One at a time while few are open, then as many again as are open already: a
            // search this deep would otherwise extend the shared index over and over.
            let more = if index < shared_index::LIST_AFTER_PACKS {
                1
            } else {
                index
            };
            for opened in 0..more {
                let Some(path) = state.unopened_packs.pop() else {
                    break;
                };
                match self.open_pack(&path) {
                    Ok(pack) => state.add_pack(pack),
                    Err(error) => {
                        state.unopened_packs.push(path);
                        if opened == 0 {
                            return Err(error);
                        }
                        // Damage in a pack the search may never need is reported once it does.
                        break;
                    }
                }
            }
            if let Some(entry) = state.find(digest, index, &self.io)? {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    /// Opt in to compact v2 packs for future writes. Existing packs remain readable
    /// and unchanged. The selection is shared by clones and persisted for later opens.
    /// A pending pack prevents a mode switch so it can never be published with a
    /// different framing than the one it started with.
    pub fn enable_compact_storage(&mut self) -> io::Result<()> {
        self.require_writable()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        self.check()?;
        if state.writer_format == PackFormat::V2 {
            return Ok(());
        }
        if state.pending.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot change pack format while a pack has pending nodes",
            ));
        }
        let marker = self.objects_dir.join(FORMAT_MARKER);
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .objects_dir
            .join(format!("{FORMAT_MARKER}.{nonce}.tmp"));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(b"BRIXPACK2\n")?;
        file.sync_all()?;
        fs::rename(&tmp, &marker)?;
        File::open(&self.objects_dir)?.sync_all()?;
        state.writer_format = PackFormat::V2;
        Ok(())
    }

    /// Read and validate only the pack footer; returns (index start, count, chain).
    fn read_footer(&self, file: &mut File, format: PackFormat) -> io::Result<(u64, u64, Digest)> {
        let size = file.metadata()?.len();
        if !(8 + format.pack_record_len() + FOOTER..=MAX_PACK).contains(&size) {
            return Err(invalid("invalid pack size"));
        }
        file.seek(SeekFrom::Start(size - FOOTER))?;
        let mut footer = [0; FOOTER as usize];
        file.read_exact(&mut footer)?;
        let start = u64_at(&footer, 0);
        let count = u64_at(&footer, 8);
        if &footer[48..] != format.end_magic()
            || count == 0
            || count > MAX_COUNT
            || start < 8
            || count
                .checked_mul(format.pack_record_len())
                .and_then(|n| start.checked_add(n))
                .and_then(|n| n.checked_add(FOOTER))
                != Some(size)
        {
            return Err(invalid("invalid pack footer"));
        }
        self.io.bytes_read.fetch_add(FOOTER, Ordering::Relaxed);
        Ok((start, count, digest_at(&footer, 16)))
    }

    /// Scan bounded v2 block headers without reading their payloads.
    fn scan_blocks(&self, file: &File, index_start: u64) -> io::Result<Vec<BlockEntry>> {
        let mut blocks = Vec::new();
        let mut position = 8u64;
        while position < index_start {
            if blocks.len() >= MAX_V2_BLOCKS {
                return Err(invalid("v2 block directory exceeds limit"));
            }
            let mut header = [0u8; V2_BLOCK_HEADER as usize];
            read_exact_at(file, &mut header, position)?;
            let raw_len = u32::from_be_bytes(header[0..4].try_into().expect("fixed framing"));
            let stored_len = u32::from_be_bytes(header[4..8].try_into().expect("fixed framing"));
            let codec = header[8];
            let reserved = &header[9..12];
            let checksum = digest_at(&header, 12);
            let payload_offset = position + V2_BLOCK_HEADER;
            let next = payload_offset
                .checked_add(u64::from(stored_len))
                .filter(|end| *end <= index_start)
                .ok_or_else(|| invalid("v2 block payload out of bounds"))?;
            if raw_len == 0
                || u64::from(raw_len) > MAX_BODY
                || stored_len == 0
                || reserved != [0, 0, 0]
                || !matches!(codec, 0 | 1)
                || (codec == 0 && stored_len != raw_len)
                || (codec == 1 && stored_len >= raw_len)
            {
                return Err(invalid("invalid v2 block header"));
            }
            blocks.push(BlockEntry {
                raw_len,
                stored_len,
                codec,
                checksum,
                payload_offset,
            });
            position = next;
        }
        if position != index_start {
            return Err(invalid("v2 blocks do not end at inline index"));
        }
        if blocks.is_empty() {
            return Err(invalid("v2 pack has no data blocks"));
        }
        self.io.bytes_read.fetch_add(
            (blocks.len() as u64).saturating_mul(V2_BLOCK_HEADER),
            Ordering::Relaxed,
        );
        Ok(blocks)
    }

    fn pack_format(&self, file: &mut File) -> io::Result<PackFormat> {
        let mut magic = [0u8; 8];
        file.read_exact(&mut magic)?;
        let format = if &magic == MAGIC {
            Ok(PackFormat::V1)
        } else if &magic == V2_MAGIC {
            Ok(PackFormat::V2)
        } else {
            Err(invalid("invalid pack version"))
        }?;
        self.io.bytes_read.fetch_add(8, Ordering::Relaxed);
        Ok(format)
    }

    /// Full validation of a pack's own index; O(count). Used to (re)build an idx.
    fn scan_pack(&self, path: &Path) -> io::Result<ScannedPack> {
        let mut file = File::open(path)?;
        let format = self.pack_format(&mut file)?;
        let (start, count, footer_chain) = self.read_footer(&mut file, format)?;
        let blocks = if format == PackFormat::V2 {
            self.scan_blocks(&file, start)?
        } else {
            Vec::new()
        };
        let record_len = format.pack_record_len() as usize;
        let mut position = start;
        let mut chain = if format == PackFormat::V1 {
            chain_start()
        } else {
            chain_start_v2()
        };
        let mut expected_offset = 8u64;
        let mut previous_logical = None;
        let mut previous_block = None;
        let mut expected_block_offset = 0u64;
        let mut block_entry_counts = vec![0usize; blocks.len()];
        let mut block_is_whole_node = vec![false; blocks.len()];
        let mut entries = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let mut record = vec![0; record_len];
            read_exact_at(&file, &mut record, position)?;
            position += record_len as u64;
            chain = if format == PackFormat::V1 {
                chain_next(chain, record.as_slice().try_into().expect("v1 record size"))
            } else {
                chain_next_v2(chain, &record)
            };
            let entry = if format == PackFormat::V1 {
                Entry {
                    offset: u64_at(&record, 32),
                    length: u64_at(&record, 40),
                    checksum: digest_at(&record, 48),
                }
            } else {
                Entry {
                    offset: u64_at(&record, 32),
                    length: u64::from(u32::from_be_bytes(
                        record[40..44].try_into().expect("fixed framing"),
                    )),
                    checksum: digest_at(&record, 44),
                }
            };
            if format == PackFormat::V1 {
                if entry.offset != expected_offset || entry.length == 0 || entry.length > MAX_BODY {
                    return Err(invalid("invalid pack record bounds"));
                }
                expected_offset = entry
                    .offset
                    .checked_add(entry.length)
                    .filter(|end| *end <= start)
                    .ok_or_else(|| invalid("pack body out of bounds"))?;
            } else {
                validate_entry(format, &entry, start, &blocks)?;
                if previous_logical.is_some_and(|previous| previous >= entry.offset) {
                    return Err(invalid("v2 pack records are not in body order"));
                }
                previous_logical = Some(entry.offset);
                let ordinal = (entry.offset >> 32) as usize;
                let block_offset = u64::from(entry.offset as u32);
                match previous_block {
                    Some(previous) if ordinal == previous => {
                        if block_offset != expected_block_offset {
                            return Err(invalid("v2 nodes are not contiguous within block"));
                        }
                    }
                    Some(previous) if ordinal == previous + 1 => {
                        if expected_block_offset != u64::from(blocks[previous].raw_len)
                            || block_offset != 0
                        {
                            return Err(invalid("v2 block coverage is not contiguous"));
                        }
                    }
                    None if ordinal == 0 && block_offset == 0 => {}
                    _ => return Err(invalid("v2 block records are not contiguous")),
                }
                expected_block_offset = block_offset + entry.length;
                previous_block = Some(ordinal);
                block_entry_counts[ordinal] += 1;
                if entry.offset as u32 == 0 && entry.length == u64::from(blocks[ordinal].raw_len) {
                    block_is_whole_node[ordinal] = true;
                }
            }
            entries.push((digest_at(&record, 0), entry));
        }
        if format == PackFormat::V1 && expected_offset != start {
            return Err(invalid("pack bodies do not end at index"));
        }
        if format == PackFormat::V2 {
            if previous_block != Some(blocks.len() - 1)
                || expected_block_offset != u64::from(blocks.last().unwrap().raw_len)
            {
                return Err(invalid("v2 block directory is not fully referenced"));
            }
            for (ordinal, block) in blocks.iter().enumerate() {
                if block.raw_len as usize > V2_BLOCK_BYTES
                    && (block_entry_counts[ordinal] != 1 || !block_is_whole_node[ordinal])
                {
                    return Err(invalid("oversized v2 block is not one whole node"));
                }
                if block_entry_counts[ordinal] == 0 {
                    return Err(invalid("unreferenced v2 block"));
                }
            }
        }
        if chain != footer_chain {
            return Err(invalid("pack index checksum mismatch"));
        }
        self.io
            .bytes_read
            .fetch_add(count * format.pack_record_len(), Ordering::Relaxed);
        Ok((entries, footer_chain, format, blocks))
    }

    /// Open one published pack: footer + idx header only; rebuild idx if unusable.
    fn open_pack(&self, path: &Path) -> io::Result<PackRef> {
        let mut file = File::open(path)?;
        let format = self.pack_format(&mut file)?;
        let (start, count, chain) = self.read_footer(&mut file, format)?;
        let blocks = if format == PackFormat::V2 {
            Arc::new(self.scan_blocks(&file, start)?)
        } else {
            Arc::new(Vec::new())
        };
        let idx_path = path.with_extension("idx");
        let fanout = match self.read_idx_header(&idx_path, count, &chain, format) {
            Ok(fanout) => fanout,
            Err(error) if self.read_only => return Err(error),
            Err(_) => {
                let (mut entries, chain, _, _) = self.scan_pack(path)?;
                let tmp = self.write_idx_tmp(&idx_path, &mut entries, &chain, format)?;
                File::open(&tmp)?.sync_all()?;
                fs::rename(&tmp, &idx_path)?;
                self.read_idx_header(&idx_path, count, &chain, format)?
            }
        };
        Ok(PackRef {
            path: Arc::new(path.to_path_buf()),
            idx_path,
            start,
            count,
            format,
            blocks,
            fanout,
            filter: None,
            sparse: None,
            probes: 0,
            retired: false,
        })
    }

    fn read_idx_header(
        &self,
        idx_path: &Path,
        count: u64,
        chain: &Digest,
        format: PackFormat,
    ) -> io::Result<Box<[u32; 256]>> {
        let mut file = File::open(idx_path)?;
        let size = file.metadata()?.len();
        if count
            .checked_mul(format.idx_record_len())
            .and_then(|n| n.checked_add(IDX_HEADER + 32))
            != Some(size)
        {
            return Err(invalid("idx size mismatch"));
        }
        let mut header = vec![0; IDX_HEADER as usize];
        file.read_exact(&mut header)?;
        self.io.bytes_read.fetch_add(IDX_HEADER, Ordering::Relaxed);
        if &header[..8] != format.idx_magic()
            || u64_at(&header, 8) != count
            || digest_at(&header, 16) != *chain
        {
            return Err(invalid("idx header does not match pack"));
        }
        let mut fanout = Box::new([0u32; 256]);
        let mut previous = 0u32;
        for (i, slot) in fanout.iter_mut().enumerate() {
            let at = 48 + i * 4;
            let v = u32::from_be_bytes(header[at..at + 4].try_into().expect("fixed framing"));
            if v < previous {
                return Err(invalid("idx fanout not monotone"));
            }
            *slot = v;
            previous = v;
        }
        if u64::from(previous) != count {
            return Err(invalid("idx fanout total mismatch"));
        }
        Ok(fanout)
    }

    /// Write a sorted idx to a unique temp file; the caller makes it durable and renames it.
    fn write_idx_tmp(
        &self,
        idx_path: &Path,
        entries: &mut [(Digest, Entry)],
        pack_chain: &Digest,
        format: PackFormat,
    ) -> io::Result<PathBuf> {
        let v2_records = if format == PackFormat::V2 {
            let mut records: Vec<_> = entries
                .iter()
                .enumerate()
                .map(|(slot, (digest, _))| (*digest, slot as u32))
                .collect();
            // Slots break digest ties in body order, preserving the old stable
            // sort's exact bytes without a second sort of the larger entries.
            records.sort_unstable_by_key(|record| *record);
            let mut destination_of_slot = vec![0usize; entries.len()];
            for (destination, (_, slot)) in records.iter().enumerate() {
                destination_of_slot[*slot as usize] = destination;
            }
            for slot in 0..entries.len() {
                while destination_of_slot[slot] != slot {
                    let destination = destination_of_slot[slot];
                    entries.swap(slot, destination);
                    destination_of_slot.swap(slot, destination);
                }
            }
            Some(records)
        } else {
            entries.sort_by_key(|a| a.0);
            None
        };
        let mut fanout = [0u32; 256];
        for (digest, _) in entries.iter() {
            fanout[digest.as_bytes()[0] as usize] += 1;
        }
        let mut total = 0u32;
        for slot in &mut fanout {
            total += *slot;
            *slot = total;
        }
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let tmp = idx_path.with_extension(format!("{}.{nonce}.tmp", std::process::id()));
        let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let mut writer = BufWriter::with_capacity(
            64 * 1024,
            CountedFile {
                file,
                io: self.io.clone(),
            },
        );
        writer.write_all(format.idx_magic())?;
        writer.write_all(&(entries.len() as u64).to_be_bytes())?;
        writer.write_all(pack_chain.as_bytes())?;
        for v in fanout {
            writer.write_all(&v.to_be_bytes())?;
        }
        let mut chain = if format == PackFormat::V1 {
            chain_start()
        } else {
            idx_chain_start_v2()
        };
        if format == PackFormat::V1 {
            for (digest, entry) in entries.iter() {
                let record = encode_entry(digest, entry);
                writer.write_all(&record)?;
                chain = chain_next(chain, &record);
            }
        } else if let Some(records) = v2_records {
            for (digest, slot) in records {
                let mut record = [0u8; V2_IDX_RECORD as usize];
                record[..32].copy_from_slice(digest.as_bytes());
                record[32..].copy_from_slice(&slot.to_be_bytes());
                writer.write_all(&record)?;
                chain = chain_next_v2(chain, &record);
            }
        }
        writer.write_all(chain.as_bytes())?;
        writer.flush()?;
        Ok(tmp)
    }

    /// Audit: re-derive every idx from its pack (O(total nodes)) and require
    /// byte equality. Never called on the open or lookup paths.
    pub fn verify_indexes(&self) -> io::Result<()> {
        self.require_writable()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        self.each_pack(&mut state, |pack| self.verify_index(&pack.path))?;
        Ok(())
    }

    fn verify_index(&self, pack: &Path) -> io::Result<()> {
        let idx = pack.with_extension("idx");
        let (mut entries, chain, format, _) = self.scan_pack(pack)?;
        let tmp = self.write_idx_tmp(&idx, &mut entries, &chain, format)?;
        let expected = fs::read(&tmp);
        let _ = fs::remove_file(&tmp);
        if expected? != fs::read(&idx)? {
            return Err(invalid(&format!(
                "{} does not match its pack; delete it and it is made again from the pack",
                idx.display()
            )));
        }
        Ok(())
    }

    /// Number of pack indexes opened by this handle and its clones.
    pub fn opened_pack_indexes(&self) -> usize {
        self.state
            .lock()
            .expect("poisoned pack index")
            .live_packs()
            .count()
    }

    pub fn io_stats(&self) -> StoreIoStats {
        StoreIoStats {
            reads: self.io.reads.load(Ordering::Relaxed),
            bytes_read: self.io.bytes_read.load(Ordering::Relaxed),
            writes: self.io.writes.load(Ordering::Relaxed),
            bytes_written: self.io.bytes_written.load(Ordering::Relaxed),
            physical_writes: self.io.physical_writes.load(Ordering::Relaxed),
            files_synced: self.io.files_synced.load(Ordering::Relaxed),
            directories_synced: self.io.directories_synced.load(Ordering::Relaxed),
            cache_hits: self.io.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.io.cache_misses.load(Ordering::Relaxed),
            evictions: self.io.evictions.load(Ordering::Relaxed),
        }
    }

    /// Set maximum number of nodes cached in memory. Evicts excess nodes immediately.
    pub fn set_cache_capacity(&self, max_nodes: usize) {
        if let Ok(mut state) = self.state.lock() {
            state.max_cached_nodes = max_nodes;
            state.cache_evict(&self.io);
        }
    }

    /// Bound the raw node cache by accounted bytes instead of node count (payload plus a
    /// fixed per-entry overhead). Evicts immediately when shrinking.
    pub fn set_cache_budget_bytes(&self, max_bytes: usize) {
        if let Ok(mut state) = self.state.lock() {
            state.max_cached_nodes = usize::MAX;
            state.max_cached_bytes = max_bytes;
            state.cache_evict(&self.io);
        }
    }

    /// Bound the decoded-node cache used by store-aware reads through this handle (0
    /// disables it). Shared by all clones; evicts immediately when shrinking.
    pub fn set_decoded_cache_capacity(&self, cap_bytes: usize) {
        self.decoded.set_capacity(cap_bytes);
    }

    /// Number of nodes currently resident in the in-memory cache.
    pub fn cached_nodes_count(&self) -> usize {
        self.state.lock().map_or(0, |s| s.node_cache.len())
    }

    pub fn objects_dir(&self) -> &Path {
        &self.objects_dir
    }

    fn object_path(&self, digest: &Digest) -> PathBuf {
        let hex = digest.to_hex();
        self.objects_dir
            .join(&hex[..2])
            .join(format!("{}.bin", &hex[2..]))
    }

    fn legacy_shard_present(&self, digest: &Digest) -> bool {
        self.legacy_shards[digest.as_bytes()[0] as usize].load(Ordering::Relaxed)
    }

    fn legacy_contains(&self, digest: &Digest) -> io::Result<bool> {
        if !self.legacy_shard_present(digest) {
            return Ok(false);
        }
        match fs::metadata(self.object_path(digest)) {
            Ok(meta) if meta.is_file() => Ok(true),
            Ok(_) => Err(invalid("legacy node is not a file")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Like [`NodeStore::contains`] but an I/O failure is an error, never `false`.
    pub fn try_contains(&self, digest: &Digest) -> io::Result<bool> {
        self.latch((|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| invalid("poisoned pack index"))?;
            self.check()?;
            if state.known.contains(digest) {
                return Ok(true);
            }
            if self.find_published(&mut state, digest)?.is_some() {
                if state.known.len() >= KNOWN_CAP {
                    state.known.clear();
                }
                state.known.insert(*digest);
                return Ok(true);
            }
            if state
                .pending
                .as_ref()
                .is_some_and(|p| p.lookup.contains_key(digest))
            {
                return Ok(true);
            }
            self.legacy_contains(digest)
        })())
    }

    fn pending(&self, format: PackFormat) -> io::Result<Pending> {
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let path = self
            .objects_dir
            .join(format!("pack-{}-{now}-{nonce}.tmp", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let mut writer = BufWriter::with_capacity(
            64 * 1024,
            CountedFile {
                file,
                io: self.io.clone(),
            },
        );
        writer.write_all(format.magic())?;
        Ok(Pending {
            path,
            writer,
            entries: Vec::new(),
            lookup: BTreeMap::new(),
            end: 8,
            format,
            blocks: Arc::new(Vec::new()),
            current_block: Vec::with_capacity(V2_BLOCK_BYTES),
            reader: None,
            flushed_end: 0,
        })
    }

    fn require_writable(&self) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "read-only pack store",
            ));
        }
        Ok(())
    }

    fn check(&self) -> io::Result<()> {
        if self.failed.load(Ordering::SeqCst) {
            Err(io::Error::other("node I/O failed in FileNodeStore"))
        } else {
            Ok(())
        }
    }
    fn latch<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if result.is_err() {
            self.failed.store(true, Ordering::SeqCst);
        }
        result
    }

    /// Diagnostic traversal; never used by point reads, writes, or publication. A pack that
    /// cannot be read is an error, so the count is never short without saying so.
    pub fn node_count(&self) -> io::Result<usize> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        let packed = self.each_pack(&mut state, |pack| {
            let mut file = File::open(&*pack.path)?;
            let format = self.pack_format(&mut file)?;
            Ok(self.read_footer(&mut file, format)?.1 as usize)
        })?;
        let pending = state.pending.as_ref().map_or(0, |p| p.entries.len());
        Ok(packed.iter().sum::<usize>() + pending + self.loose_count()?)
    }

    /// Legacy loose objects.
    fn loose_count(&self) -> io::Result<usize> {
        let mut loose = 0;
        for item in fs::read_dir(&self.objects_dir)? {
            let path = item?.path();
            if path.is_dir() {
                for file in fs::read_dir(&path)? {
                    let file = file?.path();
                    loose += usize::from(file.extension().is_some_and(|e| e == "bin"));
                }
            }
        }
        Ok(loose)
    }

    /// `(nodes, bytes)` appended to the not-yet-published pack. Zero when none is open.
    pub fn pending_stats(&self) -> (usize, u64) {
        let state = self.state.lock().expect("poisoned pack index");
        state.pending.as_ref().map_or((0, 0), |p| {
            (p.entries.len(), p.end + p.current_block.len() as u64)
        })
    }

    /// Physical bytes on disk plus bytes still in the bounded pending buffer.
    pub fn total_bytes(&self) -> u64 {
        let state = self.state.lock().expect("poisoned pack index");
        let mut total = state.pending.as_ref().map_or(0, |p| {
            p.writer.buffer().len() as u64 + p.current_block.len() as u64
        });
        if let Ok(items) = fs::read_dir(&self.objects_dir) {
            for item in items.flatten() {
                if let Ok(meta) = item.metadata() {
                    if meta.is_file() {
                        total += meta.len();
                    } else if let Ok(files) = fs::read_dir(item.path()) {
                        total += files
                            .flatten()
                            .filter_map(|f| f.metadata().ok())
                            .map(|m| m.len())
                            .sum::<u64>();
                    }
                }
            }
        }
        total
    }

    /// Publish the pending nodes, durably.
    pub fn flush(&self) -> io::Result<()> {
        let sync = |path: &Path| File::open(path)?.sync_all();
        self.flush_with(sync, sync)
    }

    /// [`Self::flush`] with the caller's own calls for making a file or folder durable.
    /// `sync_rest` may leave that to a later call of `sync_pack`, which must then make durable
    /// everything that `sync_rest` was given before. So the pack and its idx, which nothing
    /// may ever see torn, are whole before they get their names. The names themselves, and with
    /// them the nodes, then depend on a flush that the caller still has to do.
    pub fn flush_with(
        &self,
        sync_pack: impl Fn(&Path) -> io::Result<()>,
        sync_rest: impl Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        self.require_writable()?;
        self.latch((|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| invalid("poisoned pack index"))?;
            self.check()?;
            let Some(pending) = state.pending.as_mut() else {
                return Ok(());
            };
            if pending.format == PackFormat::V2 {
                pending.flush_current_block()?;
            }
            let mut chain = if pending.format == PackFormat::V1 {
                chain_start()
            } else {
                chain_start_v2()
            };
            for (digest, entry) in &pending.entries {
                if pending.format == PackFormat::V1 {
                    let record = encode_entry(digest, entry);
                    pending.writer.write_all(&record)?;
                    chain = chain_next(chain, &record);
                } else {
                    let record = encode_v2_pack_entry(digest, entry);
                    pending.writer.write_all(&record)?;
                    chain = chain_next_v2(chain, &record);
                }
            }
            pending.writer.write_all(&pending.end.to_be_bytes())?;
            pending
                .writer
                .write_all(&(pending.entries.len() as u64).to_be_bytes())?;
            pending.writer.write_all(chain.as_bytes())?;
            pending.writer.write_all(pending.format.end_magic())?;
            pending.writer.flush()?;
            let published = pending.path.with_extension("pack");
            let idx_path = published.with_extension("idx");
            let mut sorted = pending.entries.clone();
            let idx_tmp = self.write_idx_tmp(&idx_path, &mut sorted, &chain, pending.format)?;
            sync_rest(&idx_tmp)?;
            sync_pack(&pending.path)?;
            self.io.files_synced.fetch_add(1, Ordering::Relaxed);
            // Index first: readers discover packs by listing `.pack` files, so a
            // pack must never be visible before the index they need to open it.
            // An index without its pack is ignored.
            fs::rename(&idx_tmp, &idx_path)?;
            fs::rename(&pending.path, &published)?;
            sync_rest(&self.objects_dir)?;
            self.io.directories_synced.fetch_add(1, Ordering::Relaxed);
            if !state.root_synced {
                sync_rest(self.objects_dir.parent().expect("objects parent"))?;
                self.io.directories_synced.fetch_add(1, Ordering::Relaxed);
                state.root_synced = true;
            }
            let pending = state.pending.take().expect("pending pack");
            let mut fanout = Box::new([0u32; 256]);
            let mut filter = Bloom::with_capacity(pending.entries.len() as u64);
            for (digest, _) in &pending.entries {
                fanout[digest.as_bytes()[0] as usize] += 1;
                filter.insert(digest);
            }
            // `sorted` is the idx order (sorted in place by `write_idx_tmp`).
            let sparse = Sparse {
                prefixes: sorted
                    .iter()
                    .step_by(SPARSE_STRIDE as usize)
                    .map(|(d, _)| digest_prefix(d))
                    .collect(),
            };
            let mut total = 0u32;
            for slot in fanout.iter_mut() {
                total += *slot;
                *slot = total;
            }
            state.add_pack(PackRef {
                path: Arc::new(published),
                idx_path,
                start: pending.end,
                count: pending.entries.len() as u64,
                format: pending.format,
                blocks: pending.blocks.clone(),
                fanout,
                filter: Some(filter),
                sparse: Some(sparse),
                probes: 0,
                retired: false,
            });
            Ok(())
        })())
    }

    fn read_entry(
        &self,
        file: &File,
        path: &Path,
        format: PackFormat,
        blocks: &[BlockEntry],
        entry: &Entry,
    ) -> io::Result<Vec<u8>> {
        self.read_entry_inner(file, path, format, blocks, entry, None)
    }

    /// Reads an entry using an audit-owned one-block cache, bypassing shared decoded blocks.
    /// Pack records are emitted in write order, so consecutive entries usually reuse a block.
    fn read_entry_for_audit(
        &self,
        file: &File,
        path: &Path,
        format: PackFormat,
        blocks: &[BlockEntry],
        entry: &Entry,
        audit_block: &mut Option<(u32, Vec<u8>)>,
    ) -> io::Result<Vec<u8>> {
        self.read_entry_inner(file, path, format, blocks, entry, Some(audit_block))
    }

    fn read_entry_inner(
        &self,
        file: &File,
        path: &Path,
        format: PackFormat,
        blocks: &[BlockEntry],
        entry: &Entry,
        audit_block: Option<&mut Option<(u32, Vec<u8>)>>,
    ) -> io::Result<Vec<u8>> {
        let bytes = if format == PackFormat::V1 {
            let mut bytes = vec![0; entry.length as usize];
            read_exact_at(file, &mut bytes, entry.offset)?;
            self.io
                .bytes_read
                .fetch_add(entry.length, Ordering::Relaxed);
            bytes
        } else {
            let ordinal = (entry.offset >> 32) as u32;
            let offset = entry.offset as u32 as usize;
            let block = blocks
                .get(ordinal as usize)
                .ok_or_else(|| invalid("v2 entry block ordinal out of bounds"))?;
            let decoded = if let Some(audit_block) = audit_block {
                if audit_block
                    .as_ref()
                    .is_none_or(|(cached, _)| *cached != ordinal)
                {
                    let mut stored = vec![0; block.stored_len as usize];
                    read_exact_at(file, &mut stored, block.payload_offset)?;
                    self.io
                        .bytes_read
                        .fetch_add(u64::from(block.stored_len), Ordering::Relaxed);
                    if Digest::of(Domain::Value, &stored) != block.checksum {
                        return Err(invalid("v2 encoded block checksum mismatch"));
                    }
                    let decoded = match block.codec {
                        0 => stored,
                        1 => block_codec::decompress(
                            &stored,
                            block.raw_len as usize,
                            MAX_BODY as usize,
                        )?,
                        _ => return Err(invalid("unsupported v2 block codec")),
                    };
                    if decoded.len() != block.raw_len as usize {
                        return Err(invalid("v2 decoded block length mismatch"));
                    }
                    *audit_block = Some((ordinal, decoded));
                }
                let decoded = &audit_block.as_ref().expect("audit block loaded").1;
                let end = offset
                    .checked_add(entry.length as usize)
                    .filter(|end| *end <= decoded.len())
                    .ok_or_else(|| invalid("v2 node slice out of block bounds"))?;
                decoded[offset..end].to_vec()
            } else {
                let decoded = {
                    let mut state = self
                        .state
                        .lock()
                        .map_err(|_| invalid("poisoned pack index"))?;
                    if let Some(cached) = state.cached_block(path, ordinal) {
                        cached
                    } else {
                        drop(state);
                        let mut stored = vec![0; block.stored_len as usize];
                        read_exact_at(file, &mut stored, block.payload_offset)?;
                        self.io
                            .bytes_read
                            .fetch_add(u64::from(block.stored_len), Ordering::Relaxed);
                        if Digest::of(Domain::Value, &stored) != block.checksum {
                            return Err(invalid("v2 encoded block checksum mismatch"));
                        }
                        let decoded = match block.codec {
                            0 => stored,
                            1 => block_codec::decompress(
                                &stored,
                                block.raw_len as usize,
                                MAX_BODY as usize,
                            )?,
                            _ => return Err(invalid("unsupported v2 block codec")),
                        };
                        if decoded.len() != block.raw_len as usize {
                            return Err(invalid("v2 decoded block length mismatch"));
                        }
                        let decoded = Arc::new(decoded);
                        if let Ok(mut state) = self.state.lock() {
                            state.cache_block(path, ordinal, decoded.clone());
                        }
                        decoded
                    }
                };
                let end = offset
                    .checked_add(entry.length as usize)
                    .filter(|end| *end <= decoded.len())
                    .ok_or_else(|| invalid("v2 node slice out of block bounds"))?;
                decoded[offset..end].to_vec()
            };
            decoded
        };
        if Digest::of(Domain::Value, &bytes) != entry.checksum {
            return Err(invalid("pack body checksum mismatch"));
        }
        Ok(bytes)
    }
}

impl NodeStore for FileNodeStore {
    fn decoded_cache(&self) -> Option<&DecodedNodeCache> {
        Some(&self.decoded)
    }

    fn contains(&self, digest: &Digest) -> bool {
        self.try_contains(digest).unwrap_or(false)
    }

    fn get_node(&self, digest: &Digest) -> Result<Option<Vec<u8>>, StorageError> {
        self.read_node(digest, true)
    }

    fn get_node_scan(&self, digest: &Digest) -> Result<Option<Vec<u8>>, StorageError> {
        self.read_node(digest, false)
    }

    fn put_node(&mut self, digest: Digest, bytes: Vec<u8>) {
        self.put_node_impl(digest, bytes, true);
    }

    fn put_new_node(&mut self, digest: Digest, bytes: Vec<u8>) {
        self.put_node_impl(digest, bytes, false);
    }
}

impl FileNodeStore {
    /// Read a node; `admit` controls whether a miss enters the raw node cache (bulk scans
    /// pass `false` so they cannot evict hot nodes).
    fn read_node(&self, digest: &Digest, admit: bool) -> Result<Option<Vec<u8>>, StorageError> {
        self.io.reads.fetch_add(1, Ordering::Relaxed);
        let storage_err = |e: io::Error| {
            if e.kind() == io::ErrorKind::InvalidData {
                self.corrupt.store(true, Ordering::SeqCst);
                StorageError::CorruptedNode(*digest)
            } else {
                StorageError::Io(e.to_string())
            }
        };
        if self.check().is_err() {
            // A latched failure stays an error for every later read (also cached nodes).
            return Err(if self.corrupt.load(Ordering::SeqCst) {
                StorageError::CorruptedNode(*digest)
            } else {
                StorageError::Io("node I/O failed in FileNodeStore".into())
            });
        }
        // 1. Check in-memory LRU cache
        if let Ok(state) = self.state.lock() {
            if let Some(bytes) = state.node_cache.get(digest) {
                self.io.cache_hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Some(bytes.clone()));
            }
        }
        self.io.cache_misses.fetch_add(1, Ordering::Relaxed);

        let result = self
            .latch((|| {
                let target = {
                    let mut state = self
                        .state
                        .lock()
                        .map_err(|_| invalid("poisoned pack index"))?;
                    self.check()?;
                    // The pack is opened here too: once open, it can be read after it is unlinked.
                    let published = self.relisting(&mut state, |state| {
                        let Some((path, entry, format, blocks)) =
                            self.search_packs(state, digest)?
                        else {
                            return Ok(None);
                        };
                        let file = state.pack_file(&path)?;
                        Ok(Some((file, path.as_ref().clone(), format, blocks, entry)))
                    })?;
                    if published.is_some() {
                        published
                    } else if let Some(pending) = state.pending.as_mut() {
                        if let Some(&idx) = pending.lookup.get(digest) {
                            // Flush the buffer only when the node is not yet in the file.
                            if pending.format == PackFormat::V2 {
                                pending.flush_current_block()?;
                            }
                            if pending.flushed_end < pending.end {
                                pending.writer.flush()?;
                                pending.flushed_end = pending.end;
                            }
                            // Open the temporary pack while holding the state lock (once per
                            // pending pack). A cloned handle may flush immediately after we
                            // release it, renaming this path; the open file descriptor
                            // remains valid across that rename.
                            if pending.reader.is_none() {
                                pending.reader = Some(Arc::new(File::open(&pending.path)?));
                            }
                            Some((
                                pending.reader.clone().expect("opened above"),
                                pending.path.clone(),
                                pending.format,
                                pending.blocks.clone(),
                                pending.entries[idx].1.clone(),
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((file, path, format, blocks, entry)) = target {
                    return self
                        .read_entry(&file, &path, format, &blocks, &entry)
                        .map(Some);
                }
                if !self.legacy_shard_present(digest) {
                    return Ok(None);
                }
                match fs::read(self.object_path(digest)) {
                    Ok(bytes) => {
                        self.io
                            .bytes_read
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                        Ok(Some(bytes))
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(err) => Err(err),
                }
            })())
            .map_err(storage_err)?;

        if admit {
            if let Some(ref bytes) = result {
                if let Ok(mut state) = self.state.lock() {
                    state.cache_insert(*digest, bytes.clone(), &self.io);
                }
            }
        }

        Ok(result)
    }

    /// Append a node. With `check_existing` the node is skipped when already stored; callers
    /// that have just established absence (via `contains`) pass `false` to avoid a second probe.
    fn put_node_impl(&mut self, digest: Digest, bytes: Vec<u8>, check_existing: bool) {
        if self.latch(self.require_writable()).is_err() {
            return;
        }
        let _ = self.latch((|| {
            let mut state = self
                .state
                .lock()
                .map_err(|_| invalid("poisoned pack index"))?;
            self.check()?;
            if check_existing
                && (self.find_published(&mut state, &digest)?.is_some()
                    || state
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.lookup.contains_key(&digest))
                    || self.legacy_contains(&digest)?)
            {
                return Ok(());
            }
            let length = bytes.len() as u64;
            if length == 0 || length > MAX_BODY {
                return Err(invalid("pack node exceeds body bounds"));
            }
            if state.pending.is_none() {
                // Another independently opened handle may have persisted the
                // opt-in marker since this handle was created.
                state.writer_format = read_writer_format(&self.objects_dir)?;
                let format = state.writer_format;
                state.pending = Some(self.pending(format)?);
            }
            let pending = state.pending.as_mut().expect("pending pack");
            let count = pending.entries.len() as u64 + 1;
            let checksum = Digest::of(Domain::Value, &bytes);
            let entry = if pending.format == PackFormat::V1 {
                let end = pending
                    .end
                    .checked_add(length)
                    .ok_or_else(|| invalid("pack length overflow"))?;
                if count > MAX_COUNT
                    || end
                        .checked_add(count * RECORD + FOOTER)
                        .is_none_or(|size| size > MAX_PACK)
                {
                    return Err(invalid("pack exceeds format bounds"));
                }
                pending.writer.write_all(&bytes)?;
                let entry = Entry {
                    offset: pending.end,
                    length,
                    checksum,
                };
                pending.end = end;
                entry
            } else {
                let (ordinal, offset) = if bytes.len() <= V2_BLOCK_BYTES {
                    if pending.current_block.len() + bytes.len() > V2_BLOCK_BYTES {
                        pending.flush_current_block()?;
                    }
                    let ordinal = u32::try_from(pending.blocks.len())
                        .map_err(|_| invalid("v2 block ordinal overflow"))?;
                    let offset = pending.current_block.len() as u32;
                    pending.current_block.extend_from_slice(&bytes);
                    (ordinal, offset)
                } else {
                    pending.flush_current_block()?;
                    (pending.write_v2_block(&bytes)?, 0)
                };
                Entry {
                    offset: (u64::from(ordinal) << 32) | u64::from(offset),
                    length,
                    checksum,
                }
            };
            let estimated_end = pending
                .end
                .checked_add(pending.current_block.len() as u64)
                .and_then(|end| {
                    end.checked_add(if pending.current_block.is_empty() {
                        0
                    } else {
                        V2_BLOCK_HEADER
                    })
                })
                .ok_or_else(|| invalid("pack length overflow"))?;
            if count > MAX_COUNT
                || estimated_end
                    .checked_add(count * pending.format.pack_record_len() + FOOTER)
                    .is_none_or(|size| size > MAX_PACK)
            {
                return Err(invalid("pack exceeds format bounds"));
            }
            pending.lookup.insert(digest, pending.entries.len());
            pending.entries.push((digest, entry));
            self.io.writes.fetch_add(1, Ordering::Relaxed);
            // Write-through: freshly written nodes are the likeliest next reads.
            state.cache_insert(digest, bytes, &self.io);
            Ok(())
        })());
    }
}
