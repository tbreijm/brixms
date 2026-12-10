//! Explicitly non-atomic, bounded-operation world batch ingestion.
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use brix_canon::{DigestHasher, Domain};
use brix_kb::world::batch::{WorldBatchOp, BATCH_SCHEMA};
use brix_kb::world::WorldBatch;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Value};

struct Spool(Option<PathBuf>);
impl Drop for Spool {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(Debug)]
struct Header {
    base: u64,
    key: String,
}

// A first pass validates the complete envelope before any commit; the second
// pass feeds operations to the caller without retaining the complete array.
fn scan(
    reader: impl Read,
    mut operation: impl FnMut(WorldBatchOp) -> Result<(), String>,
) -> Result<Header, String> {
    struct Ops<'a, F>(&'a mut F);
    impl<'de, F: FnMut(WorldBatchOp) -> Result<(), String>> DeserializeSeed<'de> for Ops<'_, F> {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            struct V<'a, F>(&'a mut F);
            impl<'de, F: FnMut(WorldBatchOp) -> Result<(), String>> Visitor<'de> for V<'_, F> {
                type Value = ();
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("an operations array")
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                    while let Some(value) = seq.next_element::<Value>()? {
                        let op =
                            WorldBatchOp::from_json(&value).map_err(serde::de::Error::custom)?;
                        (self.0)(op).map_err(serde::de::Error::custom)?;
                    }
                    Ok(())
                }
            }
            d.deserialize_seq(V(self.0))
        }
    }
    struct Envelope<'a, F>(&'a mut F);
    impl<'de, F: FnMut(WorldBatchOp) -> Result<(), String>> DeserializeSeed<'de> for Envelope<'_, F> {
        type Value = Header;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Header, D::Error> {
            struct V<'a, F>(&'a mut F);
            impl<'de, F: FnMut(WorldBatchOp) -> Result<(), String>> Visitor<'de> for V<'_, F> {
                type Value = Header;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a batch object")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Header, A::Error> {
                    let (mut schema, mut base, mut key, mut seen_ops) = (None, None, None, false);
                    while let Some(field) = map.next_key::<String>()? {
                        match field.as_str() {
                            "schema" if schema.is_none() => {
                                schema = Some(map.next_value::<String>()?)
                            }
                            "expected_base_revision" if base.is_none() => {
                                base = Some(map.next_value::<u64>()?)
                            }
                            "idempotency_key" if key.is_none() => {
                                key = Some(map.next_value::<String>()?)
                            }
                            "operations" if !seen_ops => {
                                seen_ops = true;
                                map.next_value_seed(Ops(self.0))?;
                            }
                            "schema"
                            | "expected_base_revision"
                            | "idempotency_key"
                            | "operations" => {
                                return Err(serde::de::Error::custom(format!(
                                "duplicate batch field '{field}' is unsupported in chunked mode"
                            )))
                            }
                            _ => {
                                map.next_value::<IgnoredAny>()?;
                            }
                        }
                    }
                    if schema.as_deref() != Some(BATCH_SCHEMA) {
                        return Err(serde::de::Error::custom("invalid or missing batch schema"));
                    }
                    if !seen_ops {
                        return Err(serde::de::Error::custom("batch missing operations"));
                    }
                    Ok(Header {
                        base: base.ok_or_else(|| {
                            serde::de::Error::custom("batch missing expected_base_revision")
                        })?,
                        key: key.ok_or_else(|| {
                            serde::de::Error::custom("batch missing idempotency_key")
                        })?,
                    })
                }
            }
            d.deserialize_map(V(self.0))
        }
    }
    let mut de = serde_json::Deserializer::from_reader(reader);
    let header = Envelope(&mut operation)
        .deserialize(&mut de)
        .map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(header)
}

