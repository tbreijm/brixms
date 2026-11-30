//! Physical pack compression must preserve every logical revision and retained read.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use brix_kb::world::gc::{gc_world, verify_store, GcCrashPoint, GcOptions};
use brix_kb::world::{WorldBatch, WorldError, WorldKey, WorldSession};
use serde_json::json;

const SOURCE: &str = r#"
rel input songs: { id: Str, n: Int } key id
rel input plays: { id: Str, song: Str } key id
rel derived totals = select { id: s.id, n: count_or_zero() }
  from s in songs, p in plays where p.song == s.id group by s.id
decide total for t in totals per id { propose count priority 1 when true = t.n }
"#;

fn batch(rev: u64, operations: serde_json::Value) -> WorldBatch {
    WorldBatch::from_json(&json!({
        "schema":"brix.world.batch@1", "expected_base_revision":rev,
        "idempotency_key":format!("revision-{rev}"), "operations":operations
    }))
    .unwrap()
}

fn tree_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, here: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(here).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

#[test]
fn read_only_open_accepts_compact_packs_and_never_repairs_a_bad_compact_index() {
    let dir = std::env::temp_dir().join(format!("brix-compact-read-only-{}", std::process::id()));
    assert!(!dir.exists());
    fs::create_dir(&dir).unwrap();
    let sources = BTreeMap::from([("root".into(), SOURCE.into())]);
    let mut writer = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    writer.enable_compact_storage().unwrap();
    writer
        .apply_batch(batch(
            0,
            json!([
                {"op":"upsert","relation":"root::songs","key":"s1","tuple":{"id":"s1","n":5}},
                {"op":"upsert","relation":"root::plays","key":"p1","tuple":{"id":"p1","song":"s1"}}
            ]),
        ))
        .unwrap();
    let expected = writer.query_page("root::songs", None, 10).unwrap().entries;
    drop(writer);

    let before_read_only = tree_bytes(&dir);
    let reader = WorldSession::open_read_only(&dir).expect("read-only V2 preflight");
    assert!(
        reader.network.is_none(),
        "read-only open must not replay globally"
    );
    let page = reader.query_page("root::songs", None, 10).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].0, WorldKey::from_str("s1"));
    assert_eq!(page.entries, expected);
    drop(reader);
    assert_eq!(
        tree_bytes(&dir),
        before_read_only,
        "read-only use must not write"
    );

    let idx = fs::read_dir(dir.join("objects"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().is_some_and(|extension| extension == "idx")
                && fs::read(path).unwrap().starts_with(b"BRIXIDX2")
        })
        .expect("compact index");
    let mut corrupt = fs::read(&idx).unwrap();
    corrupt[0] ^= 1;
    fs::write(&idx, corrupt).unwrap();
    let before_refusal = tree_bytes(&dir);
    assert!(WorldSession::open_read_only(&dir).is_err());
    assert_eq!(
        tree_bytes(&dir),
        before_refusal,
        "failed read-only open must not repair"
    );

    drop(WorldSession::open(&dir).expect("writable open repairs derived index"));
    let reader =
        WorldSession::open_read_only(&dir).expect("repaired compact index opens read-only");
    assert_eq!(
        reader
            .query_page("root::songs", None, 10)
            .unwrap()
            .entries
            .len(),
        1
    );
    assert_eq!(
        reader.query_page("root::songs", None, 10).unwrap().entries,
        expected
    );
    drop(reader);

    fs::remove_file(&idx).unwrap();
    let before_missing_refusal = tree_bytes(&dir);
    assert!(WorldSession::open_read_only(&dir).is_err());
    assert_eq!(
        tree_bytes(&dir),
        before_missing_refusal,
        "failed read-only open must not create a missing index"
    );
    drop(WorldSession::open(&dir).expect("writable open rebuilds missing index"));
    WorldSession::open_read_only(&dir)
        .expect("rebuilt missing index opens read-only")
        .query_page("root::songs", None, 10)
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compact_packs_preserve_canonical_history_through_cold_open_and_gc() {
    let temp = std::env::temp_dir().join(format!("brix-compact-world-{}", std::process::id()));
    assert!(!temp.exists());
    fs::create_dir(&temp).unwrap();
    let plain_dir = temp.join("plain");
    let compact_dir = temp.join("compact");
    let sources = BTreeMap::from([("root".into(), SOURCE.into())]);
    let mut plain = WorldSession::from_program_with_sources(&plain_dir, "root", &sources).unwrap();
    let mut compact =
        WorldSession::from_program_with_sources(&compact_dir, "root", &sources).unwrap();
    assert_eq!(
        plain.current_revision_digest,
        compact.current_revision_digest
    );

    // Read-only and stale handles cannot change the mode.
    let mut reader = WorldSession::open_read_only(&compact_dir).unwrap();
    assert!(matches!(
        reader.enable_compact_storage(),
        Err(WorldError::ReadOnlySession)
    ));
    compact.enable_compact_storage().unwrap();
    compact.enable_compact_storage().unwrap();
    let mut stale = WorldSession::open(&compact_dir).unwrap();

    let operations = [
        json!([
            {"op":"upsert","relation":"root::songs","key":"a","tuple":{"id":"a","n":1}},
            {"op":"upsert","relation":"root::songs","key":"b","tuple":{"id":"b","n":2}},
            {"op":"upsert","relation":"root::plays","key":"p1","tuple":{"id":"p1","song":"a"}},
            {"op":"upsert","relation":"root::plays","key":"p2","tuple":{"id":"p2","song":"a"}}
        ]),
        json!([{"op":"upsert","relation":"root::plays","key":"p1","tuple":{"id":"p1","song":"b"}}]),
        json!([{"op":"remove","relation":"root::plays","key":"p2"}]),
        json!([{"op":"remove","relation":"root::songs","key":"b"}]),
    ];
    for (revision, ops) in operations.into_iter().enumerate() {
        let b = batch(revision as u64, ops);
        let a = plain.apply_batch(b.clone()).unwrap();
        let b = compact.apply_batch(b).unwrap();
        assert_eq!(a.revision_digest, b.revision_digest);
        assert_eq!(
            plain.get_derived("root::totals").unwrap(),
            compact.get_derived("root::totals").unwrap()
        );
    }
    assert!(matches!(
        stale.enable_compact_storage(),
        Err(WorldError::StaleBaseRevision { .. })
    ));
    assert!(matches!(
        compact.enable_compact_storage(),
        Err(WorldError::InvalidSchema(_))
    ));
    // Compare the authoritative bytes, rather than just output counts.
    for name in ["HEAD", "program.json"] {
        assert_eq!(
            fs::read(plain_dir.join(name)).unwrap(),
            fs::read(compact_dir.join(name)).unwrap()
        );
    }
    for entry in fs::read_dir(plain_dir.join("revisions")).unwrap() {
        let entry = entry.unwrap();
        assert_eq!(
            fs::read(entry.path()).unwrap(),
            fs::read(compact_dir.join("revisions").join(entry.file_name())).unwrap()
        );
    }
    let head = compact.current_revision_digest;
    let explanations: Vec<_> = (1..=4)
        .map(|rev| {
            ["a", "b"].map(|id| {
                format!(
                    "{:?}",
                    compact.historical_settlement(rev, None, id).unwrap()
                )
            })
        })
        .collect();
    drop((plain, compact, stale, reader));
    let cold = WorldSession::open(&compact_dir).unwrap();
    assert_eq!(cold.current_revision_digest, head);
    cold.verify_state().unwrap();
    cold.verify_oracle().unwrap();
    drop(cold);
    verify_store(&compact_dir).unwrap();
    let report = gc_world(&compact_dir, &GcOptions::default()).unwrap();
    assert_eq!(report.revisions_retained, report.revisions_total);
    let mut cold = WorldSession::open(&compact_dir).unwrap();
    for (rev, expected) in (1..=4).zip(explanations) {
        assert_eq!(
            ["a", "b"]
                .map(|id| format!("{:?}", cold.historical_settlement(rev, None, id).unwrap())),
            expected
        );
    }
    cold.verify_state().unwrap();
    cold.verify_oracle().unwrap();
    // A post-GC writer still uses the persisted compact mode and can restore.
    cold.apply_batch(batch(
        4,
        json!([{"op":"upsert","relation":"root::songs","key":"c","tuple":{"id":"c","n":3}}]),
    ))
    .unwrap();
    drop(cold);
    WorldSession::open(&compact_dir)
        .unwrap()
        .verify_state()
        .unwrap();
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn compact_gc_crash_boundaries_keep_history_and_stale_writers_usable() {
    for (index, crash) in [
        GcCrashPoint::AfterFirstNewPack,
        GcCrashPoint::BeforeFinalFlush,
        GcCrashPoint::AfterCopyBeforeRetire,
        GcCrashPoint::MidRetire,
        GcCrashPoint::AfterRetire,
    ]
    .into_iter()
    .enumerate()
    {
        let dir = std::env::temp_dir().join(format!(
            "brix-compact-gc-crash-{}-{index}",
            std::process::id()
        ));
        assert!(!dir.exists());
        let mut live = WorldSession::from_program_with_sources(
            &dir,
            "root",
            &BTreeMap::from([("root".into(), SOURCE.into())]),
        )
        .unwrap();
        live.enable_compact_storage().unwrap();
        let seed: Vec<_> = (0..20)
            .flat_map(|n| {
                [
                    json!({"op":"upsert","relation":"root::songs","key":format!("s{n}"),"tuple":{"id":format!("s{n}"),"n":n}}),
                    json!({"op":"upsert","relation":"root::plays","key":format!("p{n}"),"tuple":{"id":format!("p{n}"),"song":format!("s{n}")}}),
                ]
            })
            .collect();
        live.apply_batch(batch(0, json!(seed))).unwrap();
        live.apply_batch(batch(
            1,
            json!([{"op":"remove","relation":"root::plays","key":"p0"}]),
        ))
        .unwrap();
        live.apply_batch(batch(2, json!([{"op":"upsert","relation":"root::plays","key":"p1","tuple":{"id":"p1","song":"s0"}}]))).unwrap();
        let head = fs::read(dir.join("HEAD")).unwrap();
        let history: Vec<_> = (1..=3)
            .map(|rev| format!("{:?}", live.historical_settlement(rev, None, "s0").unwrap()))
            .collect();
        // Warm both semantic and physical caches before another store performs GC.
        assert_eq!(live.get_derived("root::totals").unwrap().unwrap().len(), 20);
        let error = gc_world(
            &dir,
            &GcOptions {
                crash: Some(crash),
                pack_target_bytes: Some(8 * 1024),
                ..GcOptions::default()
            },
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("injected gc crash"),
            "{crash:?}: {error}"
        );
        assert_eq!(fs::read(dir.join("HEAD")).unwrap(), head);
        let cold = WorldSession::open(&dir).unwrap();
        cold.verify_state().unwrap();
        cold.verify_oracle().unwrap();
        for (rev, expected) in (1..=3).zip(history.iter()) {
            assert_eq!(
                &format!("{:?}", cold.historical_settlement(rev, None, "s0").unwrap()),
                expected
            );
        }
        drop(cold);
        verify_store(&dir).unwrap();
        // Re-create an earlier node through a handle that predates the GC epoch.
        live.apply_batch(batch(3, json!([{"op":"upsert","relation":"root::plays","key":"p0","tuple":{"id":"p0","song":"s0"}}]))).unwrap();
        drop(live);
        WorldSession::open(&dir).unwrap().verify_state().unwrap();
        let report = gc_world(&dir, &GcOptions::default()).unwrap();
        assert_eq!(report.revisions_retained, 5);
        let cold = WorldSession::open(&dir).unwrap();
        for (rev, expected) in (1..=3).zip(history) {
            assert_eq!(
                format!("{:?}", cold.historical_settlement(rev, None, "s0").unwrap()),
                expected
            );
        }
        drop(cold);
        fs::remove_dir_all(dir).unwrap();
    }
}
