//! Merging small packs loses nothing, whoever is reading and wherever it stops.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use brix_canon::{Digest, Domain};
use soc_core::store::{FileNodeStore, MergePoint, NodeStore, MERGE_PACKS};

fn dir(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("pack_merge_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn node(n: u32) -> (Digest, Vec<u8>) {
    let body = format!("node-{n}-{}", "x".repeat(n as usize % 90)).into_bytes();
    (Digest::of(Domain::Value, &body), body)
}

fn on_disk(root: &Path) -> usize {
    fs::read_dir(root.join("objects"))
        .unwrap()
        .filter(|f| f.as_ref().unwrap().path().extension() == Some("pack".as_ref()))
        .count()
}

/// One commit: some new nodes and a copy of an earlier one.
fn commit(store: &mut FileNodeStore, model: &mut BTreeMap<u32, Vec<u8>>, n: u32) {
    // Every other commit is large enough for the next size class.
    let extra = if n % 2 == 1 { 36 } else { 0 };
    let own = [3 * n, 3 * n + 1, 3 * n + 2, n / 2].into_iter();
    for k in own.chain((0..extra).map(|k| 100_000 + 36 * n + k)) {
        let (digest, body) = node(k);
        store.put_new_node(digest, body.clone());
        model.insert(k, body);
    }
    store.flush().unwrap();
}

fn check(store: &FileNodeStore, model: &BTreeMap<u32, Vec<u8>>, who: &str) {
    for (n, body) in model {
        let got = store.get_node(&node(*n).0).unwrap();
        assert_eq!(got.as_ref(), Some(body), "{who}: node {n}");
    }
    assert_eq!(store.get_node(&node(9_999_999).0).unwrap(), None);
}

fn quietly(_: MergePoint) -> io::Result<()> {
    Ok(())
}

#[test]
fn packs_stay_few_and_every_handle_keeps_reading() {
    for compact in [false, true] {
        let root = dir(&format!("model{compact}"));
        let mut store = FileNodeStore::new(&root).unwrap();
        if compact {
            store.enable_compact_storage().unwrap();
        }
        let mut model = BTreeMap::new();
        let mut others = Vec::new();
        let mut merges = 0;
        for n in 0..300 {
            commit(&mut store, &mut model, n);
            if let Some(done) = store.merge_small_packs(&mut quietly).unwrap() {
                assert_eq!(done.packs, MERGE_PACKS);
                assert!(done.nodes > 0);
                merges += 1;
            }
            assert!(on_disk(&root) < 3 * MERGE_PACKS, "commit {n}");
            if n % 80 == 20 {
                // Handles of other processes, which nobody tells about the merges.
                others.push((
                    model.clone(),
                    FileNodeStore::new(&root).unwrap(),
                    FileNodeStore::open_read_only_lazy(&root).unwrap(),
                ));
            }
        }
        assert_eq!(merges, 2 * (150 / MERGE_PACKS), "both size classes");
        assert_eq!(store.published_packs().unwrap().len(), on_disk(&root));
        check(&store, &model, "writer");
        for (then, open, lazy) in &others {
            check(open, then, "an older handle");
            check(lazy, then, "an older lazy handle");
        }
        let reopened = FileNodeStore::new(&root).unwrap();
        check(&reopened, &model, "reopened");
        reopened.verify_store().unwrap();
        assert_eq!(reopened.unique_node_count().unwrap(), model.len() as u64);
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_merge_interrupted_anywhere_loses_nothing() {
    let mut points = vec![MergePoint::Copied, MergePoint::Published];
    points.extend([1, MERGE_PACKS / 2].map(MergePoint::Unlinked));
    for point in points {
        let root = dir("crash");
        let mut store = FileNodeStore::new(&root).unwrap();
        let mut model = BTreeMap::new();
        for n in 0..MERGE_PACKS as u32 {
            commit(&mut store, &mut model, 2 * n);
        }
        let stop = |at| {
            if at == point {
                return Err(io::Error::other("stopped"));
            }
            Ok(())
        };
        store.merge_small_packs(&mut { stop }).unwrap_err();
        // The handle that failed goes on, and so does whoever opens the store next.
        check(&store, &model, "the interrupted handle");
        commit(&mut store, &mut model, 1000);
        assert_eq!(store.merge_small_packs(&mut quietly).unwrap(), None);
        let mut reopened = FileNodeStore::new(&root).unwrap();
        check(&reopened, &model, "reopened");
        for n in 0..MERGE_PACKS as u32 {
            commit(&mut reopened, &mut model, 2000 + 2 * n);
            reopened.merge_small_packs(&mut quietly).unwrap();
        }
        assert!(on_disk(&root) <= 4, "{point:?}: {}", on_disk(&root));
        check(&reopened, &model, "merged later");
        reopened.verify_store().unwrap();
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_damaged_pack_is_left_alone() {
    let root = dir("damaged");
    let mut store = FileNodeStore::new(&root).unwrap();
    let mut model = BTreeMap::new();
    for n in 0..MERGE_PACKS as u32 {
        commit(&mut store, &mut model, 2 * n);
    }
    let victim = store.published_packs().unwrap()[7].clone();
    let good = fs::read(&victim).unwrap();
    let mut bad = good.clone();
    bad[12] ^= 1;
    fs::write(&victim, &bad).unwrap();
    let error = store.merge_small_packs(&mut quietly).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(on_disk(&root), MERGE_PACKS, "nothing was removed");
    let files = fs::read_dir(root.join("objects")).unwrap().count();
    assert_eq!(files, 2 * MERGE_PACKS, "nothing was left behind");
    // Commits go on, without trying the damaged pack again and again.
    commit(&mut store, &mut model, 1000);
    assert_eq!(store.merge_small_packs(&mut quietly).unwrap(), None);
    fs::write(&victim, &good).unwrap();
    check(&store, &model, "after the pack is restored");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn readers_come_and_go_while_packs_are_merged() {
    let root = dir("readers");
    let mut store = FileNodeStore::new(&root).unwrap();
    let mut model = BTreeMap::new();
    commit(&mut store, &mut model, 0);
    let (written, done) = (AtomicU32::new(1), AtomicBool::new(false));
    std::thread::scope(|threads| {
        for reader in 0..3 {
            let (root, written, done) = (&root, &written, &done);
            threads.spawn(move || {
                let mut rounds = 0;
                while !done.load(Ordering::Acquire) || rounds == 0 {
                    let upto = written.load(Ordering::Acquire);
                    if reader == 0 {
                        FileNodeStore::new(root).unwrap().verify_store().unwrap();
                    }
                    let store = if reader == 0 {
                        FileNodeStore::new(root).unwrap()
                    } else {
                        FileNodeStore::open_read_only_lazy(root).unwrap()
                    };
                    for n in 0..3 * upto {
                        let (digest, body) = node(n);
                        let got = store.get_node(&digest).unwrap();
                        assert_eq!(got, Some(body), "reader {reader}, node {n} of {upto}");
                    }
                    rounds += 1;
                }
            });
        }
        for n in 1..200 {
            commit(&mut store, &mut model, n);
            written.store(n + 1, Ordering::Release);
            store.merge_small_packs(&mut quietly).unwrap();
        }
        done.store(true, Ordering::Release);
    });
    let _ = fs::remove_dir_all(&root);
}

/// A copy taken while packs are merged holds everything that was there when it began, and
/// opens like any other store.
#[test]
fn a_store_can_be_copied_while_packs_are_merged() {
    let root = dir("copied");
    let mut store = FileNodeStore::new(&root).unwrap();
    let mut model = BTreeMap::new();
    commit(&mut store, &mut model, 0);
    let (written, done) = (AtomicU32::new(1), AtomicBool::new(false));
    std::thread::scope(|threads| {
        for copier in 0..2 {
            let (root, written, done) = (&root, &written, &done);
            threads.spawn(move || {
                let mut rounds = 0;
                while !done.load(Ordering::Acquire) || rounds == 0 {
                    let upto = written.load(Ordering::Acquire);
                    let copy = dir(&format!("copy{copier}"));
                    let source = FileNodeStore::open_read_only_lazy(root).unwrap();
                    source.copy_to(&copy).unwrap();
                    let store = FileNodeStore::new(&copy).unwrap();
                    for n in 0..3 * upto {
                        let (digest, body) = node(n);
                        assert_eq!(store.get_node(&digest).unwrap(), Some(body), "node {n}");
                    }
                    store.verify_store().unwrap();
                    let _ = fs::remove_dir_all(&copy);
                    rounds += 1;
                }
            });
        }
        for n in 1..150 {
            commit(&mut store, &mut model, n);
            written.store(n + 1, Ordering::Release);
            store.merge_small_packs(&mut quietly).unwrap();
        }
        done.store(true, Ordering::Release);
    });
    let _ = fs::remove_dir_all(&root);
}

/// Copying a store's folder file by file can catch the marker but not the merged pack. The old
/// packs are then all there is, and must be read.
#[test]
fn removed_packs_are_read_when_the_merged_one_is_missing() {
    let root = dir("no_replacement");
    let mut store = FileNodeStore::new(&root).unwrap();
    let mut model = BTreeMap::new();
    for n in 0..MERGE_PACKS as u32 {
        commit(&mut store, &mut model, 2 * n);
    }
    let old = store.published_packs().unwrap();
    let stop = |at| match at {
        MergePoint::Unlinked(1) => Err(io::Error::other("stopped")),
        _ => Ok(()),
    };
    let first = [fs::read(&old[0]).unwrap(), {
        fs::read(old[0].with_extension("idx")).unwrap()
    }];
    store.merge_small_packs(&mut { stop }).unwrap_err();
    fs::write(old[0].with_extension("idx"), &first[1]).unwrap();
    fs::write(&old[0], &first[0]).unwrap();

    let reopened = FileNodeStore::new(&root).unwrap();
    assert_eq!(reopened.published_packs().unwrap().len(), 1);
    check(&reopened, &model, "with the merged pack");

    let merged = reopened.published_packs().unwrap().remove(0);
    fs::remove_file(&merged).unwrap();
    let reopened = FileNodeStore::new(&root).unwrap();
    assert_eq!(reopened.published_packs().unwrap(), old);
    check(&reopened, &model, "without it");
    reopened.verify_store().unwrap();
    // Nor does the next merge take them for leftovers.
    reopened.merge_small_packs(&mut quietly).unwrap().unwrap();
    check(&reopened, &model, "merged again");
    let reopened = FileNodeStore::new(&root).unwrap();
    check(&reopened, &model, "merged again and reopened");
    assert_eq!(on_disk(&root), 1);
    let _ = fs::remove_dir_all(&root);
}

/// A merge that was cut off leaves the list of packs it was removing, and whoever removes packs
/// next finishes the job. A damaged list must not make that remove the merged pack.
#[test]
fn a_damaged_list_of_merged_packs_removes_nothing_else() {
    let root = dir("damaged_list");
    let mut store = FileNodeStore::new(&root).unwrap();
    let mut model = BTreeMap::new();
    for n in 0..MERGE_PACKS as u32 {
        commit(&mut store, &mut model, 2 * n);
    }
    let stop = |at| match at {
        MergePoint::Unlinked(30) => Err(io::Error::other("stopped")),
        _ => Ok(()),
    };
    store.merge_small_packs(&mut { stop }).unwrap_err();
    drop(store);
    let list = root.join("objects/PACKS_RETIRED");
    let good = fs::read_to_string(&list).unwrap();
    let (removed, kept) = (good.matches("\n-").count(), good.matches("\n+").count());
    assert_eq!((removed, kept), (MERGE_PACKS, 1));
    let merged = good.lines().find_map(|l| l.strip_prefix('+')).unwrap();
    let gone = good.lines().find_map(|l| l.strip_prefix('-')).unwrap();
    let damaged = [
        good.replace("\n+", "\n-"),
        good.replace(&format!("+{merged}\n"), ""),
        good.replace(gone, merged),
        good.replacen("\n-", "\n+", 1),
        good.replace(&format!("+{merged}"), &format!("-{merged}\n+{merged}")),
        good[..good.find('+').unwrap()].to_string() + "end\n",
        good[..good.len() - 1].to_string(),
        String::new(),
    ];
    for text in std::iter::once(&good).chain(&damaged) {
        let copy = dir("damaged_list_copy");
        copy_dir(&root, &copy);
        fs::write(copy.join("objects/PACKS_RETIRED"), text).unwrap();
        let store = FileNodeStore::new(&copy).unwrap();
        check(&store, &model, text);
        store.retire_packs(&[], &mut |_| Ok(())).unwrap();
        check(&store, &model, text);
        check(&FileNodeStore::new(&copy).unwrap(), &model, text);
        let _ = fs::remove_dir_all(&copy);
    }
    let _ = fs::remove_dir_all(&root);
}

/// A list can be whole and still name no pack that took over. Then nothing may go for it.
#[test]
fn a_list_without_a_pack_that_took_over_removes_nothing() {
    let root = dir("no_successor");
    let mut store = FileNodeStore::new(&root).unwrap();
    let mut model = BTreeMap::new();
    for n in 0..3 {
        commit(&mut store, &mut model, 2 * n);
    }
    drop(store);
    let mut lines = "at 1 2 3\n".to_string();
    for item in fs::read_dir(root.join("objects")).unwrap() {
        let name = item.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".pack") {
            lines += &format!("-{name}\n");
        }
    }
    assert_eq!(lines.lines().count(), 4);
    let sum = brix_canon::Digest::of(brix_canon::Domain::Value, lines.as_bytes()).to_hex();
    let list = root.join("objects/PACKS_RETIRED");
    fs::write(list, format!("{lines}end {sum}\n")).unwrap();
    let store = FileNodeStore::new(&root).unwrap();
    check(&store, &model, "listed");
    store.retire_packs(&[], &mut |_| Ok(())).unwrap();
    check(&store, &model, "next removal");
    check(&FileNodeStore::new(&root).unwrap(), &model, "reopened");
    let _ = fs::remove_dir_all(&root);
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for f in fs::read_dir(from).unwrap() {
        let (from, to) = (f.as_ref().unwrap().path(), to.join(f.unwrap().file_name()));
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            fs::copy(from, to).unwrap();
        }
    }
}

/// A handle that has some of the merged packs open, and starts its shared table only after it
/// noticed that they are gone, must not look for them again.
#[test]
fn a_handle_forgets_packs_it_opened_before_they_were_merged() {
    for opened in 28..=33 {
        let root = dir("forgets");
        let mut store = FileNodeStore::new(&root).unwrap();
        let mut model = BTreeMap::new();
        let commits = 2 * MERGE_PACKS as u32;
        for n in 0..commits {
            commit(&mut store, &mut model, n);
        }
        let lazy = FileNodeStore::open_read_only_lazy(&root).unwrap();
        let mut newest_first = (0..commits).rev();
        while lazy.opened_pack_indexes() < opened {
            let n = 3 * newest_first.next().unwrap();
            assert_eq!(lazy.get_node(&node(n).0).unwrap(), Some(node(n).1));
        }
        store.merge_small_packs(&mut quietly).unwrap().unwrap();
        check(&lazy, &model, &format!("{opened} packs open"));
        let _ = fs::remove_dir_all(&root);
    }
}

/// Two processes take turns, and each finds its packs merged by the other.
#[test]
fn two_writers_keep_the_packs_few_together() {
    let root = dir("writers");
    let mut model = BTreeMap::new();
    let mut writers = [(); 2].map(|()| FileNodeStore::new(&root).unwrap());
    let mut own = [(); 2].map(|()| BTreeMap::new());
    let mut merges = [0; 2];
    for n in 0..6 * MERGE_PACKS as u32 {
        // Turns of different lengths, so that both reach a full class now and then.
        let turn = usize::from(n % 48 >= 20);
        commit(&mut writers[turn], &mut own[turn], n);
        let done = writers[turn].merge_small_packs(&mut quietly).unwrap();
        merges[turn] += u32::from(done.is_some());
    }
    assert!(merges[0] > 0 && merges[1] > 0, "{merges:?}");
    for (writer, own) in writers.iter().zip(own) {
        check(writer, &own, "a writer, its own nodes");
        model.extend(own);
    }
    // What neither could see alone is merged by whoever opens the store next.
    let store = FileNodeStore::new(&root).unwrap();
    while store.merge_small_packs(&mut quietly).unwrap().is_some() {}
    assert!(on_disk(&root) < 2 * MERGE_PACKS);
    check(&store, &model, "reopened");
    store.verify_store().unwrap();
    let _ = fs::remove_dir_all(&root);
}

/// What a handle says about the packs has to be true of the packs on disk now, whichever of
/// them it had opened before another process merged them.
#[test]
fn counts_survive_a_merge_by_another_handle() {
    let count = |store: &FileNodeStore| {
        let packs = store.published_packs().unwrap();
        let unique = store.unique_node_count().unwrap();
        (store.node_count().unwrap(), unique, packs)
    };
    for compact in [false, true] {
        let root = dir(&format!("counts{compact}"));
        let mut store = FileNodeStore::new(&root).unwrap();
        if compact {
            store.enable_compact_storage().unwrap();
        }
        let mut model = BTreeMap::new();
        for n in 0..MERGE_PACKS as u32 {
            commit(&mut store, &mut model, 2 * n);
        }
        let first = node(0);
        let lazy = |read: bool| {
            let lazy = FileNodeStore::open_read_only_lazy(&root).unwrap();
            if read {
                assert_eq!(lazy.get_node(&first.0).unwrap(), Some(first.1.clone()));
            }
            assert_eq!(lazy.opened_pack_indexes() > 0, read);
            lazy
        };
        let before = count(&store);
        assert_eq!(before.1, model.len() as u64);
        assert!(before.0 > model.len(), "some nodes are in several packs");
        // One handle for each question, so that none profits from what another noticed.
        let handles: [Vec<FileNodeStore>; 4] = std::array::from_fn(|_| {
            let writable = FileNodeStore::new(&root).unwrap();
            vec![writable, lazy(false), lazy(true)]
        });
        for handle in handles.iter().flatten() {
            assert_eq!(count(handle), before);
        }

        let merged = store.merge_small_packs(&mut quietly).unwrap().unwrap();
        let now = count(&FileNodeStore::new(&root).unwrap());
        assert_eq!(now.0 as u64, merged.nodes);
        assert_eq!((now.1, now.2.len()), (before.1, 1));
        let [counted, distinct, listed, audited] = &handles;
        for i in 0..3 {
            assert_eq!(counted[i].node_count().unwrap(), now.0, "handle {i}");
            assert_eq!(distinct[i].unique_node_count().unwrap(), now.1);
            assert_eq!(listed[i].published_packs().unwrap(), now.2);
        }
        audited[0].verify_indexes().unwrap();
        for handle in handles.iter().flatten() {
            check(handle, &model, "after the merge");
            assert_eq!(count(handle), now);
        }

        // A pack that cannot be read is an error, never a smaller number.
        fs::write(&now.2[0], b"").unwrap();
        let _ = lazy(false).node_count().unwrap_err();
        let _ = lazy(false).unique_node_count().unwrap_err();
        let _ = fs::remove_dir_all(&root);
    }
}
