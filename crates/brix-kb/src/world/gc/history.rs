//! What a world's files say about its history: which revision is the last, which are pinned and
//! which were given up on purpose.
//!
//! Whatever they do not claim is removed. So a file that is damaged must not pass for one that
//! claims less: it is checked before anything is removed, and what cannot be checked allows no
//! removal.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use brix_canon::{Digest, Domain};

use super::super::durable;
use super::super::error::WorldError;
use super::super::paths::WorldPaths;
use super::super::revision::WorldRevision;
use super::super::session::{check_head, read_head_line};
use super::super::state_store::StateError;

/// HEAD and the pins, checked against the records they name.
pub(crate) struct History {
    pub(crate) head: WorldRevision,
    pub(crate) pins: BTreeSet<u64>,
}

impl History {
    /// The caller holds the writer lock.
    pub(crate) fn read(paths: &WorldPaths) -> Result<Self, WorldError> {
        let (seq, line) = read_head_line(paths)?;
        let head = read_record(paths, seq)?;
        check_head(&line, &head, false)?;
        // An interrupted commit leaves one record that HEAD does not name yet, but not two.
        let mut last = 0;
        for file in fs::read_dir(paths.revisions_dir())? {
            let name = file?.file_name();
            let name = name.to_str().and_then(|n| n.strip_suffix(".json"));
            last = last.max(name.and_then(|n| n.parse().ok()).unwrap_or(0));
        }
        if last > seq + 1 {
            return Err(WorldError::CorruptedHead(format!(
                "HEAD names revision {seq}, but there is a record of revision {last}"
            )));
        }
        let pins = read_pins(paths)?;
        for &pin in &pins {
            if pin > seq {
                return Err(WorldError::RevisionNotFound(pin));
            }
            read_record(paths, pin)?;
        }
        Ok(Self { head, pins })
    }
}

fn read_json(file: PathBuf) -> Result<Option<serde_json::Value>, WorldError> {
    match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| WorldError::Json(format!("{}: {e}", file.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The digest that the receipt of commit `seq` gives its revision. Every commit leaves a
/// receipt and nothing removes it, so it still tells which revision that was when the record
/// is gone, or when it is not the right one. Genesis has none.
fn receipt_digest(paths: &WorldPaths, seq: u64) -> Result<Option<String>, WorldError> {
    let Some(receipt) = read_json(paths.receipt_file(seq))? else {
        return Ok(None);
    };
    match receipt["revision_digest"].as_str() {
        Some(digest) => Ok(Some(digest.to_string())),
        None => Err(damaged(format!("receipts/{seq}.json is damaged"))),
    }
}

/// The record of revision `seq` of a world without managed transitions. A record from a copy of
/// the world that went on differently is as whole as the right one, so the receipt has to name
/// it.
pub(super) fn read_record(paths: &WorldPaths, seq: u64) -> Result<WorldRevision, WorldError> {
    let record = read_json(paths.revision_file(seq))?.ok_or(WorldError::RevisionNotFound(seq))?;
    let rev = WorldRevision::from_json(&record)?;
    if rev.seq != seq {
        return Err(WorldError::InvalidSchema(format!(
            "revision file {seq} contains revision {}",
            rev.seq
        )));
    }
    if receipt_digest(paths, seq)?.is_some_and(|d| d != rev.revision_digest.to_hex()) {
        return Err(damaged(format!(
            "revisions/{seq}.json and receipts/{seq}.json are about different revisions"
        )));
    }
    Ok(rev)
}

pub(super) fn damaged(what: impl Into<String>) -> WorldError {
    WorldError::CorruptState(StateError::Io(what.into()))
}

/// `body` with a last line that gives damage away.
fn seal(body: String) -> String {
    let sum = Digest::of(Domain::Value, body.as_bytes()).to_hex();
    format!("{body}check {sum}\n")
}

fn unseal(text: &str) -> Option<&str> {
    let (body, _) = text.rsplit_once("check ")?;
    (seal(body.into()) == text).then_some(body)
}

fn to_ranges(all: &BTreeSet<u64>) -> Result<String, WorldError> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for &n in all {
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == n => *end = n,
            _ => ranges.push((n, n)),
        }
    }
    serde_json::to_string(&ranges).map_err(|e| WorldError::Json(e.to_string()))
}

fn from_ranges(text: &str) -> Option<BTreeSet<u64>> {
    let ranges: Vec<(u64, u64)> = serde_json::from_str(text).ok()?;
    Some(ranges.into_iter().flat_map(|(a, b)| a..=b).collect())
}

/// The checkpoint pins on disk. Whoever is about to remove history has to know them all, so a
/// list that cannot be read is an error and not an empty one.
///
/// Older versions know only `pins.json`, which is a bare list of numbers. The second file shows
/// what that list was before it was damaged. A pin in either of them counts.
pub(crate) fn read_pins(paths: &WorldPaths) -> Result<BTreeSet<u64>, WorldError> {
    let file = paths.pins_file();
    let mut pins: BTreeSet<u64> = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| WorldError::Json(format!("{}: {e}", file.display())))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e.into()),
    };
    match fs::read(paths.pins_copy_file()) {
        Ok(bytes) => {
            let copy = std::str::from_utf8(&bytes).ok().and_then(unseal);
            let copy = copy.and_then(|c| from_ranges(c.strip_prefix("pins ")?));
            pins.extend(copy.ok_or_else(|| damaged("pins.copy is damaged"))?);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(pins)
}

/// Replace both lists. The caller holds the writer lock. If this is cut off between them, a new
/// pin counts already and a released one still does.
pub(crate) fn write_pins(paths: &WorldPaths, pins: &BTreeSet<u64>) -> Result<(), WorldError> {
    let list = serde_json::to_vec_pretty(pins).map_err(|e| WorldError::Json(e.to_string()))?;
    let copy = seal(format!("pins {}\n", to_ranges(pins)?));
    let tmp = paths.pins_tmp_file();
    for (file, bytes) in [
        (paths.pins_file(), list),
        (paths.pins_copy_file(), copy.into_bytes()),
    ] {
        fs::write(&tmp, bytes)?;
        durable::full(&tmp)?;
        fs::rename(&tmp, file)?;
    }
    durable::full(&paths.root)?;
    Ok(())
}

/// The GC generation marker: the whole content of `objects/GC_EPOCH` (empty when no GC ever
/// ran). Compared for equality by sessions; see the module docs of `gc`.
pub(crate) fn read_gc_epoch(paths: &WorldPaths) -> String {
    fs::read_to_string(paths.gc_epoch_file()).unwrap_or_default()
}

/// What was given up of the history on purpose. It tells a loss from what is missing on purpose,
/// and is no permission to remove anything.
///
/// It is in `objects/GC_EPOCH`, which older versions rewrite in a shorter form, and once more in
/// `given-up.copy`. What either of them says counts, so one that is lost, damaged or about another
/// history is not needed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GivenUp {
    /// The last `keep_revisions` GC dropped the rows of the revisions below this one, other than
    /// genesis and the pinned ones. 0 when there was none.
    pub(crate) floor: u64,
    /// The revisions whose records are gone on purpose.
    pub(crate) records: BTreeSet<u64>,
}

