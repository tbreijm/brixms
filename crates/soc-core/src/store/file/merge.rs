//! Merging small packs, and how other handles notice that packs are gone.
//!
//! Every commit publishes a pack. [`FileNodeStore::merge_small_packs`] keeps their number down:
//! once a size class holds [`MERGE_PACKS`] of them, it copies those into one pack and removes
//! them. It keeps every node and drops only repeated copies, so nothing in memory that vouches
//! for a node becomes wrong. Finding nodes that are no longer needed is the collector's work.
//!
//! The merged pack is durable before the first old one is unlinked, so a crash leaves the old
//! packs, the merged one, or both, and every node is in at least one of them.
//!
//! Handles of other processes still list the old packs. A listed pack that has disappeared makes
//! them read the directory again. The marker [`RETIRED`] names the packs being removed and those
//! that took over their nodes, so that reading leaves out all the old ones at once, and does not
//! meet them again one by one. Reading a directory is not atomic either: it can miss the new pack
//! because it came too late, and an old one because it was already gone. The marker changes
//! between those two events, so a listing during which it changed is discarded.

use super::*;

/// Packs of one size class that are merged together, and size classes are powers of it.
pub const MERGE_PACKS: usize = 32;
/// Most pack bytes read by one merge. It bounds how long a commit can wait for it.
const MERGE_BYTES: u64 = 64 * 1024 * 1024;
/// Fewer packs than this are not worth a merge when the byte bound cuts it short.
const MERGE_AT_LEAST: usize = 8;
/// Written before the first pack of a batch is unlinked and again after the last. The first
/// line makes it unique. Then one line a pack: `-` and the file name of a pack to remove, `+`
/// and that of a pack holding what the removed ones held. The last line is a checksum: the next
/// merge finishes a removal that was cut off, so it has to know that the list is as written.
const RETIRED: &str = "PACKS_RETIRED";
/// How often a search starts again because packs it had listed are gone.
const RELISTS: usize = 64;

/// Where [`FileNodeStore::merge_small_packs`] can be interrupted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePoint {
    /// The merged pack is written but not published.
    Copied,
    /// The merged pack is durable and every old pack is still there.
    Published,
    /// This many old packs are gone.
    Unlinked(usize),
}

/// What one merge did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackMerge {
    pub packs: usize,
    pub nodes: u64,
    /// Copies of nodes that another merged pack also held.
    pub repeated: u64,
}

/// What the marker [`RETIRED`] says.
#[derive(Default, PartialEq, Eq)]
struct Retired {
    at: String,
    gone: std::collections::BTreeSet<PathBuf>,
    kept: std::collections::BTreeSet<PathBuf>,
}

/// The marker's text with its last line.
fn end_retired(lines: &str) -> String {
    let sum = Digest::of(Domain::Value, lines.as_bytes()).to_hex();
    format!("{lines}end {sum}\n")
}

fn size_class(count: u64) -> u32 {
    count.max(1).ilog2() / (MERGE_PACKS as u64).ilog2()
}

impl State {
    /// Take packs out of view. Their numbers stay used until as many are gone as are left, so
    /// the shared index and the idx handles need not start again each time.
    fn retire(&mut self, gone: &std::collections::BTreeSet<PathBuf>) {
        for pack in &mut self.packs {
            pack.retired |= gone.contains(&*pack.path);
        }
        self.pack_files.retain(|(path, _)| !gone.contains(&**path));
        let retired = self.packs.iter().filter(|p| p.retired).count();
        if retired * 2 > self.packs.len() {
            let packs = std::mem::take(&mut self.packs);
            self.set_packs(packs.into_iter().filter(|p| !p.retired).collect());
        }
    }

    /// The published packs in view.
    pub(super) fn live_packs(&self) -> impl Iterator<Item = &PackRef> {
        self.packs.iter().filter(|p| !p.retired)
    }
}

