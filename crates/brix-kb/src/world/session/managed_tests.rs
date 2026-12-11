use super::*;
use crate::world::gc::{gc_world, GcOptions};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Barrier;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-managed-world-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn manifest() -> WorldManifest {
    WorldManifest::new(
        "managed-test",
        "genesis",
        Digest::of(Domain::Value, b"example schema"),
        vec![RelationDecl::new("row", vec!["id".into()], vec![], vec![])],
    )
}

fn batch(parent: u64, key: &str) -> WorldBatch {
    let mut tuple = TupleRecord::new();
    tuple.set_str("id", key);
    WorldBatch::new(
        parent,
        key,
        vec![WorldBatchOp::Upsert {
            relation: "row".into(),
            key: WorldKey::from_str(key),
            tuple: tuple.to_tuple(),
        }],
    )
}

fn persist_evidence(world: &WorldSession, seq: u64, body: &[u8]) {
    atomic_write(
        &world
            .paths
            .revisions_dir()
            .join(format!("{seq}.transition")),
        body,
    )
    .unwrap();
}

#[test]
fn managed_world_rejects_ordinary_publication_and_collection() {
    let dir = TestDir::new();
    let mut ordinary = WorldSession::create(dir.0.join("ordinary"), manifest()).unwrap();
    let managed = dir.0.join("managed");
    WorldSession::create_transition(&managed, manifest()).unwrap();
    let paths = WorldPaths::new(&managed);
    let unchanged = fs::read(paths.head()).unwrap();

    assert!(matches!(
        WorldSession::open(&managed),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert!(matches!(
        WorldSession::open_for_views(&managed),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert!(matches!(
        gc_world(&managed, &GcOptions::default()),
        Err(WorldError::TransitionWriteRequired)
    ));
    // Direct GC in older binaries recognizes revision schemas independently
    // of manifests. Managed genesis must fail that parser as well.
    let genesis = read_managed_json(&paths.revision_file(0)).unwrap();
    assert!(matches!(
        WorldRevision::from_json(&genesis),
        Err(WorldError::InvalidSchema(_))
    ));

    ordinary.paths = paths.clone();
    assert!(matches!(
        ordinary.apply_batch_bounded(batch(0, "bypass"), None),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert!(matches!(
        ordinary.stage_chunk("bypass", 0, &batch(0, "bypass")),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert!(matches!(
        ordinary.commit_staged("bypass", 1, "bypass"),
        Err(WorldError::TransitionWriteRequired)
    ));
    assert_eq!(fs::read(paths.head()).unwrap(), unchanged);
    assert!(!paths.revision_file(1).exists());
}

#[test]
fn managed_publication_requires_exact_retained_evidence() {
    let dir = TestDir::new();
    WorldSession::create_transition(&dir.0, manifest()).unwrap();
    let digest = transition_record_digest(b"planned");
    WorldSession::with_transition_writer(&dir.0, |world| {
        assert!(world
            .apply_transition_locked(batch(0, "attempt"), digest)
            .is_err());
        persist_evidence(world, 1, b"substitute");
        assert!(matches!(
            world.apply_transition_locked(batch(0, "attempt"), digest),
            Err(WorldError::InvalidSchema(_))
        ));
        assert_eq!(world.current_revision(), 0);
        persist_evidence(world, 1, b"planned");
        let applied = world.apply_transition_locked(batch(0, "attempt"), digest)?;
        assert_eq!(applied.revision_seq, 1);
        assert!(matches!(
            world.apply_transition_locked(
                batch(0, "attempt"),
                transition_record_digest(b"changed intent")
            ),
            Err(WorldError::IdempotencyConflict { .. })
        ));
        persist_evidence(world, 1, b"corrupt");
        assert!(matches!(
            world.apply_transition_locked(batch(0, "attempt"), digest),
            Err(WorldError::InvalidSchema(_))
        ));
        Ok::<_, WorldError>(())
    })
    .unwrap();
}

#[test]
fn managed_commit_retries_across_publication_crash_points() {
    let evidence = b"checked transition body";
    let digest = transition_record_digest(evidence);
    for (point, published) in [
        (CrashPoint::BeforeObjectsFsync, false),
        (CrashPoint::AfterObjectsFsyncBeforeRevisionFsync, false),
        (CrashPoint::AfterRevisionFsyncBeforeHeadRename, false),
        (CrashPoint::AfterHeadRenameBeforeDirectoryFsync, true),
    ] {
        let dir = TestDir::new();
        WorldSession::create_transition(&dir.0, manifest()).unwrap();
        let initial = WorldSession::open_transition_for_views(&dir.0).unwrap();
        let genesis = initial.current_revision_digest();
        let interrupted = WorldSession::with_transition_writer(&dir.0, |world| {
            persist_evidence(world, 1, evidence);
            world.set_crash_point(Some(point));
            world.apply_transition_locked(batch(0, "retry"), digest)
        });
        assert!(matches!(interrupted, Err(WorldError::InjectedCrash(actual)) if actual == point));

        let reopened = WorldSession::open_transition_for_views(&dir.0).unwrap();
        assert_eq!(reopened.current_revision(), u64::from(published));
        assert_eq!(
            reopened.transition_lookup("retry").unwrap().is_some(),
            published
        );
        let receipt = WorldSession::with_transition_writer(&dir.0, |world| {
            world.apply_transition_locked(batch(0, "retry"), digest)
        })
        .unwrap();
        assert_eq!(receipt.revision_seq, 1);
        assert_eq!(receipt.is_idempotent_replay, published);
        let completed = WorldSession::open_transition_for_views(&dir.0).unwrap();
        let revision = completed.pin_revision(1).unwrap().revision;
        assert_eq!(revision.previous_revision_digest, genesis);
        assert_eq!(revision.transition_digest, Some(digest));
        assert_eq!(revision.revision_digest, receipt.revision_digest);
    }
}

#[test]
fn managed_writers_from_the_same_parent_publish_at_most_one_successor() {
    let dir = TestDir::new();
    WorldSession::create_transition(&dir.0, manifest()).unwrap();
    let barrier = Barrier::new(2);
    let root = &dir.0;
    let results = std::thread::scope(|scope| {
        ["left", "right"]
            .map(|key| {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    WorldSession::with_transition_writer(root, |world| {
                        if world.current_revision() == 0 {
                            persist_evidence(world, 1, key.as_bytes());
                        }
                        world.apply_transition_locked(
                            batch(0, key),
                            transition_record_digest(key.as_bytes()),
                        )
                    })
                })
            })
            .map(|thread| thread.join().unwrap())
    });
    let succeeds = results.iter().filter(|result| result.is_ok()).count();
    let stale = results
        .iter()
        .filter(|result| {
            matches!(
                result,
                Err(WorldError::StaleBaseRevision {
                    expected: 0,
                    current: 1
                })
            )
        })
        .count();
    assert_eq!((succeeds, stale), (1, 1), "{results:?}");
    let world = WorldSession::open_transition_for_views(root).unwrap();
    assert_eq!(world.current_revision(), 1);
    assert!(!world.paths.revision_file(2).exists());
}

#[test]
fn managed_history_gaps_stop_new_publication() {
    let dir = TestDir::new();
    WorldSession::create_transition(&dir.0, manifest()).unwrap();
    WorldSession::with_transition_writer(&dir.0, |world| {
        for (parent, key) in [(0, "first"), (1, "second")] {
            persist_evidence(world, parent + 1, key.as_bytes());
            world.apply_transition_locked(
                batch(parent, key),
                transition_record_digest(key.as_bytes()),
            )?;
        }
        Ok::<_, WorldError>(())
    })
    .unwrap();
    let paths = WorldPaths::new(&dir.0);
    fs::remove_file(paths.revision_file(1)).unwrap();
    let result = WorldSession::with_transition_writer(&dir.0, |world| {
        world.apply_transition_locked(batch(2, "third"), transition_record_digest(b"third"))
    });
    assert!(matches!(result, Err(WorldError::RevisionNotFound(1))));
    let world = WorldSession::open_transition_for_views(&dir.0).unwrap();
    assert_eq!(world.current_revision(), 2);
    assert!(!paths.revision_file(3).exists());
}
