//! Persisted audit pins must survive GC and ordinary writes by other handles.
use brix_kb::world::{
    gc::{gc_world, GcOptions},
    TupleRecord, WorldBatch, WorldBatchOp, WorldError, WorldKey, WorldSession,
};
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

/// For two revisions, replace the original row so HEAD cannot keep it alive.
fn world_of(name: &str, commits: u64) -> Dir {
    let dir = Dir(std::env::temp_dir().join(format!("brix-pins-{name}-{}", std::process::id())));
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
            key: WorldKey::from_u64(if commits == 2 { 1 } else { seq }),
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

fn trim(root: &Path) -> Result<(), WorldError> {
    gc_world(
        root,
        &GcOptions {
            keep_revisions: Some(1),
            ..Default::default()
        },
    )
    .map(drop)
}

fn audit(root: &Path, seq: u64) -> Result<usize, WorldError> {
    let w = WorldSession::open_read_only(root)?;
    let snap = w.pin_revision(seq)?;
    Ok(snap.query_page("root::rows", None, 100)?.entries.len())
}

#[test]
fn keep_pins_across_ordinary_and_repeated_trim_gc() {
    let dir = world_of("normal", 8);
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    w.pin_checkpoint(1).unwrap();
    w.pin_checkpoint(3).unwrap();
    drop(w);
    for k in [None, Some(2), None, Some(5), Some(0), None] {
        gc_world(
            root,
            &GcOptions {
                keep_revisions: k,
                ..Default::default()
            },
        )
        .unwrap();
        for n in [0, 1, 3, 8] {
            assert_eq!(audit(root, n).unwrap(), n as usize);
        }
    }
}

#[test]
fn two_sessions_adding_checkpoints_must_keep_both() {
    let dir = world_of("stale", 4);
    let root = &dir.0;
    let mut a = WorldSession::open(root).unwrap();
    let mut b = WorldSession::open(root).unwrap();
    a.pin_checkpoint(1).unwrap();
    b.pin_checkpoint(2).unwrap();
    drop((a, b));
    trim(root).unwrap();
    assert_eq!(audit(root, 2).unwrap(), 2);
    let read = read_first(root);
    assert!(matches!(read, Ok(1)), "no one unpinned revision 1");
}

#[test]
fn unreadable_pins_must_not_erase_a_checkpoint() {
    let dir = world("bad-pins");
    let root = &dir.0;
    WorldSession::open(root).unwrap().pin_checkpoint(1).unwrap();
    let file = root.join("pins.json");
    let good = fs::read(&file).unwrap();
    fs::write(&file, b"[").unwrap();
    let gc = trim(root);
    fs::write(&file, good).unwrap();
    let read = read_first(root);
    assert!(
        matches!(read, Ok(1)),
        "restoring pins must recover the checkpoint"
    );
    assert!(gc.is_err());
}

#[test]
fn missing_pinned_record_must_not_erase_its_nodes() {
    let dir = world("lost-record");
    let root = &dir.0;
    WorldSession::open(root).unwrap().pin_checkpoint(1).unwrap();
    let file = root.join("revisions/1.json");
    let good = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();
    let gc = gc_world(root, &GcOptions::default());
    fs::write(&file, good).unwrap();
    let read = read_first(root);
    assert!(
        matches!(read, Ok(1)),
        "a pinned record can never be compacted history"
    );
    assert!(gc.is_err());
}

#[test]
fn cannot_checkpoint_a_revision_already_compacted() {
    let dir = world("late");
    let root = &dir.0;
    trim(root).unwrap();
    assert!(matches!(
        read_first(root),
        Err(WorldError::RevisionCompacted(1))
    ));
    let pin = WorldSession::open(root).unwrap().pin_checkpoint(1);
    assert!(matches!(pin, Err(WorldError::RevisionCompacted(1))));
}

#[test]
fn compact_history_observes_pins_added_after_open() {
    let dir = world("compact");
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    WorldSession::open(root).unwrap().pin_checkpoint(1).unwrap();
    w.compact_history(1).unwrap();
    let read = read_first(root);
    assert!(matches!(read, Ok(1)), "protected revision deleted");
}

#[test]
fn a_handle_opened_before_a_pin_still_reads_the_pinned_revision() {
    let dir = world("reader");
    let root = &dir.0;
    let early = WorldSession::open_read_only(root).unwrap();
    WorldSession::open(root).unwrap().pin_checkpoint(1).unwrap();
    trim(root).unwrap();
    early.pin_revision(1).unwrap();
}

#[test]
fn releasing_a_pin_leaves_the_pins_of_other_handles() {
    let dir = world_of("release", 4);
    let root = &dir.0;
    let mut a = WorldSession::open(root).unwrap();
    a.pin_checkpoint(1).unwrap();
    WorldSession::open(root).unwrap().pin_checkpoint(2).unwrap();
    assert!(a.unpin_checkpoint(1));
    assert!(!a.unpin_checkpoint(1));
    trim(root).unwrap();
    assert_eq!(audit(root, 2).unwrap(), 2);
    assert!(matches!(
        audit(root, 1),
        Err(WorldError::RevisionCompacted(1))
    ));
}

/// Asking to compact through HEAD cannot delete HEAD. After another commit
/// the former HEAD is still readable, and its journal record is still needed.
#[test]
fn a_missing_former_head_is_not_a_compacted_record() {
    let dir = world_of("former-head", 1);
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    let report = w.compact_history(1).unwrap();
    assert_eq!(report.revisions_reclaimed, 0);
    assert!(report.pinned_revisions.contains(&1));
    let mut tuple = TupleRecord::new();
    tuple.set_str("id", "replacement");
    let op = WorldBatchOp::Upsert {
        relation: "root::rows".into(),
        key: WorldKey::from_u64(1),
        tuple: tuple.to_tuple(),
    };
    w.apply_batch(WorldBatch::new(1, "k2", vec![op])).unwrap();
    drop(w);
    assert_eq!(read_first(root).unwrap(), 1);
    let record = root.join("revisions/1.json");
    let aside = root.join("aside");
    fs::rename(&record, &aside).unwrap();
    fs::rename(&aside, &record).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
    fs::rename(&record, &aside).unwrap();
    let result = gc_world(root, &GcOptions::default());
    fs::rename(&aside, &record).unwrap();
    let after = read_first(root);
    assert!(
        matches!(after, Ok(1)),
        "gc={result:?}, after restore={after:?}"
    );
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(1))),
        "{result:?}"
    );
}

