//! Production publication records checked by the independent oracle.
mod oracle_ops_support;
use brix_kb::world::categorical::{chase::ReadOnlySpec, final_goal::FinalGoal};
use brix_kb::world::transition_contract::{self as tc, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{proof_publication::v2 as proof, RowId, Rows, Rule};
use oracle_ops_support::record::{budget, fixture, inputs, meter, schema};
use oracle_ops_support::{oracle_with_limits, result_of};
use serde_json::{json, Value};

#[test]
fn production_true_gates_are_verified_and_tampering_is_refused() {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    let gate = |on: Value, role: &str| json!({"on":on,"role":role,"requirement":{"kind":"kernel_holds","prop":{"kind":"true"},"limits":{"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16}}});
    doc["body"]["policy"]["gates"] = json!({"auth":gate(json!({"kind":"row","relation":"A","change":"add"}),"authorization"),"always":gate(json!({"kind":"every_unit"}),"integrity")});
    doc["body"]["policy"]["actions"][0]["authorization"] = json!(["auth"]);
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap() {
        Run::Finished(a) => a,
        _ => panic!("admission exhausted"),
    };
    let root = std::env::temp_dir().join(format!("brix-oracle-true-gates-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-true-gates", admitted.policy()).unwrap();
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
    let req = proof::preview_unit(
        &root,
        base,
        vec![rule],
        "add",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &req, budget()).unwrap();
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
    let (limited, _) = oracle_with_limits(
        "record",
        &inputs(record.clone(), &policy, base_json.clone(), &root),
        json!({"work":5}),
    );
    assert_eq!(limited["status"], "unfinished", "{limited}");
    for path in [
        "/sites/0/reports/0/target/role",
        "/sites/0/reports/0/reads/footprint",
        "/sites/0/reports/0/evidence/proof/term_hex",
        "/sites/1/reports/0/evidence/proof/certificate",
    ] {
        let mut bad = record.clone();
        *bad.pointer_mut(path).unwrap() = json!("bad");
        let (answer, _) = fixture(bad, &policy, base_json.clone(), &root);
        assert_eq!(answer["status"], "refused", "{path}: {answer}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn production_finish_integrity_gate_without_intent_is_verified() {
    let purpose = proof::Purpose::Finish {
        spec: ReadOnlySpec {
            target: vec![],
            denials: vec![],
            equalities: vec![],
        },
        goal: FinalGoal::default(),
    };
    let (record, policy, base_json, root) = finish_gate_record(purpose, "empty");
    let (answer, code) = fixture(record.clone(), &policy, base_json, &root);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "completed", "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    // Verified as a finish, but not against any migration goal, and it says so.
    assert_eq!(result_of(&answer)["verification"]["intent_checked"], false);
    let head = brix_kb::world::transition_preview::current_base(&root).unwrap();
    assert_eq!(
        proof::finish_binding(&root, head).unwrap(),
        proof::FinishBinding::Unbound
    );
    assert_eq!(record["request"]["intent"], Value::Null);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn production_finish_gate_binds_nonempty_spec_and_final_goal_without_intent() {
    let purpose = serde_json::from_value(json!({
        "kind":"finish",
        "spec":{"target":[],"denials":[{"vars":{},"rows":{"r":{"relation":"A","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"A"},"text":"gone"}},"fields":{}}},"tests":[]}],"equalities":[]},
        "goal":{"present":[{"item":"must_be_present","relation":"A","key":"a","fields":{}}]}
    })).unwrap();
    let (record, policy, base_json, root) = finish_gate_record(purpose, "rich");
    let (answer, code) = fixture(record.clone(), &policy, base_json.clone(), &root);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "completed", "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    assert_eq!(
        record["request"]["purpose"]["spec"]["denials"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        record["request"]["purpose"]["goal"]["present"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(record["request"].get("intent").is_none());

    let mut changed_key = record.clone();
    changed_key["request"]["request_key"] = json!("changed-after-gate-proof");
    let (answer, _) = fixture(changed_key, &policy, base_json, &root);
    assert_eq!(
        answer["status"], "refused",
        "request key must be gate-bound: {answer}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

fn finish_gate_record(
    purpose: proof::Purpose,
    suffix: &str,
) -> (Value, tp::Schema2, Value, std::path::PathBuf) {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["policy"]["gates"] = json!({"finish_check":{"on":{"kind":"finish_integrity"},"role":"integrity","requirement":{"kind":"kernel_holds","prop":{"kind":"true"},"limits":{"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16}}}});
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap() {
        Run::Finished(a) => a,
        _ => panic!("admission exhausted"),
    };
    let root = std::env::temp_dir().join(format!(
        "brix-oracle-finish-{suffix}-gate-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(
        &root,
        &format!("oracle-finish-{suffix}-gate"),
        admitted.policy(),
    )
    .unwrap();
    let right = Rows::from([(
        RowId {
            relation: "A".into(),
            key: "a".into(),
        },
        Default::default(),
    )]);
    let req = proof::preview_unit(
        &root,
        base,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right,
        }],
        &format!("finish-{suffix}"),
        purpose,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &req, budget()).unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    (record, policy, serde_json::to_value(base).unwrap(), root)
}

#[test]
fn production_row_comparisons_validate_locus_and_read_footprint() {
    for (op, value) in [
        ("eq", 4),
        ("ne", 3),
        ("lt", 5),
        ("le", 4),
        ("gt", 3),
        ("ge", 4),
    ] {
        check_comparison(op, "int", "4", json!(value));
    }
    for (op, value) in [
        ("eq", "2024-02-29"),
        ("ne", "2023-02-28"),
        ("lt", "2024-03-01"),
        ("le", "2024-02-29"),
        ("gt", "2024-02-28"),
        ("ge", "2024-02-29"),
    ] {
        check_comparison(op, "date", "2024-02-29", json!(value));
    }
}

fn check_comparison(op: &str, ty: &str, stored: &str, value: Value) {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["catalogue"]["relations"]["A"]["attributes"]["n"] = json!(ty);
    let field =
        |name: &str| json!({"kind":"field","var":{"kind":"subject"},"arrows":[],"field":name});
    let gate = |role: &str, prop: Value| json!({"on":{"kind":"row","relation":"A","change":"add"},"role":role,"requirement":{"kind":"kernel_holds","prop":prop,"limits":{"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16}}});
    doc["body"]["policy"]["gates"] = json!({"z_auth":gate("authorization",json!({"kind":"cmp","op":"eq","lhs":field("id"),"rhs":{"kind":"lit","value":{"kind":"str","value":"a"}}})),"a_check":gate("integrity",json!({"kind":"cmp","op":op,"lhs":field("n"),"rhs":{"kind":"lit","value":{"kind":ty,"value":value}}}))});
    doc["body"]["policy"]["actions"][0]["authorization"] = json!(["z_auth"]);
    doc["body"]["policy"]["actions"][0]["integrity"] = json!(["a_check"]);
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap() {
        Run::Finished(a) => a,
        _ => panic!("admission exhausted"),
    };
    let root =
        std::env::temp_dir().join(format!("brix-oracle-compare-gates-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-compare-gates", admitted.policy()).unwrap();
    let mut right = Rows::new();
    right.insert(
        RowId {
            relation: "A".into(),
            key: "a".into(),
        },
        [("n".into(), stored.into())].into_iter().collect(),
    );
    let req = proof::preview_unit(
        &root,
        base,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right,
        }],
        "add",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &req, budget()).unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    let b = serde_json::to_value(base).unwrap();
    let (answer, code) = fixture(record.clone(), &policy, b.clone(), &root);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "completed", "{op}: {answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    if op == "eq" {
        let different = if ty == "date" { "2024-03-01" } else { "5" };
        use brix_canon::{CanonWriter, Domain};
        let mut tuple = CanonWriter::new();
        tuple.write_bytes(b"brix.tuple@1\0");
        tuple.write_uint(2);
        tuple.write_str("id");
        tuple.write_bytes(b"a");
        tuple.write_str("n");
        tuple.write_bytes(different.as_bytes());
        let mut result = CanonWriter::new();
        result.write_tag("brix.world.transition.logical-result@1");
        result.write_uint(1);
        result.write_str("A");
        result.write_str("a");
        result.write_bytes(&tuple.finish());
        let digest = result.digest(Domain::Value).to_hex();
        let mut false_record = record.clone();
        false_record["request"]["steps"][0]["right"][0]["fields"]["n"] = json!(different);
        false_record["request"]["expected_result_digest"] = json!(digest);
        for site in false_record["sites"].as_array_mut().unwrap() {
            site["after"] = json!(digest);
            for report in site["reports"].as_array_mut().unwrap() {
                report["target"]["site_after"] = json!(digest);
                report["target"]["unit_result"] = json!(digest);
                if report["target"]["role"] == "integrity" {
                    report["judged_at"]["rows"] = json!(digest);
                }
            }
        }
        let (answer, _) = fixture(false_record, &policy, b.clone(), &root);
        assert_eq!(answer["status"], "refused", "false equality: {answer}");
    }
    for path in [
        "/sites/0/reports/0/reads/footprint",
        "/sites/0/reports/0/judged_at/side",
        "/sites/0/reports/0/evidence/proof/proposition_id",
    ] {
        let mut bad = record.clone();
        *bad.pointer_mut(path).unwrap() = json!("bad");
        let (answer, _) = fixture(bad, &policy, b.clone(), &root);
        assert_eq!(answer["status"], "refused", "{path}: {answer}");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn production_gate_arrow_reads_are_independently_replayed() {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    doc["body"]["catalogue"]["relations"]["A"]["arrows"]["link"] = json!("B");
    doc["body"]["catalogue"]["relations"]["B"] =
        json!({"key_field":"id","attributes":{},"arrows":{}});
    for change in ["add", "remove", "update"] {
        doc["body"]["policy"]["actions"].as_array_mut().unwrap().push(json!({"on":{"relation":"B","change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":[],"integrity":[],"successors":[],"selection_guard":null}));
    }
    doc["body"]["policy"]["gates"] = json!({"check":{"on":{"kind":"row","relation":"A","change":"add"},"role":"integrity","requirement":{"kind":"kernel_holds","prop":{"kind":"cmp","op":"eq","lhs":{"kind":"field","var":{"kind":"subject"},"arrows":["link"],"field":"id"},"rhs":{"kind":"lit","value":{"kind":"str","value":"b"}}},"limits":{"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16}}}});
    doc["body"]["policy"]["actions"][0]["integrity"] = json!(["check"]);
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap() {
        Run::Finished(a) => a,
        _ => panic!("admission exhausted"),
    };
    let root = std::env::temp_dir().join(format!("brix-oracle-arrow-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-arrow-gate", admitted.policy()).unwrap();
    let mut right = Rows::new();
    right.insert(
        RowId {
            relation: "A".into(),
            key: "a".into(),
        },
        [("link".into(), "b".into())].into_iter().collect(),
    );
    right.insert(
        RowId {
            relation: "B".into(),
            key: "b".into(),
        },
        Default::default(),
    );
    let req = proof::preview_unit(
        &root,
        base,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right,
        }],
        "add",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(&root, &req, budget()).unwrap();
    let record: Value = serde_json::from_slice(
        &std::fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    let b = serde_json::to_value(base).unwrap();
    let (answer, code) = fixture(record.clone(), &policy, b.clone(), &root);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "completed", "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    let mut bad = record;
    bad["sites"][0]["reports"][0]["reads"]["lookups"] = json!(0);
    let (answer, _) = fixture(bad, &policy, b, &root);
    assert_eq!(answer["status"], "refused", "{answer}");
    std::fs::remove_dir_all(root).unwrap();
}
