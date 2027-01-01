//! Whatever a world still needs, GC notices when it is gone, and then it removes
//! nothing. What was lost may come back from a backup.
use brix_canon::{Digest, Domain};
use brix_kb::world::{
    gc::{gc_world, GcOptions},
    RelationDecl, TupleRecord, WorldBatch, WorldBatchOp, WorldError, WorldKey, WorldManifest,
    WorldSession,
};
use soc_core::store::FileNodeStore;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// Joins, a count, support sets and candidates with several supports.
const MODEL: &str = r#"
export rel input orders: { id: Str, sku: Str, express: Str } key id
export rel input stock: { id: Str, sku: Str } key id
export rel derived wanted = select { order: o.id, sku: o.sku, express: o.express } from o in orders, s in stock where o.sku == s.sku
export rel derived counts = select { sku: w.sku, orders: count() } from w in wanted group by w.sku
export rel derived left = select { sku: o.sku } from o in orders
export rel derived right = select { sku: s.sku } from s in stock
export rel derived skus = union distinct left, right
export decide dispatch for w in wanted per sku {
  propose fast priority 10 when w.express == "yes" = "air"
  propose slow priority 20 when w.express != "yes" = "ground"
}
"#;

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("brix-gc-lost-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        Self(p)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn row(relation: &str, n: u64, fields: &[(&str, &str)]) -> WorldBatchOp {
    let mut tuple = TupleRecord::new();
    tuple.set_str("id", &format!("i{n}"));
    for &(k, v) in fields {
        tuple.set_str(k, v);
    }
    WorldBatchOp::Upsert {
        relation: relation.into(),
        key: WorldKey::from_u64(n),
        tuple: tuple.to_tuple(),
    }
}

/// Two commits to a program that uses every kind of stored state.
fn program(name: &str) -> Dir {
    let dir = Dir::new(name);
    let mut w = WorldSession::from_program_with_sources(
        &dir.0,
        "root",
        &[("root".to_string(), MODEL.to_string())].into(),
    )
    .unwrap();
    let order = |n: u64| {
        let express = if n.is_multiple_of(2) { "yes" } else { "no" };
        row(
            "root::orders",
            n,
            &[
                ("sku", ["a", "b"][n as usize % 5 / 3]),
                ("express", express),
            ],
        )
    };
    let mut first: Vec<_> = (0..6).map(order).collect();
    for (n, sku) in [(20, "a"), (21, "a"), (22, "b")] {
        first.push(row("root::stock", n, &[("sku", sku)]));
    }
    w.apply_batch(WorldBatch::new(0, "first", first)).unwrap();
    w.apply_batch(WorldBatch::new(1, "second", (6..8).map(order).collect()))
        .unwrap();
    w.refresh_state_cache().unwrap();
    w.persist_idempotency_index().unwrap();
    dir
}

