//! The supplier example of the README, run for real: a Brix decision chooses the replacement, the planner orders the
//! change, the checked writer commits it in two revisions, and the independent verifier checks each record.
mod oracle_ops_support;
use brix_kb::world::{
    categorical::{
        execute::*,
        plot::{rows_digest, Goal, MigrationSpec, Rewire},
    },
    transition_contract::{self as tc, Pin, Run},
    transition_policy as tp,
    transition_preview::{
        current_base,
        proof_publication::{self, v2 as proof},
        RowId, Rows, Rule,
    },
};
use brix_lower::{
    finite_decision::{
        lower_finite_decision_plan, run_finite_decision_plan_with_inputs, FINITE_DECISION_PROFILE,
    },
    input::{canonicalize_input_shards, decode_input_shard, InputLimits},
    l3_v2::L3ValueV2,
};
use oracle_ops_support::{
    oracle,
    record::{budget, meter, published},
    result_of,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        TestDir(std::env::temp_dir().join(format!("brix-supplier-example-{}", std::process::id())))
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The ```brix block of the README, so the page and this test cannot drift apart.
fn readme_decision() -> String {
    let readme = include_str!("../../../README.md");
    let blocks = readme.split("```brix\n").skip(1);
    let mut found = blocks
        .filter_map(|b| b.split("```").next())
        .filter(|b| b.contains("certified_b"));
    found
        .next()
        .expect("the README shows the supplier decision")
        .to_owned()
}

fn done<T>(run: Run<T>) -> T {
    match run {
        Run::Finished(v) => v,
        Run::Unfinished(reason) => panic!("Unfinished {reason:?}"),
    }
}
fn id(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}
fn policy() -> tp::Schema2 {
    let mut actions = vec![];
    for relation in ["supplier", "part", "allocation", "outage"] {
        for change in ["add", "remove", "update"] {
            let auth = if (relation, change) == ("supplier", "remove") {
                vec!["unused"]
            } else {
                vec![]
            };
            actions.push(json!({"on":{"relation":relation,"change":change},
    "grant":{"kind":"schema_permit","name":"open"},"authorization":auth,
    "integrity":[],"successors":[],"selection_guard":null}));
        }
    }
    let gate = |on: Value, role: &str, body: Value| {
        json!({"on":on,"role":role,
   "requirement":{"kind":"kernel_holds","limits":{"nodes":4096,"extent_rows":256,"bytes":65536,"steps":100000,"depth":64},
   "prop":{"kind":"for_all","var":"a","scope":{"kind":"all","relation":"allocation"},"body":body}}})
    };
    let supplier = |field: &str| json!({"kind":"field","var":{"kind":"bound","name":"a"},"arrows":["supplier"],"field":field});
    let unused = gate(
        json!({"kind":"row","relation":"supplier","change":"remove"}),
        "authorization",
        json!({"kind":"cmp","op":"ne","lhs":supplier("id"),"rhs":{"kind":"field","var":{"kind":"subject"},"arrows":[],"field":"id"}}),
    );
    let certified = gate(
        json!({"kind":"finish_integrity"}),
        "integrity",
        json!({"kind":"cmp","op":"eq","lhs":supplier("certified"),"rhs":{"kind":"lit","value":{"kind":"bool","value":true}}}),
    );
    let doc = json!({"format":"brix.world.transition-schema@2","body":{
    "catalogue":{"relations":{
     "supplier":{"key_field":"id","attributes":{"certified":"bool"},"arrows":{}},
     "part":{"key_field":"id","attributes":{},"arrows":{}},
     "allocation":{"key_field":"id","attributes":{},"arrows":{"part":"part","supplier":"supplier"}},
     "outage":{"key_field":"id","attributes":{"reported_supplier":"str"},"arrows":{}}
    },"equations":[]},
    "policy":{"actions":actions,"immutable_fields":[],"gates":{"unused":unused,"certified":certified},"denials":[]},
    "profile":tc::doc_ref(&tc::ReplayProfile::BETA1).unwrap()}});
    tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap()
}
fn insert(root: &Path, base: Pin, key: &str, rows: Rows) -> Pin {
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows,
    };
    let req = proof::preview_unit(
        root,
        base,
        vec![rule],
        key,
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    assert_eq!(current_base(root).unwrap(), base);
    let receipt = proof::apply_unit(root, &req, budget()).unwrap();
    assert_eq!(req.expected_result_digest, receipt.result_digest);
    proof_publication::verify(root, &receipt, budget()).unwrap();
    receipt.child
}
fn goal(pin: Pin, to: &str) -> Goal {
    Goal {
        origin: pin,
        dest_origin: pin,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            rewires: vec![Rewire {
                victim: id("supplier", "A"),
                into: id("supplier", to),
            }],
            ..Default::default()
        },
    }
}
/// The application's part: what the world says of B and C goes into the decision, its answer into the goal.
fn choose(rows: &Rows) -> String {
    let certified =
        |s: &str| json!({"type":"bool","value":rows[&id("supplier", s)]["certified"] == "true"});
    let input = json!({"schema":"brix.input@1","values":{"certified_b":certified("B"),"certified_c":certified("C")}});
    let limits = InputLimits::default();
    let shard = decode_input_shard(input.to_string().as_bytes(), &limits).unwrap();
    let inputs = canonicalize_input_shards(vec![shard], &limits).unwrap();
    let module = brix_syntax::parse(&readme_decision()).unwrap();
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
    let run = run_finite_decision_plan_with_inputs(&plan, &inputs).unwrap();
    let decision = run.decision.expect("one proposal is admitted");
    assert_eq!(
        decision.candidate.as_str(),
        "use_b",
        "C is preferred but not certified"
    );
    match decision.value {
        L3ValueV2::Str(supplier) => supplier,
        other => panic!("a supplier's name, not {other:?}"),
    }
}

