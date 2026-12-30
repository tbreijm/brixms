//! Production proof-record fixtures shared by the differential tests.
use super::oracle;
use brix_kb::world::transition_contract::{self as tc, Meter, MeterLimits};
use brix_kb::world::transition_policy as tp;
use brix_kernel::Budget;
use serde_json::{json, Value};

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
