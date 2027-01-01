//! GC removes nothing while an index or a pack is damaged or missing, because it
//! would take what it cannot find for garbage.
use brix_canon::{Digest, Domain};
use brix_kb::world::{
    gc::{gc_world, GcOptions},
    session::WorldLockGuard,
    TupleRecord, WorldBatch, WorldBatchOp, WorldError, WorldKey, WorldSession,
};
use soc_core::store::{FileNodeStore, MergePoint, NodeStore, MERGE_PACKS};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn world(name: &str) -> Dir {
    world_of(name, 2)
}

/// Each commit adds a row.
fn world_of(name: &str, commits: u64) -> Dir {
    let dir =
        Dir(std::env::temp_dir().join(format!("brix-gc-damage-{name}-{}", std::process::id())));
    let src = "export rel input rows: { id: Str } key id\nexport decide pick for r in rows per id {\n  propose yes priority 1 when true = 1\n}\n";
    let mut w = WorldSession::from_program_with_sources(
        &dir.0,
        "root",
        &[("root".to_string(), src.to_string())].into(),
    )
    .unwrap();
    for seq in 1..=commits {
        let mut tuple = TupleRecord::new();
        tuple.set_str("id", &format!("r{seq}"));
        let op = WorldBatchOp::Upsert {
            relation: "root::rows".into(),
            key: WorldKey::from_u64(seq),
            tuple: tuple.to_tuple(),
        };
        let r = w
            .apply_batch(WorldBatch::new(seq - 1, format!("k{seq}"), vec![op]))
            .unwrap();
        assert_eq!(r.revision_seq, seq);
    }
    dir
}

fn read_first(root: &Path) -> Result<usize, WorldError> {
    let w = WorldSession::open_read_only(root)?;
    let snap = w.pin_revision(1)?;
    Ok(snap.query_page("root::rows", None, 10)?.entries.len())
}

fn clear_derived(root: &Path) {
    for f in fs::read_dir(root.join("objects")).unwrap() {
        let p = f.unwrap().path();
        if p.extension() == Some("idx".as_ref()) {
            fs::remove_file(p).unwrap();
        }
    }
    FileNodeStore::new(root).unwrap().verify_store().unwrap();
}

fn corrupt_one_index_bit(root: &Path) {
    let rev: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("revisions/1.json")).unwrap()).unwrap();
    let hex = rev["relation_roots"]["root::rows"].as_str().unwrap();
    let mut flips = 0;
    for pack in FileNodeStore::new(root).unwrap().published_packs().unwrap() {
        let idx = pack.with_extension("idx");
        let mut bytes = fs::read(&idx).unwrap();
        let stride = if &bytes[..8] == b"BRIXIDX2" { 36 } else { 80 };
        let end = bytes.len() - 32;
        for rec in bytes[1072..end].chunks_exact_mut(stride) {
            if Digest::from_bytes(rec[..32].try_into().unwrap()).to_hex() == hex {
                rec[7] ^= 1;
                flips += 1;
            }
        }
        fs::write(idx, bytes).unwrap();
    }
    assert_eq!(flips, 1);
    assert!(FileNodeStore::new(root).unwrap().verify_indexes().is_err());
}

