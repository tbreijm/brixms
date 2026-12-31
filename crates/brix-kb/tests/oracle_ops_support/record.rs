//! Production proof-record fixtures shared by the differential tests.
use super::{oracle, rows_json};
use brix_kb::world::categorical::execute::rows_at;
use brix_kb::world::transition_contract::{self as tc, Meter, MeterLimits, Pin, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{current_base, Rows};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::path::Path;

pub fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
pub fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 1 << 30,
        bytes: 1 << 30,
        firings: 1 << 30,
        unions: 1 << 30,
        rows: 1 << 30,
        nulls: 1 << 30,
        depth: 1024,
        matches: 1 << 30,
        attempts: 1 << 30,
    })
}
pub fn schema() -> tp::Schema2 {
    let action = |change: &str| json!({"on":{"relation":"A","change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":[],"integrity":[],"successors":[],"selection_guard":null});
    let document = json!({"format":"brix.world.transition-schema@2","body":{
        "catalogue":{"relations":{"A":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]},
        "policy":{"actions":[action("add"),action("remove"),action("update")],"immutable_fields":[],"gates":{},"denials":[]},
        "profile":tc::doc_ref(&tc::ReplayProfile::BETA1).unwrap()}});
    tc::decode_doc_admit(&serde_json::to_vec(&document).unwrap(), &tc::WireLimits::V1).unwrap()
}
pub fn fixture(
    record: Value,
    policy: &tp::Schema2,
    base: Value,
    root: &std::path::Path,
) -> (Value, i32) {
    oracle("record", &inputs(record, policy, base, root))
}

/// The documents that tie a plan's rows and policy to the world at `seq`.
#[allow(dead_code)]
pub fn located(
    policy: &tp::Schema2,
    root: &std::path::Path,
    seq: u64,
) -> Vec<(&'static str, &'static str, Value)> {
    let mut found = inputs(Value::Null, policy, Value::Null, root);
    found.retain(|input| input.0 == "world");
    if seq > 0 {
        let revision = journal(root, &format!("{seq}.json"));
        found.push(("revision", "brix.oracle.revision@1", revision));
    }
    found.push(("history", "brix.oracle.history@1", history(root, seq)));
    found
}

pub fn inputs(
    record: Value,
    policy: &tp::Schema2,
    base: Value,
    root: &std::path::Path,
) -> Vec<(&'static str, &'static str, Value)> {
    let doc: Value = serde_json::from_slice(&tc::encode_doc(policy).unwrap()).unwrap();
    let catalogue = doc["body"]["catalogue"].clone();
    let world: Value =
        serde_json::from_slice(&std::fs::read(root.join("world.json")).unwrap()).unwrap();
    let bytes = std::fs::read(root.join("transition-proof-policy.json")).unwrap();
    let program_hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    vec![
        ("record", "brix.world.proof-transition-record@2", record),
        (
            "policy",
            "brix.world.transition-schema@2",
            doc["body"].clone(),
        ),
        ("schema", "brix.oracle.schema@1", catalogue),
        ("parent", "brix.oracle.rows@1", json!({"rows":[]})),
        ("base", "brix.oracle.base@1", base),
        (
            "world",
            "brix.oracle.world@1",
            json!({"world_id":world["world_id"], "program_hex":program_hex}),
        ),
        (
            "profile",
            "brix.world.replay-profile@1",
            serde_json::to_value(tc::ReplayProfile::BETA1).unwrap(),
        ),
    ]
}

/// A named oracle input: name, format and body.
pub type Input = (&'static str, &'static str, Value);

/// A retained document of the world's journal.
pub fn journal(root: &Path, name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(root.join("revisions").join(name)).unwrap()).unwrap()
}

pub fn rows_of(root: &Path, seq: u64) -> Rows {
    let mut pin = json!(current_base(root).unwrap());
    pin["revision_seq"] = json!(seq);
    pin["revision_digest"] = journal(root, &format!("{seq}.json"))["revision_digest"].clone();
    let pin: Pin = serde_json::from_value(pin).unwrap();
    let Run::Finished(rows) = rows_at(root, pin, &mut meter()).unwrap() else {
        panic!("rows exhausted")
    };
    rows
}

/// Every revision below `seq`, with its rows.
pub fn history(root: &Path, seq: u64) -> Value {
    json!({
        "revisions": (0..seq).map(|n| journal(root, &format!("{n}.json"))).collect::<Vec<_>>(),
        "snapshots": (0..seq)
            .map(|n| json!({"seq":n,"rows":rows_json(&rows_of(root, n))["rows"]}))
            .collect::<Vec<_>>(),
    })
}

/// Everything the oracle needs to verify the record that produced `seq`.
pub fn published(root: &Path, policy: &tp::Schema2, seq: u64) -> Vec<Input> {
    let record = journal(root, &format!("{seq}.transition"));
    let base = record["request"]["base"].clone();
    let mut supplied = inputs(record, policy, base, root);
    supplied.iter_mut().find(|i| i.0 == "parent").unwrap().2 = rows_json(&rows_of(root, seq - 1));
    let revision = journal(root, &format!("{}.json", seq - 1));
    supplied.push(("revision", "brix.oracle.revision@1", revision));
    supplied.push(("history", "brix.oracle.history@1", history(root, seq - 1)));
    supplied
}