#[test]
fn a_record_skipped_for_a_pin_is_not_a_compacted_record() {
    let dir = world("skipped-pin");
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    w.pin_checkpoint(1).unwrap();
    assert_eq!(w.compact_history(1).unwrap().revisions_reclaimed, 0);
    assert!(w.unpin_checkpoint(1));
    drop(w);
    assert_eq!(read_first(root).unwrap(), 1);
    let record = root.join("revisions/1.json");
    let aside = root.join("aside");
    fs::rename(&record, &aside).unwrap();
    fs::rename(&aside, &record).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
    fs::rename(&record, &aside).unwrap();
    let result = gc_world(root, &GcOptions::default());
    fs::rename(&aside, &record).unwrap();
    let after = read_first(root);
    assert!(
        matches!(after, Ok(1)),
        "gc={result:?}, after restore={after:?}"
    );
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(1))),
        "{result:?}"
    );
}

/// A single incorrect sequence digit conflicts with HEAD's unchanged digest.
#[test]
fn gc_checks_head_before_retiring_packs() {
    let dir = world("head-digit");
    let root = &dir.0;
    WorldSession::open(root).unwrap().pin_checkpoint(2).unwrap();
    let path = root.join("HEAD");
    let good = fs::read(&path).unwrap();
    assert_eq!(audit(root, 2).unwrap(), 1);
    let mut broken = good.clone();
    assert_eq!(broken[0], b'2');
    broken[0] = b'1';
    fs::write(&path, &broken).unwrap();
    let before = audit(root, 2);
    assert!(matches!(before, Err(WorldError::CorruptedHead(_))));
    fs::write(&path, &good).unwrap();
    assert_eq!(audit(root, 2).unwrap(), 1);
    fs::write(&path, &broken).unwrap();
    let result = gc_world(root, &GcOptions::default());
    fs::write(&path, good).unwrap();
    let after = audit(root, 2);
    assert!(
        matches!(after, Ok(1)),
        "before={before:?}, gc={result:?}, after restore={after:?}"
    );
    assert!(result.is_err(), "{result:?}");
}

#[test]
fn compaction_checks_all_pinned_records_before_deleting_any() {
    let dir = world_of("missing-pin", 3);
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    w.pin_checkpoint(2).unwrap();
    let record = root.join("revisions/2.json");
    let aside = root.join("aside");
    fs::rename(&record, &aside).unwrap();
    let result = w.compact_history(2);
    fs::rename(&aside, &record).unwrap();
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(2))),
        "{result:?}"
    );
    assert_eq!(read_first(root).unwrap(), 1);
}

