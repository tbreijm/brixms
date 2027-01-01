//! Production publication records checked by the independent oracle.
mod oracle_ops_support;
use brix_kb::world::transition_contract::{self as tc, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{proof_publication::v2 as proof, RowId, Rows, Rule};
use oracle_ops_support::record::{budget, fixture, inputs, meter, schema};
use oracle_ops_support::{oracle, result_of};
use serde_json::{json, Value};

#[test]
fn production_legacy_record_and_tampered_site() {
    let schema = schema();
    let admitted = match tp::admit_schema2(&schema, |_| None, &mut meter()).unwrap() {
        Run::Finished(a) => a,
        Run::Unfinished(_) => panic!("admission exhausted"),
    };
    let root = std::env::temp_dir().join(format!("brix-oracle-record-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-record", admitted.policy()).unwrap();
    let mut right = Rows::new();
    right.insert(
        RowId {
            relation: "A".into(),
            key: "a".into(),
        },
        Default::default(),
    );
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right,
    };
    let request = proof::preview_unit(
        &root,
        base,
        vec![rule],
        "add",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &request, budget()).unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    let base_json = serde_json::to_value(base).unwrap();
    let (answer, code) = fixture(record.clone(), &schema, base_json.clone(), &root);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    assert_eq!(result_of(&answer)["manifest_checked"], true);
    assert_eq!(result_of(&answer)["parent_checked"], true);
    let mut bad = inputs(record.clone(), &schema, base_json.clone(), &root);
    bad.retain(|(name, _, _)| *name != "world");
    assert_eq!(oracle("record", &bad).0["status"], "refused");
    let mut bad = inputs(record.clone(), &schema, base_json.clone(), &root);
    bad.iter_mut().find(|i| i.0 == "record").unwrap().1 = "brix.oracle.unrelated@1";
    assert_eq!(oracle("record", &bad).0["status"], "refused");
    let mut bad = inputs(record.clone(), &schema, base_json.clone(), &root);
    for (name, _, body) in &mut bad {
        match *name {
            "record" => body["request"]["base"]["revision_digest"] = json!("00".repeat(32)),
            "base" => body["revision_digest"] = json!("00".repeat(32)),
            _ => {}
        }
    }
    assert_eq!(oracle("record", &bad).0["status"], "refused");
    let mut renamed: Value = serde_json::from_slice(&tc::encode_doc(&schema).unwrap()).unwrap();
    renamed["body"]["policy"]["actions"][0]["grant"]["name"] = json!("renamed");
    let other: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&renamed).unwrap(), &tc::WireLimits::V1).unwrap();
    let (answer, _) = fixture(record.clone(), &other, base_json.clone(), &root);
    assert_eq!(answer["status"], "refused", "{answer}");
    let mut bad = record;
    bad["sites"][1]["after"] = bad["sites"][0]["before"].clone();
    let (answer, _) = fixture(bad, &schema, base_json, &root);
    assert_eq!(answer["status"], "refused", "{answer}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn production_credential_issuance_is_verified_but_ordinary_write_is_denied() {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["catalogue"]["relations"]["B"] =
        json!({"key_field":"id","attributes":{},"arrows":{}});
    let mut actions = doc["body"]["policy"]["actions"].as_array().unwrap().clone();
    actions[0]["authorization"] = json!(["auth"]);
    for change in ["add", "remove", "update"] {
        actions.push(json!({"on":{"relation":"B","change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":[],"integrity":[],"successors":[],"selection_guard":null}));
    }
    doc["body"]["policy"]["actions"] = json!(actions);
    doc["body"]["policy"]["gates"]["auth"] = json!({
        "on":{"kind":"row","relation":"A","change":"add"},"role":"authorization",
        "requirement":{"kind":"kernel_holds","limits":{"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16},
        "prop":{"kind":"exists","var":"x","scope":{"kind":"all","relation":"B"},"body":{"kind":"cmp","op":"eq",
        "lhs":{"kind":"field","var":{"kind":"subject"},"arrows":[],"field":"id"},
        "rhs":{"kind":"field","var":{"kind":"bound","name":"x"},"arrows":[],"field":"id"}}}}});
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap() {
        Run::Finished(a) => a,
        Run::Unfinished(_) => panic!("admission exhausted"),
    };
    let root = std::env::temp_dir().join(format!("brix-oracle-issuance-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-issuance", admitted.policy()).unwrap();
    let mut right = Rows::new();
    right.insert(
        RowId {
            relation: "B".into(),
            key: "a".into(),
        },
        Default::default(),
    );
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right,
    };
    let receipt = proof::issue_credentials(&root, base, vec![rule], "owner", budget()).unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    let base_json = serde_json::to_value(base).unwrap();
    let (answer, code) = fixture(record.clone(), &policy, base_json.clone(), &root);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    let mut bad = record;
    bad["request"]["request_key"] = json!("ordinary");
    let (answer, _) = fixture(bad, &policy, base_json, &root);
    assert_eq!(answer["status"], "refused", "{answer}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn production_finish_binds_ground_and_logical_obligations_and_final_site() {
    // Bind the entire nested purpose to a report at the net site, including
    // both kinds of dependency, the denial and the source-to-target clauses.
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["policy"]["gates"] = json!({"net":{
        "on":{"kind":"every_unit"},"role":"integrity",
        "requirement":{"kind":"kernel_holds","prop":{"kind":"true"},
            "limits":{"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16}}
    }});
    let schema: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let Run::Finished(admitted) = tp::admit_schema2(&schema, |_| None, &mut meter()).unwrap()
    else {
        panic!("admission exhausted")
    };
    let root = std::env::temp_dir().join(format!("brix-oracle-finish-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-finish", admitted.policy()).unwrap();
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::from([(
            RowId {
                relation: "A".into(),
                key: "a".into(),
            },
            Default::default(),
        )]),
    };
    let key =
        |s: &str| json!({"kind":"const","value":{"sort":{"kind":"key","relation":"A"},"text":s}});
    let fixed = |s: &str| json!({"vars":{},"rows":{"r":{"relation":"A","key":key(s),"fields":{}}},"tests":[]});
    let var = json!({"kind":"var","value":"k"});
    let all = json!({"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"r":{"relation":"A","key":var,"fields":{}}},"tests":[]});
    let k = json!({"kind":"var","name":"k"});
    let constant = |key: &str| json!({"kind":"const","value":key});
    let atom = |key: Value| json!({"relation":"A","key":key,"fields":{}});
    let body = json!([atom(k.clone())]);
    let purpose = serde_json::from_value(json!({
        "kind":"finish", "spec":{
            "target":[{"body":all,"head":fixed("a"),"exists":{}}],
            "denials":[fixed("gone")],
            "equalities":[{"body":all,"a":var,"b":key("a")}]
        },
        "goal":{
            "tgds":[
                {"name":"anchored","body":body,"head":[atom(constant("a"))],"exists":{}},
                {"name":"witness","body":body,"head":[atom(json!({"kind":"var","name":"z"}))],"exists":{"z":"fresh"}}
            ],
            "egds":[{"name":"only_a","body":body,"a":k,"b":constant("a")}],
            "denials":[{"name":"no_gone","body":[atom(constant("gone"))]}],
            "revisions":[{"relation":"A","key":"a","fields":{}}],
            "st":[{"item":"fixed","relation":"A","key":"a","head":{}},{"item":"some","relation":"A","head":{}}],
            "absent":[{"item":"retired","relation":"A","key":"gone"}],
            "present":[{"item":"added","relation":"A","key":"a","fields":{}}]
        }
    }))
    .unwrap();
    let request =
        proof::preview_unit(&root, base, vec![rule], "complete", purpose, budget()).unwrap();
    let receipt = proof::apply_unit(&root, &request, budget()).unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    let check = |r| fixture(r, &schema, serde_json::to_value(base).unwrap(), &root).0;
    assert_eq!(
        result_of(&check(record.clone()))["verification"]["sites"],
        3
    );
    let mut swapped = record.clone();
    swapped["request"]["purpose"]["goal"]["tgds"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    let refresh_goal = |record: &mut Value| {
        let proof::Purpose::Finish { goal, .. } =
            serde_json::from_value(record["request"]["purpose"].clone()).unwrap()
        else {
            unreachable!()
        };
        let mut w = brix_canon::CanonWriter::new();
        w.write_tag("brix.world.finish-goal@1");
        w.write_bytes(&serde_json::to_vec(&goal).unwrap());
        record["finish"]["goal"] = json!(w.digest(brix_canon::Domain::Value).to_hex());
    };
    refresh_goal(&mut swapped);
    // The constraints are still true, but the original report was issued
    // for a different request.
    let answer = check(swapped);
    assert_eq!(
        answer["witness"],
        oracle_ops_support::object(
            "brix.oracle.refusal@1",
            &json!({"refusal":"gate_report_mismatch"})
        )
        .0,
        "{answer}"
    );
    // Refresh the production goal digest after each forgery. Only the
    // independent check of the final rows can expose the false claim.
    for (path, replacement) in [
        ("/tgds/0/head/0/key", constant("missing")),
        ("/egds/0/b", constant("different")),
        ("/denials/0/body/0/key", constant("a")),
    ] {
        let mut bad = record.clone();
        let purpose = &mut bad["request"]["purpose"];
        *purpose["goal"].pointer_mut(path).unwrap() = replacement;
        refresh_goal(&mut bad);
        let answer = check(bad);
        assert_eq!(answer["status"], "refused", "{path} {answer}");
        assert_eq!(
            answer["witness"],
            oracle_ops_support::object(
                "brix.oracle.refusal@1",
                &json!({"refusal":"finish_goal_constraint_violated"})
            )
            .0,
            "{path}"
        );
    }
    for (path, replacement) in [
        ("/tgds/1/exists", json!({})),
        ("/egds/0/a", json!({"kind":"var","name":"unbound"})),
        ("/denials/0/name", json!("only_a")),
        ("/denials/0/body/0/fields", json!({"unknown":constant("x")})),
    ] {
        let mut bad = record.clone();
        *bad["request"]["purpose"]["goal"].pointer_mut(path).unwrap() = replacement;
        assert_eq!(check(bad)["status"], "invalid", "{path}");
    }
    let limited = oracle_ops_support::oracle_with_limits(
        "record",
        &inputs(record.clone(), &schema, json!(base), &root),
        json!({"work":15}),
    )
    .0;
    assert_eq!(limited["status"], "unfinished", "{limited}");
    // A forged constraint must fail even when the spec digest is recomputed.
    for (path, replacement) in [
        ("/target/0/head", fixed("missing")),
        ("/denials/0", fixed("a")),
        ("/equalities/0/b", key("different")),
    ] {
        let mut bad = record.clone();
        let spec = &mut bad["request"]["purpose"]["spec"];
        *spec.pointer_mut(path).unwrap() = replacement;
        let (reference, _) = oracle_ops_support::object("brix.world.read-only-constraints@2", spec);
        bad["finish"]["spec"] = reference["digest"].clone();
        let answer = check(bad);
        assert_eq!(answer["status"], "refused", "{path} {answer}");
        assert_eq!(
            answer["witness"],
            oracle_ops_support::object(
                "brix.oracle.refusal@1",
                &json!({"refusal":"finish_spec_violated"})
            )
            .0
        );
    }
    for (path, changed) in [
        ("/finish/outcome", json!("violated")),
        ("/finish/spec", json!("00".repeat(32))),
        ("/finish/goal", json!("00".repeat(32))),
        ("/sites/2/site/kind", json!("net")),
        ("/request/purpose/goal/st/0/key", json!("missing")),
        (
            "/request/purpose/goal/st/1/head",
            json!({"undeclared":"value"}),
        ),
        ("/request/purpose/goal/absent/0/key", json!("a")),
        ("/request/purpose/goal/present/0/item", json!("substituted")),
    ] {
        let mut bad = record.clone();
        *bad.pointer_mut(path).unwrap() = changed;
        let answer = check(bad);
        assert_eq!(answer["status"], "refused", "{path} {answer}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn parent_rows_and_revision_metadata_must_reconstruct_the_supplied_pin() {
    use oracle_ops_support::{oracle_with_limits, rows_json};
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["catalogue"]["relations"]["A"]["attributes"]["v"] = json!("str");
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let Run::Finished(admitted) = tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap()
    else {
        panic!("admission")
    };
    let root = std::env::temp_dir().join(format!("brix-oracle-parent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let initial = proof::init(&root, "authenticated-parent", admitted.policy()).unwrap();
    let add = |range: std::ops::Range<u32>| Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: range
            .map(|i| {
                (
                    RowId {
                        relation: "A".into(),
                        key: format!("r-{i}"),
                    },
                    std::collections::BTreeMap::from([("v".into(), format!("value-{i}"))]),
                )
            })
            .collect(),
    };
    let seed = add(0..64);
    let rows = rows_json(&seed.right);
    let req = proof::preview_unit(
        &root,
        initial,
        vec![seed],
        "seed",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let base = proof::apply_unit(&root, &req, budget()).unwrap().child;
    let req = proof::preview_unit(
        &root,
        base,
        vec![add(64..65)],
        "insert",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &req, budget()).unwrap();
    let read = |path: String| -> Value {
        serde_json::from_slice(&std::fs::read(root.join("revisions").join(path)).unwrap()).unwrap()
    };
    let record = read(format!("{}.transition", receipt.child.revision_seq));
    let revision = read(format!("{}.json", base.revision_seq));
    let mut supplied = inputs(record, &policy, serde_json::to_value(base).unwrap(), &root);
    supplied.iter_mut().find(|i| i.0 == "parent").unwrap().2 = rows;
    assert_eq!(oracle("record", &supplied).0["status"], "refused");
    supplied.push(("revision", "brix.oracle.revision@1", revision));
    let (answer, code) = oracle("record", &supplied);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(result_of(&answer)["parent_checked"], true);
    let rooted =
        |pin| oracle_ops_support::oracle_with_roots("record", &supplied, json!({}), &[pin]).0;
    assert_eq!(rooted(json!(initial))["status"], "refused");
    assert_eq!(rooted(json!(base))["status"], "completed");
    for (input, pointer, replacement) in [
        ("parent", "/rows/2/fields/v", json!("substituted")),
        ("revision", "/relation_roots/A", json!("00".repeat(32))),
        ("revision", "/relation_cardinalities/A", json!(63)),
        ("revision", "/timestamp", json!("altered")),
        ("revision", "/changed_keys/A/0", json!("00")),
        ("revision", "/transition_digest", json!("00".repeat(32))),
        (
            "revision",
            "/previous_revision_digest",
            json!("00".repeat(32)),
        ),
    ] {
        let mut bad = supplied.clone();
        let body = &mut bad.iter_mut().find(|i| i.0 == input).unwrap().2;
        *body.pointer_mut(pointer).unwrap() = replacement;
        let answer = oracle("record", &bad).0;
        assert_eq!(answer["status"], "refused", "{pointer} {answer}");
        assert_eq!(
            answer["witness"],
            oracle_ops_support::object(
                "brix.oracle.refusal@1",
                &json!({"refusal":"parent_revision_mismatch"})
            )
            .0,
            "{pointer}"
        );
    }
    let stopped = oracle_with_limits("record", &supplied, json!({"work":2})).0;
    assert_eq!(stopped["status"], "unfinished", "{stopped}");
    std::fs::remove_dir_all(root).unwrap();
}
