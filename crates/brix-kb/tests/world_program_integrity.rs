use std::collections::BTreeMap;
use std::fs;

use brix_kb::world::{WorldBatch, WorldError, WorldSession};

const SOURCE: &str = "rel input orders: { id: Str, item: Str } key id";

fn sources() -> BTreeMap<String, String> {
    BTreeMap::from([("root".to_owned(), SOURCE.to_owned())])
}

fn test_dir(name: &str) -> std::path::PathBuf {
    let path =
        std::env::temp_dir().join(format!("brix_world_program_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn executable_world_binds_closure_in_manifest_and_each_revision() {
    let dir = test_dir("revision_binding");
    let source_map = sources();
    let session = WorldSession::from_program_with_sources(&dir, "root", &source_map).unwrap();
    let digest = session.manifest().program_digest;
    assert!(session.manifest().program_required);
    drop(session);

    let opened = WorldSession::open(&dir).unwrap();
    assert_eq!(opened.manifest().program_digest, digest);
    assert!(opened.network.is_some());
    let revision: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("revisions/0.json")).unwrap()).unwrap();
    assert_eq!(revision["program_digest"], digest.to_hex());
    drop(opened);

    let mut world = WorldSession::open(&dir).unwrap();
    world
        .apply_batch(WorldBatch::new(0, "one", Vec::new()))
        .unwrap();
    drop(world);
    let revision: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("revisions/1.json")).unwrap()).unwrap();
    assert_eq!(revision["program_digest"], digest.to_hex());
    let reopened = WorldSession::open(&dir).unwrap();
    assert_eq!(
        reopened.pin_revision(0).unwrap().revision.program_digest,
        Some(digest)
    );
    assert_eq!(
        reopened.pin_revision(1).unwrap().revision.program_digest,
        Some(digest)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn executable_program_cannot_be_rebound_after_a_commit() {
    let dir = test_dir("no_rebind");
    let source_map = sources();
    let mut session = WorldSession::from_program_with_sources(&dir, "root", &source_map).unwrap();
    session
        .apply_batch(WorldBatch::new(0, "one", Vec::new()))
        .unwrap();
    let changed = BTreeMap::from([(
        "root".to_owned(),
        "rel input orders: { id: Str, item: Int } key id".to_owned(),
    )]);
    assert!(session.save_program_closure("root", &changed).is_err());
    drop(session);
    assert!(WorldSession::open(&dir).is_ok());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn source_bound_reopen_checks_the_complete_reachable_source() {
    let dir = test_dir("source_bound_reopen");
    let mut sources = BTreeMap::from([
        (
            "root".into(),
            "use stock\nrel derived listed = select { id: o.id } from o in stock::orders".into(),
        ),
        ("stock".into(), format!("export {SOURCE}")),
    ]);
    let mut world = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    let receipt = world
        .apply_batch(WorldBatch::new(0, "one", Vec::new()))
        .unwrap();
    drop(world);

    let program_path = dir.join("program.json");
    let before = fs::read(&program_path).unwrap();
    let head_before = fs::read(dir.join("HEAD")).unwrap();
    sources.insert("unused".into(), "this is not parsed".into());
    let opened = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    assert_eq!(
        opened.current_revision_digest(),
        Some(receipt.revision_digest)
    );
    assert_eq!(opened.open_mode.as_str(), "restored");
    drop(opened);

    // The edit leaves the executable behavior identical but changes its source identity.
    sources
        .get_mut("stock")
        .unwrap()
        .push_str("\n// changed source");
    assert!(matches!(
        WorldSession::from_program_with_sources(&dir, "root", &sources),
        Err(WorldError::InvalidSchema(_))
    ));
    assert_eq!(fs::read(&program_path).unwrap(), before);
    assert_eq!(fs::read(dir.join("HEAD")).unwrap(), head_before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn writer_reopen_reuses_authenticated_compiled_view_and_checks_sources() {
    let dir = test_dir("writer_view_cache");
    let source_map = BTreeMap::from([(
        "root".to_owned(),
        format!("{SOURCE}\n// writer-cache-regression"),
    )]);
    let mut created = WorldSession::from_program_with_sources(&dir, "root", &source_map).unwrap();
    created
        .apply_batch(WorldBatch::new(0, "seed", Vec::new()))
        .unwrap();
    drop(created);

    // The per-open result identifies reuse directly; this assertion does not depend on global
    // compiler counters, so other parallel tests cannot make it pass spuriously.
    let first_reopen = WorldSession::from_program_with_sources(&dir, "root", &source_map).unwrap();
    drop(first_reopen);
    let reopened = WorldSession::from_program_with_sources(&dir, "root", &source_map).unwrap();
    assert!(reopened.program_cache_hit);
    assert_eq!(reopened.open_mode.as_str(), "restored");
    drop(reopened);

    let mut changed = source_map.clone();
    changed
        .get_mut("root")
        .unwrap()
        .push_str("\n// changed source bytes");
    assert!(matches!(
        WorldSession::from_program_with_sources(&dir, "root", &changed),
        Err(WorldError::InvalidSchema(_))
    ));

    // A cached template cannot authenticate edits to the on-disk source artifact. Leave the
    // stored digest untouched and confirm a plain writer open still rejects the mismatch.
    let program_path = dir.join("program.json");
    let mut artifact: serde_json::Value =
        serde_json::from_slice(&fs::read(&program_path).unwrap()).unwrap();
    artifact["sources"]["root"] = format!("{SOURCE}\n// altered artifact bytes").into();
    fs::write(&program_path, serde_json::to_vec(&artifact).unwrap()).unwrap();
    assert!(matches!(
        WorldSession::open(&dir),
        Err(WorldError::InvalidSchema(_))
    ));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn executable_world_fails_closed_for_missing_or_tampered_closure() {
    let dir = test_dir("tampered");
    let source_map = sources();
    let session = WorldSession::from_program_with_sources(&dir, "root", &source_map).unwrap();
    drop(session);

    let closure_path = dir.join("program.json");
    let mut closure: serde_json::Value =
        serde_json::from_slice(&fs::read(&closure_path).unwrap()).unwrap();
    closure["sources"]["root"] = "rel input orders: { id: Str, item: Int } key id".into();
    fs::write(&closure_path, serde_json::to_vec(&closure).unwrap()).unwrap();
    assert!(
        WorldSession::open(&dir).is_err(),
        "tampered executable closure must be rejected"
    );
    assert!(WorldSession::from_program_with_sources(&dir, "root", &source_map).is_err());

    fs::remove_file(&closure_path).unwrap();
    assert!(
        WorldSession::open(&dir).is_err(),
        "missing executable closure must be rejected"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn storage_only_world_remains_valid_without_source_closure() {
    let dir = test_dir("storage_only");
    let manifest = brix_kb::world::WorldManifest::new(
        "storage-only",
        "2026-10-04T00:00:00Z",
        brix_canon::Digest::of(brix_canon::Domain::Value, b"storage-only"),
        vec![],
    );
    WorldSession::create(&dir, manifest).unwrap();
    assert!(
        !WorldSession::open(&dir)
            .unwrap()
            .manifest()
            .program_required
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn upgrade_binds_program_at_the_head_publication_boundary() {
    use brix_kb::world::CrashPoint;

    for point in [
        CrashPoint::AfterRevisionFsyncBeforeHeadRename,
        CrashPoint::AfterHeadRenameBeforeDirectoryFsync,
    ] {
        let dir = test_dir(&format!("upgrade_{point:?}"));
        let original = sources();
        let upgraded = BTreeMap::from([(
            "root".to_owned(),
            format!("{SOURCE}\nrel derived items = select {{ item: r.item }} from r in orders"),
        )]);
        let mut world = WorldSession::from_program_with_sources(&dir, "root", &original).unwrap();
        let original_digest = world.manifest().program_digest;
        world
            .apply_batch(WorldBatch::new(0, "seed", Vec::new()))
            .unwrap();
        world.set_crash_point(Some(point));
        assert!(matches!(
            world.upgrade_program("root", &upgraded),
            Err(WorldError::InjectedCrash(found)) if found == point
        ));
        drop(world);

        let mut reopened = WorldSession::open(&dir).unwrap();
        if point == CrashPoint::AfterRevisionFsyncBeforeHeadRename {
            assert_eq!(reopened.current_revision(), 1);
            assert_eq!(reopened.manifest().program_digest, original_digest);
            reopened.upgrade_program("root", &upgraded).unwrap();
        }
        assert_eq!(reopened.current_revision(), 2);
        let activated = reopened.manifest().program_digest;
        assert_ne!(activated, original_digest);
        reopened.verify_state().unwrap();
        drop(reopened);
        let archive = dir
            .join("programs")
            .join(format!("{}.json", activated.to_hex()));
        let mut artifact: serde_json::Value =
            serde_json::from_slice(&fs::read(&archive).unwrap()).unwrap();
        artifact["sources"]["root"] = SOURCE.into();
        fs::write(archive, serde_json::to_vec(&artifact).unwrap()).unwrap();
        assert!(WorldSession::open(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