impl FileNodeStore {
    /// The marker's packs: those removed last, and those that hold their nodes.
    fn read_retired(&self) -> io::Result<Retired> {
        let mut retired = Retired::default();
        let text = match fs::read(self.objects_dir.join(RETIRED)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(retired),
            Err(e) => return Err(e),
        };
        // It is not flushed. A torn or damaged one names no pack.
        let text = String::from_utf8_lossy(&text);
        let lines = text.rsplit_once("end ").map(|(lines, _)| lines);
        let Some(lines) = lines.filter(|lines| end_retired(lines) == text) else {
            retired.at = text.into_owned();
            return Ok(retired);
        };
        for line in lines.lines() {
            if let Some(name) = line.strip_prefix('-') {
                retired.gone.insert(self.objects_dir.join(name));
            } else if let Some(name) = line.strip_prefix('+') {
                retired.kept.insert(self.objects_dir.join(name));
            } else {
                retired.at = line.to_string();
            }
        }
        // Without a pack that took over, nothing shows that a pack may go.
        if retired.kept.is_empty() {
            retired.gone.clear();
        }
        Ok(retired)
    }

    /// The published packs on disk by name, and the shards that hold legacy loose objects.
    pub(super) fn list_packs(&self) -> io::Result<(Vec<PathBuf>, Vec<u8>)> {
        let mut before = self.read_retired()?;
        loop {
            let (mut packs, mut shards) = (Vec::new(), Vec::new());
            for item in fs::read_dir(&self.objects_dir)? {
                let path = item?.path();
                let kind = path.extension().and_then(|s| s.to_str());
                if kind == Some("pack") {
                    packs.push(path);
                } else if kind.is_none() && path.is_dir() {
                    let name = path.file_name().and_then(|n| n.to_str());
                    let shard = name.filter(|n| n.len() == 2);
                    shards.extend(shard.and_then(|n| u8::from_str_radix(n, 16).ok()));
                }
            }
            let after = self.read_retired()?;
            if after == before {
                packs.sort();
                // Not without what took over, as in a folder copied file by file meanwhile.
                if after.kept.iter().all(|p| packs.binary_search(p).is_ok()) {
                    packs.retain(|path| !after.gone.contains(path));
                }
                return Ok((packs, shards));
            }
            before = after;
        }
    }

