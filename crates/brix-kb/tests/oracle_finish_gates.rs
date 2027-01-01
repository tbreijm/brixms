//! A goal that needs no change must still satisfy the policy's finish gates at
//! the pin it names, in production and in the independent verifier.
mod oracle_ops_support;
use brix_kb::world::categorical::{
    execute::{plot_with, BoundIntent, Plot},
    plot::Goal,
};
use brix_kb::world::transition_contract::{self as tc, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::proof_publication::v2 as proof;
use oracle_ops_support::{
    oracle,
    record::{budget, inputs, meter, schema},
    result_of,
};
use serde_json::{json, Value};

fn gate(kind: &str, bytes: usize) -> Value {
    json!({"on":{"kind":"finish_integrity"},"role":"integrity","requirement":{
        "kind":"kernel_holds","prop":{"kind":kind},"limits":{
            "nodes":64,"extent_rows":8,"bytes":bytes,"steps":100000,"depth":16}}})
}

fn at_unchanged_pin(gates: Value) -> (Value, Value) {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["catalogue"]["relations"]["A"]["attributes"] = json!({"status":"str"});
    doc["body"]["policy"]["gates"] = gates;
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let Run::Finished(admitted) = tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap()
    else {
        panic!()
    };
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "brix-oracle-finish-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let base = proof::init(&root, "finish", admitted.policy()).unwrap();
    let id = json!({"relation":"A","key":"one"});
    let set = json!({"status":"done"});
    let rows = json!([{"id":id,"fields":set}]);
    let rule = tc::Rule2 {
        left: vec![],
        interface: vec![],
        right: serde_json::from_value(rows.clone()).unwrap(),
    };
    let req = proof::preview_steps(
        &root,
        base,
        vec![proof::StepDto::Rule2(rule)],
        "seed",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let pin = proof::apply_unit(&root, &req, budget()).unwrap().child;
    let goal = Goal {
        origin: pin,
        dest_origin: pin,
        enrolled: vec![],
        spec_ref: None,
        spec: serde_json::from_value(
            json!({"rewires":[],"retire":[],"revise":[{"row":id,"set":set}]}),
        )
        .unwrap(),
    };
    let intent = BoundIntent {
        goal: tc::doc_ref(&goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };
    let production =
        match plot_with(&root, &goal, pin, &intent, &[], &mut meter(), budget()).unwrap() {
            Run::Finished(Plot::Blocked { .. }) => json!("blocked"),
            Run::Finished(Plot::Satisfied(_)) => json!("satisfied"),
            Run::Unfinished(stop) => json!({"unfinished":stop.limit}),
            other => panic!("{other:?}"),
        };
    oracle_ops_support::note_root(&root);
    let mut supplied = inputs(Value::Null, &policy, json!(pin), &root);
    supplied.retain(|i| !["record", "base", "parent"].contains(&i.0));
    supplied.extend([
        ("goal", "brix.world.migration-goal@1", json!(goal)),
        ("revision","brix.oracle.revision@1",oracle_ops_support::record::journal(&root, "1.json")),
        ("history","brix.oracle.history@1",oracle_ops_support::record::history(&root,1)),
        (
            "intent",
            "brix.oracle.intent@1",
            json!({"bindings":[],"adoption_refs":[],"adoptions":[],"target":pin}),
        ),
        (
            "plan_inputs",
            "brix.oracle.plan@1",
            json!({
            "sources":[{"seq":1,"rows":rows}],"frame":rows,"now":rows,"gates":[],
            "final_check":{"schema":doc["body"]["catalogue"],"frame":rows,"revisions":[{"row":id,"fields":set}]}}),
        ),
    ]);
    let (answer, _) = oracle("plot", &supplied);
    std::fs::remove_dir_all(&root).unwrap();
    let independent = if answer["status"] == "unfinished" {
        json!({"unfinished":answer["stop"]["limit"]})
    } else {
        result_of(&answer)["outcome"].clone()
    };
    (production, independent)
}

#[test]
fn true_finish_is_satisfied() {
    assert_eq!(
        at_unchanged_pin(json!({"f":gate("true",65536)})),
        (json!("satisfied"), json!("satisfied"))
    );
}

#[test]
fn false_finish_blocks_even_an_empty_diff() {
    assert_eq!(
        at_unchanged_pin(json!({"f":gate("false",65536)})),
        (json!("blocked"), json!("blocked"))
    );
}

#[test]
fn unavailable_finish_proof_is_unfinished() {
    let want = json!({"unfinished":"profile"});
    assert_eq!(
        at_unchanged_pin(json!({"f":gate("true",1)})),
        (want.clone(), want)
    );
}

#[test]
fn refusal_dominates_open_finish() {
    for name in ["a", "z"] {
        assert_eq!(
            at_unchanged_pin(json!({name:gate("true",1),"m":gate("false",65536)})),
            (json!("blocked"), json!("blocked"))
        );
    }
}