#[test]
fn a_supplier_is_replaced_in_two_checked_commits_and_each_record_is_verified() {
    let dir = TestDir::new();
    let root = dir.0.as_path();
    let schema = policy();
    let admitted = done(tp::admit_schema2(&schema, |_| None, &mut meter()).unwrap());
    let base = proof::init(root, "supply", admitted.policy()).unwrap();
    let mut seed = Rows::new();
    for (s, c) in [("A", "true"), ("B", "true"), ("C", "false")] {
        seed.insert(id("supplier", s), [("certified".into(), c.into())].into());
    }
    for p in ["bolt", "nut"] {
        seed.insert(id("part", p), Default::default());
        seed.insert(
            id("allocation", p),
            [("part".into(), p.into()), ("supplier".into(), "A".into())].into(),
        );
    }
    let seeded = insert(root, base, "seed", seed.clone());
    // The outage is a report the world accepted. What to do about it is decided below.
    let pin = insert(
        root,
        seeded,
        "report",
        Rows::from([(
            id("outage", "report-1"),
            [("reported_supplier".into(), "A".into())].into(),
        )]),
    );

    // Removing A while two parts still depend on it is refused, and names a reference that would break.
    let deletion = Rule {
        left: Rows::from([(id("supplier", "A"), seed[&id("supplier", "A")].clone())]),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let refused = proof::preview_unit(
        root,
        pin,
        vec![deletion],
        "delete",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap_err();
    assert!(format!("{refused:?}").contains("Dangling"), "{refused:?}");

    // C is not certified, so no order of changes leads to it. The Brix decision picks B.
    let simulate = |g: &Goal, at| done(plot(root, g, at, &[], &mut meter(), budget()).unwrap());
    match simulate(&goal(pin, "C"), pin) {
        Plot::Blocked { residual } => assert!(format!("{residual:?}").contains("certified")),
        other => panic!("expected a blocked goal, got {other:?}"),
    }
    let winner = choose(&done(rows_at(root, pin, &mut meter()).unwrap()));
    assert_eq!(winner, "B");

    // Five edits in two commits, found without touching the live world.
    let g = goal(pin, &winner);
    let intent = BoundIntent {
        goal: tc::doc_ref(&g).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };
    let Plot::Ready(plan) = simulate(&g, pin) else {
        panic!("no plan for B")
    };
    assert_eq!((plan.steps.len(), plan.units.len()), (5, 2));
    assert_eq!((current_base(root).unwrap(), pin.revision_seq), (pin, 2));

    let mut at = pin;
    for (i, predicted) in plan.units.iter().enumerate() {
        // After a commit the rest is planned again, from the state that is there.
        let current = match i {
            0 => plan.clone(),
            _ => match simulate(&g, at) {
                Plot::Ready(next) => next,
                other => panic!("no plan from revision {}: {other:?}", at.revision_seq),
            },
        };
        assert_eq!(current.units[0].after, predicted.after);
        done(verify_plan(root, &g, &intent, at, &current, &mut meter(), budget()).unwrap());
        let receipt =
            done(execute_next(root, &g, &intent, at, &current, &mut meter(), budget()).unwrap());
        assert_eq!(receipt.parent, at);
        at = receipt.child;
        proof_publication::verify(root, &receipt, budget()).unwrap();

        // The committed state is the simulated one: both parts on B, and A gone only after the second commit.
        let rows = done(rows_at(root, at, &mut meter()).unwrap());
        assert_eq!(rows_digest(&rows), predicted.after.0);
        let mut parts = Vec::new();
        for (_, fields) in rows.iter().filter(|(r, _)| r.relation == "allocation") {
            assert_eq!(fields["supplier"], "B");
            parts.push(fields["part"].as_str());
        }
        parts.sort_unstable();
        assert_eq!(parts, ["bolt", "nut"]);
        assert_eq!(rows.contains_key(&id("supplier", "A")), i == 0);

        // The verifier shares no code with the writer. It accepts the record, and refuses it with a changed proof.
        let mut inputs = published(root, &schema, at.revision_seq);
        inputs.iter_mut().find(|p| p.0 == "base").unwrap().2 = json!(receipt.parent);
        let (answer, code) = oracle("record", &inputs);
        assert_eq!(code, 0, "{answer}");
        let verified = result_of(&answer);
        assert_eq!(verified["verification"]["verified"], true);
        assert_eq!(verified["verification"]["intent_checked"], true);
        // Only removing A needs a proof, so only the second record holds one.
        let record = &mut inputs.iter_mut().find(|p| p.0 == "record").unwrap().2;
        let reports = record["sites"].as_array_mut().unwrap().iter_mut();
        let mut proofs = reports
            .flat_map(|s| s["reports"].as_array_mut().unwrap().iter_mut())
            .filter_map(|r| r.pointer_mut("/evidence/proof/term_hex"));
        let proof = proofs.next();
        assert_eq!(proof.is_some(), i == 1);
        if let Some(proof) = proof {
            *proof = json!("00");
            assert_eq!(oracle("record", &inputs).0["status"], "refused");
        }
    }
    assert_eq!(at.revision_seq, 4);
    let Complete::Satisfied(c) = done(complete(root, &g, at, &intent, &[], &mut meter()).unwrap())
    else {
        panic!("incomplete")
    };
    done(verify_completion(root, &g, &intent, at, &c, &mut meter()).unwrap());
}
