//! Exercise abrupt process loss, stale handles and errors in count diagnostics.
use brix_canon::{Digest, Domain};
use soc_core::store::{FileNodeStore, MergePoint, NodeStore, MERGE_PACKS};
use std::{fs, path::PathBuf, process::Command};

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn store(name: &str, n: usize) -> (Dir, FileNodeStore) {
    let dir =
        Dir(std::env::temp_dir().join(format!("brix-pack-loss-{name}-{}", std::process::id())));
    let mut store = FileNodeStore::new(&dir.0).unwrap();
    for i in 0..n {
        if i == n / 2 {
            store.enable_compact_storage().unwrap();
        }
        let body = format!("row-{i}").into_bytes();
        store.put_new_node(Digest::of(Domain::Value, &body), body);
        store.flush().unwrap();
    }
    (dir, store)
}

#[test]
fn process_loss_at_every_merge_point() {
    if let Some(dir) = std::env::var_os("BRIX_CRASH_ROOT") {
        let step = std::env::var("BRIX_CRASH_STEP")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let other = FileNodeStore::new(dir).unwrap();
        other
            .merge_small_packs(&mut |point| {
                let pos = match point {
                    MergePoint::Copied => 0,
                    MergePoint::Published => 1,
                    MergePoint::Unlinked(n) => n + 1,
                };
                if pos == step {
                    std::process::exit(42);
                }
                Ok(())
            })
            .unwrap();
        panic!("point never reached");
    }
    let (src, _) = store("src", MERGE_PACKS);
    for step in 0..MERGE_PACKS + 2 {
        let dir = Dir(src.0.with_extension(step.to_string()));
        fs::create_dir_all(dir.0.join("objects")).unwrap();
        for entry in fs::read_dir(src.0.join("objects")).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), dir.0.join("objects").join(entry.file_name())).unwrap();
        }
        let lazy = FileNodeStore::open_read_only_lazy(&dir.0).unwrap();
        let eager = FileNodeStore::new(&dir.0).unwrap();
        let exit = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "process_loss_at_every_merge_point",
                "--test-threads=1",
            ])
            .env("BRIX_CRASH_ROOT", &dir.0)
            .env("BRIX_CRASH_STEP", step.to_string())
            .output()
            .unwrap();
        assert_eq!(exit.status.code(), Some(42), "step {step}: {exit:?}");
        let mut reopened = FileNodeStore::new(&dir.0).unwrap();
        for reader in [&lazy, &eager, &reopened] {
            assert_eq!(reader.unique_node_count().unwrap(), MERGE_PACKS as u64);
            for i in 0..MERGE_PACKS {
                let b = format!("row-{i}").into_bytes();
                assert_eq!(
                    reader.get_node(&Digest::of(Domain::Value, &b)).unwrap(),
                    Some(b),
                    "step {step}"
                );
            }
        }
        reopened.verify_store().unwrap();
        reopened.sweep_unpublished().unwrap();
        let b = b"after crash".to_vec();
        let d = Digest::of(Domain::Value, &b);
        reopened.put_node(d, b.clone());
        reopened.flush().unwrap();
        reopened.merge_small_packs(&mut |_| Ok(())).unwrap();
        assert_eq!(
            FileNodeStore::new(&dir.0).unwrap().get_node(&d).unwrap(),
            Some(b)
        );
    }
}

#[test]
fn reload_of_a_lazy_reader_does_not_duplicate_packs() {
    let (dir, writer) = store("reload", 2);
    let lazy = FileNodeStore::open_read_only_lazy(&dir.0).unwrap();
    lazy.reload_from_disk().unwrap();
    let listed = lazy.published_packs().unwrap();
    assert_eq!(
        (listed.len(), lazy.node_count().unwrap()),
        (
            writer.published_packs().unwrap().len(),
            writer.node_count().unwrap()
        )
    );
}

#[test]
fn already_open_handle_must_report_unreadable_pack() {
    let (dir, writer) = store("lost", 1);
    let eager = FileNodeStore::new(&dir.0).unwrap();
    let pack = &writer.published_packs().unwrap()[0];
    fs::write(pack, b"").unwrap();
    assert!(FileNodeStore::open_read_only_lazy(&dir.0)
        .unwrap()
        .node_count()
        .is_err());
    let count = eager.node_count();
    assert!(count.is_err(), "empty pack counted as {count:?}");
}