#[derive(Clone, Copy, Default)]
struct Progress {
    attempted: u64,
    committed: u64,
    reused: u64,
    through_revision: Option<u64>,
    skipped_operations: usize,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute(
    dir: &Path,
    path: &Path,
    replay: bool,
    profile: bool,
    skip: bool,
    size: usize,
    json_out: bool,
) -> u8 {
    if profile {
        return fail(
            json_out,
            Progress::default(),
            "--chunk-operations cannot be combined with --profile",
        );
    }
    match run(dir, path, replay, skip, size) {
        Ok(progress) => {
            if json_out {
                crate::json::emit_result_json(
                    &json!({"schema": super::world::WORLD_JSON_SCHEMA, "command": "world batch", "ok": true, "chunked": true, "attempted_chunks": progress.attempted, "committed_chunks": progress.committed, "reused_chunks": progress.reused, "skipped_operations": progress.skipped_operations, "through_revision": progress.through_revision}),
                );
            } else {
                println!(
                    "Applied {} chunk(s), reused {}; through revision {:?}",
                    progress.committed, progress.reused, progress.through_revision
                );
            }
            crate::cli::EXIT_SUCCESS
        }
        Err((progress, error)) => fail(json_out, progress, &error),
    }
}
fn fail(json_out: bool, progress: Progress, message: &str) -> u8 {
    if json_out {
        crate::json::emit_result_json(
            &json!({"schema": super::world::WORLD_JSON_SCHEMA, "command": "world batch", "ok": false, "chunked": true, "attempted_chunks": progress.attempted, "committed_chunks": progress.committed, "reused_chunks": progress.reused, "skipped_operations": progress.skipped_operations, "through_revision": progress.through_revision, "error": message}),
        );
    } else {
        eprintln!("Chunked batch stopped: {} attempted, {} committed, {} reused, through revision {:?}: {message}", progress.attempted, progress.committed, progress.reused, progress.through_revision);
    }
    crate::cli::EXIT_REJECTED_OR_UNKNOWN
}

fn run(
    dir: &Path,
    path: &Path,
    replay: bool,
    skip: bool,
    size: usize,
) -> Result<Progress, (Progress, String)> {
    let mut source = File::open(path).map_err(|e| (Progress::default(), e.to_string()))?;
    let name = format!(
        "brix-batch-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let spool_path = std::env::temp_dir().join(name);
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&spool_path)
        .map_err(|e| (Progress::default(), e.to_string()))?;
    let mut spool = Spool(Some(spool_path.clone()));
    if cfg!(unix) {
        std::fs::remove_file(&spool_path).map_err(|e| (Progress::default(), e.to_string()))?;
        spool.0 = None;
    }
    let _spool = spool;
    let mut hash = DigestHasher::new(Domain::Value);
    let mut buf = [0; 65536];
    loop {
        let n = source
            .read(&mut buf)
            .map_err(|e| (Progress::default(), e.to_string()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| (Progress::default(), e.to_string()))?;
    }
    let source_digest = hash.finish().to_hex();
    file.seek(SeekFrom::Start(0))
        .map_err(|e| (Progress::default(), e.to_string()))?;
    let header =
        scan(BufReader::new(&mut file), |_| Ok(())).map_err(|e| (Progress::default(), e))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| (Progress::default(), e.to_string()))?;
    let mut session = super::world::open_session(dir, replay)
        .map_err(|e| (Progress::default(), e.to_string()))?;
    let mut ops = Vec::new();
    let mut progress = Progress::default();
    let key_prefix = format!(
        "brix:chunked:v1:{}:{}:{source_digest}:{size}:{skip}",
        header.key.len(),
        header.key,
    );
    let mut commit = |ops: &mut Vec<WorldBatchOp>| -> Result<(), String> {
        let ordinal = progress.committed + progress.reused;
        let base = header
            .base
            .checked_add(ordinal)
            .ok_or("revision overflow")?;
        let key = format!("{key_prefix}:{ordinal}");
        progress.attempted += 1;
        let mut batch = WorldBatch::new(base, key, std::mem::take(ops));
        let skipped = if skip {
            super::world::skip_unknown_batch_relations(&session, &mut batch)
                .values()
                .sum()
        } else {
            0
        };
        let receipt = session.apply_batch(batch).map_err(|e| e.to_string())?;
        progress.skipped_operations += skipped;
        progress.through_revision = Some(receipt.revision_seq);
        if receipt.is_idempotent_replay {
            progress.reused += 1;
        } else {
            progress.committed += 1;
        }
        Ok(())
    };
    let mut saw_any = false;
    let result = scan(BufReader::new(&mut file), |op| {
        saw_any = true;
        ops.push(op);
        if ops.len() == size {
            commit(&mut ops)?;
        }
        Ok(())
    });
    if let Err(e) = result {
        return Err((progress, e));
    }
    if !ops.is_empty() || !saw_any {
        if let Err(e) = commit(&mut ops) {
            return Err((progress, e));
        }
    }
    Ok(progress)
}
