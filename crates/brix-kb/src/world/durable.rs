//! Making a world's files durable, no more often than their order needs.
//!
//! On Apple systems `File::sync_all` empties the cache of the whole drive, which takes
//! milliseconds however little was written. A commit writes half a dozen files, and only two
//! moments matter: a pack and its idx must be whole before they get their published names,
//! since torn ones would stop the world from opening or hide nodes, and everything must be on
//! the drive before `HEAD` names it. The other files are not looked at until then, and a torn
//! one is replaced by the next attempt. Those go to the drive with [`soon`], and the next
//! [`full`] flush covers them.
//!
//! Everywhere else the two are the same call.

use std::cell::RefCell;
use std::fs::{self, File};
use std::io;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use soc_core::store::FileNodeStore;

thread_local! {
    static SCRATCH: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    #[cfg(test)]
    pub(crate) static TRACE: RefCell<Vec<(&'static str, PathBuf)>> =
        const { RefCell::new(Vec::new()) };
}

/// A new folder for worlds that nobody will open again. It is deleted when this is dropped,
/// so files below it are not made durable, by the thread that created it.
pub(crate) struct Scratch(PathBuf, PhantomData<Rc<()>>);

impl Scratch {
    /// Fails if `path` exists: no world can already be there.
    pub(crate) fn create(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)?;
        SCRATCH.with_borrow_mut(|all| all.push(path.clone()));
        Ok(Self(path, PhantomData))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        SCRATCH.with_borrow_mut(|all| all.retain(|path| *path != self.0));
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whether `path` is in a [`Scratch`] folder of this thread.
pub(crate) fn is_scratch(path: &Path) -> bool {
    SCRATCH.with_borrow(|all| all.iter().any(|scratch| path.starts_with(scratch)))
}

/// Make a file or folder durable, and with it everything that was flushed [`soon`].
pub(crate) fn full(path: &Path) -> io::Result<()> {
    if is_scratch(path) {
        return Ok(());
    }
    #[cfg(test)]
    TRACE.with_borrow_mut(|trace| trace.push(("full", path.to_path_buf())));
    File::open(path)?.sync_all()
}

/// Hand a file or folder to the drive, which may still lose it, or keep a later write and lose
/// this one. It is durable after the next [`full`] flush of anything on the same drive.
pub(crate) fn soon(path: &Path) -> io::Result<()> {
    if is_scratch(path) {
        return Ok(());
    }
    #[cfg(test)]
    TRACE.with_borrow_mut(|trace| trace.push(("soon", path.to_path_buf())));
    let file = File::open(path)?;
    #[cfg(target_vendor = "apple")]
    return Ok(rustix::fs::fsync(&file)?);
    #[cfg(not(target_vendor = "apple"))]
    file.sync_all()
}

/// Publish the store's pending nodes durably.
pub(crate) fn flush(store: &FileNodeStore) -> io::Result<()> {
    store.flush_with(full, full)
}

/// Publish the store's pending nodes for a commit whose `HEAD` is flushed [`full`]y later.
pub(crate) fn flush_soon(store: &FileNodeStore) -> io::Result<()> {
    store.flush_with(full, soon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicU64, Ordering};

    const PROGRAM: &str = "export rel input rows: { id: Str } key id\n\
        export decide pick for r in rows per id {\n  propose yes priority 1 when true = 1\n}\n";

    fn folder(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("brix-durable-{name}-{}-{n}", std::process::id()))
    }

    fn create(root: &Path) -> WorldSession {
        let sources = BTreeMap::from([("root".to_string(), PROGRAM.to_string())]);
        WorldSession::from_program_with_sources(root, "root", &sources).unwrap()
    }

    fn commit(world: &mut WorldSession, n: u64) {
        let row = |i| {
            let mut tuple = TupleRecord::new();
            tuple.set_str("id", &format!("r{n}-{i}"));
            WorldBatchOp::Upsert {
                relation: "root::rows".into(),
                key: WorldKey::from_u64(100 * n + i),
                tuple: tuple.to_tuple(),
            }
        };
        let batch = WorldBatch::new(n - 1, format!("k{n}"), (0..20).map(row).collect());
        assert_eq!(world.apply_batch(batch).unwrap().revision_seq, n);
    }

    fn files(root: &Path) -> BTreeSet<PathBuf> {
        let mut found = BTreeSet::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for item in fs::read_dir(folder).unwrap() {
                let path = item.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    found.insert(path.strip_prefix(root).unwrap().to_path_buf());
                }
            }
        }
        found
    }

    fn copy(from: &Path, to: &Path) {
        for file in files(from) {
            fs::create_dir_all(to.join(&file).parent().unwrap()).unwrap();
            fs::copy(from.join(&file), to.join(&file)).unwrap();
        }
    }

    fn state(world: &WorldSession) -> String {
        format!("{:?}", world.all_settlements().unwrap())
    }

    /// `HEAD` is flushed fully, after everything it names. Files are flushed before they are
    /// renamed, and their folders after.
    #[test]
    fn a_commit_flushes_in_the_order_that_a_power_cut_needs() {
        let root = folder("order");
        let mut world = create(&root);
        commit(&mut world, 1);
        let before = files(&root);
        TRACE.with_borrow_mut(Vec::clear);
        commit(&mut world, 2);
        let name = |path: &Path| {
            let name = path.strip_prefix(&root).unwrap().display().to_string();
            match (
                name.strip_prefix("objects/pack-"),
                name.matches('.').count(),
            ) {
                (Some(_), 1) => "the pack".to_string(),
                (Some(_), _) => "its idx".to_string(),
                _ => name,
            }
        };
        let trace: Vec<(&str, String)> =
            TRACE.with_borrow(|all| all.iter().map(|(how, path)| (*how, name(path))).collect());
        let trace: Vec<(&str, &str)> = trace.iter().map(|(how, name)| (*how, &**name)).collect();
        assert_eq!(
            trace,
            [
                ("soon", "its idx"),
                ("full", "the pack"),
                ("soon", "objects"),
                ("soon", "revisions/.2.decisions.tmp"),
                ("soon", "revisions/.2.tmp"),
                ("soon", "revisions"),
                ("soon", "receipts/.2.tmp"),
                ("soon", "receipts"),
                ("full", ".HEAD.tmp"),
                ("full", ""),
            ]
        );
        // Nothing else was written, except caches, which are checked when they are read.
        let after = files(&root);
        let new = after.difference(&before).filter(|f| {
            let folder = f.parent().unwrap();
            ["objects", "revisions", "receipts"].contains(&folder.to_str().unwrap())
        });
        assert_eq!(new.count(), 5);
        fs::remove_dir_all(&root).unwrap();
    }

    /// What a power cut before `HEAD` can leave of the files that were only flushed [`soon`].
    #[test]
    fn torn_files_of_an_unfinished_commit_do_no_harm() {
        let (old, new) = (folder("old"), folder("new"));
        let mut world = create(&old);
        commit(&mut world, 1);
        let want = state(&world);
        drop(world);
        copy(&old, &new);
        let mut world = WorldSession::open(&new).unwrap();
        commit(&mut world, 2);
        let after = state(&world);
        drop(world);

        let fresh: Vec<PathBuf> = files(&new).difference(&files(&old)).cloned().collect();
        // Packs and their idx files were whole before they were renamed.
        let whole = |f: &Path| f.starts_with("objects");
        assert!(
            fresh.iter().any(|f| whole(f)) && fresh.len() >= 4,
            "{fresh:?}"
        );
        type Tear = fn(&[u8]) -> Option<Vec<u8>>;
        let tears: [(&str, Tear); 5] = [
            ("missing", |_| None),
            ("empty", |_| Some(Vec::new())),
            ("half", |b| Some(b[..b.len() / 2].to_vec())),
            ("zeros", |b| Some(vec![0; b.len()])),
            ("a gap", |b| {
                let (mut b, third) = (b.to_vec(), b.len() / 3);
                b[third..2 * third].fill(0);
                Some(b)
            }),
        ];
        // Each file alone, and all of them together.
        let torn = fresh.iter().filter(|f| !whole(f));
        let mut cases: Vec<Vec<&PathBuf>> = torn.clone().map(|f| vec![f]).collect();
        cases.push(torn.collect());
        for case in &cases {
            for (how, tear) in tears {
                let root = folder("torn");
                copy(&old, &root);
                for file in &fresh {
                    let bytes = fs::read(new.join(file)).unwrap();
                    let bytes = if case.contains(&file) {
                        tear(&bytes)
                    } else {
                        Some(bytes)
                    };
                    if let Some(bytes) = bytes {
                        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
                        fs::write(root.join(file), bytes).unwrap();
                    }
                }
                let mut world =
                    WorldSession::open(&root).unwrap_or_else(|e| panic!("{how} {case:?}: {e}"));
                assert_eq!(state(&world), want, "{how} {case:?}");
                commit(&mut world, 2);
                drop(world);
                let world = WorldSession::open(&root).unwrap();
                assert_eq!(state(&world), after, "{how} {case:?}");
                world.verify_state().unwrap();
                drop(world);
                crate::world::gc::verify_store(&root).unwrap();
                fs::remove_dir_all(&root).unwrap();
            }
        }
        fs::remove_dir_all(&old).unwrap();
        fs::remove_dir_all(&new).unwrap();
    }

    #[test]
    fn only_a_new_folder_that_is_deleted_again_goes_without_flushes() {
        let real = folder("real");
        let mut world = create(&real);
        commit(&mut world, 1);
        assert!(Scratch::create(real.clone()).is_err(), "a world is there");
        assert!(!is_scratch(&real));

        let base = folder("scratch");
        let scratch = Scratch::create(base.clone()).unwrap();
        let mut copied = {
            copy(&real, &scratch.path().join("world"));
            WorldSession::open(scratch.path().join("world")).unwrap()
        };
        TRACE.with_borrow_mut(Vec::clear);
        commit(&mut copied, 2);
        assert_eq!(TRACE.with_borrow(Vec::len), 0);
        // The real world still flushes meanwhile, and so does another thread's scratch.
        commit(&mut world, 2);
        assert!(TRACE.with_borrow(Vec::len) > 5);
        assert_eq!(state(&world), state(&copied));
        assert!(!is_scratch(Path::new(&format!("{}x", base.display()))));
        let path = base.join("world");
        assert!(is_scratch(&path));
        assert!(!std::thread::spawn(move || is_scratch(&path))
            .join()
            .unwrap());
        drop(copied);
        drop(scratch);
        assert!(!base.exists() && !is_scratch(&base));
        fs::remove_dir_all(&real).unwrap();
    }
}
