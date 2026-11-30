//! Opt-in compact physical packs preserve logical node bytes across mixed-format stores.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use brix_canon::{Digest, Domain};
use soc_core::store::{FileNodeStore, NodeStore};

struct TestDir(PathBuf);
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

impl TestDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "brix-compact-pack-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create unique test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn packs(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(self.0.join("objects"))
            .expect("read objects")
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "pack")
            })
            .collect();
        paths.sort();
        paths
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn content(n: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| b"compact node payload"[i % 20] ^ n)
        .collect()
}

fn digest(bytes: &[u8]) -> Digest {
    Digest::of(Domain::Value, bytes)
}

fn incompressible(mut state: u64, len: usize) -> Vec<u8> {
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

#[test]
fn compact_index_keeps_body_slots_and_lookup_order_after_one_sort() {
    let dir = TestDir::new();
    let mut store = FileNodeStore::new(dir.path()).unwrap();
    store.enable_compact_storage().unwrap();
    let nodes: Vec<_> = (1..=2048)
        .map(|seed| {
            let bytes = incompressible(seed, 128);
            (digest(&bytes), bytes)
        })
        .collect();
    for (id, bytes) in &nodes {
        store.put_node(*id, bytes.clone());
    }
    store.flush().unwrap();
    let pack = dir.packs().pop().unwrap();
    let index = fs::read(pack.with_extension("idx")).unwrap();
    let mut expected: Vec<_> = nodes
        .iter()
        .enumerate()
        .map(|(slot, (id, _))| (*id, slot as u32))
        .collect();
    // Reference the original stable digest ordering and original body slots.
    expected.sort_by_key(|(id, _)| *id);
    for (position, (id, slot)) in expected.iter().enumerate() {
        let at = 1072 + position * 36;
        assert_eq!(&index[at..at + 32], id.as_bytes());
        assert_eq!(&index[at + 32..at + 36], &slot.to_be_bytes());
    }
    // The writer's live Bloom/sparse indexes use the permuted full entries.
    // Disable the node cache so it cannot hide an incorrect permutation.
    store.set_cache_capacity(0);
    for (id, bytes) in &nodes {
        assert_eq!(store.get_node(id).unwrap().as_ref(), Some(bytes));
    }
    drop(store);
    let cold = FileNodeStore::new(dir.path()).unwrap();
    cold.set_cache_capacity(0);
    for (id, bytes) in &nodes {
        assert_eq!(cold.get_node(id).unwrap().as_ref(), Some(bytes));
    }
    cold.verify_store().unwrap();
}

#[test]
fn opt_in_v2_roundtrips_and_mixes_with_legacy_v1_after_reopen() {
    let dir = TestDir::new();
    let mut store = FileNodeStore::new(dir.path()).expect("open");
    let legacy = content(1, 700);
    let legacy_id = digest(&legacy);
    store.put_node(legacy_id, legacy.clone());
    store.flush().expect("flush v1");

    store.enable_compact_storage().expect("enable v2");
    let small = content(2, 15_000);
    let large = content(3, 90_000);
    let small_id = digest(&small);
    let large_id = digest(&large);
    store.put_node(small_id, small.clone());
    store.put_node(large_id, large.clone());
    store.flush().expect("flush v2");

    let packs = dir.packs();
    assert_eq!(packs.len(), 2);
    assert_eq!(&fs::read(&packs[0]).unwrap()[..8], b"BRIXPK01");
    assert_eq!(&fs::read(&packs[1]).unwrap()[..8], b"BRIXPK02");
    assert!(fs::read(dir.path().join("objects/PACK_FORMAT")).is_ok());

    let reopened = FileNodeStore::new(dir.path()).expect("reopen mixed store");
    assert_eq!(reopened.get_node(&legacy_id).unwrap(), Some(legacy));
    assert_eq!(reopened.get_node(&small_id).unwrap(), Some(small));
    assert_eq!(reopened.get_node(&large_id).unwrap(), Some(large));
    reopened
        .verify_indexes()
        .expect("both index formats verify");
    assert_eq!(reopened.verify_store().unwrap().nodes, 3);
}

#[test]
fn verify_store_reads_v2_payload_from_disk_even_after_block_was_cached() {
    let dir = TestDir::new();
    let mut store = FileNodeStore::new(dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    let bytes = content(7, 20_000);
    let id = digest(&bytes);
    store.put_node(id, bytes.clone());
    store.flush().expect("flush");
    assert_eq!(store.get_node(&id).unwrap(), Some(bytes)); // warm decoded block cache

    let pack = dir.packs().pop().expect("one v2 pack");
    // Pack header is 8 bytes; the first block header is 44 bytes. Flip encoded payload data.
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(pack)
        .unwrap();
    file.seek(SeekFrom::Start(52)).unwrap();
    let mut byte = [0];
    file.read_exact(&mut byte).unwrap();
    byte[0] ^= 0x80;
    file.seek(SeekFrom::Start(52)).unwrap();
    file.write_all(&byte).unwrap();
    file.sync_all().unwrap();

    let error = store
        .verify_store()
        .expect_err("audit must observe disk corruption");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn v2_keeps_raw_fallback_and_oversized_nodes_in_standalone_blocks() {
    let dir = TestDir::new();
    let mut store = FileNodeStore::new(dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    let raw = incompressible(0x7261_772d_626c_6f63, 12_000);
    let oversized = incompressible(0x6f76_6572_7369_7a65, 80 * 1024);
    let raw_id = digest(&raw);
    let oversized_id = digest(&oversized);
    store.put_node(raw_id, raw.clone());
    store.put_node(oversized_id, oversized.clone());
    store.flush().expect("flush");

    let reopened = FileNodeStore::new(dir.path()).expect("reopen");
    assert_eq!(reopened.get_node(&raw_id).unwrap(), Some(raw));
    assert_eq!(reopened.get_node(&oversized_id).unwrap(), Some(oversized));
    reopened
        .verify_store()
        .expect("audit raw and standalone blocks");
}

#[test]
fn v2_rebuilds_missing_compact_index() {
    let dir = TestDir::new();
    let mut store = FileNodeStore::new(dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    let bytes = content(11, 8_000);
    let id = digest(&bytes);
    store.put_node(id, bytes.clone());
    store.flush().expect("flush");
    let pack = dir.packs().pop().expect("one pack");
    let idx = pack.with_extension("idx");
    fs::remove_file(&idx).expect("remove compact index");

    let reopened = FileNodeStore::new(dir.path()).expect("rebuild index from pack");
    assert_eq!(reopened.get_node(&id).unwrap(), Some(bytes));
    reopened.verify_indexes().expect("rebuilt index verifies");
    assert!(idx.exists());
}

#[test]
fn v2_rebuilds_derived_slot_index_but_fails_closed_on_pack_pointer_and_header_corruption() {
    let slot_dir = TestDir::new();
    let mut store = FileNodeStore::new(slot_dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    let bytes = content(12, 4_000);
    let id = digest(&bytes);
    store.put_node(id, bytes.clone());
    store.flush().expect("flush");
    let pack = slot_dir.packs().pop().unwrap();
    let idx = pack.with_extension("idx");
    let mut sidecar = fs::read(&idx).unwrap();
    // V2 sidecar records begin after the 1072-byte shared header; slot is digest32 + u32.
    sidecar[1072 + 32..1072 + 36].copy_from_slice(&u32::MAX.to_be_bytes());
    fs::write(&idx, sidecar).unwrap();
    let damaged = FileNodeStore::new(slot_dir.path()).expect("cold open reads bounded headers");
    assert!(
        damaged.get_node(&id).is_err(),
        "invalid slots must fail closed"
    );
    assert!(damaged.verify_indexes().is_err());
    fs::remove_file(&idx).expect("remove damaged derived index");
    let reopened = FileNodeStore::new(slot_dir.path()).expect("derived index can be rebuilt");
    assert_eq!(reopened.get_node(&id).unwrap(), Some(bytes));
    reopened
        .verify_indexes()
        .expect("rebuilt slot index verifies");

    let pointer_dir = TestDir::new();
    let mut store = FileNodeStore::new(pointer_dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    let bytes = content(13, 4_000);
    let id = digest(&bytes);
    store.put_node(id, bytes);
    store.flush().expect("flush");
    let pack = pointer_dir.packs().pop().unwrap();
    let mut bytes = fs::read(&pack).unwrap();
    let footer = bytes.len() - 56;
    let index_start = u64::from_be_bytes(bytes[footer..footer + 8].try_into().unwrap()) as usize;
    // Corrupt the inline record's block ordinal while leaving its chain unchanged.
    bytes[index_start + 32] ^= 1;
    fs::write(&pack, bytes).unwrap();
    let damaged = FileNodeStore::new(pointer_dir.path()).expect("cold open reads bounded headers");
    assert!(
        damaged.get_node(&id).is_err(),
        "bad inline pointer must fail closed"
    );
    assert!(damaged.verify_indexes().is_err());

    let header_dir = TestDir::new();
    let mut store = FileNodeStore::new(header_dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    store.put_node(id, content(12, 4_000));
    store.flush().expect("flush");
    let pack = header_dir.packs().pop().unwrap();
    let mut bytes = fs::read(&pack).unwrap();
    bytes[0] ^= 1;
    fs::write(pack, bytes).unwrap();
    assert!(
        FileNodeStore::new(header_dir.path()).is_err(),
        "bad header must fail closed"
    );
}

#[test]
fn v2_rejects_in_bounds_gaps_and_overlaps_after_valid_chain_rebuild() {
    for shift in [1i64, -1] {
        let dir = TestDir::new();
        let mut store = FileNodeStore::new(dir.path()).expect("open");
        store.enable_compact_storage().expect("enable v2");
        let values: Vec<_> = (41..44).map(|n| content(n, 32)).collect();
        let ids: Vec<_> = values.iter().map(|bytes| digest(bytes)).collect();
        for (id, bytes) in ids.into_iter().zip(values) {
            store.put_node(id, bytes);
        }
        store.flush().expect("flush");

        let pack = dir.packs().pop().unwrap();
        let mut bytes = fs::read(&pack).unwrap();
        let footer = bytes.len() - 56;
        let index_start =
            u64::from_be_bytes(bytes[footer..footer + 8].try_into().unwrap()) as usize;
        let second_offset = index_start + 76 + 32;
        let old = u64::from_be_bytes(bytes[second_offset..second_offset + 8].try_into().unwrap());
        let changed = if shift > 0 {
            old + shift as u64
        } else {
            old - (-shift) as u64
        };
        bytes[second_offset..second_offset + 8].copy_from_slice(&changed.to_be_bytes());

        // Recompute the valid V2 inline record chain, so rejection exercises the node-slice
        // coverage invariant rather than merely detecting a stale checksum.
        let mut chain = Digest::of(Domain::Value, b"brix:pack:index:v2");
        for ordinal in 0..3 {
            let record_start = index_start + ordinal * 76;
            let mut input = Vec::with_capacity(32 + 76);
            input.extend_from_slice(chain.as_bytes());
            input.extend_from_slice(&bytes[record_start..record_start + 76]);
            chain = Digest::of(Domain::Value, &input);
        }
        bytes[footer + 16..footer + 48].copy_from_slice(chain.as_bytes());
        fs::write(&pack, bytes).unwrap();
        fs::remove_file(pack.with_extension("idx")).unwrap();

        let error = FileNodeStore::new(dir.path()).expect_err("malformed coverage fails cold open");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(
            error.to_string().contains("contiguous"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn v2_pending_clone_and_stale_handle_follow_persisted_marker() {
    let dir = TestDir::new();
    let mut enabling = FileNodeStore::new(dir.path()).expect("open enabling handle");
    let mut stale = FileNodeStore::new(dir.path()).expect("open stale handle");
    enabling.enable_compact_storage().expect("enable v2");

    let bytes = content(21, 18_000);
    let id = digest(&bytes);
    stale.put_node(id, bytes.clone());
    let reader = stale.clone();
    assert_eq!(reader.get_node(&id).unwrap(), Some(bytes.clone()));
    stale
        .flush()
        .expect("stale handle refreshes mode before pack creation");
    let pack = dir.packs().pop().unwrap();
    assert_eq!(&fs::read(&pack).unwrap()[..8], b"BRIXPK02");
    assert_eq!(
        FileNodeStore::new(dir.path())
            .unwrap()
            .get_node(&id)
            .unwrap(),
        Some(bytes)
    );
}

#[test]
fn v2_unpublished_writes_are_ignored_and_published_packs_can_be_retired() {
    let dir = TestDir::new();
    let mut store = FileNodeStore::new(dir.path()).expect("open");
    store.enable_compact_storage().expect("enable v2");
    let abandoned = content(31, 2_000);
    let abandoned_id = digest(&abandoned);
    store.put_node(abandoned_id, abandoned);
    drop(store); // an unflushed V2 temp pack is not published

    let mut store = FileNodeStore::new(dir.path()).expect("reopen ignores temp pack");
    assert!(!store.contains(&abandoned_id));
    let live = content(32, 6_000);
    let live_id = digest(&live);
    store.put_node(live_id, live.clone());
    store.flush().expect("publish v2 pack");
    let packs = store.published_packs().unwrap();
    assert_eq!(packs.len(), 1);
    store
        .retire_packs(&packs, &mut |_| Ok(()))
        .expect("retire v2 pack");
    assert!(!store.contains(&live_id));
    assert!(store.published_packs().unwrap().is_empty());
}
