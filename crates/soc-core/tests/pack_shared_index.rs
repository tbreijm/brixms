//! Lookups across many packs agree with a plain model, whatever the shared index covers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use brix_canon::{Digest, Domain};
use soc_core::store::{FileNodeStore, NodeStore};

fn dir(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("pack_shared_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn node(n: u32) -> (Digest, Vec<u8>) {
    let body = format!("node-{n}").into_bytes();
    (Digest::of(Domain::Value, &body), body)
}

fn check(store: &FileNodeStore, model: &BTreeMap<u32, Vec<u8>>, up_to: u32) {
    for n in 0..up_to {
        assert_eq!(
            store.get_node(&node(n).0).unwrap(),
            model.get(&n).cloned(),
            "node {n}"
        );
    }
}

/// `packs` packs of a few nodes each. Node numbers divisible by 7 stay absent, and every
/// pack repeats a node of an earlier one.
fn fill(root: &Path, packs: u32) -> (BTreeMap<u32, Vec<u8>>, u32) {
    let mut store = FileNodeStore::new(root).unwrap();
    let mut model = BTreeMap::new();
    let mut next = 0;
    for p in 0..packs {
        for _ in 0..3 + p % 5 {
            if next % 7 != 0 {
                let (digest, body) = node(next);
                store.put_new_node(digest, body.clone());
                model.insert(next, body);
            }
            next += 1;
        }
        if p > 0 {
            let (digest, body) = node(1 + p % 6);
            store.put_new_node(digest, body);
        }
        store.flush().unwrap();
        // The writer sees its own packs before, at and after each extension of the table.
        if p % 13 == 0 {
            check(&store, &model, next + 5);
        }
    }
    check(&store, &model, next + 5);
    (model, next)
}

#[test]
fn many_packs_agree_with_the_model_for_every_kind_of_open() {
    for packs in [1, 31, 32, 33, 200] {
        let root = dir(&format!("model{packs}"));
        let (model, next) = fill(&root, packs);
        check(&FileNodeStore::new(&root).unwrap(), &model, next + 5);
        let lazy = FileNodeStore::open_read_only_lazy(&root).unwrap();
        check(&lazy, &model, next + 5);
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn retiring_and_reloading_packs_starts_the_table_again() {
    let root = dir("retire");
    let (model, next) = fill(&root, 90);
    let store = FileNodeStore::new(&root).unwrap();
    let other = FileNodeStore::new(&root).unwrap();
    check(&store, &model, next);
    check(&other, &model, next);
    let gone: Vec<PathBuf> = store
        .published_packs()
        .unwrap()
        .into_iter()
        .step_by(3)
        .collect();
    store.retire_packs(&gone, &mut |_| Ok(())).unwrap();
    let reopened = FileNodeStore::new(&root).unwrap();
    other.reload_from_disk().unwrap();
    let mut kept = 0;
    for n in 0..next {
        let digest = node(n).0;
        let expected = reopened.get_node(&digest).unwrap();
        kept += usize::from(expected.is_some());
        assert_eq!(store.get_node(&digest).unwrap(), expected, "retired: {n}");
        assert_eq!(other.get_node(&digest).unwrap(), expected, "reloaded: {n}");
    }
    assert!(0 < kept && kept < model.len());
    let _ = fs::remove_dir_all(&root);
}