#[test]
fn gc_must_not_destroy_a_rebuildable_historical_root() {
    let dir = world("rebuild");
    let root = &dir.0;
    assert_eq!(read_first(root).unwrap(), 1);
    corrupt_one_index_bit(root);
    clear_derived(root);
    assert_eq!(read_first(root).unwrap(), 1);
    corrupt_one_index_bit(root);
    let before = packs(root);
    for dry_run in [true, false] {
        let error = gc_world(
            root,
            &GcOptions {
                dry_run,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(error, WorldError::CorruptState(_)), "{error:?}");
        assert!(
            error.to_string().contains(".idx does not match its pack"),
            "{error}"
        );
    }
    assert_eq!(packs(root), before);
    clear_derived(root);
    assert_eq!(read_first(root).unwrap(), 1);
    gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
}

fn packs(root: &Path) -> Vec<PathBuf> {
    FileNodeStore::new(root).unwrap().published_packs().unwrap()
}

/// A pack that is missing may come back from a backup. What only it leads to is
/// still there then.
#[test]
fn gc_removes_nothing_while_a_pack_is_missing() {
    let dir = world("lost-pack");
    let root = &dir.0;
    let all = packs(root);
    for lost in &all {
        let aside = lost.with_extension("aside");
        fs::rename(lost, &aside).unwrap();
        let result = gc_world(root, &GcOptions::default());
        assert!(result.is_err(), "{result:?}");
        assert!(all.iter().all(|p| p == lost || p.exists()));
        fs::rename(&aside, lost).unwrap();
        assert_eq!(packs(root), all);
        assert_eq!(read_first(root).unwrap(), 1);
    }
    gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
}

/// History that was given up on purpose is not damage.
#[test]
fn gc_works_again_after_history_was_dropped() {
    let dir = world_of("dropped", 12);
    let root = &dir.0;
    let keep = |n| GcOptions {
        keep_revisions: n,
        ..Default::default()
    };
    gc_world(root, &keep(Some(1))).unwrap();
    assert!(matches!(
        read_first(root),
        Err(WorldError::RevisionCompacted { .. })
    ));
    for n in [Some(1), None, Some(5)] {
        gc_world(root, &keep(n)).unwrap_or_else(|e| panic!("keep {n:?}: {e}"));
    }
}

#[test]
fn gc_from_a_second_process_during_a_merge() {
    if let Some(root) = std::env::var_os("BRIX_MERGE_GC_DIR") {
        let err = gc_world(&root, &GcOptions::default()).unwrap_err();
        assert!(matches!(err, WorldError::WorldLocked(_)), "{err:?}");
        assert_eq!(read_first(Path::new(&root)).unwrap(), 1);
        return;
    }
    let dir = world("locked");
    let root = &dir.0;
    let guard = WorldLockGuard::acquire(root).unwrap();
    let mut store = FileNodeStore::new(root).unwrap();
    for n in 0..MERGE_PACKS {
        let body = format!("surplus-{n}").into_bytes();
        store.put_new_node(Digest::of(Domain::Value, &body), body);
        store.flush().unwrap();
    }
    let lazy = WorldSession::open_for_views(root).unwrap();
    let merged = store
        .merge_small_packs(&mut |at| {
            if matches!(
                at,
                MergePoint::Copied | MergePoint::Published | MergePoint::Unlinked(16)
            ) {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "gc_from_a_second_process_during_a_merge",
                        "--test-threads=1",
                    ])
                    .env("BRIX_MERGE_GC_DIR", root)
                    .status()
                    .unwrap();
                assert!(status.success(), "{at:?}");
            }
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(merged.packs, MERGE_PACKS);
    drop(guard);
    assert_eq!(
        lazy.pin_revision(1)
            .unwrap()
            .query_page("root::rows", None, 10)
            .unwrap()
            .entries
            .len(),
        1
    );
    gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
}

#[test]
fn gc_preserves_children_of_a_missing_internal_node() {
    let dir = world_of("subtree", 12);
    let root = &dir.0;
    let read = || -> Result<usize, WorldError> {
        let w = WorldSession::open_read_only(root)?;
        let snap = w.pin_revision(12)?;
        Ok(snap.query_page("root::rows", None, 100)?.entries.len())
    };
    gc_world(
        root,
        &GcOptions {
            keep_revisions: Some(1),
            pack_target_bytes: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(read().unwrap(), 12);
    let all = packs(root);
    let mut missing = 0;
    let mut missed = 0;
    for lost in &all {
        let aside = lost.with_extension("aside");
        fs::rename(lost, &aside).unwrap();
        if read().is_ok() {
            fs::rename(&aside, lost).unwrap();
            continue;
        }
        missing += 1;
        let dry = gc_world(
            root,
            &GcOptions {
                dry_run: true,
                ..Default::default()
            },
        );
        fs::rename(&aside, lost).unwrap();
        assert_eq!(read().unwrap(), 12, "before collection a restore must work");
        let Ok(report) = dry else { continue };
        missed += 1;
        // A missing internal node can make live descendants look unreachable.
        if report.dead_nodes == 0 {
            continue;
        }
        fs::rename(lost, &aside).unwrap();
        let result = gc_world(root, &GcOptions::default());
        fs::rename(&aside, lost).unwrap();
        // Rebuild every index from disk so the result only depends on the packs.
        clear_derived(root);
        let recovered = read();
        assert!(
            matches!(recovered, Ok(12)),
            "GC returned {result:?}, after restoring the pack {recovered:?}"
        );
        assert!(result.is_err());
        assert_eq!(packs(root), all);
    }
    assert!(missing > 0);
    assert_eq!(missed, 0, "dry run accepted a world with missing rows");
}
