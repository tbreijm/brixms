//! Small synthetic probe for the cost of maintaining same-progression song pairs.
//!
//! This is a BrixMS baseline probe, not the Sweet Tea Studio model. It compares the
//! same `songs` facts in two ephemeral operator networks; one program also maintains
//! `song_pairs`. Logical bytes are encoded input tuples plus encoded pair output tuples,
//! not physical heap or persisted-state attribution.
//!
//! Usage: cargo run -p brix-kb --example music_pairs_probe -- --songs 300 --progressions 40
//! Defaults are modest. `--check-retraction` removes the first song and checks that all
//! its supported pairs retract while unrelated pairs remain.

use brix_canon::{Digest, Domain};
use brix_kb::world::{TupleRecord, Value, WorldBatch, WorldBatchOp, WorldKey, WorldNetwork};
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};
use serde_json::json;
use std::collections::BTreeMap;
use std::env;
use std::time::Instant;

const PROGRAM_WITH_PAIRS: &str = r#"
rel input songs: { id: Str, progression: Str, ordinal: Int } key id
rel derived song_pairs = select { left: a.id, right: b.id }
    from a in songs, b in songs
    where a.progression == b.progression && a.ordinal < b.ordinal
"#;
const PROGRAM_WITHOUT_PAIRS: &str =
    "rel input songs: { id: Str, progression: Str, ordinal: Int } key id\n";

fn usage() -> String {
    "usage: music_pairs_probe [--songs N] [--progressions N] [--check-retraction] (1 <= progressions <= songs <= 2000)".into()
}

fn parse_args() -> Result<(usize, usize, bool), String> {
    let mut songs = 300usize;
    let mut progressions = 40usize;
    let mut check_retraction = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--songs" => {
                songs = args
                    .next()
                    .ok_or_else(usage)?
                    .parse()
                    .map_err(|_| usage())?
            }
            "--progressions" => {
                progressions = args
                    .next()
                    .ok_or_else(usage)?
                    .parse()
                    .map_err(|_| usage())?
            }
            "--check-retraction" => check_retraction = true,
            _ => return Err(usage()),
        }
    }
    if songs == 0 || songs > 2_000 || progressions == 0 || progressions > songs {
        return Err(usage());
    }
    Ok((songs, progressions, check_retraction))
}