    /// Run `attempt`, and again on a fresh list of packs while it finds a listed one gone.
    pub(super) fn relisting<T>(
        &self,
        state: &mut State,
        attempt: impl Fn(&mut State) -> io::Result<T>,
    ) -> io::Result<T> {
        for _ in 0..RELISTS {
            match attempt(state) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if !self.relist(state)? {
                        return Err(e); // Something else is missing.
                    }
                }
                done => return done,
            }
        }
        attempt(state)
    }

    /// What `of` says about every published pack, opening those that a lazy handle has not
    /// needed yet. `of` has to touch the pack's files, which is how a missing one is noticed.
    pub(super) fn each_pack<T>(
        &self,
        state: &mut State,
        of: impl Fn(&PackRef) -> io::Result<T>,
    ) -> io::Result<Vec<T>> {
        self.relisting(state, |state| {
            let unopened = state.unopened_packs.iter();
            let unopened = unopened.map(|path| of(&self.open_pack(path)?));
            unopened.chain(state.live_packs().map(&of)).collect()
        })
    }

    /// Bring the packs in view up to date with the directory, reopening none that is still there.
    /// Whether that changed anything.
    pub(super) fn relist(&self, state: &mut State) -> io::Result<bool> {
        for _ in 0..RELISTS {
            let (listed, _) = self.list_packs()?;
            let listed: std::collections::BTreeSet<PathBuf> = listed.into_iter().collect();
            let known: std::collections::BTreeSet<PathBuf> =
                state.live_packs().map(|p| (*p.path).clone()).collect();
            let fresh: Vec<PathBuf> = listed.difference(&known).cloned().collect();
            let mut opened = Vec::new();
            let mut unopened = fresh.clone();
            unopened.sort();
            state.unopened_packs.sort();
            let changed = !known.is_subset(&listed) || unopened != state.unopened_packs;
            if !self.read_only {
                let packs: io::Result<Vec<_>> = fresh.iter().map(|p| self.open_pack(p)).collect();
                match packs {
                    Ok(packs) => opened = packs,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
            let unopened = state.unopened_packs.iter();
            state.packs_vanished |= known.iter().chain(unopened).any(|p| !listed.contains(p));
            state.retire(&known.difference(&listed).cloned().collect());
            // Whoever removed the packs may have dropped nodes, which nothing here may vouch for.
            state.known.clear();
            if changed {
                self.decoded.clear();
            }
            state.unopened_packs = if self.read_only { fresh } else { Vec::new() };
            for pack in opened {
                state.add_pack(pack);
            }
            return Ok(changed);
        }
        Err(io::Error::other(
            "packs keep changing while they are listed",
        ))
    }

    /// Unlink published packs whose needed nodes are all in the packs `kept`, telling
    /// concurrent listings first.
    pub(super) fn unlink_packs(
        &self,
        packs: &[PathBuf],
        kept: &[PathBuf],
        after_each: &mut dyn FnMut(usize) -> io::Result<()>,
    ) -> io::Result<u64> {
        // The marker is about to forget the packs of a removal that was interrupted: finish it.
        let before = self.read_retired()?;
        if before.kept.iter().all(|p| p.exists()) {
            for pack in before.gone.iter().filter(|p| p.exists()) {
                fs::remove_file(pack)?;
                let _ = fs::remove_file(pack.with_extension("idx"));
            }
        }
        self.write_retired(packs, kept)?;
        let mut freed = 0;
        for (i, pack) in packs.iter().enumerate() {
            let idx = pack.with_extension("idx");
            for path in [pack, &idx] {
                match fs::metadata(path) {
                    Ok(meta) => {
                        freed += meta.len();
                        fs::remove_file(path)?;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            after_each(i)?;
        }
        self.write_retired(&[], &[])?;
        Ok(freed)
    }

    /// Replace the marker. No two have the same text. Only processes running now depend on it,
    /// so it need not survive a crash.
    fn write_retired(&self, gone: &[PathBuf], kept: &[PathBuf]) -> io::Result<()> {
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let now = now.map_err(io::Error::other)?.as_nanos();
        let mut text = format!("at {now:032x} {:08x} {nonce:016x}\n", std::process::id());
        for (sign, packs) in [("-", gone), ("+", kept)] {
            for name in packs.iter().filter_map(|p| p.file_name()?.to_str()) {
                text.extend([sign, name, "\n"]);
            }
        }
        let text = end_retired(&text);
        let tmp = format!("{RETIRED}.{}.{nonce}.tmp", std::process::id());
        let tmp = self.objects_dir.join(tmp);
        fs::write(&tmp, text)?;
        fs::rename(&tmp, self.objects_dir.join(RETIRED))
    }

    /// Copy every published node, and the files that say how to read them, to the store at
    /// `root`, which must not exist yet. Another process may go on writing and merging: the
    /// copy has every node that was published when it began.
    pub fn copy_to(&self, root: impl AsRef<Path>) -> io::Result<()> {
        let to = root.as_ref().join("objects");
        fs::create_dir_all(&to)?;
        for item in fs::read_dir(&self.objects_dir)? {
            let (from, name) = item.map(|i| (i.path(), i.file_name()))?;
            if from.is_dir() {
                fs::create_dir_all(to.join(&name))?;
                for file in fs::read_dir(&from)? {
                    let file = file?;
                    fs::copy(file.path(), to.join(&name).join(file.file_name()))?;
                }
                continue;
            }
            // Packs follow. The marker is about packs the copy may not have a merged pack for.
            let kind = from.extension().and_then(|s| s.to_str());
            if name != RETIRED && !matches!(kind, Some("pack" | "idx" | "tmp")) {
                fs::copy(&from, to.join(&name))?;
            }
        }
        let copied = |pack: &Path| to.join(pack.file_name().expect("listed by name"));
        for _ in 0..RELISTS {
            let (packs, _) = self.list_packs()?;
            let missing: Vec<_> = packs.iter().filter(|p| !copied(p).exists()).collect();
            // What replaced a pack that went away while it was copied is on the next list.
            let mut gone = false;
            for pack in missing {
                let (idx, target) = (pack.with_extension("idx"), copied(pack));
                // The idx first: without its pack it is ignored. A pack may lack one, which is
                // made when the store is opened.
                let done = match fs::copy(&idx, target.with_extension("idx")) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                    _ => fs::copy(pack, &target),
                };
                match done {
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => gone = true,
                    Err(e) => return Err(e),
                }
            }
            if !gone {
                return Ok(());
            }
        }
        Err(io::Error::other(
            "packs keep changing while they are copied",
        ))
    }

    /// Merge one batch of small packs, if any size class has enough of them. The caller must be
    /// the store's only writer and must have flushed; with a pack pending this does nothing.
    /// `at` runs at every [`MergePoint`], and an error from it stops the merge there.
    ///
    /// An error leaves the store as readable as before. This handle then stops merging, so that
    /// one damaged pack does not cost every later commit another attempt.
    pub fn merge_small_packs(
        &self,
        at: &mut dyn FnMut(MergePoint) -> io::Result<()>,
    ) -> io::Result<Option<PackMerge>> {
        self.require_writable()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        self.check()?;
        if state.pending.is_some() || state.merging_failed {
            return Ok(None);
        }
        let mut done = self.merge_batch(&mut state, at);
        if matches!(&done, Err(e) if e.kind() == io::ErrorKind::NotFound) {
            // Another process merged them first.
            done = self
                .relist(&mut state)
                .and_then(|_| self.merge_batch(&mut state, at));
        }
        state.merging_failed = done.is_err();
        done
    }

    fn merge_batch(
        &self,
        state: &mut State,
        at: &mut dyn FnMut(MergePoint) -> io::Result<()>,
    ) -> io::Result<Option<PackMerge>> {
        let mut sizes: BTreeMap<u32, usize> = BTreeMap::new();
        for pack in state.live_packs() {
            *sizes.entry(size_class(pack.count)).or_default() += 1;
        }
        let mut batch = Vec::new();
        for (class, _) in sizes.into_iter().filter(|(_, n)| *n >= MERGE_PACKS) {
            let mut packs: Vec<(u64, &PathBuf)> = state
                .live_packs()
                .filter(|p| size_class(p.count) == class)
                .map(|p| (p.start, &*p.path))
                .collect();
            packs.sort();
            let mut bytes = 0;
            packs.truncate(MERGE_PACKS);
            packs.retain(|(size, _)| {
                bytes += size;
                bytes <= MERGE_BYTES
            });
            if packs.len() >= MERGE_AT_LEAST {
                batch = packs.into_iter().map(|(_, path)| path.clone()).collect();
                break;
            }
        }
        if batch.is_empty() {
            return Ok(None);
        }

        // A handle of its own, so that a failed copy leaves nothing pending or latched here.
        let mut copy = Self {
            objects_dir: self.objects_dir.clone(),
            read_only: false,
            state: Arc::new(Mutex::new(State::default())),
            failed: Arc::new(AtomicBool::new(false)),
            corrupt: Arc::new(AtomicBool::new(false)),
            io: self.io.clone(),
            legacy_shards: Arc::new((0..256).map(|_| AtomicBool::new(false)).collect()),
            decoded: Arc::new(DecodedNodeCache::new(0)),
        };
        let mut merged = PackMerge {
            packs: batch.len(),
            ..Default::default()
        };
        let copied = self
            .copy_packs(&batch, &mut copy, &mut merged)
            .and_then(|()| at(MergePoint::Copied))
            .and_then(|()| copy.flush());
        let mut copy = copy
            .state
            .lock()
            .map_err(|_| invalid("poisoned pack index"))?;
        if let Err(error) = copied {
            if let Some(pending) = copy.pending.take() {
                let _ = fs::remove_file(&pending.path);
            }
            return Err(error);
        }
        let mut kept = Vec::new();
        for pack in std::mem::take(&mut copy.packs) {
            kept.push((*pack.path).clone());
            state.add_pack(pack);
        }
        at(MergePoint::Published)?;
        state.retire(&batch.iter().cloned().collect());
        self.unlink_packs(&batch, &kept, &mut |i| at(MergePoint::Unlinked(i + 1)))?;
        Ok(Some(merged))
    }

    fn copy_packs(
        &self,
        from: &[PathBuf],
        to: &mut Self,
        merged: &mut PackMerge,
    ) -> io::Result<()> {
        let mut seen = std::collections::BTreeSet::new();
        for path in from {
            let (entries, _, format, blocks) = self.scan_pack(path)?;
            let file = File::open(path)?;
            let mut block = None;
            for (digest, entry) in entries {
                // Every body is checked, also a repeated one: its pack is about to go.
                let body =
                    self.read_entry_for_audit(&file, path, format, &blocks, &entry, &mut block)?;
                if seen.insert(digest) {
                    to.put_new_node(digest, body);
                    merged.nodes += 1;
                } else {
                    merged.repeated += 1;
                }
            }
        }
        Ok(())
    }
}
