#![allow(dead_code)]
//! Shared fixture plumbing for running the oracle executable entry point.
pub mod record;

use brix_csets_oracle::json::{canon, parse, Limits, J};
use brix_csets_oracle::model::{doc_bytes, doc_digest, hex};
use brix_kb::world::transition_preview::Rows;
use serde_json::{json, Value};

pub fn oj(v: &Value) -> J {
    parse(v.to_string().as_bytes(), &Limits::BETA1).unwrap()
}

pub fn object(format: &str, body: &Value) -> (Value, Value) {
    let body = oj(body);
    let reference = json!({"format": format, "digest": hex(&doc_digest(format, &body))});
    let bytes: String = doc_bytes(format, &body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    (
        reference.clone(),
        json!({"reference": reference, "bytes_hex": bytes}),
    )
}

thread_local! {
    static WORLD_ROOT: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Remember the world a test is working in so plan fixtures can name its
/// identities (the oracle cannot derive `WorldIds` from rows alone).
pub fn note_root(root: &std::path::Path) {
    WORLD_ROOT.with(|r| *r.borrow_mut() = Some(root.to_path_buf()));
}

fn world_ids() -> Option<Value> {
    let root = WORLD_ROOT.with(|r| r.borrow().clone())?;
    let (_, ids) = brix_kb::world::categorical::PinnedStore::open_proof_world(&root).ok()?;
    serde_json::to_value(ids).ok()
}

/// Run the oracle on one fixture; `(answer body, exit code)`.
pub fn oracle(op: &str, inputs: &[(&str, &str, Value)]) -> (Value, i32) {
    oracle_with_limits(op, inputs, json!({"firings": 1000}))
}

pub fn oracle_with_limits(op: &str, inputs: &[(&str, &str, Value)], limits: Value) -> (Value, i32) {
    oracle_with_roots(op, inputs, limits, &[])
}

pub fn oracle_with_roots(
    op: &str,
    inputs: &[(&str, &str, Value)],
    limits: Value,
    roots: &[Value],
) -> (Value, i32) {
    let mut refs = serde_json::Map::new();
    let mut objects = Vec::new();
    for (name, format, body) in inputs {
        let mut named;
        let body = if *name == "plan_inputs" && body.get("ids").is_none() {
            named = body.clone();
            if let Some(ids) = world_ids() {
                named["ids"] = ids;
            }
            &named
        } else {
            body
        };
        let (r, o) = object(format, body);
        refs.insert((*name).to_owned(), r);
        objects.push(o);
    }
    let fixture = json!({"format": "brix.oracle.fixture@1", "body": {
        "operation": op, "inputs": refs, "roots": roots, "objects": objects,
        "limits": limits}});
    let (bytes, code) = brix_csets_oracle::fixture::answer_bytes(fixture.to_string().as_bytes());
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    (answer["body"].clone(), code)
}

/// The oracle's completed result document body.
pub fn result_of(answer: &Value) -> Value {
    assert_eq!(answer["status"], "completed", "{answer}");
    let hexed = answer["bytes_hex"].as_str().unwrap();
    let bytes: Vec<u8> = (0..hexed.len() / 2)
        .map(|i| u8::from_str_radix(&hexed[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let doc: Value =
        serde_json::from_slice(&canon(&parse(&bytes, &Limits::BETA1).unwrap())).unwrap();
    doc["body"].clone()
}

pub fn rows_json(rows: &Rows) -> Value {
    json!({"rows": rows.iter().map(|(id, f)| json!({
        "id": {"relation": id.relation, "key": id.key}, "fields": f})).collect::<Vec<_>>()})
}
