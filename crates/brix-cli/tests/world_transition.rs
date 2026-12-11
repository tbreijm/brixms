use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn transition(args: &[&str], expected_exit: i32) -> Value {
    let binary = std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")));
    let output = Command::new(binary)
        .args(["world", "transition"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn operator_can_preview_commit_retry_and_verify_an_exact_rule() {
    let scratch = std::env::temp_dir().join(format!(
        "brix-world-transition-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&scratch).unwrap();
    let world = scratch.join("world");
    let schema = scratch.join("schema.json");
    let base = scratch.join("base.json");
    let seed = scratch.join("seed.json");
    let proposal = scratch.join("proposal.json");
    let retirement = scratch.join("retirement.json");
    fs::write(
        &schema,
        json!({
            "relations": {
                "endpoints": {"key_field":"id", "attributes":{}, "arrows":{}},
                "bindings": {"key_field":"id", "attributes":{}, "arrows":{"endpoint":"endpoints"}},
            },
            "equations": [],
        })
        .to_string(),
    )
    .unwrap();
    let endpoint = json!({"id":{"relation":"endpoints", "key":"old"}, "fields":{}});
    let binding = json!({"id":{"relation":"bindings", "key":"kept"}, "fields":{"endpoint":"old"}});
    fs::write(
        &seed,
        json!({"left":[], "interface":[], "right":[endpoint, binding]}).to_string(),
    )
    .unwrap();
    fs::write(
        &retirement,
        json!({"left":[endpoint], "interface":[], "right":[]}).to_string(),
    )
    .unwrap();

    let base_zero = transition(&["init", path(&world), "fixture", path(&schema)], 0);
    assert_eq!(base_zero["revision_seq"], 0);
    assert_eq!(
        transition(&["status", path(&world), "--json"], 0),
        base_zero
    );
    fs::write(&base, base_zero.to_string()).unwrap();
    let ready = transition(
        &[
            "preview",
            path(&world),
            path(&schema),
            path(&base),
            path(&seed),
            "seed",
        ],
        0,
    );
    assert_eq!(ready["base"], base_zero);

    let apply = ["apply", path(&world), path(&schema), path(&proposal)];
    let mut tampered = ready.clone();
    tampered["expected_result_digest"] = json!("0".repeat(64));
    fs::write(&proposal, tampered.to_string()).unwrap();
    assert_eq!(transition(&apply, 1)["status"], "rejected");
    assert_eq!(transition(&["status", path(&world)], 0), base_zero);

    fs::write(&proposal, ready.to_string()).unwrap();
    let commit = transition(&apply, 0);
    assert_eq!(commit["status"], "committed");
    assert_eq!(commit["revision_seq"], 1);
    assert_eq!(commit["is_idempotent_replay"], false);
    let digest = commit["revision_digest"].as_str().unwrap();
    let retry = transition(&apply, 0);
    assert_eq!(retry["revision_digest"], digest);
    assert_eq!(retry["is_idempotent_replay"], true);

    let verified = transition(&["verify", path(&world), path(&schema), "1", digest], 0);
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["result_digest"], ready["expected_result_digest"]);
    let wrong = transition(
        &["verify", path(&world), path(&schema), "1", &"0".repeat(64)],
        1,
    );
    assert_eq!(wrong["status"], "rejected");

    let base_one = transition(&["status", path(&world)], 0);
    assert_eq!(base_one["revision_digest"], digest);

    let mut stale = ready;
    stale["request_key"] = json!("late-seed");
    fs::write(&proposal, stale.to_string()).unwrap();
    assert_eq!(transition(&apply, 1)["status"], "stale");
    assert_eq!(transition(&["status", path(&world)], 0), base_one);

    fs::write(&base, base_one.to_string()).unwrap();
    let blocked = transition(
        &[
            "preview",
            path(&world),
            path(&schema),
            path(&base),
            path(&retirement),
            "retirement",
        ],
        1,
    );
    assert_eq!(
        blocked,
        json!({
            "schema":"brix.cli.world-transition-result@1",
            "status":"blocked",
            "blocker":{"reason":"dangling", "detail":{
                "source":{"relation":"bindings", "key":"kept"},
                "arrow":"endpoint",
                "target":{"relation":"endpoints", "key":"old"},
            }},
        })
    );
    assert_eq!(transition(&["status", path(&world)], 0), base_one);
    fs::remove_dir_all(scratch).unwrap();
}
