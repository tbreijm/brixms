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