/// The revision that was HEAD when a file was written, and its digest.
type At = (u64, String);

impl GivenUp {
    /// What was given up of the history that ends at `head`.
    pub(crate) fn read(paths: &WorldPaths, head: &WorldRevision) -> Result<Self, WorldError> {
        let (mut all, mut wrong) = (None::<Self>, None);
        for file in [paths.gc_epoch_file(), paths.given_up_copy_file()] {
            let (given_up, at) = match Self::load(&file)? {
                None => continue,
                Some(None) => {
                    wrong = wrong.or(Some((file, "is damaged")));
                    continue;
                }
                Some(Some(read)) => read,
            };
            if let Some((seq, digest)) = &at {
                let ours = match receipt_digest(paths, *seq)? {
                    None => read_record(paths, *seq)
                        .ok()
                        .map(|r| r.revision_digest.to_hex()),
                    ours => ours,
                };
                if *seq > head.seq || ours.as_ref() != Some(digest) {
                    wrong = wrong.or(Some((file, "belongs to another history")));
                    continue;
                }
            }
            let all = all.get_or_insert_with(Self::default);
            all.floor = all.floor.max(given_up.floor);
            all.records.extend(given_up.records);
            if at.is_none() {
                // An older version did not note the records that it removed.
                for seq in 1..given_up.floor.min(head.seq) {
                    if !paths.revision_file(seq).try_exists()? {
                        all.records.insert(seq);
                    }
                }
            }
        }
        match (all, wrong) {
            (Some(all), _) => Ok(all),
            (None, None) => Ok(Self::default()),
            (None, Some((file, what))) => Err(damaged(format!(
                "{} {what}. Restore it from a backup, or say with --keep-revisions how much \
                 history to keep, which can be no more than is still there",
                file.strip_prefix(&paths.root).unwrap_or(&file).display()
            ))),
        }
    }