#[test]
fn a_damaged_history_floor_cannot_discard_rows() {
    let dir = world("floor-digit");
    let root = &dir.0;
    gc_world(root, &GcOptions::default()).unwrap();
    let files = ["objects/GC_EPOCH", "given-up.copy"].map(|file| root.join(file));
    let good = fs::read_to_string(&files[0]).unwrap();
    let broken = good.replace("floor 0", "floor 2");
    assert_ne!(good, broken);
    assert_eq!(read_first(root).unwrap(), 1);
    // The copy says how it was. Without it there is nothing to go by.
    for damaged in [&files[..1], &files[1..], &files[..]] {
        for file in damaged {
            fs::write(file, &broken).unwrap();
        }
        let result = gc_world(root, &GcOptions::default());
        assert_eq!(result.is_err(), damaged.len() == 2, "{result:?}");
        if result.is_err() {
            for file in damaged {
                fs::write(file, &good).unwrap();
            }
        }
        assert_eq!(read_first(root).unwrap(), 1);
    }
}

#[test]
fn repeated_compaction_keeps_holes_and_the_older_suffix() {
    let dir = world_of("range-suffix", 8);
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    w.pin_checkpoint(2).unwrap();
    w.pin_checkpoint(5).unwrap();
    let reader = w.pin_reader(4).unwrap();
    assert_eq!(w.compact_history(8).unwrap().revisions_reclaimed, 4);
    assert!(w.unpin_checkpoint(2));
    assert!(w.unpin_reader(reader));
    assert_eq!(w.compact_history(3).unwrap().revisions_reclaimed, 1);
    drop(w);
    gc_world(root, &GcOptions::default()).unwrap();
    for seq in [4, 5, 8] {
        assert_eq!(audit(root, seq).unwrap(), seq as usize);
    }
    // Revision 4 survived both compactions. A missing record must still
    // prevent GC even though the earlier compaction reached revision 8.
    let record = root.join("revisions/4.json");
    let aside = root.join("aside");
    fs::rename(&record, &aside).unwrap();
    let result = gc_world(root, &GcOptions::default());
    fs::rename(&aside, &record).unwrap();
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(4))),
        "{result:?}"
    );
    assert_eq!(audit(root, 4).unwrap(), 4);
    let mut w = WorldSession::open(root).unwrap();
    assert_eq!(w.compact_history(7).unwrap().revisions_reclaimed, 1);
    drop(w);
    gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!(audit(root, 5).unwrap(), 5);
}

#[test]
fn legacy_compaction_limit_does_not_authorize_an_unexplained_gap() {
    let dir = world("old-marker");
    let root = &dir.0;
    let path = root.join("objects/GC_EPOCH");
    fs::write(&path, "epoch 1-2-3\nfloor 0\nrecords 1\n").unwrap();
    let record = root.join("revisions/1.json");
    let aside = root.join("aside");
    fs::rename(&record, &aside).unwrap();
    let result = gc_world(root, &GcOptions::default());
    fs::rename(&aside, &record).unwrap();
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(1))),
        "{result:?}"
    );
    gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
}

#[test]
fn failure_to_remove_a_record_never_counts_as_compaction() {
    let dir = world("failed-delete");
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    let record = root.join("revisions/1.json");
    let aside = root.join("aside");
    fs::rename(&record, &aside).unwrap();
    fs::create_dir(&record).unwrap();
    let result = w.compact_history(1);
    fs::remove_dir(&record).unwrap();
    assert!(result.is_err());
    assert!(matches!(
        gc_world(root, &GcOptions::default()),
        Err(WorldError::RevisionNotFound(1))
    ));
    fs::rename(&aside, &record).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
}

/// One digit of the pin list changes, and the history around the pin is given up.
#[test]
fn a_damaged_pin_list_cannot_release_a_pin() {
    let dir = world("pin-digit");
    let root = &dir.0;
    WorldSession::open(root).unwrap().pin_checkpoint(1).unwrap();
    let file = root.join("pins.json");
    let good = fs::read_to_string(&file).unwrap();
    for broken in [good.replace('1', "2"), "[]".into(), String::new()] {
        fs::write(&file, broken).unwrap();
        let _ = trim(root);
        fs::write(&file, &good).unwrap();
        assert_eq!(read_first(root).unwrap(), 1);
    }
    fs::remove_file(&file).unwrap();
    let _ = trim(root);
    fs::write(&file, &good).unwrap();
    assert_eq!(read_first(root).unwrap(), 1);
}

/// HEAD comes back from a backup that is older than the rest of the world.
#[test]
fn an_older_head_does_not_discard_newer_revisions() {
    for (behind, name) in [(1, "head-by-one"), (2, "head-by-two")] {
        let dir = world_of(name, 4);
        let root = &dir.0;
        let head = root.join("HEAD");
        let good = fs::read(&head).unwrap();
        let old = 4 - behind;
        let record = fs::read(root.join(format!("revisions/{old}.json"))).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
        let digest = record["revision_digest"].as_str().unwrap();
        fs::write(&head, format!("{old} {digest}\n")).unwrap();
        let result = gc_world(root, &GcOptions::default());
        fs::write(&head, good).unwrap();
        assert_eq!(audit(root, 4).unwrap(), 4, "gc={result:?}");
    }
}
