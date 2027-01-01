//! A few small files say what has to be kept: HEAD, the pins, the marker of the last collection
//! and the revision records. Whatever happens to one of them, neither `gc` nor
//! `compact_history` may remove what the undamaged file would have kept.
use brix_kb::world::{
    gc::{gc_world, GcCrashPoint, GcOptions},
    TupleRecord, WorldBatch, WorldBatchOp, WorldError, WorldKey, WorldSession,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

const MODEL: &str = "export rel input rows: { id: Str } key id\nexport decide pick for r in rows per id {\n  propose yes priority 1 when true = 1\n}\n";
/// Files that a restored backup or a bad disk can change on their own.
const FILES: [&str; 5] = [
    "HEAD",
    "pins.json",
    "pins.copy",
    "objects/GC_EPOCH",
    "given-up.copy",
];

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("brix-gc-meta-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        Self(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every commit replaces the only row, so nothing keeps an old one alive but its own revision.
fn commit(w: &mut WorldSession, letter: &str) {
    let seq = w.current_revision();
    let mut tuple = TupleRecord::new();
    // Of different lengths, so that the size of what a run keeps tells which rows those are.
    tuple.set_str("id", &letter.repeat(100 << seq));
    let op = WorldBatchOp::Upsert {
        relation: "root::rows".into(),
        key: WorldKey::from_u64(1),
        tuple: tuple.to_tuple(),
    };
    w.apply_batch(WorldBatch::new(seq, format!("k{}", seq + 1), vec![op]))
        .unwrap();
}

/// Revision 2 is pinned, 1 and 3 are compacted, and with `floor` a collection dropped the rows
/// below revision 5. `older` gets every earlier content of [`FILES`].
fn world(dir: &Path, floor: bool, older: &mut Vec<(&'static str, Option<Vec<u8>>)>) {
    let mut w = WorldSession::from_program_with_sources(
        dir,
        "root",
        &[("root".to_string(), MODEL.to_string())].into(),
    )
    .unwrap();
    let mut note = || older.extend(FILES.map(|f| (f, fs::read(dir.join(f)).ok())));
    for n in 1..=7 {
        note();
        commit(&mut w, "r");
        match n {
            3 => w.pin_checkpoint(2).unwrap(),
            4 => assert_eq!(w.compact_history(3).unwrap().revisions_reclaimed, 2),
            5 => drop(gc_world(dir, &GcOptions::default()).unwrap()),
            6 if floor => drop(gc_world(dir, &keep(Some(2))).unwrap()),
            _ => {}
        }
    }
    older.retain(|(f, old)| *old != fs::read(dir.join(f)).ok());
    older.sort();
    older.dedup();
}

fn keep(keep_revisions: Option<u64>) -> GcOptions {
    GcOptions {
        keep_revisions,
        ..Default::default()
    }
}

fn dry(run: &GcOptions) -> GcOptions {
    GcOptions {
        dry_run: true,
        ..run.clone()
    }
}

/// The one row of each revision that can be read.
fn readable(root: &Path) -> BTreeMap<u64, String> {
    let w = WorldSession::open_read_only(root).unwrap();
    let row = |seq| -> Result<String, WorldError> {
        let page = w.pin_revision(seq)?.query_page("root::rows", None, 9)?;
        Ok(format!("{:?}", page.entries))
    };
    (1..=w.current_revision())
        .filter_map(|seq| Some((seq, row(seq).ok()?)))
        .collect()
}

fn copy_all(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    fs::create_dir_all(to).unwrap();
    for f in fs::read_dir(from).unwrap() {
        let (from, to) = (f.as_ref().unwrap().path(), to.join(f.unwrap().file_name()));
        if from.is_dir() {
            copy_all(&from, &to);
        } else {
            fs::copy(from, to).unwrap();
        }
    }
}

fn put(file: &Path, content: Option<&[u8]>) {
    match content {
        Some(bytes) => fs::write(file, bytes).unwrap(),
        None => drop(fs::remove_file(file)),
    }
}

/// `good` with one byte changed, one missing, or cut short there. For a digit, every other.
fn damages(good: &[u8], step: usize) -> Vec<Vec<u8>> {
    let mut all = vec![Vec::new()];
    for at in (0..good.len()).step_by(step) {
        let (before, after) = (&good[..at], &good[at + 1..]);
        let others: Vec<u8> = match good[at] {
            b'0'..=b'9' => (b'0'..=b'9').filter(|b| *b != good[at]).collect(),
            b => vec![b ^ 1, b' '],
        };
        all.extend(others.iter().map(|b| [before, &[*b], after].concat()));
        all.push([before, after].concat());
        all.push(before.to_vec());
    }
    all.retain(|bytes| bytes != good);
    all
}

/// Damage one file in every way.
fn sweep(name: &str, floor: bool) -> (usize, usize) {
    let dir = Dir::new(name);
    let mut older = Vec::new();
    world(&dir.0, floor, &mut older);
    let runs = [keep(None), keep(Some(2)), keep(Some(3))];
    let kept = undamaged(&dir.0, &runs);
    assert_eq!(kept[0].contains_key(&4), !floor);
    assert!(kept
        .iter()
        .all(|k| k.contains_key(&2) && !k.contains_key(&3)));

    let mut cases: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    for (file, old) in older {
        cases.push((file.into(), old));
    }
    for file in FILES {
        let good = fs::read(dir.0.join(file)).unwrap();
        cases.push((file.into(), None));
        cases.extend(
            damages(&good, 1)
                .into_iter()
                .map(|b| (file.into(), Some(b))),
        );
    }
    for seq in [0, 2, 4, 5, 6, 7] {
        let file = format!("revisions/{seq}.json");
        let good = fs::read(dir.0.join(&file)).unwrap();
        cases.push((file.clone(), None));
        cases.extend(
            damages(&good, 97)
                .into_iter()
                .map(|b| (file.clone(), Some(b))),
        );
    }

    try_all(&dir.0, &cases, &runs, &kept)
}

/// What each run keeps while nothing is damaged.
fn undamaged(dir: &Path, runs: &[GcOptions]) -> Vec<BTreeMap<u64, String>> {
    let copy = Dir(dir.with_extension("copy"));
    let each = runs.iter().map(|run| {
        copy_all(dir, &copy.0);
        gc_world(&copy.0, run).unwrap();
        readable(&copy.0)
    });
    each.collect()
}

/// Replace a file, collect, and put it back, for each of `cases` and `runs`. All of `kept` has
/// to be there afterwards. Returns how many runs refused and how many went through.
///
/// A dry run makes the same checks and does not wait for the disk. So a real one follows only
/// where a dry run reports something new.
fn try_all(
    dir: &Path,
    cases: &[(String, Option<Vec<u8>>)],
    runs: &[GcOptions],
    kept: &[BTreeMap<u64, String>],
) -> (usize, usize) {
    let counts = std::sync::Mutex::new((0, 0));
    let seen = std::sync::Mutex::new(std::collections::BTreeSet::new());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|threads| {
        for part in 0..4 {
            let (counts, seen, next) = (&counts, &seen, &next);
            threads.spawn(move || {
                let base = Dir(dir.with_extension(format!("{part}")));
                let trial = Dir(dir.with_extension(format!("{part}-trial")));
                copy_all(dir, &base.0);
                loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((file, damage)) = cases.get(n) else {
                        return;
                    };
                    let good = fs::read(dir.join(file)).unwrap();
                    put(&base.0.join(file), damage.as_deref());
                    for (run, kept) in runs.iter().zip(kept) {
                        let Ok(report) = gc_world(&base.0, &dry(run)) else {
                            counts.lock().unwrap().0 += 1;
                            continue;
                        };
                        counts.lock().unwrap().1 += 1;
                        let what = (report.live_nodes, report.live_bytes, report.roots);
                        if !seen
                            .lock()
                            .unwrap()
                            .insert((run.keep_revisions, file, what))
                        {
                            continue;
                        }
                        copy_all(&base.0, &trial.0);
                        let result = gc_world(&trial.0, run);
                        put(&trial.0.join(file), Some(&good));
                        let left = readable(&trial.0);
                        for (seq, row) in kept {
                            assert_eq!(
                                left.get(seq),
                                Some(row),
                                "revision {seq} is lost: {file} = {:?}, keep {:?}, {result:?}",
                                damage.as_ref().map(|b| String::from_utf8_lossy(b)),
                                run.keep_revisions
                            );
                        }
                    }
                    put(&base.0.join(file), Some(&good));
                }
            });
        }
    });
    counts.into_inner().unwrap()
}

#[test]
fn no_damage_to_one_file_makes_gc_remove_more() {
    let (refused, went_through) = sweep("plain", false);
    assert!(
        refused > 500 && went_through > 50,
        "{refused} {went_through}"
    );
}

#[test]
fn no_damage_to_one_file_makes_gc_remove_more_after_history_was_dropped() {
    let (refused, went_through) = sweep("floor", true);
    assert!(
        refused > 500 && went_through > 50,
        "{refused} {went_through}"
    );
}

/// The same for `compact_history`, in a session that was open before the damage.
#[test]
fn no_damage_to_one_file_makes_compaction_remove_more() {
    let dir = Dir::new("compact");
    let mut older = Vec::new();
    world(&dir.0, false, &mut older);
    let mut cases = older;
    for file in FILES {
        let good = fs::read(dir.0.join(file)).unwrap();
        cases.push((file, None));
        cases.extend(damages(&good, 11).into_iter().map(|b| (file, Some(b))));
    }
    let trial = Dir::new("compact-trial");
    let open = || {
        copy_all(&dir.0, &trial.0);
        WorldSession::open(&trial.0).unwrap()
    };
    let (mut w, mut refused, mut went_through) = (open(), 0, 0);
    for (file, damage) in cases {
        let file = trial.0.join(file);
        let good = fs::read(&file).unwrap();
        put(&file, damage.as_deref());
        let result = w.compact_history(4);
        put(&file, Some(&good));
        for seq in [2, 5, 6, 7] {
            w.pin_revision(seq).unwrap();
        }
        match result {
            Ok(report) => {
                assert!(report.pinned_revisions.contains(&2));
                w = open();
                went_through += 1;
            }
            Err(_) => {
                w.pin_revision(4).unwrap();
                refused += 1;
            }
        }
    }
    assert!(
        refused > 100 && went_through > 5,
        "{refused} {went_through}"
    );
}

/// Worlds that an older version collected have a marker without a checksum. Its floor may be
/// wrong, but nothing that is still whole is given up for it.
#[test]
fn a_floor_of_an_older_version_is_checked_against_what_is_there() {
    // With the copy, a newer version collected before the older one did.
    for (floor, with_copy, name) in [
        (false, false, "old-plain"),
        (true, false, "old-floor"),
        (false, true, "old-plain-copy"),
        (true, true, "old-floor-copy"),
    ] {
        let dir = Dir::new(name);
        world(&dir.0, floor, &mut Vec::new());
        let before = readable(&dir.0);
        let marker = dir.0.join("objects/GC_EPOCH");
        let true_floor = if floor { 5 } else { 0 };
        for said in 0..=9 {
            let copy = Dir::new(&format!("{name}-copy"));
            copy_all(&dir.0, &copy.0);
            let marker = copy.0.join(marker.strip_prefix(&dir.0).unwrap());
            fs::write(&marker, format!("epoch 1-2-3\nfloor {said}\n")).unwrap();
            if !with_copy {
                fs::remove_file(copy.0.join("given-up.copy")).unwrap();
                // The records dropped by `compact_history` were not noted then: drop them again.
                let mut w = WorldSession::open(&copy.0).unwrap();
                w.compact_history(3).unwrap();
            }
            let result = gc_world(&copy.0, &GcOptions::default());
            let enough = with_copy || said >= true_floor;
            assert_eq!(result.is_ok(), enough, "{said}: {result:?}");
            if result.is_ok() {
                // The new marker does not repeat the wrong floor.
                assert_eq!(readable(&copy.0), before, "floor {said}");
            }
            fs::write(&marker, format!("epoch 1-2-3\nfloor {true_floor}\n")).unwrap();
            assert_eq!(
                readable(&copy.0),
                before,
                "floor {true_floor} read as {said}"
            );
        }
    }
}

/// What to do when neither the marker nor its copy can be read.
#[test]
fn a_damaged_marker_can_be_replaced_by_saying_how_much_to_keep() {
    let dir = Dir::new("replace");
    world(&dir.0, true, &mut Vec::new());
    for file in ["objects/GC_EPOCH", "given-up.copy"] {
        fs::write(dir.0.join(file), "epoch").unwrap();
    }
    let refused = gc_world(&dir.0, &GcOptions::default()).unwrap_err();
    assert!(
        refused.to_string().contains("--keep-revisions"),
        "{refused}"
    );
    // More than there is: the rows below revision 5 are gone.
    gc_world(&dir.0, &keep(Some(4))).unwrap_err();
    gc_world(&dir.0, &keep(Some(3))).unwrap();
    gc_world(&dir.0, &GcOptions::default()).unwrap();
    assert_eq!(
        readable(&dir.0).into_keys().collect::<Vec<_>>(),
        [2, 5, 6, 7]
    );
}

/// Deleting `pins.json` in an older version, or losing it, does not release a pin. Releasing
/// it does.
#[test]
fn a_pin_is_released_only_on_purpose() {
    let dir = Dir::new("release");
    world(&dir.0, false, &mut Vec::new());
    fs::remove_file(dir.0.join("pins.json")).unwrap();
    gc_world(&dir.0, &keep(Some(1))).unwrap();
    assert_eq!(readable(&dir.0).into_keys().collect::<Vec<_>>(), [2, 7]);
    let mut w = WorldSession::open(&dir.0).unwrap();
    assert!(w.unpin_checkpoint(2));
    drop(w);
    gc_world(&dir.0, &keep(Some(1))).unwrap();
    assert_eq!(readable(&dir.0).into_keys().collect::<Vec<_>>(), [7]);
}

/// A record from another world is intact, but it leads to other nodes.
#[test]
fn a_record_of_another_history_stops_gc() {
    let (dir, other) = (Dir::new("chain"), Dir::new("chain-other"));
    world(&dir.0, false, &mut Vec::new());
    let mut w = WorldSession::from_program_with_sources(
        &other.0,
        "root",
        &[("root".to_string(), MODEL.to_string())].into(),
    )
    .unwrap();
    for _ in 0..6 {
        commit(&mut w, "s");
    }
    let before = readable(&dir.0);
    for (seq, receipts, message) in [
        (5, true, "are about different revisions"),
        (6, true, "are about different revisions"),
        // Without them, a record still has to name the one before it.
        (5, false, "does not follow"),
        (6, false, "does not follow"),
    ] {
        if !receipts {
            let _ = fs::remove_dir_all(dir.0.join("receipts"));
            // As older versions wrote it, so that it does not name a revision.
            fs::write(dir.0.join("objects/GC_EPOCH"), "epoch 1-2-3\nfloor 4\n").unwrap();
        }
        let file = format!("revisions/{seq}.json");
        let good = fs::read(dir.0.join(&file)).unwrap();
        let foreign = fs::read(other.0.join(&file)).unwrap();
        fs::write(dir.0.join(&file), foreign).unwrap();
        let result = gc_world(&dir.0, &GcOptions::default());
        fs::write(dir.0.join(&file), good).unwrap();
        let error = result.unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
        assert_eq!(readable(&dir.0), before);
    }
}

/// What came back from a backup counts again, so losing it once more is a loss.
#[test]
fn a_dropped_record_that_came_back_is_no_longer_given_up() {
    let dir = Dir::new("back");
    world(&dir.0, false, &mut Vec::new());
    let record = dir.0.join("revisions/4.json");
    let good = fs::read(&record).unwrap();
    let mut w = WorldSession::open(&dir.0).unwrap();
    w.compact_history(4).unwrap();
    drop(w);
    fs::write(&record, &good).unwrap();
    gc_world(&dir.0, &GcOptions::default()).unwrap();
    fs::remove_file(&record).unwrap();
    let result = gc_world(&dir.0, &GcOptions::default());
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(4))),
        "{result:?}"
    );
    fs::write(&record, &good).unwrap();
    assert_eq!(
        readable(&dir.0).into_keys().collect::<Vec<_>>(),
        [2, 4, 5, 6, 7]
    );
}

