use super::*;
use crate::world::gc::{gc_world, GcOptions};
use crate::world::transition_preview::CheckedTransition;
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

/// Test-only token (see `CheckedTransition::for_managed_tests`): crash-point
/// tests configure their own session, which public `apply` cannot expose.
fn token(parent: u64, parent_digest: Option<Digest>, key: &str, body: &[u8]) -> CheckedTransition {
    CheckedTransition::for_managed_tests(parent, parent_digest.unwrap(), batch(parent, key), body)
}

fn genesis_digest(root: &Path) -> Option<Digest> {
    WorldSession::open_transition_for_views(root)
        .unwrap()
        .current_revision_digest()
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
fn managed_publication_binds_token_bytes_and_refuses_stale_parents() {
    let dir = TestDir::new();
    WorldSession::create_transition(&dir.0, manifest()).unwrap();
    let genesis = genesis_digest(&dir.0);
    let digest = transition_record_digest(b"planned");
    WorldSession::with_transition_writer(&dir.0, |world| {
        // An orphan left by a crashed attempt is replaced by the token's bytes.
        atomic_write(
            &world.paths.revisions_dir().join("1.transition"),
            b"substitute",
        )?;
        let applied = world.publish_checked_transition(token(0, genesis, "attempt", b"planned"))?;
        assert_eq!(applied.revision_seq, 1);
        require_transition_record(&world.paths, 1, digest)?;
        assert!(matches!(
            world.publish_checked_transition(token(0, genesis, "attempt", b"changed intent")),
            Err(WorldError::IdempotencyConflict { .. })
        ));
        let replay = world.publish_checked_transition(token(0, genesis, "attempt", b"planned"))?;
        assert!(replay.is_idempotent_replay);
        // Retained evidence corrupted after publication is detected on retry.
        atomic_write(
            &world.paths.revisions_dir().join("1.transition"),
            b"corrupt",
        )?;
        assert!(matches!(
            world.publish_checked_transition(token(0, genesis, "attempt", b"planned")),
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
        let genesis = genesis_digest(&dir.0);
        let interrupted = WorldSession::with_transition_writer(&dir.0, |world| {
            world.set_crash_point(Some(point));
            world.publish_checked_transition(token(0, genesis, "retry", evidence))
        });
        assert!(matches!(interrupted, Err(WorldError::InjectedCrash(actual)) if actual == point));

        let reopened = WorldSession::open_transition_for_views(&dir.0).unwrap();
        assert_eq!(reopened.current_revision(), u64::from(published));
        assert_eq!(
            reopened.transition_lookup("retry").unwrap().is_some(),
            published
        );
        let receipt = WorldSession::with_transition_writer(&dir.0, |world| {
            world.publish_checked_transition(token(0, genesis, "retry", evidence))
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
    let genesis = genesis_digest(&dir.0);
    let barrier = Barrier::new(2);
    let root = &dir.0;
    let results = std::thread::scope(|scope| {
        ["left", "right"]
            .map(|key| {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    WorldSession::with_transition_writer(root, |world| {
                        world.publish_checked_transition(token(0, genesis, key, key.as_bytes()))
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
            let head = world.current_revision_digest();
            world.publish_checked_transition(token(parent, head, key, key.as_bytes()))?;
        }
        Ok::<_, WorldError>(())
    })
    .unwrap();
    let paths = WorldPaths::new(&dir.0);
    fs::remove_file(paths.revision_file(1)).unwrap();
    let result = WorldSession::with_transition_writer(&dir.0, |world| {
        let head = world.current_revision_digest();
        world.publish_checked_transition(token(2, head, "third", b"third"))
    });
    assert!(matches!(result, Err(WorldError::RevisionNotFound(1))));
    let world = WorldSession::open_transition_for_views(&dir.0).unwrap();
    assert_eq!(world.current_revision(), 2);
    assert!(!paths.revision_file(3).exists());
}

// The old (batch, digest) publish entry point is gone, and
// `CheckedTransition` has private fields with a private constructor in
// `transition_preview::publication` (plus a `cfg(test)`-only one). Ordinary
// world code therefore cannot express "publish a batch under the digest of
// arbitrary bytes"; grepping src for the old name finds nothing.
#[test]
fn managed_writer_requires_checked_transition() {
    use crate::world::transition_preview::{
        apply, current_base, init, preview, verify, AttrType, Preview, Relation, Rule, Schema,
    };
    let dir = TestDir::new();
    let root = dir.0.join("checked");
    let schema = Schema {
        relations: BTreeMap::from([(
            "row".to_string(),
            Relation {
                key_field: "id".into(),
                attributes: BTreeMap::from([("n".to_string(), AttrType::Int)]),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let base = init(&root, "checked", &schema).unwrap();
    let id = crate::world::transition_preview::RowId {
        relation: "row".into(),
        key: "r1".into(),
    };
    let rule = Rule {
        left: BTreeMap::new(),
        interface: BTreeMap::new(),
        right: BTreeMap::from([(id, BTreeMap::from([("n".to_string(), "1".to_string())]))]),
    };
    let Preview::Ready { result_digest, .. } = preview(&root, base, &schema, &rule).unwrap() else {
        panic!("expected a ready preview");
    };
    // End to end: the checked publish succeeds and replays under verify.
    let receipt = apply(&root, base, &schema, &rule, "add-r1", result_digest).unwrap();
    assert_eq!(
        verify(
            &root,
            &schema,
            receipt.revision_seq,
            receipt.revision_digest
        )
        .unwrap(),
        result_digest
    );
    assert_ne!(current_base(&root).unwrap(), base);

    // A token whose parent is stale relative to the locked HEAD is refused.
    let head_before = fs::read(WorldPaths::new(&root).head()).unwrap();
    let stale = WorldSession::with_transition_writer(&root, |world| {
        world.publish_checked_transition(token(0, Some(base.revision_digest), "late", b"late"))
    });
    assert!(matches!(
        stale,
        Err(WorldError::StaleBaseRevision {
            expected: 0,
            current: 1
        })
    ));
    // Same sequence but a different parent digest is also refused.
    let forked = WorldSession::with_transition_writer(&root, |world| {
        let wrong = Some(Digest::of(Domain::Value, b"not the parent"));
        world.publish_checked_transition(token(1, wrong, "forked", b"forked"))
    });
    assert!(matches!(forked, Err(WorldError::InvalidSchema(_))));
    assert_eq!(
        fs::read(WorldPaths::new(&root).head()).unwrap(),
        head_before
    );
    assert!(!WorldPaths::new(&root).revision_file(2).exists());
}