/// Two commits to a relation with a secondary index.
fn indexed(name: &str) -> Dir {
    let dir = Dir::new(name);
    let decl = RelationDecl::new(
        "orders",
        vec!["id".into()],
        vec!["customer".into()],
        vec!["customer".into()],
    );
    let program = Digest::of(Domain::Value, b"indexed");
    let mut w = WorldSession::create(
        &dir.0,
        WorldManifest::new("indexed", "2026-12-31", program, vec![decl]),
    )
    .unwrap();
    let order = |n: u64| row("orders", n, &[("customer", ["x", "y"][n as usize % 2])]);
    for (seq, rows) in [0..8, 8..10].into_iter().enumerate() {
        w.apply_batch(WorldBatch::new(
            seq as u64,
            format!("k{seq}"),
            rows.map(order).collect(),
        ))
        .unwrap();
    }
    dir
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut all: Vec<_> = fs::read_dir(root.join("objects"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension() != Some("idx".as_ref()))
        .collect();
    all.sort();
    all
}

fn rows(root: &Path, seq: u64, relation: &str) -> Result<usize, WorldError> {
    let w = WorldSession::open_read_only(root)?;
    Ok(w.pin_revision(seq)?
        .query_page(relation, None, 100)?
        .entries
        .len())
}

fn packs_of(bytes: u64) -> GcOptions {
    GcOptions {
        pack_target_bytes: Some(bytes),
        ..Default::default()
    }
}

/// Lose every node in turn. After a collection all that is left is needed, if only by a cache:
/// `cached` nodes.
fn every_lost_node_stops_gc(root: &Path, cached: usize) {
    let report = gc_world(root, &packs_of(1)).unwrap();
    assert_eq!(report.packs_after, report.live_nodes);
    // What is left without the caches. Each pack holds one node, so its bytes tell which.
    let bare = Dir(root.with_extension("bare"));
    copy_all(root, &bare.0);
    fs::remove_file(bare.0.join("idempotency.json")).unwrap();
    let _ = fs::remove_file(bare.0.join("state-cache.json"));
    gc_world(&bare.0, &packs_of(1)).unwrap();
    let needed: BTreeSet<Vec<u8>> = packs(&bare.0)
        .iter()
        .map(|p| fs::read(p).unwrap())
        .collect();
    assert_eq!(packs(root).len(), needed.len() + cached);
    std::thread::scope(|threads| {
        for part in 0..4 {
            let needed = &needed;
            threads.spawn(move || {
                let copy = Dir(root.with_extension(part.to_string()));
                copy_all(root, &copy.0);
                lose_nodes(&copy.0, part, needed);
            });
        }
    });
    let again = gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!((again.live_nodes, again.dead_nodes), (report.live_nodes, 0));
}

fn copy_all(from: &Path, to: &Path) {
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

fn packs(root: &Path) -> Vec<PathBuf> {
    FileNodeStore::new(root).unwrap().published_packs().unwrap()
}

/// Lose every fourth node in turn, starting with `part`.
fn lose_nodes(root: &Path, part: usize, needed: &BTreeSet<Vec<u8>>) {
    let all = files(root);
    let packs = packs(root);
    for (n, lost) in packs.iter().enumerate().skip(part).step_by(4) {
        let aside = root.join("aside");
        let only_cached = !needed.contains(&fs::read(lost).unwrap());
        fs::rename(lost, &aside).unwrap();
        if only_cached {
            let copy = Dir(root.with_extension(format!("{part}-cached")));
            copy_all(root, &copy.0);
            gc_world(&copy.0, &GcOptions::default()).unwrap();
            let w = WorldSession::open(&copy.0).unwrap();
            w.verify_state().unwrap();
            let known = |key| w.idempotency_lookup(key).unwrap().map(|found| found.seq);
            let keys = [["first", "second"], ["k0", "k1"]].map(|keys| keys.map(known));
            assert!(keys.contains(&[Some(1), Some(2)]), "{keys:?}");
            fs::rename(&aside, lost).unwrap();
            continue;
        }
        let mut runs = vec![GcOptions {
            dry_run: true,
            ..Default::default()
        }];
        // A dry run looks for the same nodes, and it does not wait for the disk.
        if n / 4 % 4 == 0 {
            runs.push(GcOptions::default());
        }
        if n / 4 % 8 == 0 {
            runs.push(packs_of(4096));
        }
        let refused = runs.iter().all(|run| gc_world(root, run).is_err());
        assert!(refused, "node {n} of {} was not missed", packs.len());
        fs::rename(&aside, lost).unwrap();
        assert_eq!(files(root), all, "a refused collection leaves no trace");
    }
}

#[test]
fn every_lost_node_of_a_program_stops_gc() {
    let dir = program("program");
    every_lost_node_stops_gc(&dir.0, 3);
    assert_eq!(rows(&dir.0, 1, "root::orders").unwrap(), 6);
    assert_eq!(rows(&dir.0, 2, "root::orders").unwrap(), 8);
    WorldSession::open(&dir.0).unwrap().verify_state().unwrap();
}

#[test]
fn every_lost_node_of_a_secondary_index_stops_gc() {
    let dir = indexed("indexed");
    every_lost_node_stops_gc(&dir.0, 3);
    assert_eq!(rows(&dir.0, 1, "orders").unwrap(), 8);
    assert_eq!(rows(&dir.0, 2, "orders").unwrap(), 10);
}

/// The record of a revision says which nodes it needs.
#[test]
fn a_lost_revision_record_stops_gc() {
    let dir = program("record");
    let root = &dir.0;
    let (record, aside) = (root.join("revisions/1.json"), root.join("aside"));
    let all = files(root);
    fs::rename(&record, &aside).unwrap();
    let result = gc_world(root, &GcOptions::default());
    fs::rename(&aside, &record).unwrap();
    assert_eq!(rows(root, 1, "root::orders").unwrap(), 6);
    assert!(
        matches!(result, Err(WorldError::RevisionNotFound(1))),
        "{result:?}"
    );
    assert_eq!(files(root), all);
}

/// History that `compact_history` dropped is not lost.
#[test]
fn gc_works_after_compact_history() {
    let dir = program("compacted");
    let root = &dir.0;
    let mut w = WorldSession::open(root).unwrap();
    assert_eq!(w.compact_history(1).unwrap().revisions_reclaimed, 1);
    drop(w);
    for _ in 0..2 {
        gc_world(root, &GcOptions::default()).unwrap();
        assert_eq!(rows(root, 2, "root::orders").unwrap(), 8);
    }
}

/// Older versions left no note of what `compact_history` dropped.
#[test]
fn records_dropped_without_a_note_can_be_given_up() {
    let dir = program("unnoted");
    let root = &dir.0;
    fs::remove_file(root.join("revisions/1.json")).unwrap();
    assert!(gc_world(root, &GcOptions::default()).is_err());
    let keep = GcOptions {
        keep_revisions: Some(1),
        dry_run: true,
        ..Default::default()
    };
    gc_world(root, &keep).unwrap();
    let mut w = WorldSession::open(root).unwrap();
    w.compact_history(1).unwrap();
    drop(w);
    gc_world(root, &GcOptions::default()).unwrap();
    assert_eq!(rows(root, 2, "root::orders").unwrap(), 8);
}
