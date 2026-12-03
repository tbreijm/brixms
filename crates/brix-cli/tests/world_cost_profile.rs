use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "brix-cost-profile-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove test scratch");
    }
}

fn brix_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")))
}

fn brix(args: &[&str]) -> Value {
    let output = Command::new(brix_bin()).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn opt_in_profile_explains_commit_and_cached_receipt_has_no_fresh_work() {
    let scratch = Scratch::new();
    let source = scratch.0.join("music.brix");
    fs::write(&source, "rel input songs: { id: Str, n: Int } key id\nrel derived heard = select { id: s.id, n: s.n } from s in songs\n").unwrap();
    let world = scratch.0.join("world");
    brix(&[
        "world",
        "init",
        "--json",
        world.to_str().unwrap(),
        source.to_str().unwrap(),
    ]);
    let batch = scratch.0.join("batch.json");
    fs::write(&batch, json!({
        "schema": "brix.world.batch@1", "expected_base_revision": 0,
        "idempotency_key": "seed", "operations": [{"op": "upsert", "relation": "music::songs", "key": "a", "tuple": {"id":"a", "n":1}}]
    }).to_string()).unwrap();
    let applied = brix(&[
        "world",
        "batch",
        "--json",
        "--profile",
        world.to_str().unwrap(),
        batch.to_str().unwrap(),
    ]);
    assert_eq!(
        applied["cost_profile"]["schema"],
        "brix.world.cost-profile@1"
    );
    let profile = &applied["cost_profile"];
    assert!(!profile["operators"].as_array().unwrap().is_empty());
    assert!(profile["relations"]
        .as_array()
        .unwrap()
        .iter()
        .any(|relation| relation["relation"] == "music::heard"));
    let replayed = brix(&[
        "world",
        "batch",
        "--json",
        "--profile",
        world.to_str().unwrap(),
        batch.to_str().unwrap(),
    ]);
    assert_eq!(replayed["is_idempotent_replay"], true);
    assert_eq!(replayed["digest"], applied["digest"]);
    assert!(
        replayed["cost_profile"].is_null(),
        "replay must not masquerade as fresh work"
    );
    let plain = brix(&[
        "world",
        "batch",
        "--json",
        world.to_str().unwrap(),
        batch.to_str().unwrap(),
    ]);
    assert!(
        plain.get("cost_profile").is_none(),
        "legacy response remains opt-in"
    );
}

#[test]
fn human_profile_includes_commit_io_and_replay_does_not_claim_fresh_work() {
    let scratch = Scratch::new();
    let source = scratch.0.join("music.brix");
    fs::write(&source, "rel input songs: { id: Str } key id\n").unwrap();
    let world = scratch.0.join("world");
    brix(&[
        "world",
        "init",
        "--json",
        world.to_str().unwrap(),
        source.to_str().unwrap(),
    ]);
    let batch = scratch.0.join("batch.json");
    fs::write(
        &batch,
        json!({
            "schema": "brix.world.batch@1", "expected_base_revision": 0,
            "idempotency_key": "seed", "operations": [{"op": "upsert", "relation": "music::songs", "key": "a", "tuple": {"id":"a"}}]
        })
        .to_string(),
    )
    .unwrap();
    let args = [
        "world",
        "batch",
        "--profile",
        world.to_str().unwrap(),
        batch.to_str().unwrap(),
    ];
    let output = Command::new(brix_bin()).args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let metrics: Value = serde_json::from_str(
        text.lines()
            .find_map(|line| line.strip_prefix("Commit metrics: "))
            .expect("human profiling includes whole-commit metrics"),
    )
    .unwrap();
    assert!(metrics["total_ms"].as_f64().unwrap() >= 0.0);
    assert!(metrics["state_node_reads"].is_u64());
    assert!(metrics["state_bytes_read"].is_u64());
    assert!(metrics["state_bytes_written"].as_u64().unwrap() > 0);
    assert!(metrics["chunks"].as_u64().unwrap() >= 1);
    assert!(metrics["phases_ms"].is_array());
    assert!(text.contains("Cost profile: "));

    let replay = Command::new(brix_bin()).args(args).output().unwrap();
    assert!(replay.status.success(), "{replay:?}");
    let text = String::from_utf8(replay.stdout).unwrap();
    assert!(text.contains("Idempotent replay:"));
    assert!(!text.contains("Commit metrics:"));
    assert!(!text.contains("Cost profile:"));
}