fn network(source: &str) -> Result<WorldNetwork, String> {
    let sources = BTreeMap::from([("root".to_string(), source.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .map_err(|e| format!("module load: {e}"))?
        .link()
        .map_err(|e| format!("module link: {e}"))?;
    WorldNetwork::from_program(&linked).map_err(|e| format!("network: {e}"))
}

fn songs_batch(songs: usize, progressions: usize) -> (Vec<WorldBatchOp>, Vec<usize>, u64) {
    let mut ops = Vec::with_capacity(songs);
    let mut sizes = vec![0usize; progressions];
    let mut logical_bytes = 0u64;
    for ordinal in 0..songs {
        let id = format!("song-{ordinal:06}");
        let progression = ordinal % progressions;
        sizes[progression] += 1;
        let mut record = TupleRecord::new();
        record.set_str("id", &id);
        record.set_str("progression", &format!("prog-{progression:04}"));
        record.set("ordinal", Value::Int(ordinal as i64).to_bytes());
        let tuple = record.to_tuple();
        logical_bytes += (id.len() + tuple.as_bytes().len()) as u64;
        ops.push(WorldBatchOp::Upsert {
            relation: "root::songs".into(),
            key: WorldKey::from_str(&id),
            tuple,
        });
    }
    (ops, sizes, logical_bytes)
}

fn expected_pairs(sizes: &[usize]) -> usize {
    sizes.iter().map(|n| n * n.saturating_sub(1) / 2).sum()
}

fn expected_pair_identities(
    songs: usize,
    progressions: usize,
) -> std::collections::BTreeSet<(String, String)> {
    let mut pairs = std::collections::BTreeSet::new();
    for left in 0..songs {
        for right in (left + 1)..songs {
            if left % progressions == right % progressions {
                pairs.insert((format!("song-{left:06}"), format!("song-{right:06}")));
            }
        }
    }
    pairs
}

fn actual_pair_identities(
    rows: &[TupleRecord],
) -> Result<std::collections::BTreeSet<(String, String)>, String> {
    rows.iter()
        .map(|row| {
            let left = row
                .get_str("left")
                .ok_or_else(|| "pair row lacks UTF-8 left id".to_string())?;
            let right = row
                .get_str("right")
                .ok_or_else(|| "pair row lacks UTF-8 right id".to_string())?;
            Ok((left.to_string(), right.to_string()))
        })
        .collect()
}

fn main() -> Result<(), String> {
    let (songs, progressions, check_retraction) = parse_args()?;
    let (ops, sizes, input_logical_bytes) = songs_batch(songs, progressions);
    let expected = expected_pairs(&sizes);
    let expected_identities = expected_pair_identities(songs, progressions);
    let source_fingerprints = json!({
        "without_pairs": Digest::of(Domain::Value, PROGRAM_WITHOUT_PAIRS.as_bytes()).to_hex(),
        "with_pairs": Digest::of(Domain::Value, PROGRAM_WITH_PAIRS.as_bytes()).to_hex()
    });
    let mut results = Vec::new();

    for (name, source, maintain_pairs) in [
        ("without_pairs", PROGRAM_WITHOUT_PAIRS, false),
        ("with_pairs", PROGRAM_WITH_PAIRS, true),
    ] {
        let start = Instant::now();
        let mut net = network(source)?;
        let batch = WorldBatch::new(0, format!("{name}-load"), ops.clone());
        let report = net.apply_batch(&batch).map_err(|e| format!("apply: {e}"))?;
        let load_ms = start.elapsed().as_secs_f64() * 1000.0;
        let mut pair_count = 0usize;
        let mut pair_logical_bytes = 0u64;
        if maintain_pairs {
            let pairs = net
                .get_derived_tuples("root::song_pairs")
                .map_err(|e| format!("read pairs: {e}"))?
                .ok_or_else(|| "song_pairs view missing".to_string())?;
            pair_count = pairs.len();
            pair_logical_bytes = pairs
                .iter()
                .map(|r| r.to_tuple().as_bytes().len() as u64)
                .sum();
            if pair_count != expected || actual_pair_identities(&pairs)? != expected_identities {
                return Err("pair identities differ from independent synthetic fixture".into());
            }
            if check_retraction {
                let removed_progression_size = sizes[0];
                let remove = WorldBatch::new(
                    1,
                    "retract-song-0",
                    vec![WorldBatchOp::Remove {
                        relation: "root::songs".into(),
                        key: WorldKey::from_str("song-000000"),
                    }],
                );
                net.apply_batch(&remove)
                    .map_err(|e| format!("retract: {e}"))?;
                let after = net
                    .get_derived_tuples("root::song_pairs")
                    .map_err(|e| format!("read retracted pairs: {e}"))?
                    .ok_or_else(|| "song_pairs view missing after retraction".to_string())?;
                let expected_after = expected_identities
                    .iter()
                    .filter(|(left, right)| left != "song-000000" && right != "song-000000")
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>();
                if actual_pair_identities(&after)? != expected_after
                    || after.len() != expected - removed_progression_size.saturating_sub(1)
                {
                    return Err(
                        "retraction survivors differ from independent expected pairs".into(),
                    );
                }
            }
        }
        results.push(json!({
            "case": name,
            "song_rows": songs,
            "pair_rows": pair_count,
            "load_ms": load_ms,
            "input_logical_bytes": input_logical_bytes,
            "pair_logical_bytes": pair_logical_bytes,
            "encoded_payload_bytes": input_logical_bytes + pair_logical_bytes,
            "load_diagnostics": {
                "work_units": report.diagnostics.work_units,
                "matches": report.diagnostics.matches,
                "expressions_evaluated": report.diagnostics.expressions_evaluated,
                "operator_work": report.diagnostics.operator_work.iter()
                    .map(|(id, work)| json!({"operator": id.0, "work": work}))
                    .collect::<Vec<_>>(),
                "relation_deltas": report.diagnostics.relation_deltas,
                "join_fanout": report.diagnostics.join_fanout.iter()
                    .map(|(id, matches)| json!({"operator": id.0, "matches": matches}))
                    .collect::<Vec<_>>()
            },
            "retraction_checked": maintain_pairs && check_retraction
        }));
    }
    let output = json!({
        "schema": "brix.alpha10.music-pairs-probe@1",
        "source_fingerprints": source_fingerprints,
        "songs": songs,
        "distinct_progressions": progressions,
        "expected_pair_rows": expected,
        "pair_view": "unordered same-progression pairs (ordinal ordered)",
        "logical_bytes_definition": "encoded input key+tuple bytes plus encoded derived pair tuple bytes; excludes runtime indexes, heap overhead, and disk framing",
        "results": results
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?
    );
    Ok(())
}