/// The old packs go only after the new ones were read back.
#[test]
fn a_new_pack_that_cannot_be_read_back_costs_nothing() {
    let dir = Dir::new("read-back");
    world(&dir.0, false, &mut Vec::new());
    let before = readable(&dir.0);
    for pack_target_bytes in [None, Some(1)] {
        gc_world(
            &dir.0,
            &GcOptions {
                pack_target_bytes,
                crash: Some(GcCrashPoint::DamagedCopy),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(readable(&dir.0), before);
    }
    gc_world(&dir.0, &GcOptions::default()).unwrap();
    assert_eq!(readable(&dir.0), before);
}

/// HEAD and the record it names have to agree before anything is written, not after.
#[test]
fn a_head_with_the_wrong_digest_stops_gc_at_once() {
    let dir = Dir::new("head");
    world(&dir.0, false, &mut Vec::new());
    let head = dir.0.join("HEAD");
    let good = fs::read_to_string(&head).unwrap();
    let digest = good.split_whitespace().nth(1).unwrap();
    let packs = || {
        let files = fs::read_dir(dir.0.join("objects")).unwrap();
        let mut names: Vec<_> = files.map(|f| f.unwrap().file_name()).collect();
        names.sort();
        names
    };
    let before = packs();
    for broken in [
        format!("6 {digest}\n"),
        format!("7 {}\n", "0".repeat(64)),
        "7\n".into(),
        "0\n".into(),
        format!("7 {digest} 7\n"),
    ] {
        fs::write(&head, &broken).unwrap();
        for run in [keep(None), keep(Some(1)), dry(&keep(None))] {
            let result = gc_world(&dir.0, &run);
            assert!(
                matches!(result, Err(WorldError::CorruptedHead(_))),
                "{broken:?}: {result:?}"
            );
            assert_eq!(packs(), before);
        }
    }
}

/// Each file is swapped for the one of a copy of the world that went on differently. That one
/// is whole and has the right checksum, but it is about another history.
#[test]
fn files_of_a_copy_that_went_on_differently_remove_nothing() {
    for (compact, name) in [(false, "fork"), (true, "fork-compacted")] {
        let (dir, forked, collected) = (
            Dir::new(name),
            Dir::new(&format!("{name}-forked")),
            Dir::new(&format!("{name}-collected")),
        );
        let mut w = WorldSession::from_program_with_sources(
            &dir.0,
            "root",
            &[("root".to_string(), MODEL.to_string())].into(),
        )
        .unwrap();
        commit(&mut w, "r");
        copy_all(&dir.0, &forked.0);
        for _ in 2..=5 {
            commit(&mut w, "r");
        }
        copy_all(&dir.0, &collected.0);
        w.pin_checkpoint(2).unwrap();
        if compact {
            assert_eq!(w.compact_history(3).unwrap().revisions_reclaimed, 2);
        }
        drop(w);
        gc_world(&dir.0, &keep(None)).unwrap();

        // Other commits. The second one has the row of the fourth here, so that its record leads
        // to nodes that are there.
        let mut w = WorldSession::open(&forked.0).unwrap();
        commit(&mut w, "rrrr");
        for _ in 3..=5 {
            commit(&mut w, "s");
        }
        w.pin_checkpoint(4).unwrap();
        drop(w);
        gc_world(&forked.0, &keep(Some(1))).unwrap();
        // The same commits, but another pin, and the history is gone.
        let mut w = WorldSession::open(&collected.0).unwrap();
        w.pin_checkpoint(4).unwrap();
        w.compact_history(3).unwrap();
        drop(w);
        gc_world(&collected.0, &keep(Some(1))).unwrap();

        let runs = [keep(None), keep(Some(1)), keep(Some(3))];
        let kept = undamaged(&dir.0, &runs);
        assert!(kept.iter().all(|k| k.contains_key(&2)));
        assert_eq!(kept[0].len(), if compact { 3 } else { 5 });
        let mut files: Vec<String> = FILES.map(String::from).into();
        files.extend((0..=5).map(|n| format!("revisions/{n}.json")));
        files.extend((1..=5).map(|n| format!("receipts/{n}.json")));
        // Caches, and the list of packs that a merge or a collection removes.
        for item in fs::read_dir(&dir.0).unwrap() {
            let item = item.unwrap();
            if item.path().is_file() && item.file_name() != "LOCK" {
                files.push(item.file_name().into_string().unwrap());
            }
        }
        files.push("objects/PACKS_RETIRED".into());
        files.sort();
        files.dedup();
        files.retain(|file| dir.0.join(file).exists());
        let mut cases = Vec::new();
        for copy in [&forked.0, &collected.0] {
            for file in &files {
                cases.push((file.clone(), fs::read(copy.join(file)).ok()));
            }
        }
        let (refused, went_through) = try_all(&dir.0, &cases, &runs, &kept);
        assert!(
            refused > 10 && went_through > 10,
            "{refused} {went_through}"
        );

        // With its receipt, a record of the other history still has to fit the one after it.
        if !compact {
            let pair = ["revisions/2.json", "receipts/2.json"];
            let good = pair.map(|file| fs::read(dir.0.join(file)).unwrap());
            for file in pair {
                fs::copy(forked.0.join(file), dir.0.join(file)).unwrap();
            }
            let error = gc_world(&dir.0, &keep(Some(1))).unwrap_err().to_string();
            assert!(error.contains("revision 3 does not follow"), "{error}");
            for (file, good) in pair.iter().zip(good) {
                fs::write(dir.0.join(file), good).unwrap();
            }
            assert_eq!(readable(&dir.0), kept[0]);
        }

        // Without one of this history there is nothing to go by.
        for file in ["objects/GC_EPOCH", "given-up.copy"] {
            fs::copy(forked.0.join(file), dir.0.join(file)).unwrap();
        }
        let error = gc_world(&dir.0, &keep(None)).unwrap_err().to_string();
        assert!(error.contains("belongs to another history"), "{error}");
        let mut w = WorldSession::open(&dir.0).unwrap();
        w.compact_history(4).unwrap_err();
    }
}

/// Only `--keep-revisions` gives up a revision that can still be read, also if its record is lost.
/// From the second review.
#[test]
fn a_released_revision_stays_until_history_is_dropped_again() {
    let dir = Dir::new("released");
    world(&dir.0, true, &mut Vec::new());
    let mut w = WorldSession::open(&dir.0).unwrap();
    assert!(w.unpin_checkpoint(2));
    drop(w);
    let file = dir.0.join("revisions/2.json");
    let record = fs::read(&file).unwrap();
    for (run, lost, left) in [
        (keep(None), false, true),
        (keep(None), true, true),
        (keep(None), false, true),
        (keep(Some(2)), true, false),
        (keep(None), true, false),
    ] {
        put(&file, (!lost).then_some(&record[..]));
        let result = gc_world(&dir.0, &run);
        // Once it was given up, it is no longer missed.
        assert_eq!(result.is_err(), lost && left, "{result:?}");
        let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
        let root = record["relation_roots"]["root::rows"].as_str().unwrap();
        let store = soc_core::store::FileNodeStore::new(&dir.0).unwrap();
        let root = brix_canon::Digest::from_bytes(std::array::from_fn(|i| {
            u8::from_str_radix(&root[2 * i..2 * i + 2], 16).unwrap()
        }));
        assert_eq!(
            store.try_contains(&root).unwrap(),
            left,
            "{:?}",
            run.keep_revisions
        );
    }
}

/// From the independent review: records and a marker of a copy that went on differently.
fn review_fork(name: &str, compact: bool, marker: bool) {
    let dir = Dir::new(name);
    let other = Dir::new(&format!("{name}-fork"));
    let mut w = WorldSession::from_program_with_sources(
        &dir.0,
        "root",
        &[("root".to_string(), MODEL.to_string())].into(),
    )
    .unwrap();
    commit(&mut w, "r");
    drop(w);
    copy_all(&dir.0, &other.0);
    let mut w = WorldSession::open(&dir.0).unwrap();
    let mut branch = WorldSession::open(&other.0).unwrap();
    for _ in 2..=5 {
        commit(&mut w, "r");
    }
    // The fork's second revision has the same row as the original's fourth.
    commit(&mut branch, "rrrr");
    for _ in 3..=5 {
        commit(&mut branch, "s");
    }
    if !marker {
        w.pin_checkpoint(2).unwrap();
    }
    if compact {
        assert_eq!(w.compact_history(3).unwrap().revisions_reclaimed, 2);
    }
    drop(w);
    drop(branch);
    gc_world(&dir.0, &keep(None)).unwrap();
    gc_world(&other.0, &keep(Some(1))).unwrap();
    let before = readable(&dir.0);
    assert!(before.contains_key(&2));
    let name_of_test = name;
    let name = if marker {
        "objects/GC_EPOCH"
    } else {
        "revisions/2.json"
    };
    let file = dir.0.join(name);
    let good = fs::read(&file).unwrap();
    let foreign = fs::read(other.0.join(name)).unwrap();
    assert_ne!(good, foreign);
    if !marker {
        let receipt = fs::read(dir.0.join("receipts/2.json")).unwrap();
        let digest = |bytes: &[u8]| {
            serde_json::from_slice::<serde_json::Value>(bytes).unwrap()["revision_digest"].clone()
        };
        assert_eq!(digest(&receipt), digest(&good));
        assert_ne!(digest(&receipt), digest(&foreign));
    }
    let mut opts = if compact || marker {
        keep(None)
    } else {
        keep(Some(1))
    };
    opts.verify_after = true;
    let control = Dir::new(&format!("{name_of_test}-control"));
    copy_all(&dir.0, &control.0);
    gc_world(&control.0, &opts).unwrap();
    let expected = readable(&control.0);
    assert_eq!(expected.get(&2), before.get(&2));
    if compact || marker {
        assert!(expected == before);
    }
    // Control without GC: putting the original file back restores all rows.
    fs::write(&file, &foreign).unwrap();
    fs::write(&file, &good).unwrap();
    assert!(readable(&dir.0) == before);
    fs::write(&file, &foreign).unwrap();
    let result = gc_world(&dir.0, &opts);
    fs::write(&file, good).unwrap();
    let after = readable(&dir.0);
    let query = WorldSession::open_read_only(&dir.0)
        .unwrap()
        .pin_revision(2)
        .and_then(|r| r.query_page("root::rows", None, 9))
        .map(|p| p.entries.len());
    // If GC refuses, every revision has to be left. It cannot know the nodes of a revision
    // without its record.
    let expected = if result.is_ok() { expected } else { before };
    assert!(
        after == expected,
        "{name_of_test}: GC {result:?}, control {:?}, restored {:?}, revision 2 {query:?}",
        expected.keys(),
        after.keys()
    );
}

#[test]
fn review_pin_after_compaction() {
    review_fork("review-compact", true, false);
}
#[test]
fn review_pin_with_neighbors_on_disk() {
    review_fork("review-keep", false, false);
}
#[test]
fn review_epoch_from_divergent_backup() {
    review_fork("review-marker", false, true);
}

/// Alpha.12 did not note which records `compact_history` removed. Below its floor that is no
/// loss, also when a pinned revision further down is still whole.
#[test]
fn records_that_an_older_version_compacted_do_not_stop_gc() {
    let dir = Dir::new("old-gap");
    let mut w = WorldSession::from_program_with_sources(
        &dir.0,
        "root",
        &[("root".to_string(), MODEL.to_string())].into(),
    )
    .unwrap();
    for _ in 1..=6 {
        commit(&mut w, "r");
    }
    w.pin_checkpoint(2).unwrap();
    w.compact_history(3).unwrap();
    drop(w);
    gc_world(&dir.0, &keep(Some(3))).unwrap();
    fs::write(dir.0.join("objects/GC_EPOCH"), "epoch 1-2-3\nfloor 4\n").unwrap();
    fs::remove_file(dir.0.join("given-up.copy")).unwrap();
    for _ in 0..2 {
        gc_world(&dir.0, &GcOptions::default()).unwrap();
        assert_eq!(
            readable(&dir.0).into_keys().collect::<Vec<_>>(),
            [2, 4, 5, 6]
        );
    }
}

/// The power fails while a collection removes the old packs. Two of the revisions it drops share
/// a tree of which a part is gone already. Neither is whole, and neither stops the next run.
#[test]
fn a_collection_cut_off_by_a_power_failure_can_go_on() {
    let dir = Dir::new("power");
    let mut w = WorldSession::from_program_with_sources(
        &dir.0,
        "root",
        &[("root".to_string(), MODEL.to_string())].into(),
    )
    .unwrap();
    let packs = || -> BTreeSet<PathBuf> {
        let files = fs::read_dir(dir.0.join("objects")).unwrap();
        let files = files.map(|f| f.unwrap().path());
        files
            .filter(|f| f.extension().is_some_and(|e| e == "pack"))
            .collect()
    };
    let mut commit = |rows: std::ops::Range<u64>, text: &str| {
        let ops = rows.map(|n| {
            let mut tuple = TupleRecord::new();
            tuple.set_str("id", &format!("{text} {n}"));
            WorldBatchOp::Upsert {
                relation: "root::rows".into(),
                key: WorldKey::from_u64(n),
                tuple: tuple.to_tuple(),
            }
        });
        let seq = w.current_revision();
        w.apply_batch(WorldBatch::new(seq, format!("k{seq}"), ops.collect()))
            .unwrap();
    };
    let before = packs();
    commit(0..200, "first");
    let first: Vec<PathBuf> = packs().difference(&before).cloned().collect();
    assert_eq!(first.len(), 1);
    commit(0..1, "second");
    commit(0..1, "second"); // The same row again: a revision with the same trees.
    commit(0..200, "last");
    drop(w);
    let cut_off = GcOptions {
        crash: Some(GcCrashPoint::MidRetire),
        ..keep(Some(1))
    };
    gc_world(&dir.0, &cut_off).unwrap_err();
    // The list of packs being removed was not flushed. Which of them are gone is chance.
    fs::remove_file(dir.0.join("objects/PACKS_RETIRED")).unwrap();
    let _ = fs::remove_file(&first[0]);
    assert!(packs().len() > 2, "{:?}", packs());
    gc_world(&dir.0, &keep(None)).unwrap();
    assert_eq!(readable(&dir.0).into_keys().collect::<Vec<_>>(), [4]);
    assert_eq!(packs().len(), 1);
}

/// Caches can be built again. One that names something that is not there does not stop `gc`, nor
/// does it stop the world from opening. From the second review.
#[test]
fn a_cache_that_names_something_else_is_not_missed() {
    let dir = Dir::new("caches");
    world(&dir.0, false, &mut Vec::new());
    let before = readable(&dir.0);
    let mut w = WorldSession::open(&dir.0).unwrap();
    w.refresh_state_cache().unwrap();
    assert!(w.persist_idempotency_index().unwrap());
    drop(w);
    for (file, field) in [
        ("state-cache.json", "network_state_root"),
        ("idempotency.json", "root"),
    ] {
        let file = dir.0.join(file);
        let good = fs::read(&file).unwrap();
        let mut cache: serde_json::Value = serde_json::from_slice(&good).unwrap();
        cache[field] = "7".repeat(64).into();
        fs::write(&file, serde_json::to_vec(&cache).unwrap()).unwrap();
        for run in [dry(&keep(None)), keep(None), keep(None)] {
            gc_world(&dir.0, &run).unwrap();
        }
        // Now the nodes are gone that the right file names.
        fs::write(&file, &good).unwrap();
        gc_world(&dir.0, &keep(None)).unwrap();
        let w = WorldSession::open(&dir.0).unwrap();
        w.verify_state().unwrap();
        assert!(w.idempotency_lookup("k6").unwrap().is_some());
        assert_eq!(readable(&dir.0), before);
    }
}

/// An older version that drops history writes only the marker, so the copy lags behind. The other
/// way round, the copy alone still tells readers what was dropped.
#[test]
fn the_marker_and_its_copy_fill_in_for_each_other() {
    let dir = Dir::new("both");
    world(&dir.0, false, &mut Vec::new());
    let (marker, copy) = (dir.0.join("objects/GC_EPOCH"), dir.0.join("given-up.copy"));
    let behind = fs::read(&copy).unwrap();
    gc_world(&dir.0, &keep(Some(3))).unwrap();
    let by_older_version = "epoch 1-2-3\nfloor 5\n";
    fs::write(&marker, by_older_version).unwrap();
    fs::write(&copy, behind).unwrap();
    gc_world(&dir.0, &keep(None)).unwrap();
    let left = || readable(&dir.0).into_keys().collect::<Vec<_>>();
    assert_eq!(left(), [2, 5, 6, 7]);

    fs::remove_file(&marker).unwrap();
    let dropped = WorldSession::open(&dir.0).unwrap().pin_revision(4).err();
    assert!(
        matches!(dropped, Some(WorldError::RevisionCompacted(4))),
        "{dropped:?}"
    );
    // No version writes a copy without a checksum.
    let good = fs::read(&copy).unwrap();
    fs::write(&copy, by_older_version).unwrap();
    let error = gc_world(&dir.0, &keep(None)).unwrap_err().to_string();
    assert!(error.contains("given-up.copy is damaged"), "{error}");
    fs::write(&copy, good).unwrap();
    gc_world(&dir.0, &keep(None)).unwrap();
    assert_eq!(left(), [2, 5, 6, 7]);
}
