use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn brix_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")))
}

fn run(args: &[&str]) -> (bool, Value) {
    let output = Command::new(brix_bin())
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}
fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn chunked_retry_and_partial_failure_are_reported() {
    let dir = std::env::temp_dir().join(format!(
        "brix-chunk-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let program = dir.join("fixture.brix");
    fs::write(&program, "rel input rows: { id: Str } key id\n").unwrap();
    let world = dir.join("world");
    assert!(run(&["world", "init", p(&world), p(&program), "--json"]).0);
    let batch = dir.join("batch.json");
    fs::write(&batch, r#"{"schema":"brix.world.batch@1","expected_base_revision":0,"idempotency_key":"invalid","operations":[{"op":"remove","relation":"fixture::rows","key":"one"},{"op":"invalid"}]}"#).unwrap();
    let (ok, invalid) = run(&[
        "world",
        "batch",
        p(&world),
        p(&batch),
        "--chunk-operations",
        "1",
        "--json",
    ]);
    assert!(!ok, "{invalid}");
    assert_eq!(invalid["attempted_chunks"], 0);
    let mut payload = json!({"schema":"brix.world.batch@1","expected_base_revision":0,"idempotency_key":"test","operations":[
        {"op":"upsert","relation":"fixture::rows","key":"one","tuple":{"id":"one"}},
        {"op":"upsert","relation":"missing","key":"two","tuple":{"id":"two"}}
    ]});
    fs::write(&batch, payload.to_string()).unwrap();
    let args = [
        "world",
        "batch",
        p(&world),
        p(&batch),
        "--chunk-operations",
        "1",
        "--json",
    ];
    let (ok, first) = run(&args);
    assert!(!ok, "{first}");
    assert_eq!(first["attempted_chunks"], 2);
    assert_eq!(first["committed_chunks"], 1);
    assert_eq!(first["through_revision"], 1);
    let (ok, retry) = run(&args);
    assert!(!ok, "{retry}");
    assert_eq!(retry["reused_chunks"], 1);
    assert_eq!(retry["committed_chunks"], 0);
    payload["operations"][1]["relation"] = json!("fixture::rows");
    fs::write(&batch, payload.to_string()).unwrap();
    let (ok, changed) = run(&args);
    assert!(
        !ok,
        "changed input must not resume the old batch: {changed}"
    );
    assert_eq!(changed["committed_chunks"], 0);
    let world2 = dir.join("world_skip");
    assert!(run(&["world", "init", p(&world2), p(&program), "--json"]).0);
    payload["operations"][1]["relation"] = json!("missing");
    fs::write(&batch, payload.to_string()).unwrap();
    let skip_args = [
        "world",
        "batch",
        p(&world2),
        p(&batch),
        "--chunk-operations",
        "1",
        "--skip-unknown-relations",
        "--json",
    ];
    let (ok, skipped) = run(&skip_args);
    assert!(ok, "{skipped}");
    assert_eq!(skipped["skipped_operations"], 1);
    assert_eq!(skipped["committed_chunks"], 2);
    let (ok, replay) = run(&skip_args);
    assert!(ok, "{replay}");
    assert_eq!(replay["reused_chunks"], 2);
    assert_eq!(replay["skipped_operations"], 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn chunked_success_replays_all_chunks() {
    let dir = std::env::temp_dir().join(format!(
        "brix-chunk-success-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let program = dir.join("fixture.brix");
    fs::write(&program, "rel input rows: { id: Str } key id\n").unwrap();
    let world = dir.join("world");
    assert!(run(&["world", "init", p(&world), p(&program), "--json"]).0);
    let batch = dir.join("batch.json");
    fs::write(&batch, json!({"schema":"brix.world.batch@1","expected_base_revision":0,"idempotency_key":"test","operations":[
        {"op":"upsert","relation":"fixture::rows","key":"one","tuple":{"id":"one"}},
        {"op":"upsert","relation":"fixture::rows","key":"two","tuple":{"id":"two"}}
    ]}).to_string()).unwrap();
    let args = [
        "world",
        "batch",
        p(&world),
        p(&batch),
        "--chunk-operations",
        "1",
        "--json",
    ];
    let (ok, first) = run(&args);
    assert!(ok, "{first}");
    assert_eq!(first["committed_chunks"], 2);
    assert_eq!(first["through_revision"], 2);
    let (ok, replay) = run(&args);
    assert!(ok, "{replay}");
    assert_eq!(replay["reused_chunks"], 2);
    assert_eq!(replay["committed_chunks"], 0);
    fs::remove_dir_all(dir).unwrap();
}
