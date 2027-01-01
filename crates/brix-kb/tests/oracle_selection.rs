//! Production selection-guarded publication versus the independent oracle.
mod oracle_ops_support;
use brix_kb::world::transition_contract::{self as tc, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{proof_publication::v2 as proof, RowId, Rows, Rule};
use oracle_ops_support::record::{budget, inputs, located, meter};
use oracle_ops_support::{oracle_with_limits, result_of, rows_json};
use serde_json::{json, Value};
use std::path::Path;

fn fixture(
    record: Value,
    policy: &tp::Schema2,
    base: Value,
    parent: &Rows,
    root: &Path,
    template: &tc::Template,
    work: u64,
) -> (Value, i32) {
    let revision_seq = base["revision_seq"].as_u64().unwrap();
    let mut supplied = inputs(record, policy, base, root);
    supplied.iter_mut().find(|i| i.0 == "parent").unwrap().2 = rows_json(parent);
    let doc: Value = serde_json::from_slice(&tc::encode_doc(template).unwrap()).unwrap();
    supplied.push(("template", "brix.world.template@1", doc["body"].clone()));
    if revision_seq > 0 {
        let revision: Value = serde_json::from_slice(
            &std::fs::read(root.join("revisions").join(format!("{revision_seq}.json"))).unwrap(),
        )
        .unwrap();
        supplied.push(("revision", "brix.oracle.revision@1", revision));
    }
    oracle_with_limits("record", &supplied, json!({"firings":1000, "work":work}))
}
#[test]
fn for_each_update_requires_the_complete_canonical_expansion() {
    run_for_each(false, false, "for_each");
    run_for_each(true, false, "for_each");
}

#[test]
fn guarded_planner_matches_production_and_refuses_forgery() {
    run_for_each(false, true, "for_each");
}

#[test]
fn seeded_unique_and_explicit_guarded_plans_match_production() {
    run_for_each(false, true, "unique");
    run_for_each(false, true, "explicit");
}

fn run_for_each(delete: bool, check_planner: bool, selector: &str) {
    let keep = if delete { json!([]) } else { json!(["r"]) };
    let updates = if delete {
        json!({})
    } else {
        json!({"r":{"n":{"kind":"const","value":{"sort":{"kind":"attr","ty":"int"},"text":"9"}}}})
    };
    let template: tc::Template = serde_json::from_value(json!({"left":{"vars":{"k":{"kind":"key","relation":"A"},"n":{"kind":"attr","ty":"int"}},"rows":{"r":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{"n":{"kind":"var","value":"n"}}}},"tests":[]},"keep":keep,"set_attrs":updates,"add":{},"preserved_alias_groups":[]})).unwrap();
    let key_value =
        json!({"kind":"const","value":{"sort":{"kind":"key","relation":"A"},"text":"a"}});
    let n_value = json!({"kind":"const","value":{"sort":{"kind":"attr","ty":"int"},"text":"1"}});
    let matched:tc::Match=serde_json::from_value(json!({"rows":{"r":{"relation":"A","key":key_value}},"bindings":{"k":key_value,"n":n_value}})).unwrap();
    let query = if selector == "for_each" {
        json!({"mode":"monic","require":"all","seed":{}})
    } else {
        json!({"mode":"monic","require":if selector=="unique" {"unique"} else {"all"},"seed":{"k":key_value}})
    };
    let selection = match selector {
        "unique" => json!({"kind":"unique"}),
        "explicit" => json!({"kind":"explicit","value":tc::doc_digest(&matched).unwrap().to_hex()}),
        _ => json!({"kind":"for_each"}),
    };
    let action = |change: &str| json!({"on":{"relation":"A","change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":[],"integrity":[],"successors":[],"selection_guard":if change==if delete {"remove"} else {"update"} { json!({"template":tc::doc_ref(&template).unwrap(),"query":query,"selection":selection}) } else {Value::Null}});
    let doc = json!({"format":"brix.world.transition-schema@2","body":{"catalogue":{"relations":{"A":{"key_field":"id","attributes":{"n":"int"},"arrows":{}}},"equations":[]},"policy":{"actions":[action("add"),action("remove"),action("update")],"immutable_fields":[],"gates":{},"denials":[]},"profile":tc::doc_ref(&tc::ReplayProfile::BETA1).unwrap()}});
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted =
        match tp::admit_schema2(&policy, |_| Some(template.clone()), &mut meter()).unwrap() {
            Run::Finished(a) => a,
            _ => panic!("admission exhausted"),
        };
    let root = std::env::temp_dir().join(format!(
        "brix-oracle-selection-{}-{delete}-{check_planner}-{selector}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-selection", admitted.policy()).unwrap();
    let mut parent = Rows::new();
    for (key, n) in [("a", "1"), ("b", "2")] {
        parent.insert(
            RowId {
                relation: "A".into(),
                key: key.into(),
            },
            [("n".into(), n.into())].into_iter().collect(),
        );
    }
    let seed = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: parent.clone(),
    };
    let req = proof::preview_unit(
        &root,
        base,
        vec![seed],
        "seed",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let base = proof::apply_unit(&root, &req, budget()).unwrap().child;
    if check_planner {
        check_guarded_plans(
            &root,
            &policy,
            &template,
            &admitted.policy().schema,
            base,
            &parent,
            selector,
        );
        if selector != "for_each" {
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
    }
    let steps: Vec<proof::StepDto> = [("a","1"),("b","2")].iter().map(|(key,n)| {
        let interface = if delete {json!([])} else {json!([{"id":{"relation":"A","key":key},"fields":{}}])};
        let right = if delete {json!([])} else {json!([{"id":{"relation":"A","key":key},"fields":{"n":"9"}}])};
        serde_json::from_value(json!({"form":"rule2","rule":{"left":[{"id":{"relation":"A","key":key},"fields":{"n":n}}],"interface":interface,"right":right}})).unwrap()
    }).collect();
    let req = proof::preview_steps(
        &root,
        base,
        steps,
        "update",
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
    let (answer, code) = fixture(
        record.clone(),
        &policy,
        b.clone(),
        &parent,
        &root,
        &template,
        u64::MAX,
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    let (limited, _) = fixture(
        record.clone(),
        &policy,
        b.clone(),
        &parent,
        &root,
        &template,
        5,
    );
    assert_eq!(limited["status"], "unfinished", "{limited}");
    let mut forged = record;
    forged["request"]["steps"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    let (answer, _) = fixture(forged, &policy, b, &parent, &root, &template, u64::MAX);
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(
        answer["witness"],
        oracle_ops_support::object(
            "brix.oracle.refusal@1",
            &json!({"refusal":"unit_policy_denied"})
        )
        .0,
        "the expansion itself should be rejected before site or digest checks"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unique_guard_checks_added_key_and_interface() {
    for fresh in [false, true] {
        for explicit in [false, true] {
            for context in [false, true] {
                for alias in [false, true] {
                    run_unique_guard(fresh, explicit, context, alias);
                }
            }
        }
    }
}

fn run_unique_guard(fresh: bool, explicit: bool, context: bool, alias: bool) {
    let key_expr = if fresh {
        json!({"kind":"fresh","slot":"new-key"})
    } else {
        json!({"kind":"term","value":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"b"}}})
    };
    let fields = if context {
        json!({"ref":{"kind":"const","value":{"sort":{"kind":"key","relation":"C"},"text":"c"}}})
    } else {
        json!({})
    };
    let mut atoms = json!({"r":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}});
    if alias {
        atoms["s"] = atoms["r"].clone();
    }
    let template: tc::Template = serde_json::from_value(json!({"left":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":atoms,"tests":[]},"keep":if alias {json!(["r","s"])} else {json!(["r"])},"set_attrs":{},"add":{"new":{"relation":"B","key":key_expr,"fields":fields}},"preserved_alias_groups":if alias {json!([["r","s"]])} else {json!([])}})).unwrap();
    let value = json!({"kind":"const","value":{"sort":{"kind":"key","relation":"A"},"text":"a"}});
    let mut matched_rows = json!({"r":{"relation":"A","key":value}});
    if alias {
        matched_rows["s"] = matched_rows["r"].clone();
    }
    let binding: tc::Match =
        serde_json::from_value(json!({"rows":matched_rows,"bindings":{"k":value}})).unwrap();
    let selection = if explicit {
        json!({"kind":"explicit","value":tc::doc_digest(&binding).unwrap().to_hex()})
    } else {
        json!({"kind":"unique"})
    };
    let require = if explicit { "all" } else { "unique" };
    let mut actions = Vec::new();
    for rel in if context {
        vec!["A", "B", "C"]
    } else {
        vec!["A", "B"]
    } {
        for change in ["add", "remove", "update"] {
            actions.push(json!({"on":{"relation":rel,"change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":[],"integrity":[],"successors":[],"selection_guard":if rel=="B" && change=="add" {json!({"template":tc::doc_ref(&template).unwrap(),"query":{"mode":if alias {"arbitrary"} else {"monic"},"require":require,"seed":{}},"selection":selection})} else {Value::Null}}));
        }
    }
    let mut relations = json!({"A":{"key_field":"id","attributes":{},"arrows":{}},"B":{"key_field":"id","attributes":{},"arrows":{}}});
    if context {
        relations["B"]["arrows"]["ref"] = json!("C");
        relations["C"] = json!({"key_field":"id","attributes":{},"arrows":{}});
    }
    let doc = json!({"format":"brix.world.transition-schema@2","body":{"catalogue":{"relations":relations,"equations":[]},"policy":{"actions":actions,"immutable_fields":[],"gates":{},"denials":[]},"profile":tc::doc_ref(&tc::ReplayProfile::BETA1).unwrap()}});
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted =
        match tp::admit_schema2(&policy, |_| Some(template.clone()), &mut meter()).unwrap() {
            Run::Finished(a) => a,
            _ => panic!("admission exhausted"),
        };
    let root =
        std::env::temp_dir().join(format!("brix-oracle-selection-add-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = proof::init(&root, "oracle-selection-add", admitted.policy()).unwrap();
    let mut parent = Rows::new();
    parent.insert(
        RowId {
            relation: "A".into(),
            key: "a".into(),
        },
        Default::default(),
    );
    if context {
        parent.insert(
            RowId {
                relation: "C".into(),
                key: "c".into(),
            },
            Default::default(),
        );
    }
    let seed = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: parent.clone(),
    };
    let req = proof::preview_unit(
        &root,
        base,
        vec![seed],
        "seed",
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let genesis = base;
    let base = proof::apply_unit(&root, &req, budget()).unwrap().child;
    if !fresh && !explicit && !context && !alias {
        let seed_record: Value =
            serde_json::from_slice(&std::fs::read(root.join("revisions/1.transition")).unwrap())
                .unwrap();
        let (answer, code) = fixture(
            seed_record,
            &policy,
            serde_json::to_value(genesis).unwrap(),
            &Rows::new(),
            &root,
            &template,
            u64::MAX,
        );
        assert_eq!(code, 0, "{answer}");
        assert_eq!(result_of(&answer)["verification"]["verified"], true);
    }
    let key = if fresh {
        tc::template_fresh_key(&tc::FreshKeyPreimage {
            base,
            binding,
            relation: "B".into(),
            slot: "new-key".into(),
            template: tc::doc_digest(&template).unwrap(),
        })
        .unwrap()
    } else {
        "b".into()
    };
    let a = json!({"id":{"relation":"A","key":"a"},"fields":{}});
    let c = json!({"id":{"relation":"C","key":"c"},"fields":{}});
    let b = json!({"id":{"relation":"B","key":key},"fields":if context {json!({"ref":"c"})} else {json!({})}});
    let mut left = vec![a.clone()];
    let mut right = vec![a, b];
    if context {
        left.push(c.clone());
        right.push(c);
    }
    let step: proof::StepDto = serde_json::from_value(
        json!({"form":"rule2","rule":{"left":left,"interface":left,"right":right}}),
    )
    .unwrap();
    let req = proof::preview_steps(
        &root,
        base,
        vec![step],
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
    let (answer, code) = fixture(
        record.clone(),
        &policy,
        b.clone(),
        &parent,
        &root,
        &template,
        u64::MAX,
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(result_of(&answer)["verification"]["verified"], true);
    let mut forged = record;
    forged["request"]["steps"][0]["rule"]["right"][1]["id"]["key"] = json!("evil");
    let (answer, _) = fixture(forged, &policy, b, &parent, &root, &template, u64::MAX);
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(
        answer["witness"],
        oracle_ops_support::object(
            "brix.oracle.refusal@1",
            &json!({"refusal":"unit_policy_denied"})
        )
        .0,
        "the expansion itself should be rejected before site or digest checks"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// The ordinary planner must schedule the same complete guarded expansion that
/// publication accepts; a one-row revision cannot silently drop a match.
fn check_guarded_plans(
    root: &Path,
    policy: &tp::Schema2,
    template: &tc::Template,
    schema: &brix_kb::world::transition_preview::Schema,
    base: tc::Pin,
    parent: &Rows,
    selector: &str,
) {
    use brix_kb::world::categorical::execute::{plot, Plot};
    use brix_kb::world::categorical::plot::{Goal, MigrationSpec, Revision};
    let goal_for = |keys: &[&str]| Goal {
        origin: base,
        dest_origin: base,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            revise: keys
                .iter()
                .map(|key| Revision {
                    row: RowId {
                        relation: "A".into(),
                        key: (*key).into(),
                    },
                    set: [("n".into(), "9".into())].into_iter().collect(),
                })
                .collect(),
            ..Default::default()
        },
    };
    oracle_ops_support::note_root(root);
    let call = |op: &str, goal: &Goal, plan: Option<Value>, work: u64| {
        let doc: Value = serde_json::from_slice(&tc::encode_doc(policy).unwrap()).unwrap();
        let template_doc: Value =
            serde_json::from_slice(&tc::encode_doc(template).unwrap()).unwrap();
        let array = rows_json(parent)["rows"].clone();
        let mut inputs = vec![
            (
                "goal",
                "brix.world.migration-goal@1",
                serde_json::to_value(goal).unwrap(),
            ),
            (
                "intent",
                "brix.oracle.intent@1",
                json!({"bindings":[],"adoption_refs":[],"adoptions":[],"target":base}),
            ),
            (
                "schema",
                "brix.oracle.schema@1",
                serde_json::to_value(schema).unwrap(),
            ),
            (
                "plan_inputs",
                "brix.oracle.plan@1",
                json!({"sources":[{"seq":base.revision_seq,"rows":array}],"frame":array,"now":array,"gates":[]}),
            ),
            (
                "policy",
                "brix.world.transition-schema@2",
                doc["body"].clone(),
            ),
            (
                "template",
                "brix.world.template@1",
                template_doc["body"].clone(),
            ),
            (
                "profile",
                "brix.world.replay-profile@1",
                serde_json::to_value(tc::ReplayProfile::BETA1).unwrap(),
            ),
        ];
        inputs.extend(located(policy, root, base.revision_seq));
        if let Some(plan) = plan {
            inputs.push(("plan", "brix.world.migration-plan@1", plan));
        }
        oracle_with_limits(op, &inputs, json!({"work":work,"firings":1000}))
    };
    let incomplete = if selector == "for_each" {
        goal_for(&["a"])
    } else {
        goal_for(&["b"])
    };
    let production = plot(root, &incomplete, base, &[], &mut meter(), budget()).unwrap();
    assert!(
        matches!(production, Run::Finished(Plot::Blocked { .. })),
        "{production:?}"
    );
    let (answer, code) = call("plot", &incomplete, None, u64::MAX);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(result_of(&answer)["outcome"], "blocked", "{answer}");
    let goal = if selector == "for_each" {
        goal_for(&["a", "b"])
    } else {
        goal_for(&["a"])
    };
    let production = match plot(root, &goal, base, &[], &mut meter(), budget()).unwrap() {
        Run::Finished(Plot::Ready(plan)) => plan,
        other => panic!("production expected ready: {other:?}"),
    };
    assert_eq!(production.units.len(), 1);
    let (answer, code) = call("plot", &goal, None, u64::MAX);
    assert_eq!(code, 0, "{answer}");
    let result = result_of(&answer);
    assert_eq!(result["outcome"], "ready", "{result}");
    assert_eq!(
        result["steps"],
        serde_json::to_value(&production.steps).unwrap()
    );
    assert_eq!(
        result["edges"],
        serde_json::to_value(&production.edges).unwrap()
    );
    assert_eq!(
        result["units"],
        serde_json::to_value(&production.units).unwrap()
    );
    let production_json = serde_json::to_value(&production).unwrap();
    let (answer, _) = call(
        "verify_plan",
        &goal,
        Some(production_json.clone()),
        u64::MAX,
    );
    assert_eq!(result_of(&answer)["verified"], true, "{answer}");
    let mut forged = production_json;
    if selector == "for_each" {
        forged["units"][0]["steps"]
            .as_array_mut()
            .unwrap()
            .reverse();
    } else {
        forged["units"][0]["steps"].as_array_mut().unwrap().clear();
    }
    let (answer, _) = call("verify_plan", &goal, Some(forged), u64::MAX);
    assert_eq!(answer["status"], "refused", "{answer}");
    let expected = if selector == "for_each" {
        json!({"refusal":"unit_gate_or_application_fails", "detail":{"unit":0,"reason":"policy denies the unit"}})
    } else {
        json!({"refusal":"unit_is_empty", "detail":0})
    };
    assert_eq!(
        answer["witness"],
        oracle_ops_support::object("brix.oracle.refusal@1", &expected).0,
        "forged unit did not fail as expected"
    );
    let (answer, _) = call("plot", &goal, None, 5);
    assert_eq!(answer["status"], "unfinished", "{answer}");
}

/// A goal's fresh key names the revision it is created at. A plan can create
/// one only in its first unit: the revision a later unit starts from does not
/// exist yet, so no schedule may rely on it (AR-14).
#[test]
fn a_fresh_key_is_planned_only_at_the_published_parent() {
    use brix_kb::world::categorical::execute::{plot, Plot};
    use brix_kb::world::categorical::migrate_chase::birth_of;
    use brix_kb::world::categorical::plot::Goal;
    let key = |relation: &str, text: &str| json!({"kind":"const","value":{"sort":{"kind":"key","relation":relation},"text":text}});
    let template: tc::Template = serde_json::from_value(json!({
        "left":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"r":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
        "keep":["r"],"set_attrs":{},"add":{"new":{"relation":"B","key":{"kind":"fresh","slot":"new-key"},"fields":{"of":{"kind":"var","value":"k"}}}},"preserved_alias_groups":[]})).unwrap();
    let binding: tc::Match = serde_json::from_value(
        json!({"rows":{"r":{"relation":"A","key":key("A","a")}},"bindings":{"k":key("A","a")}}),
    )
    .unwrap();
    let limits = json!({"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16});
    let mut actions = Vec::new();
    for rel in ["A", "B", "C"] {
        for change in ["add", "remove", "update"] {
            let adds = (rel, change) == ("B", "add");
            let guard = json!({"template":tc::doc_ref(&template).unwrap(),"query":{"mode":"monic","require":"unique","seed":{}},"selection":{"kind":"unique"}});
            actions.push(json!({"on":{"relation":rel,"change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":if adds {json!(["opened"])} else {json!([])},"integrity":[],"successors":[],"selection_guard":if adds {guard} else {Value::Null}}));
        }
    }
    let plain = json!({"key_field":"id","attributes":{},"arrows":{}});
    let doc = json!({"format":"brix.world.transition-schema@2","body":{"catalogue":{"relations":{"A":{"key_field":"id","attributes":{"status":"str"},"arrows":{}},"B":{"key_field":"id","attributes":{},"arrows":{"of":"A"}},"C":plain},"equations":[]},
        "policy":{"actions":actions,"immutable_fields":[],"denials":[],"gates":{"opened":{"on":{"kind":"row","relation":"B","change":"add"},"role":"authorization","requirement":{"kind":"kernel_holds","limits":limits,
            "prop":{"kind":"cmp","op":"eq","lhs":{"kind":"fixed","row":{"relation":"A","key":"a"},"field":"status"},"rhs":{"kind":"lit","value":{"kind":"str","value":"open"}}}}}}},
        "profile":tc::doc_ref(&tc::ReplayProfile::BETA1).unwrap()}});
    let policy: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
    let Run::Finished(admitted) =
        tp::admit_schema2(&policy, |_| Some(template.clone()), &mut meter()).unwrap()
    else {
        panic!("admission exhausted")
    };
    let id = |relation: &str, key: &str| RowId {
        relation: relation.into(),
        key: key.into(),
    };
    let a = |status: &str| Rows::from([(id("A", "a"), [("status".into(), status.into())].into())]);

    // Rows `now`, a goal over them and what the two planners make of it.
    struct Case {
        root: std::path::PathBuf,
        base: tc::Pin,
        now: Rows,
    }
    impl Drop for Case {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    // Replace the published A row, if any, by `now`.
    let publish = |case: &mut Case, name: &str, now: Rows| {
        let shared: Rows = case
            .now
            .keys()
            .map(|id| (id.clone(), Default::default()))
            .collect();
        let part = |rows: &Rows| rows_json(rows)["rows"].clone();
        let step: proof::StepDto = serde_json::from_value(
            json!({"form":"rule2","rule":{"left":part(&case.now),"interface":part(&shared),"right":part(&now)}}),
        )
        .unwrap();
        let request = proof::preview_steps(
            &case.root,
            case.base,
            vec![step],
            name,
            proof::Purpose::Direct,
            budget(),
        )
        .unwrap();
        case.base = proof::apply_unit(&case.root, &request, budget())
            .unwrap()
            .child;
        case.now = now;
    };
    let seeded = |name: &str, status: &str| {
        let root = std::env::temp_dir().join(format!("brix-oracle-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let base = proof::init(&root, name, admitted.policy()).unwrap();
        let mut case = Case {
            root,
            base,
            now: Rows::new(),
        };
        publish(&mut case, "seed", a(status));
        case
    };
    // `also` names a further row of C; `revise` opens the A row.
    let goal_for = |case: &Case, revise: bool, also: Option<&str>| {
        let rule = |name: &str, head: &str, fields: Value| json!({"name":name,"source_relation":"A","head_relation":head,"slot":"s","key":{"kind":"operator"},"fields":fields});
        let mut st = vec![rule("make-b", "B", json!({"of":{"kind":"source_key"}}))];
        let fresh = tc::template_fresh_key(&tc::FreshKeyPreimage {
            base: case.base,
            binding: binding.clone(),
            relation: "B".into(),
            slot: "new-key".into(),
            template: tc::doc_digest(&template).unwrap(),
        })
        .unwrap();
        let mut keys = vec![("B", fresh)];
        if let Some(c) = also {
            st.push(rule("make-c", "C", json!({})));
            keys.push(("C", c.to_owned()));
        }
        let mut spec = json!({"rewires":[],"st":st});
        if revise {
            spec["revise"] = json!([{"row":id("A","a"),"set":{"status":"open"}}]);
        }
        let goal = Goal {
            origin: case.base,
            dest_origin: case.base,
            enrolled: vec![],
            spec_ref: None,
            spec: serde_json::from_value(spec).unwrap(),
        };
        let mut binds: Vec<tc::Bind> = goal.spec.st.iter().zip(&keys).map(|(st, (relation, text))| {
            let sort = json!({"kind":"key","relation":relation});
            let birth = birth_of(st.id().unwrap(), &st.slot, &id("A", "a")).unwrap();
            serde_json::from_value(json!({"null":{"sort":sort,"birth":birth.to_hex()},"value":{"sort":sort,"text":text}})).unwrap()
        }).collect();
        binds.sort_by_key(|b| serde_json::to_string(b).unwrap());
        (goal, binds)
    };
    let ask = |case: &Case, goal: &Goal, binds: &[tc::Bind], plan: Option<Value>| {
        oracle_ops_support::note_root(&case.root);
        let array = rows_json(&case.now)["rows"].clone();
        let template_doc: Value =
            serde_json::from_slice(&tc::encode_doc(&template).unwrap()).unwrap();
        let mut inputs = vec![
            ("goal", "brix.world.migration-goal@1", json!(goal)),
            (
                "intent",
                "brix.oracle.intent@1",
                json!({"bindings":binds,"adoption_refs":[],"adoptions":[],"target":case.base}),
            ),
            (
                "schema",
                "brix.oracle.schema@1",
                doc["body"]["catalogue"].clone(),
            ),
            (
                "plan_inputs",
                "brix.oracle.plan@1",
                json!({"sources":[{"seq":case.base.revision_seq,"rows":array}],"frame":array,"now":array,"gates":[]}),
            ),
            (
                "policy",
                "brix.world.transition-schema@2",
                doc["body"].clone(),
            ),
            (
                "template",
                "brix.world.template@1",
                template_doc["body"].clone(),
            ),
            (
                "profile",
                "brix.world.replay-profile@1",
                json!(tc::ReplayProfile::BETA1),
            ),
        ];
        inputs.extend(located(&policy, &case.root, case.base.revision_seq));
        let op = if let Some(plan) = plan {
            inputs.push(("plan", "brix.world.migration-plan@1", plan));
            "verify_plan"
        } else {
            "plot"
        };
        oracle_with_limits(op, &inputs, json!({"work":u64::MAX,"firings":1000})).0
    };
    let planned = |case: &Case, goal: &Goal, binds: &[tc::Bind]| match plot(
        &case.root,
        goal,
        case.base,
        binds,
        &mut meter(),
        budget(),
    )
    .unwrap()
    {
        Run::Finished(plot) => plot,
        Run::Unfinished(stop) => panic!("production stopped: {stop:?}"),
    };
    let agreed = |case: &Case, goal: &Goal, binds: &[tc::Bind]| {
        let plan = match planned(case, goal, binds) {
            Plot::Ready(plan) => plan,
            other => panic!("production has no plan: {other:?}"),
        };
        let plan = json!(plan);
        let result = result_of(&ask(case, goal, binds, None));
        assert_eq!(result["outcome"], "ready", "{result}");
        for part in ["steps", "edges", "units"] {
            assert_eq!(result[part], plan[part], "{part}");
        }
        let answer = ask(case, goal, binds, Some(plan.clone()));
        assert_eq!(result_of(&answer)["verified"], true, "{answer}");
        plan
    };

    // The gate reads the unit's parent, so the A row must open first, and the
    // new row would then need the revision that publication will produce.
    let mut case = seeded("future-parent", "closed");
    let (goal, binds) = goal_for(&case, true, None);
    let production = planned(&case, &goal, &binds);
    assert!(matches!(production, Plot::Blocked { .. }), "{production:?}");
    let answer = ask(&case, &goal, &binds, None);
    assert_eq!(result_of(&answer)["outcome"], "blocked", "{answer}");

    // Once that revision exists, the row can be planned with its real key.
    publish(&mut case, "open", a("open"));
    let (goal, binds) = goal_for(&case, false, None);
    let plan = agreed(&case, &goal, &binds);
    assert_eq!(plan["units"].as_array().unwrap().len(), 1);

    // A schedule that creates the fresh row second is tried first when the
    // other step sorts before it. Rejecting it must not end the search.
    let case = seeded("fresh-first", "open");
    let mut orders = std::collections::BTreeSet::new();
    for n in 0..16 {
        let (goal, binds) = goal_for(&case, false, Some(&format!("c{n}")));
        let plan = agreed(&case, &goal, &binds);
        let units = plan["units"].as_array().unwrap();
        assert_eq!(units.len(), 2);
        let first = plan["steps"].as_array().unwrap();
        let fresh = first
            .iter()
            .position(|s| s["body"].to_string().contains(r#""relation":"B""#))
            .unwrap();
        assert_eq!(units[0]["steps"], json!([first[fresh]["id"]]));
        orders.insert(fresh);
        let mut swapped = plan.clone();
        swapped["units"].as_array_mut().unwrap().reverse();
        let answer = ask(&case, &goal, &binds, Some(swapped));
        assert_eq!(answer["status"], "refused", "{answer}");
        if orders.len() == 2 {
            break;
        }
    }
    assert_eq!(orders.len(), 2, "both step orders must be exercised");
}
