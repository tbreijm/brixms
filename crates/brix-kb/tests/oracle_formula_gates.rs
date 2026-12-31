//! Compound and quantified gate evidence, published by production and
//! re-derived by the independent oracle.
mod oracle_ops_support;
use brix_kb::world::transition_contract::{self as tc, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{proof_publication::v2 as proof, RowId, Rows, Rule};
use oracle_ops_support::record::{budget, fixture, inputs, meter, schema};
use oracle_ops_support::{oracle_with_limits, result_of};
use serde_json::{json, Value};
use std::path::PathBuf;

const LIMITS: [(&str, u64); 5] = [
    ("nodes", 256),
    ("extent_rows", 100),
    ("bytes", 65_536),
    ("steps", 100_000),
    ("depth", 32),
];

fn lit(kind: &str, value: Value) -> Value {
    json!({"kind":"lit","value":{"kind":kind,"value":value}})
}
fn read(var: Value, arrows: &[&str], field: &str) -> Value {
    json!({"kind":"field","var":var,"arrows":arrows,"field":field})
}
fn subject() -> Value {
    json!({"kind":"subject"})
}
fn bound(name: &str) -> Value {
    json!({"kind":"bound","name":name})
}
fn cmp(op: &str, lhs: Value, rhs: Value) -> Value {
    json!({"kind":"cmp","op":op,"lhs":lhs,"rhs":rhs})
}
fn both(kind: &str, a: Value, b: Value) -> Value {
    json!({"kind":kind,"a":a,"b":b})
}
fn quantified(kind: &str, var: &str, scope: Value, body: Value) -> Value {
    json!({"kind":kind,"var":var,"scope":scope,"body":body})
}
fn all(relation: &str) -> Value {
    json!({"kind":"all","relation":relation})
}
fn incoming(relation: &str, arrow: &str, target: Value) -> Value {
    json!({"kind":"incoming","relation":relation,"arrow":arrow,"target":target})
}

/// `A` is the changed relation; `B` rows link to an `A` and to an `owner`.
fn policy(prop: Value, limits: &[(&str, u64)]) -> tp::Schema2 {
    let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
    let body = &mut doc["body"];
    body["catalogue"]["relations"] = json!({
        "A":{"key_field":"id","attributes":{"n":"int"},"arrows":{}},
        "B":{"key_field":"id","attributes":{"w":"int"},"arrows":{"a":"A","owner":"O"}},
        "O":{"key_field":"id","attributes":{"open":"bool"},"arrows":{}},
    });
    for relation in ["B", "O"] {
        for change in ["add", "remove", "update"] {
            let mut action = body["policy"]["actions"][0].clone();
            action["on"] = json!({"relation":relation,"change":change});
            body["policy"]["actions"]
                .as_array_mut()
                .unwrap()
                .push(action);
        }
    }
    let limits: serde_json::Map<String, Value> = limits
        .iter()
        .map(|(name, n)| ((*name).to_owned(), json!(n)))
        .collect();
    body["policy"]["gates"] = json!({"check":{
        "on":{"kind":"row","relation":"A","change":"add"},"role":"integrity",
        "requirement":{"kind":"kernel_holds","prop":prop,"limits":limits},
    }});
    body["policy"]["actions"][0]["integrity"] = json!(["check"]);
    tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap()
}

struct Published {
    record: Value,
    policy: tp::Schema2,
    base: Value,
    root: PathBuf,
}
impl Drop for Published {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Add one `A` with `links` `B` rows; every owner is open except `closed`.
fn publish(
    name: &str,
    policy: tp::Schema2,
    links: usize,
    closed: Option<usize>,
) -> Result<Published, String> {
    let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()) {
        Ok(Run::Finished(admitted)) => admitted,
        other => panic!("{:?}", other.map(|_| ())),
    };
    let root = std::env::temp_dir().join(format!("brix-formula-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "formula-gates", admitted.policy()).unwrap();
    let row = |relation: &str, key: String| RowId {
        relation: relation.into(),
        key,
    };
    let mut right = Rows::from([(
        row("A", "a".into()),
        [("n".into(), "4".into())].into_iter().collect(),
    )]);
    for i in 0..links {
        let open = (closed != Some(i)).to_string();
        right.insert(
            row("O", format!("o{i}")),
            [("open".into(), open)].into_iter().collect(),
        );
        right.insert(
            row("B", format!("b{i}")),
            [
                ("a".into(), "a".into()),
                ("owner".into(), format!("o{i}")),
                ("w".into(), i.to_string()),
            ]
            .into_iter()
            .collect(),
        );
    }
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right,
    };
    let published = proof::preview_unit(
        &root,
        base,
        vec![rule],
        "add",
        proof::Purpose::Direct,
        budget(),
    )
    .and_then(|request| proof::apply_unit(&root, &request, budget()));
    let receipt = match published {
        Ok(receipt) => receipt,
        Err(refused) => {
            let _ = std::fs::remove_dir_all(&root);
            return Err(format!("{refused:?}"));
        }
    };
    let file = format!("revisions/{}.transition", receipt.child.revision_seq);
    Ok(Published {
        record: serde_json::from_slice(&std::fs::read(root.join(file)).unwrap()).unwrap(),
        policy,
        base: serde_json::to_value(base).unwrap(),
        root,
    })
}

impl Published {
    fn verified(&self, name: &str) -> Value {
        let (answer, _) = fixture(
            self.record.clone(),
            &self.policy,
            self.base.clone(),
            &self.root,
        );
        assert_eq!(answer["status"], "completed", "{name}: {answer}");
        assert_eq!(result_of(&answer)["verification"]["verified"], true);
        self.record["sites"][0]["reports"][0].clone()
    }
}

fn open_owner() -> Value {
    cmp(
        "eq",
        read(bound("b"), &["owner"], "open"),
        lit("bool", json!(true)),
    )
}

#[test]
fn compound_and_quantified_evidence_is_rederived() {
    let n = |op: &str, v: i64| cmp(op, read(subject(), &[], "n"), lit("int", json!(v)));
    let (yes, no) = (|| n("eq", 4), || n("gt", 9));
    let mine = || incoming("B", "a", subject());
    let light = |v: i64| cmp("lt", read(bound("b"), &[], "w"), lit("int", json!(v)));
    // Formula, number of linked rows, and what the proof must have scanned.
    let cases = [
        ("and", both("and", yes(), n("lt", 5)), 0, 0),
        ("or-left", both("or", yes(), no()), 0, 0),
        ("or-right", both("or", no(), yes()), 0, 0),
        ("or-both", both("or", yes(), yes()), 0, 0),
        (
            "false-side",
            both("or", json!({"kind":"false"}), json!({"kind":"true"})),
            0,
            0,
        ),
        (
            "nested",
            both(
                "and",
                both("or", no(), yes()),
                both("or", both("and", yes(), no()), yes()),
            ),
            0,
            0,
        ),
        (
            "all-none",
            quantified("for_all", "b", mine(), open_owner()),
            0,
            1,
        ),
        (
            "all-one",
            quantified("for_all", "b", mine(), open_owner()),
            1,
            1,
        ),
        (
            "all-two",
            quantified("for_all", "b", mine(), open_owner()),
            2,
            1,
        ),
        (
            "all-five",
            quantified("for_all", "b", all("B"), open_owner()),
            5,
            1,
        ),
        (
            "some-first",
            quantified("exists", "b", mine(), light(1)),
            5,
            1,
        ),
        (
            "some-last",
            quantified(
                "exists",
                "b",
                all("B"),
                cmp("eq", read(bound("b"), &[], "id"), lit("str", json!("b4"))),
            ),
            5,
            1,
        ),
        (
            "none-or-true",
            both("or", quantified("exists", "b", mine(), light(1)), yes()),
            0,
            1,
        ),
        // An inner scope reached from an outer variable.
        (
            "inner",
            quantified(
                "for_all",
                "x",
                all("A"),
                quantified("exists", "b", incoming("B", "a", bound("x")), light(3)),
            ),
            4,
            2,
        ),
    ];
    for (name, prop, links, extents) in cases {
        let published = publish(name, policy(prop, &LIMITS), links, None).unwrap();
        let report = published.verified(name);
        assert_eq!(report["reads"]["extents"], extents, "{name}");
        assert_eq!(report["evidence"]["proof"]["polarity"], "holds", "{name}");
    }
}

#[test]
fn a_record_cannot_claim_more_than_its_rows_prove() {
    let prop = quantified("for_all", "b", incoming("B", "a", subject()), open_owner());
    let refused = publish("closed", policy(prop.clone(), &LIMITS), 5, Some(3));
    assert!(refused.is_err(), "production publishes only a true gate");

    let published = publish("tampered", policy(prop, &LIMITS), 5, None).unwrap();
    published.verified("untampered");
    let refuse = |record: Value, why: &str| {
        let (answer, _) = fixture(
            record,
            &published.policy,
            published.base.clone(),
            &published.root,
        );
        assert_eq!(answer["status"], "refused", "{why}: {answer}");
        answer
    };
    let report = "/sites/0/reports/0";
    for (path, value) in [
        ("reads/extents", json!(0)),
        ("reads/lookups", json!(9)),
        ("evidence/proof/term_hex", json!("00")),
        ("evidence/proof/polarity", json!("dual_holds")),
        ("evidence/proof/grade", Value::Null),
    ] {
        let mut record = published.record.clone();
        *record.pointer_mut(&format!("{report}/{path}")).unwrap() = value;
        refuse(record, path);
    }
    // Close one owner and leave the evidence as it was.
    let mut record = published.record.clone();
    let rows = record["request"]["steps"][0]["right"]
        .as_array_mut()
        .unwrap();
    let owner = rows.iter_mut().find(|r| r["id"]["key"] == "o3").unwrap();
    owner["fields"]["open"] = json!("false");
    refuse(record, "a closed owner");
}

/// The oracle accepts exactly what the kernel accepts, up to the last unit of
/// each limit. `expected` is asserted by the oracle's own unit test as well.
#[test]
fn the_tightest_limits_production_accepts_are_accepted() {
    let prop = quantified("for_all", "b", incoming("B", "a", subject()), open_owner());
    let expected = [
        ("nodes", 6),
        ("extent_rows", 5),
        ("steps", 18),
        ("depth", 5),
    ];
    for (which, least) in expected {
        let with = |n: u64| {
            let mut limits = LIMITS;
            limits
                .iter_mut()
                .find(|(name, _)| *name == which)
                .unwrap()
                .1 = n;
            publish(
                &format!("tight-{which}-{n}"),
                policy(prop.clone(), &limits),
                5,
                None,
            )
        };
        assert!(with(least - 1).is_err(), "{which} {least} is not the least");
        with(least).unwrap().verified(which);
    }
}

#[test]
fn an_exhausted_budget_is_not_a_verdict() {
    let prop = quantified("for_all", "b", all("B"), open_owner());
    let published = publish("budget", policy(prop, &LIMITS), 5, None).unwrap();
    let inputs = inputs(
        published.record.clone(),
        &published.policy,
        published.base.clone(),
        &published.root,
    );
    let status = |work: u64| oracle_with_limits("record", &inputs, json!({ "work": work })).0;
    let enough = (0..)
        .step_by(3)
        .find(|w| status(*w)["status"] != "unfinished");
    assert_eq!(status(enough.unwrap())["status"], "completed");
}