    /// `None` if there is no such file, `Some(None)` if it is damaged.
    #[allow(clippy::type_complexity)]
    fn load(file: &Path) -> io::Result<Option<Option<(Self, Option<At>)>>> {
        match fs::read(file) {
            Ok(bytes) => {
                let read = std::str::from_utf8(&bytes).ok().and_then(Self::parse);
                // An older version writes no copy.
                let copy = file.extension().is_some();
                Ok(Some(read.filter(|(_, at)| at.is_some() || !copy)))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn parse(text: &str) -> Option<(Self, Option<At>)> {
        let floor_of = |line: &str| line.strip_prefix("floor ")?.parse().ok();
        if let Some(body) = unseal(text) {
            let mut lines = body.lines().skip(1);
            let given_up = Self {
                floor: floor_of(lines.next()?)?,
                records: from_ranges(lines.next()?.strip_prefix("records ")?)?,
            };
            let (seq, digest) = lines.next()?.strip_prefix("at ")?.split_once(' ')?;
            return Some((given_up, Some((seq.parse().ok()?, digest.to_string()))));
        }
        // An older version. What it says about records, if anything, was not exact.
        let mut lines = text.strip_suffix('\n')?.split('\n');
        lines.next()?.strip_prefix("epoch ")?;
        let floor = floor_of(lines.next()?)?;
        let given_up = Self {
            floor,
            ..Self::default()
        };
        lines
            .all(|l| l.starts_with("records "))
            .then_some((given_up, None))
    }

    /// Atomically replace both files, with a fresh first line, durable before returning. The
    /// caller holds the writer lock.
    pub(crate) fn write(&self, paths: &WorldPaths, head: &WorldRevision) -> Result<(), WorldError> {
        use std::io::Write;
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Older versions read the second line and skip the rest.
        let text = seal(format!(
            "epoch {}-{nanos}-{n}\nfloor {}\nrecords {}\nat {} {}\n",
            std::process::id(),
            self.floor,
            to_ranges(&self.records)?,
            head.seq,
            head.revision_digest.to_hex(),
        ));
        let copy = (paths.given_up_copy_tmp(), paths.given_up_copy_file());
        for (tmp, file) in [copy, (paths.gc_epoch_tmp(), paths.gc_epoch_file())] {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, file)?;
        }
        fs::File::open(&paths.root)?.sync_all()?;
        fs::File::open(paths.objects_dir())?.sync_all()?;
        Ok(())
    }
}

/// The floor for readers, who remove nothing. If neither file can be read there is none: reading
/// then says what is missing.
pub(crate) fn read_gc_floor(paths: &WorldPaths) -> u64 {
    let files = [paths.gc_epoch_file(), paths.given_up_copy_file()];
    let mut read = files.iter().filter_map(|file| GivenUp::load(file).ok()??);
    read.next().map_or(0, |(given_up, _)| given_up.floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_marker_says_nothing_new() {
        let given_up = GivenUp {
            floor: 12,
            records: [1, 2, 3, 7, 9, 10].into(),
        };
        let text = seal(format!(
            "epoch 1-2-3\nfloor 12\nrecords {}\nat 14 abc\n",
            to_ranges(&given_up.records).unwrap()
        ));
        assert!(text.contains("records [[1,3],[7,7],[9,10]]\n"), "{text}");
        let at = Some((14, "abc".to_string()));
        assert_eq!(GivenUp::parse(&text), Some((given_up, at)));
        // The same bytes with one changed, removed, or everything after it gone.
        for at in 0..text.len() {
            let (before, after) = (&text.as_bytes()[..at], &text.as_bytes()[at + 1..]);
            let changed = (0..=255u8).filter(|b| *b != text.as_bytes()[at]);
            let changed = changed.map(|b| [before, &[b][..], after].concat());
            for bytes in changed.chain([[before, after].concat(), before.to_vec()]) {
                let parsed = std::str::from_utf8(&bytes).ok().and_then(GivenUp::parse);
                // Cut short it can look like the marker of an older version.
                assert!(
                    parsed.is_none_or(|(p, at)| p.floor == 12
                        && p.records.is_empty()
                        && at.is_none()),
                    "{:?}",
                    String::from_utf8_lossy(&bytes)
                );
            }
        }
    }

    #[test]
    fn a_marker_of_an_older_version_is_read() {
        for text in [
            "epoch 1-2-3\nfloor 5\n",
            "epoch 1-2-3\nfloor 5\nrecords 4\n",
        ] {
            let (read, at) = GivenUp::parse(text).unwrap();
            assert_eq!((read.floor, read.records.len(), at), (5, 0, None));
        }
        for text in [
            "",
            "\n",
            "epoch 1\n",
            "epoch 1\nfloor 5",
            "epoch 1\nfloor x\n",
        ] {
            assert_eq!(GivenUp::parse(text), None, "{text:?}");
        }
    }
}
