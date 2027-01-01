//! Production migrations whose retained goal is re-derived by the oracle.
mod oracle_ops_support;
use brix_kb::world::categorical::execute::{
    check_goal, drive_with, plot_with, BoundIntent, DriveOutcome, Finish, Plan, Plot,
};
use brix_kb::world::categorical::final_goal::FinalGoal;
use brix_kb::world::categorical::migrate_chase::{birth_of, AdoptionDoc, MEvent};
use brix_kb::world::categorical::plot::{Goal, MigrationSpec};
use brix_kb::world::transition_contract::{self as tc, doc_ref, Bind, Pin, Ref, Row, Rule2, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{
    proof_publication::v2 as proof, PreviewError, RowId, Rows, Rule,
};
use oracle_ops_support::record::{
    budget, history, inputs, journal, meter, published, rows_of, Input,
};
use oracle_ops_support::{object, oracle, oracle_with_limits, result_of, rows_json};
use serde_json::{json, Value};
use std::path::PathBuf;

struct World {
    root: PathBuf,
    policy: tp::Schema2,
}
impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn fin<T>(run: Run<T>) -> T {
    match run {
        Run::Finished(v) => v,
        Run::Unfinished(stop) => panic!("unfinished: {stop:?}"),
    }
}

fn id(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}

/// Relation, key and fields.
type Item<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn rows(items: &[Item<'_>]) -> Rows {
    items
        .iter()
        .map(|(relation, key, fields)| {
            let fields = fields
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect();
            (id(relation, key), fields)
        })
        .collect()
}

impl World {
    /// Removing a motif needs the owner to be open at the immutable parent, so
    /// a goal that also opens the owner must publish two units.
    fn new(name: &str) -> Self {
        let relation = |attributes: Value, arrows: Value| json!({"key_field":"id","attributes":attributes,"arrows":arrows});
        let relations = json!({
            "owner": relation(json!({"status":"str"}), json!({})),
            "motif": relation(json!({}), json!({})),
            "song": relation(json!({}), json!({})),
            "use": relation(json!({}), json!({"motif":"motif","song":"song"})),
            "cons": relation(json!({}), json!({"from":"motif"})),
            "track": relation(json!({}), json!({})),
            "credit": relation(json!({"role":"str"}), json!({"track":"track"})),
            "label": relation(json!({}), json!({"credit":"credit"})),
        });
        let limits = json!({"nodes":64,"extent_rows":100,"bytes":65536,"steps":100000,"depth":16});
        let gates = json!({
            "always":{"on":{"kind":"every_unit"},"role":"integrity","requirement":{"kind":"kernel_holds","prop":{"kind":"true"},"limits":limits}},
            "owner_open":{"on":{"kind":"row","relation":"motif","change":"remove"},"role":"authorization","requirement":{"kind":"kernel_holds","limits":limits,
                "prop":{"kind":"cmp","op":"eq","lhs":{"kind":"fixed","row":{"relation":"owner","key":"o"},"field":"status"},"rhs":{"kind":"lit","value":{"kind":"str","value":"open"}}}}}});
        Self::managed(name, relations, gates)
    }

    /// Every change is permitted; a gate on a row change is required for that
    /// change.
    fn managed(name: &str, relations: Value, gates: Value) -> Self {
        let mut actions = Vec::new();
        for relation in relations.as_object().unwrap().keys() {
            for change in ["add", "remove", "update"] {
                let on = json!({"kind":"row","relation":relation,"change":change});
                let gated = |role: &str| -> Vec<_> {
                    let gates = gates.as_object().unwrap().iter();
                    gates
                        .filter(|(_, g)| g["on"] == on && g["role"] == role)
                        .map(|(name, _)| name.clone())
                        .collect()
                };
                actions.push(json!({"on":{"relation":relation,"change":change},"grant":{"kind":"schema_permit","name":"open"},"authorization":gated("authorization"),"integrity":gated("integrity"),"successors":[],"selection_guard":null}));
            }
        }
        let document = json!({"format":"brix.world.transition-schema@2","body":{
            "catalogue":{"relations":relations,"equations":[]},
            "policy":{"actions":actions,"immutable_fields":[],"denials":[],"gates":gates},
            "profile":doc_ref(&tc::ReplayProfile::BETA1).unwrap()}});
        let policy: tp::Schema2 =
            tc::decode_doc_admit(&serde_json::to_vec(&document).unwrap(), &tc::WireLimits::V1)
                .unwrap();
        let admitted = fin(tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap());
        // Tests may run as threads of one process, and may choose the same name.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nth = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let own = format!("brix-oracle-intent-{name}-{}-{nth}", std::process::id());
        let root = std::env::temp_dir().join(own);
        let _ = std::fs::remove_dir_all(&root);
        proof::init(&root, name, admitted.policy()).unwrap();
        Self { root, policy }
    }

    fn head(&self) -> Pin {
        brix_kb::world::transition_preview::current_base(&self.root).unwrap()
    }

    fn publish(&self, right: Rows, key: &str) -> Pin {
        self.try_publish(right, key).unwrap()
    }

    fn try_publish(&self, right: Rows, key: &str) -> Result<Pin, PreviewError> {
        // A rule carries the rows its own rows refer to as context.
        let context: Rows = self
            .rows_at(self.head().revision_seq)
            .into_iter()
            .filter(|(id, _)| right.values().any(|f| f.values().any(|v| *v == id.key)))
            .collect();
        let list = |rows: Rows| -> Vec<Row> {
            rows.into_iter()
                .map(|(id, fields)| Row { id, fields })
                .collect()
        };
        let rule = Rule2 {
            left: list(context.clone()),
            interface: list(context.clone()),
            right: list(context.into_iter().chain(right).collect()),
        };
        let request = proof::preview_steps(
            &self.root,
            self.head(),
            vec![proof::StepDto::Rule2(rule)],
            key,
            proof::Purpose::Direct,
            budget(),
        )?;
        proof::apply_unit(&self.root, &request, budget()).map(|receipt| receipt.child)
    }

    fn rows_at(&self, seq: u64) -> Rows {
        rows_of(&self.root, seq)
    }

    /// The oracle fixture for the record that produced revision `seq`.
    fn supplied(&self, seq: u64) -> Vec<Input> {
        published(&self.root, &self.policy, seq)
    }

    fn plan(&self, goal: &Goal, intent: &BoundIntent, docs: &[AdoptionDoc]) -> Plan {
        let plot = plot_with(
            &self.root,
            goal,
            self.head(),
            intent,
            docs,
            &mut meter(),
            budget(),
        );
        match fin(plot.unwrap()) {
            Plot::Ready(plan) => plan,
            other => panic!("expected a plan: {other:?}"),
        }
    }

    /// Adopt `value` for the first class that fires at the current head.
    fn adopt(&self, goal: &Goal, prior: &[AdoptionDoc], value: &str) -> AdoptionDoc {
        let refs = refs_of(prior);
        let plan = self.plan(goal, &intent_of(goal, vec![], refs.clone()), prior);
        let log = plan.migration.unwrap().log;
        let fired = log.events.iter().find_map(|e| match e {
            MEvent::Fire { birth, .. } => Some(*birth),
            _ => None,
        });
        AdoptionDoc {
            goal: doc_ref(goal).unwrap(),
            base: self.head(),
            prior_bindings: vec![],
            prior_adoptions: refs,
            log: doc_ref(&log).unwrap(),
            birth: fired.unwrap(),
            requested_value: value.into(),
        }
    }

    /// The oracle fixture for a plan bound to the current head.
    fn planned(&self, goal: &Goal, intent: &BoundIntent, plan: &Plan) -> Vec<Input> {
        oracle_ops_support::note_root(&self.root);
        let head = self.head();
        let rows = |seq| rows_json(&self.rows_at(seq))["rows"].clone();
        let sources: Vec<_> = std::iter::once(&goal.origin)
            .chain(&goal.enrolled)
            .map(|pin| json!({"seq":pin.revision_seq,"rows":rows(pin.revision_seq)}))
            .collect();
        let mut supplied = inputs(Value::Null, &self.policy, json!(head), &self.root);
        supplied.retain(|i| !["record", "parent", "base"].contains(&i.0));
        supplied.extend([
            ("revision", "brix.oracle.revision@1", journal(&self.root, &format!("{}.json", head.revision_seq))),
            ("history", "brix.oracle.history@1", history(&self.root, head.revision_seq)),
            ("goal", "brix.world.migration-goal@1", json!(goal)),
            ("intent", "brix.oracle.intent@1", json!({"bindings":intent.bindings,"adoption_refs":intent.adoptions,"adoptions":[],"target":head})),
            ("plan_inputs", "brix.oracle.plan@1", json!({
                "sources":sources,
                "frame":rows(goal.origin.revision_seq),"now":rows(head.revision_seq),"gates":[]})),
            ("plan", "brix.world.migration-plan@1", json!(plan)),
        ]);
        supplied
    }

    fn accept(&self, seq: u64) {
        let (answer, _) = oracle("record", &self.supplied(seq));
        assert_eq!(answer["status"], "completed", "{}", why(&answer));
        let result = result_of(&answer);
        assert_eq!(result["verification"]["verified"], true);
        assert_eq!(result["verification"]["intent_checked"], true);
    }

    /// Publish the whole goal and replay every edge with production's own
    /// verifier, then return the first and last migration revisions.
    fn migrate(&self, goal: &Goal, intent: &BoundIntent, docs: &[AdoptionDoc]) -> (u64, u64) {
        let first = self.head().revision_seq + 1;
        let report = drive_with(&self.root, goal, intent, docs, &mut meter(), budget(), 8).unwrap();
        assert!(
            matches!(report.outcome, DriveOutcome::Satisfied(_)),
            "{:?}",
            report.outcome
        );
        for receipt in &report.committed {
            let edge = proof::Edge {
                parent: receipt.parent,
                child: receipt.child,
                request: receipt.request_digest,
                record: receipt.record_digest,
                result: receipt.result_digest,
            };
            proof::verify_edge(&self.root, &edge, budget()).expect("the published edge replays");
        }
        (first, self.head().revision_seq)
    }
}

/// Refusal witnesses are digests, so name the one a fixture produced.
fn why(answer: &Value) -> String {
    let known = [
        "intent_goal_sets_not_canonical",
        "intent_names_another_goal",
        "finish_spec_differs_from_the_retained_goal",
        "finish_goal_differs_from_the_retained_goal",
        "finish_spec_violated",
        "finish_check_mismatch",
        "gate_report_mismatch",
        "history_does_not_reach_the_base",
    ];
    let name = known.iter().find(|k| refusal(k) == answer["witness"]);
    format!("{answer} {name:?}")
}

fn refusal(reason: &str) -> Value {
    object("brix.oracle.refusal@1", &json!({ "refusal": reason })).0
}

/// Every edit must be refused, for the stated reason when one is given.
fn refuse(good: &[Input], input: &str, edit: impl Fn(&mut Value), reason: &str) {
    let mut bad = good.to_vec();
    let body = &mut bad.iter_mut().find(|i| i.0 == input).unwrap().2;
    let before = body.clone();
    edit(body);
    assert_ne!(*body, before, "{reason}: the edit changed nothing");
    let (answer, _) = oracle("record", &bad);
    assert_eq!(answer["status"], "refused", "{reason}: {answer}");
    assert_eq!(
        answer["witness"],
        refusal(reason),
        "{reason}: {}",
        why(&answer)
    );
}

/// The digest a finish report carries for its final-goal obligations.
fn final_goal_digest(goal: &Value) -> String {
    let goal: FinalGoal = serde_json::from_value(goal.clone()).unwrap();
    let mut writer = brix_canon::CanonWriter::new();
    writer.write_tag("brix.world.finish-goal@1");
    writer.write_bytes(&serde_json::to_vec(&goal).unwrap());
    writer.digest(brix_canon::Domain::Value).to_hex()
}

fn goal_of(origin: Pin, enrolled: Vec<Pin>, spec: Value) -> Goal {
    Goal {
        origin,
        dest_origin: origin,
        enrolled,
        spec_ref: None,
        spec: serde_json::from_value::<MigrationSpec>(spec).unwrap(),
    }
}

fn intent_of(goal: &Goal, bindings: Vec<Bind>, adoptions: Vec<Ref>) -> BoundIntent {
    BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings,
        adoptions,
    }
}

fn refs_of(docs: &[AdoptionDoc]) -> Vec<Ref> {
    let mut refs: Vec<_> = docs.iter().map(|d| doc_ref(d).unwrap()).collect();
    refs.sort_by_key(|r| r.digest);
    refs
}

fn row(relation: &str, key: &str) -> Value {
    json!({"relation":relation,"key":key})
}

/// Two replaceable motifs. Each goal keeps only the steps its own case needs.
fn motif_world(name: &str, extra: &[Item<'_>]) -> (World, Pin) {
    let w = World::new(name);
    let mut seed = rows(&[
        ("owner", "o", &[("status", "closed")]),
        ("motif", "draft-a", &[]),
        ("motif", "draft-b", &[]),
        ("motif", "final-a", &[]),
        ("motif", "final-b", &[]),
        ("song", "s1", &[]),
    ]);
    seed.extend(rows(extra));
    let origin = w.publish(seed, "seed");
    (w, origin)
}

fn rewire_spec(rewires: &[(&str, &str)]) -> Value {
    json!({
        "rewires": rewires.iter().map(|(v, i)| json!({"victim":row("motif", v),"into":row("motif", i)})).collect::<Vec<_>>(),
        "revise": [{"row":row("owner","o"),"set":{"status":"open"}}],
    })
}

#[test]
fn continued_and_finished_units_are_rederived_from_the_retained_goal() {
    let (w, origin) = motif_world("units", &[("cons", "c1", &[("from", "draft-a")])]);
    // A use that arrives later enters the goal through an enrolled pin, and an
    // unrelated revision separates that pin from the base.
    let enrolled = w.publish(
        rows(&[("use", "u2", &[("motif", "draft-a"), ("song", "s1")])]),
        "late-use",
    );
    w.publish(rows(&[("song", "s3", &[])]), "foreign");
    let mut spec = rewire_spec(&[("draft-a", "final-a")]);
    spec["retire"] = json!([{"relation":"cons","arrow":"from","victim":row("motif","draft-a")}]);
    let goal = goal_of(origin, vec![enrolled], spec);
    let (first, last) = w.migrate(&goal, &intent_of(&goal, vec![], vec![]), &[]);
    assert_eq!(last, first + 1, "the parent gate forces a Continue");
    w.accept(first);
    w.accept(last);

    let unit = w.supplied(first);
    let done = w.supplied(last);
    assert_eq!(unit[0].2["request"]["purpose"]["kind"], "continue");
    assert_eq!(done[0].2["request"]["purpose"]["kind"], "finish");
    let published_goal = &done[0].2["request"]["purpose"]["goal"];
    assert_eq!(
        done[0].2["finish"]["goal"],
        json!(final_goal_digest(published_goal))
    );
    // A gated finish cannot shed the goal it was published for, even when the
    // finish report's own digest of the goal is restated to match.
    let shed = |r: &mut Value| {
        let request = r["request"].as_object_mut().unwrap();
        request.remove("intent").unwrap();
        let goal = request["purpose"]["goal"].as_object_mut().unwrap();
        goal.remove("intent").unwrap();
        final_goal_digest(&json!(goal))
    };
    refuse(
        &done,
        "record",
        |r| {
            shed(r);
        },
        "finish_check_mismatch",
    );
    refuse(
        &done,
        "record",
        |r| {
            let digest = shed(r);
            assert_ne!(r["finish"]["goal"], json!(digest));
            r["finish"]["goal"] = json!(digest);
        },
        "gate_report_mismatch",
    );
    // The history must be the base's own, complete down to every source pin.
    refuse(
        &done,
        "history",
        |h| h["revisions"][1]["timestamp"] = json!("altered"),
        "history_does_not_reach_the_base",
    );
    refuse(
        &done,
        "history",
        |h| {
            h["revisions"].as_array_mut().unwrap().remove(2);
        },
        "history_does_not_reach_the_base",
    );
    refuse(
        &done,
        "history",
        |h| h["snapshots"][1]["rows"][0]["fields"] = json!({"status":"x"}),
        "history_does_not_reach_the_base",
    );
    refuse(
        &done,
        "history",
        |h| {
            h["snapshots"].as_array_mut().unwrap().remove(2);
        },
        "intent_pin_rows_not_supplied",
    );
    refuse(
        &done,
        "history",
        |h| *h = json!({"revisions":[],"snapshots":[]}),
        "intent_pin_is_not_an_authenticated_ancestor",
    );
    // A valid finish must not be replayed as evidence for another goal, and a
    // subset of the obligations is not the goal.
    let request = |edit: fn(&mut Value)| move |r: &mut Value| edit(&mut r["request"]);
    refuse(
        &done,
        "record",
        request(|r| r["intent"]["goal"]["enrolled"] = json!([])),
        "intent_names_another_goal",
    );
    refuse(
        &unit,
        "record",
        request(|r| r["intent"]["goal"]["spec"]["revise"][0]["set"]["status"] = json!("ajar")),
        "intent_names_another_goal",
    );
    refuse(
        &done,
        "record",
        request(|r| {
            r["purpose"]["spec"]["denials"]
                .as_array_mut()
                .unwrap()
                .pop();
        }),
        "finish_spec_differs_from_the_retained_goal",
    );
    refuse(
        &done,
        "record",
        request(|r| {
            r["purpose"]["goal"]["frame"].as_array_mut().unwrap().pop();
        }),
        "finish_goal_differs_from_the_retained_goal",
    );
    refuse(
        &done,
        "record",
        request(|r| {
            r["purpose"]["goal"]
                .as_object_mut()
                .unwrap()
                .remove("intent");
        }),
        "retained_goal_is_not_named",
    );
    refuse(
        &done,
        "record",
        request(|r| {
            r.as_object_mut().unwrap().remove("intent");
        }),
        "named_goal_is_not_retained",
    );
    refuse(
        &unit,
        "record",
        request(|r| {
            r.as_object_mut().unwrap().remove("intent");
        }),
        "named_goal_is_not_retained",
    );
    refuse(
        &unit,
        "record",
        request(|r| r["purpose"] = json!({"kind":"direct"})),
        "retained_goal_is_not_named",
    );
    // An exhausted budget is never a verdict, wherever it runs out.
    let status = |work: u64| oracle_with_limits("record", &done, json!({ "work": work })).0;
    let enough = (0..)
        .step_by(7)
        .find(|work| status(*work)["status"] != "unfinished")
        .unwrap();
    assert!(enough > 100, "the retained goal is charged for: {enough}");
    assert_eq!(status(enough)["status"], "completed");
}

/// Spec lists are sets, so their declaration order cannot decide whether a
/// published migration still replays from its stored goal.
#[test]
fn declaration_order_of_a_goal_does_not_change_its_replay() {
    let (w, origin) = motif_world("order", &[]);
    let goal = goal_of(
        origin,
        vec![],
        rewire_spec(&[("draft-b", "final-b"), ("draft-a", "final-a")]),
    );
    let (first, last) = w.migrate(&goal, &intent_of(&goal, vec![], vec![]), &[]);
    w.accept(first);
    w.accept(last);
}

fn credit_spec(key: Value) -> Value {
    let var = |n: &str| json!({"kind":"var","name":n});
    let credit = json!([{"relation":"credit","key":var("c"),"fields":{"track":var("t")}}]);
    json!({
        "rewires": [],
        "st": [{"name":"credit","source_relation":"track","head_relation":"credit","slot":"credit","key":key,
            "fields":{"track":{"kind":"source_key"},"role":{"kind":"const","value":"mix"}}}],
        "target_tgds": [{"name":"labelled","body":credit,"head":[{"relation":"label","key":var("l"),"fields":{"credit":var("c")}}],"exists":{"l":"label/"}}],
        "egds": [{"name":"one-credit","body":[credit[0], {"relation":"credit","key":var("d"),"fields":{"track":var("t")}}],"a":var("c"),"b":var("d")}],
        "denials": [{"name":"no-unmixed","body":[{"relation":"credit","key":var("c"),"fields":{"role":{"kind":"const","value":"unmixed"}}}]}],
    })
}

#[test]
fn generated_and_bound_classes_are_rederived_from_the_retained_goal() {
    for bound in [false, true] {
        let w = World::new(if bound { "bound" } else { "generated" });
        let origin = w.publish(rows(&[("track", "t1", &[])]), "seed");
        let key = if bound {
            json!({"kind":"operator"})
        } else {
            json!({"kind":"skolem","prefix":"credit/"})
        };
        let goal = goal_of(origin, vec![], credit_spec(key));
        let st = &goal.spec.st[0];
        let birth = birth_of(st.id().unwrap(), &st.slot, &id("track", "t1")).unwrap();
        let sort = json!({"kind":"key","relation":"credit"});
        let bind: Bind = serde_json::from_value(
            json!({"null":{"sort":sort,"birth":birth.to_hex()},"value":{"sort":sort,"text":"c-1"}}),
        )
        .unwrap();
        let bindings = if bound { vec![bind] } else { vec![] };
        let (first, last) = w.migrate(&goal, &intent_of(&goal, bindings, vec![]), &[]);
        assert_eq!(first, last);
        w.accept(last);
        let done = w.supplied(last);
        refuse(
            &done,
            "record",
            |r| r["request"]["purpose"]["goal"]["st"][0]["item"] = json!("st:other"),
            "finish_goal_differs_from_the_retained_goal",
        );
        if bound {
            refuse(
                &done,
                "record",
                |r| {
                    r["request"]["purpose"]["goal"]["intent"]["bindings"][0]["value"]["text"] =
                        json!("c-2")
                },
                "finish_spec_differs_from_the_retained_goal",
            );
        }
    }
}

#[test]
fn an_adoption_is_replayed_at_its_own_historical_base() {
    let w = World::new("adopted");
    let origin = w.publish(rows(&[("track", "t1", &[])]), "seed");
    let goal = goal_of(
        origin,
        vec![],
        credit_spec(json!({"kind":"skolem","prefix":"credit/"})),
    );
    let plain = intent_of(&goal, vec![], vec![]);
    let observed = w.publish(rows(&[("track", "other", &[])]), "after-origin");
    let Plot::Ready(plan) = fin(plot_with(
        &w.root,
        &goal,
        observed,
        &plain,
        &[],
        &mut meter(),
        budget(),
    )
    .unwrap()) else {
        panic!("the unbound goal is ready")
    };
    let log = &plan.migration.as_ref().unwrap().log;
    let birth = log
        .events
        .iter()
        .find_map(|e| match e {
            MEvent::Fire { birth, .. } => Some(*birth),
            _ => None,
        })
        .unwrap();
    let doc = AdoptionDoc {
        goal: plain.goal.clone(),
        base: observed,
        prior_bindings: vec![],
        prior_adoptions: vec![],
        log: doc_ref(log).unwrap(),
        birth,
        requested_value: "c-a".into(),
    };
    let intent = intent_of(&goal, vec![], vec![doc_ref(&doc).unwrap()]);
    // HEAD moves on after the adoption was agreed.
    w.publish(rows(&[("song", "s1", &[])]), "foreign");
    let (_, last) = w.migrate(&goal, &intent, std::slice::from_ref(&doc));
    w.accept(last);

    let done = w.supplied(last);
    refuse(
        &done,
        "history",
        |h| {
            h["snapshots"].as_array_mut().unwrap().remove(2);
        },
        "intent_pin_rows_not_supplied",
    );
    refuse(
        &done,
        "record",
        |r| {
            r["request"]["intent"]
                .as_object_mut()
                .unwrap()
                .remove("adoption_docs");
        },
        "intent_adoption_document_missing",
    );
    refuse(
        &done,
        "record",
        |r| {
            let docs = r["request"]["intent"]["adoption_docs"]
                .as_array_mut()
                .unwrap();
            let mut extra = docs[0].clone();
            extra["requested_value"] = json!("c-b");
            docs.push(extra);
        },
        "intent_adoption_document_unreferenced",
    );
    // A consistently re-addressed document must still replay.
    for (field, value, reason) in [
        (
            "log",
            json!({"format":"brix.world.chase-log@1","digest":"00".repeat(32)}),
            "intent_adoption_log_does_not_replay",
        ),
        ("base", json!(origin), "intent_adoption_log_does_not_replay"),
        (
            "birth",
            json!("00".repeat(32)),
            "intent_adopted_class_did_not_fire",
        ),
        (
            "goal",
            json!({"format":"brix.world.migration-goal@1","digest":"00".repeat(32)}),
            "intent_adoption_is_for_another_goal",
        ),
    ] {
        refuse(
            &done,
            "record",
            |r| {
                let request = &mut r["request"];
                let doc = &mut request["intent"]["adoption_docs"][0];
                doc[field] = value.clone();
                let address = object("brix.world.binding-adoption@1", doc).0;
                request["purpose"]["goal"]["intent"]["adoptions"] = json!([address]);
            },
            reason,
        );
    }
}

/// A goal with no source rules has no classes, so nothing can reference a
/// retained adoption document and none may be published with it.
#[test]
fn an_unreferenced_adoption_document_is_refused_without_source_rules() {
    let (w, origin) = motif_world("stray", &[]);
    let goal = goal_of(origin, vec![], rewire_spec(&[("draft-a", "final-a")]));
    let intent = intent_of(&goal, vec![], vec![]);
    let stray = AdoptionDoc {
        goal: intent.goal.clone(),
        base: origin,
        prior_bindings: vec![],
        prior_adoptions: vec![],
        log: intent.goal.clone(),
        birth: intent.goal.digest,
        requested_value: "anything".into(),
    };
    let request = proof::preview_steps_with_intent(
        &w.root,
        origin,
        vec![proof::StepDto::Rule(Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right: rows(&[("song", "s9", &[])]),
        })],
        "stray",
        proof::Purpose::Continue {
            goal: intent.goal.clone(),
            bindings: vec![],
            adoptions: vec![],
        },
        Some(Box::new(proof::RetainedIntent {
            goal,
            adoption_docs: vec![stray],
        })),
        budget(),
    );
    assert!(request.is_err(), "an unverified document was retained");
}

/// A plan's adoptions are replayed from the documents it retains, each at its
/// own historical base and under the adoptions agreed before it.
#[test]
fn a_plan_with_chained_adoptions_is_verified_against_its_history() {
    let w = World::new("planned");
    let origin = w.publish(rows(&[("track", "t1", &[]), ("track", "t2", &[])]), "seed");
    let goal = goal_of(
        origin,
        vec![],
        credit_spec(json!({"kind":"skolem","prefix":"credit/"})),
    );
    w.publish(rows(&[("song", "s1", &[])]), "after-origin");
    let first = w.adopt(&goal, &[], "c-a");
    w.publish(rows(&[("song", "s2", &[])]), "between");
    let second = w.adopt(&goal, std::slice::from_ref(&first), "c-b");
    w.publish(rows(&[("song", "s3", &[])]), "foreign");
    let docs = [first, second];
    let intent = intent_of(&goal, vec![], refs_of(&docs));
    let plan = w.plan(&goal, &intent, &docs);
    let good = w.planned(&goal, &intent, &plan);
    let verified = |inputs: &[Input]| {
        let (answer, _) = oracle("verify_plan", inputs);
        assert_eq!(result_of(&answer)["verified"], true, "{answer}");
    };
    verified(&good);

    let edited = |input: &str, edit: &dyn Fn(&mut Value)| {
        let mut bad = good.clone();
        let body = &mut bad.iter_mut().find(|i| i.0 == input).unwrap().2;
        let before = body.clone();
        edit(body);
        assert_ne!(*body, before, "the edit changed nothing");
        bad
    };
    let refused = |inputs: &[Input], reason: &str| {
        let (answer, _) = oracle("verify_plan", inputs);
        assert_eq!(answer["status"], "refused", "{reason}: {answer}");
        let detailed = json!({"refusal":reason,"detail":null});
        let detailed = object("brix.oracle.refusal@1", &detailed).0;
        assert!(
            [refusal(reason), detailed].contains(&answer["witness"]),
            "{reason}: {}",
            why(&answer)
        );
    };
    // The assignment may be spelled out, but only as documented.
    let spelled = |value: &str| {
        let of = |doc: &AdoptionDoc, value: &str| json!({"birth":doc.birth.to_hex(),"value":value,"adoption":doc_ref(doc).unwrap()});
        json!([of(&docs[1], "c-b"), of(&docs[0], value)])
    };
    verified(&edited("intent", &|i| i["adoptions"] = spelled("c-a")));
    refused(
        &edited("intent", &|i| i["adoptions"] = spelled("c-z")),
        "intent_adoptions_are_not_the_documented_ones",
    );
    // Without the world's history nothing can be replayed.
    for (missing, reason) in [
        ("world", "world_not_supplied"),
        ("history", "intent_pin_is_not_an_authenticated_ancestor"),
    ] {
        let mut bad = good.clone();
        bad.retain(|i| i.0 != missing);
        refused(&bad, reason);
    }
    refused(
        &edited("history", &|h| {
            h["snapshots"].as_array_mut().unwrap().remove(2);
        }),
        "intent_pin_rows_not_supplied",
    );
    refused(
        &edited("history", &|h| {
            h["revisions"][1]["timestamp"] = json!("altered")
        }),
        "history_does_not_reach_the_base",
    );
    // The plan must have been derived from the rows of the pins it names.
    let extra = json!({"id":{"relation":"song","key":"never"},"fields":{}});
    let push = |list: &mut Value| list.as_array_mut().unwrap().push(extra.clone());
    refused(
        &edited("plan_inputs", &|p| push(&mut p["now"])),
        "parent_revision_mismatch",
    );
    for field in ["frame", "sources"] {
        refused(
            &edited("plan_inputs", &|p| match field {
                "frame" => push(&mut p["frame"]),
                _ => push(&mut p["sources"][0]["rows"]),
            }),
            "plan_rows_are_not_those_of_its_pins",
        );
    }
    let retained = |edit: &dyn Fn(&mut Vec<Value>)| {
        edited("plan", &|p| {
            edit(p["migration"]["adoption_docs"].as_array_mut().unwrap())
        })
    };
    refused(
        &retained(&|docs| {
            docs.pop();
        }),
        "intent_adoption_document_missing",
    );
    refused(
        &retained(&|docs| docs.reverse()),
        "intent_adoptions_not_canonical",
    );
    let address = |doc: &Value| object("brix.world.binding-adoption@1", doc).0;
    let sorted = |docs: &mut Vec<Value>| {
        docs.sort_by_key(|d| address(d)["digest"].as_str().unwrap().to_owned())
    };
    refused(
        &retained(&|docs| {
            let mut stray = docs[0].clone();
            stray["requested_value"] = json!("c-stray");
            docs.push(stray);
            sorted(docs);
        }),
        "intent_adoption_document_unreferenced",
    );
    // A document readdressed everywhere it is named must still replay.
    let last = json!(docs[1]);
    for (field, value, reason) in [
        (
            "log",
            json!({"format":"brix.world.chase-log@1","digest":"00".repeat(32)}),
            "intent_adoption_log_does_not_replay",
        ),
        // Its predecessor would then have been agreed later than itself.
        (
            "base",
            json!(origin),
            "intent_adoption_base_outside_goal_history",
        ),
        (
            "birth",
            json!(docs[0].birth.to_hex()),
            "intent_adopted_class_did_not_fire",
        ),
    ] {
        let mut forged = last.clone();
        forged[field] = value;
        let mut all = vec![json!(docs[0]), forged];
        sorted(&mut all);
        let refs: Vec<_> = all.iter().map(address).collect();
        let mut bad = edited("plan", &|p| {
            p["migration"]["adoption_docs"] = json!(all);
            p["adoptions"] = json!(refs);
        });
        let named = &mut bad.iter_mut().find(|i| i.0 == "intent").unwrap().2;
        named["adoption_refs"] = json!(refs);
        refused(&bad, reason);
    }

    // The same assignment, published and verified as a record.
    let (_, done) = w.migrate(&goal, &intent, &docs);
    w.accept(done);
}

/// The Studio managed policy over a draft motif with `uses` uses, the last of
/// which arrives after the goal's origin and joins through its own pin.
fn studio_world(name: &str, uses: usize) -> (World, Goal) {
    studio_with_extent(name, uses, 256)
}

fn studio_with_extent(name: &str, uses: usize, extent: u64) -> (World, Goal) {
    studio_with(name, uses, extent, |_| {})
}

/// `edit` may change the policy's gates.
fn studio_with(
    name: &str,
    uses: usize,
    extent: u64,
    edit: impl FnOnce(&mut Value),
) -> (World, Goal) {
    try_studio_with(name, uses, extent, edit).unwrap()
}

/// An error means that the gates do not even permit the rows to start from.
fn try_studio_with(
    name: &str,
    uses: usize,
    extent: u64,
    edit: impl FnOnce(&mut Value),
) -> Result<(World, Goal), PreviewError> {
    const RETIRE: &str = "input status: Str\n\
        input uses: Int\n\
        propose allow() priority 1 when status == \"draft\" && uses == 0 = true\n\
        propose deny() priority 2 when true = false\n\
        commit c from (allow, deny)\n";
    let relation = |attributes: Value, arrows: Value| json!({"key_field":"id","attributes":attributes,"arrows":arrows});
    let relations = json!({
        "motif": relation(json!({"status":"str"}), json!({})),
        "song": relation(json!({}), json!({})),
        "use": relation(json!({}), json!({"motif":"motif","song":"song"})),
        "cons": relation(json!({}), json!({"from":"motif","into":"motif"})),
    });
    // No use still points at the motif that `other` names.
    let unused = |other: Value| {
        json!({"kind":"kernel_holds",
            "limits":{"nodes":4096,"extent_rows":extent,"bytes":65536,"steps":100000,"depth":64},
            "prop":{"kind":"for_all","var":"u","scope":{"kind":"all","relation":"use"},"body":{"kind":"cmp","op":"ne",
                "lhs":{"kind":"field","var":{"kind":"bound","name":"u"},"arrows":["motif"],"field":"id"},"rhs":other}}})
    };
    let subject = |arrows: Value| json!({"kind":"field","var":{"kind":"subject"},"arrows":arrows,"field":"id"});
    let removal = |relation: &str| json!({"kind":"row","relation":relation,"change":"remove"});
    let profile = brix_kb::world::transition_preview::proof_gate::decision::profile_ref();
    let gates = json!({
        "retire_only_unreferenced_drafts":{"on":removal("motif"),"role":"authorization","requirement":{
            "kind":"decision_allows","source":RETIRE,"profile":profile,"inputs":{
                "status":{"ty":"str","read":{"kind":"subject","field":"status"}},
                "uses":{"ty":"int","read":{"kind":"incoming_count","relation":"use","arrow":"motif"}}}}},
        "retire_motif_empty_incoming":{"on":removal("motif"),"role":"authorization","requirement":unused(subject(json!([])))},
        "directive_removal_guard":{"on":removal("cons"),"role":"authorization","requirement":unused(subject(json!(["from"])))},
        "successor_guard":{"on":{"kind":"finish_integrity"},"role":"integrity","requirement":unused(json!({"kind":"lit","value":{"kind":"str","value":"draft"}}))},
    });
    let mut gates = gates;
    edit(&mut gates);
    let w = World::managed(name, relations, gates);
    let keys: Vec<String> = (1..=uses).map(|n| format!("u{n}")).collect();
    let used = |key| ("use", key, &[("motif", "draft"), ("song", "s1")][..]);
    let (last, first) = keys.split_last().unwrap();
    let mut seed = vec![
        ("motif", "draft", &[("status", "draft")][..]),
        ("motif", "final", &[("status", "canonical")][..]),
        ("cons", "c1", &[("from", "draft"), ("into", "final")][..]),
        ("song", "s1", &[][..]),
    ];
    seed.extend(first.iter().map(|key| used(key.as_str())));
    let origin = w.try_publish(rows(&seed), "seed")?;
    let late = w.try_publish(rows(&[used(last)]), "late-use")?;
    let goal = goal_of(
        origin,
        vec![late],
        json!({
            "rewires":[{"victim":row("motif","draft"),"into":row("motif","final")}],
            "retire":[{"relation":"cons","arrow":"from","victim":row("motif","draft")}],
        }),
    );
    Ok((w, goal))
}

/// A gate on the rows a step leaves may hold only after other steps of the same
/// unit. Being refused too early in a unit must not bar the step from it.
#[test]
fn a_step_may_wait_for_other_steps_of_its_unit() {
    let relation = |arrows: Value| json!({"key_field":"id","attributes":{},"arrows":arrows});
    let relations = json!({
        "motif": relation(json!({})),
        "song": relation(json!({})),
        "use": relation(json!({"motif":"motif","song":"song"})),
        "cons": relation(json!({"from":"motif"})),
    });
    let limits = json!({"nodes":4096,"extent_rows":256,"bytes":65536,"steps":100000,"depth":64});
    let gates = json!({"directive_goes_after_the_uses":{
        "on":{"kind":"row","relation":"cons","change":"remove"},"role":"integrity",
        "requirement":{"kind":"kernel_holds","limits":limits,"prop":{
            "kind":"for_all","var":"u","scope":{"kind":"all","relation":"use"},"body":{"kind":"cmp","op":"ne",
                "lhs":{"kind":"field","var":{"kind":"bound","name":"u"},"arrows":["motif"],"field":"id"},
                "rhs":{"kind":"lit","value":{"kind":"str","value":"draft"}}}}}}});
    let w = World::managed("wait", relations, gates);
    let origin = w.publish(
        rows(&[
            ("motif", "draft", &[]),
            ("motif", "final", &[]),
            ("cons", "c1", &[("from", "draft")]),
            ("song", "s1", &[]),
            ("use", "u1", &[("motif", "draft"), ("song", "s1")]),
            ("use", "u2", &[("motif", "draft"), ("song", "s1")]),
            ("use", "u3", &[("motif", "draft"), ("song", "s1")]),
        ]),
        "seed",
    );
    let goal = goal_of(
        origin,
        vec![],
        json!({
            "rewires":[{"victim":row("motif","draft"),"into":row("motif","final")}],
            "retire":[{"relation":"cons","arrow":"from","victim":row("motif","draft")}],
        }),
    );
    let intent = intent_of(&goal, vec![], vec![]);
    let plan = w.plan(&goal, &intent, &[]);
    let planned: Vec<_> = plan
        .units
        .iter()
        .flat_map(|u| &u.steps)
        .map(|id| id.0)
        .collect();
    let listed: Vec<_> = plan.steps.iter().map(|s| s.id).collect();
    assert_eq!((plan.units.len(), planned.len()), (1, 8));
    assert_ne!(
        planned, listed,
        "the first order tried must be a refused one"
    );
    let (answer, _) = oracle("verify_plan", &w.planned(&goal, &intent, &plan));
    assert_eq!(answer["status"], "completed", "{}", why(&answer));
    let (first, last) = w.migrate(&goal, &intent, &[]);
    assert_eq!(first, last);
    w.accept(last);
}

/// Two steps for each use, one for the motif and one for its directive. Every
/// published record is replayed by production and verified by the oracle.
#[test]
fn a_motif_with_many_uses_is_replaced_and_verified() {
    let (w, goal) = studio_world("many-uses", 8);
    let plan = w.plan(&goal, &intent_of(&goal, vec![], vec![]), &[]);
    let sizes: Vec<_> = plan.units.iter().map(|u| u.steps.len()).collect();
    assert_eq!(sizes, [16, 2]);
    let intent = intent_of(&goal, vec![], vec![]);
    let (answer, _) = oracle("verify_plan", &w.planned(&goal, &intent, &plan));
    assert_eq!(answer["status"], "completed", "{}", why(&answer));
    let (first, last) = w.migrate(&goal, &intent, &[]);
    assert_eq!(last, first + 1);
    w.accept(first);
    w.accept(last);
}

/// The Studio motif replacement under its own policy: a finite decision and two
/// quantified formulas authorize the removals, and a fourth gate guards the
/// result. Every published record must be verified, one kind of evidence
/// beside the other.
#[test]
fn the_studio_motif_replacement_is_verified_record_by_record() {
    let (w, goal) = studio_world("studio", 2);
    let (first, last) = w.migrate(&goal, &intent_of(&goal, vec![], vec![]), &[]);
    assert_eq!(last, first + 1, "the removals wait for the replaced uses");
    w.accept(first);
    w.accept(last);

    let done = w.supplied(last);
    let mut kinds = std::collections::BTreeMap::new();
    let mut count = |value: &Value| {
        let kind = value["evidence"]["kind"].as_str().unwrap().to_owned();
        *kinds.entry(kind).or_insert(0) += 1;
    };
    visit(&done[0].2, &mut count);
    assert_eq!(kinds.keys().collect::<Vec<_>>(), ["decision", "kernel"]);
    // The first unit's parent still has uses of the draft, so its rows cannot
    // support the decision to retire it.
    refuse(
        &done,
        "parent",
        |p| *p = rows_json(&w.rows_at(first - 1)),
        "parent_revision_mismatch",
    );
}

fn visit(value: &Value, report: &mut impl FnMut(&Value)) {
    match value {
        Value::Object(fields) => {
            if fields.contains_key("evidence") {
                report(value);
            }
            fields.values().for_each(|v| visit(v, report));
        }
        Value::Array(items) => items.iter().for_each(|v| visit(v, report)),
        _ => {}
    }
}

/// The steps of each unit and the rows it starts from and ends at.
fn units_of(units: &Value) -> Value {
    let unit = |u: &Value| json!([u["steps"], u["before"], u["after"]]);
    units.as_array().unwrap().iter().map(unit).collect()
}

/// What production and the oracle each say about planning `goal` now.
fn planned_by_both(w: &World, goal: &Goal) -> [Value; 2] {
    let intent = intent_of(goal, vec![], vec![]);
    let head = w.head();
    let plot = plot_with(&w.root, goal, head, &intent, &[], &mut meter(), budget());
    let production = match plot.unwrap() {
        Run::Finished(Plot::Ready(plan)) => json!({"ready":units_of(&json!(plan.units))}),
        Run::Finished(Plot::Blocked { .. }) => json!("blocked"),
        Run::Finished(Plot::Satisfied(_)) => json!("satisfied"),
        Run::Unfinished(stop) => json!({"unfinished":stop.limit}),
        other => panic!("{other:?}"),
    };
    oracle_ops_support::note_root(&w.root);
    let rows = |seq| rows_json(&w.rows_at(seq))["rows"].clone();
    let sources: Vec<_> = std::iter::once(&goal.origin)
        .chain(&goal.enrolled)
        .map(|pin| json!({"seq":pin.revision_seq,"rows":rows(pin.revision_seq)}))
        .collect();
    let mut supplied = inputs(Value::Null, &w.policy, json!(head), &w.root);
    supplied.retain(|i| !["record", "parent", "base"].contains(&i.0));
    supplied.extend([
        ("goal", "brix.world.migration-goal@1", json!(goal)),
        (
            "intent",
            "brix.oracle.intent@1",
            json!({"bindings":[],"adoption_refs":[],"adoptions":[],"target":head}),
        ),
        (
            "plan_inputs",
            "brix.oracle.plan@1",
            json!({"sources":sources,
            "frame":rows(goal.origin.revision_seq),"now":rows(head.revision_seq),"gates":[]}),
        ),
    ]);
    let (answer, _) = oracle("plot", &supplied);
    let oracle = if answer["status"] == "completed" {
        let plot = result_of(&answer);
        match plot["outcome"].as_str().unwrap() {
            "ready" => json!({"ready":units_of(&plot["units"])}),
            other => json!(other),
        }
    } else {
        json!({"unfinished":answer["stop"]["limit"]})
    };
    [production, oracle]
}

/// The gates' names decide the order they are asked in and nothing else: a gate
/// that cannot be decided never hides one that refuses, and a unit it leaves
/// open is not the end when the units after it are refused.
#[test]
fn the_order_of_the_gates_never_changes_the_plan() {
    let limits = |extent: u64| json!({"nodes":4096,"extent_rows":extent,"bytes":65536,"steps":100000,"depth":64});
    // Holds, but only where there are few enough uses to look at.
    let counts_uses = move |on: Value, extent: u64| {
        json!({"on":on,"role":"integrity","requirement":{"kind":"kernel_holds","limits":limits(extent),
            "prop":{"kind":"for_all","var":"u","scope":{"kind":"all","relation":"use"},"body":{"kind":"true"}}}})
    };
    let never = json!({"on":{"kind":"row","relation":"motif","change":"remove"},"role":"authorization",
        "requirement":{"kind":"kernel_holds","limits":limits(256),"prop":{"kind":"false"}}});
    const DECISION: &str = "retire_only_unreferenced_drafts";
    const FORMULA: &str = "retire_motif_empty_incoming";
    type Edit<'a> = &'a (dyn Fn(&mut Value) + Sync);
    let cases: [(&str, [&str; 3], Edit<'_>, &str); 4] = [
        // Until the uses are moved the decision refuses to retire the motif,
        // and there are too many of them for the formula.
        (
            "step",
            [DECISION, FORMULA, "successor_guard"],
            &|gates| {
                let formula = &mut gates[FORMULA]["requirement"];
                formula["limits"] = limits(1);
                formula["prop"]["scope"] = json!({"kind":"incoming","relation":"use","arrow":"motif","target":{"kind":"subject"}});
            },
            "ready",
        ),
        // Moving only some uses leaves too many of them, but the motif cannot
        // be retired after that anyway.
        (
            "dead-end",
            [DECISION, "counts", "successor_guard"],
            &|gates| gates["counts"] = counts_uses(json!({"kind":"every_unit"}), 2),
            "ready",
        ),
        // The plan itself is one that cannot be decided.
        (
            "open",
            [DECISION, "counts", "successor_guard"],
            &|gates| {
                gates["counts"] =
                    counts_uses(json!({"kind":"row","relation":"cons","change":"remove"}), 1)
            },
            "unfinished",
        ),
        // Whatever cannot be decided, the motif can never be retired.
        (
            "blocked",
            [DECISION, "counts", "never"],
            &|gates| {
                gates["counts"] =
                    counts_uses(json!({"kind":"row","relation":"cons","change":"remove"}), 1);
                gates["never"] = never.clone();
            },
            "blocked",
        ),
    ];
    std::thread::scope(|threads| {
        for (name, kept, edit, expected) in cases {
            threads.spawn(move || {
                for [a, b, c] in [
                    [0, 1, 2],
                    [0, 2, 1],
                    [1, 0, 2],
                    [1, 2, 0],
                    [2, 0, 1],
                    [2, 1, 0],
                ] {
                    let order = [kept[a], kept[b], kept[c]];
                    // One use is enough where every way to divide the steps is tried.
                    let uses = if expected == "blocked" { 1 } else { 2 };
                    let (w, goal) = studio_with(name, uses, 256, |gates| {
                        edit(gates);
                        let named = order.iter().enumerate();
                        *gates = named
                            .map(|(i, gate)| (format!("{i}_{gate}"), gates[gate].take()))
                            .collect();
                    });
                    let [production, oracle] = planned_by_both(&w, &goal);
                    assert_eq!(production, oracle, "{name}: {order:?}");
                    let kind = production.as_str().map(str::to_owned);
                    let kind = kind.unwrap_or_else(|| {
                        production
                            .as_object()
                            .unwrap()
                            .keys()
                            .next()
                            .unwrap()
                            .clone()
                    });
                    assert_eq!(kind, expected, "{name}: {order:?}");
                    if expected == "ready" {
                        let intent = intent_of(&goal, vec![], vec![]);
                        let (_, last) = w.migrate(&goal, &intent, &[]);
                        w.accept(last);
                    }
                }
            });
        }
    });
}

/// A repeatable source of choices.
struct Draw(u64);

impl Draw {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((x ^ (x >> 31)) % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

/// A formula about the studio world. `on` is the relation of the changed row.
fn any_formula(d: &mut Draw, on: Option<&str>, depth: usize, vars: &mut usize) -> Value {
    if depth > 0 && d.below(3) == 0 {
        let kind = d.pick(&["and", "or"]);
        let a = any_formula(d, on, depth - 1, vars);
        let b = any_formula(d, on, depth - 1, vars);
        return json!({"kind":kind,"a":a,"b":b});
    }
    let lit = |v: &str| json!({"kind":"lit","value":{"kind":"str","value":v}});
    let cmp = |op: &str, lhs: Value, rhs: Value| json!({"kind":"cmp","op":op,"lhs":lhs,"rhs":rhs});
    let field = |var: Value, arrows: &[&str], field: &str| json!({"kind":"field","var":var,"arrows":arrows,"field":field});
    let op = d.pick(&["eq", "ne"]);
    let motif = lit(d.pick(&["draft", "final"]));
    let status = lit(d.pick(&["draft", "canonical"]));
    *vars += 1;
    let name = format!("v{vars}");
    let bound = json!({"kind":"bound","name":name});
    let every = |relation: &str, body: Value| json!({"kind":"for_all","var":name,"scope":{"kind":"all","relation":relation},"body":body});
    match (d.below(8), on) {
        (0, _) => json!({"kind":"true"}),
        (1, _) => json!({"kind":"false"}),
        (2, _) => every("use", cmp(op, field(bound, &["motif"], "id"), motif)),
        (3, _) => every("motif", cmp(op, field(bound, &[], "status"), status)),
        (4, _) => {
            // The motif may be gone, and then nothing can be said of it.
            let row = json!({"relation":"motif","key":d.pick(&["draft", "final"])});
            cmp(
                op,
                json!({"kind":"fixed","row":row,"field":"status"}),
                status,
            )
        }
        (5, Some("motif")) => {
            let scope = json!({"kind":"incoming","relation":"use","arrow":"motif","target":{"kind":"subject"}});
            json!({"kind":"for_all","var":name,"scope":scope,"body":{"kind":"false"}})
        }
        (6, Some("motif")) => cmp(op, field(json!({"kind":"subject"}), &[], "status"), status),
        (5 | 6, Some("use")) => cmp(
            op,
            field(json!({"kind":"subject"}), &["motif"], "id"),
            motif,
        ),
        (5 | 6, Some("cons")) => cmp(
            op,
            field(json!({"kind":"subject"}), &["from"], "status"),
            status,
        ),
        _ => every("use", json!({"kind":"true"})),
    }
}

/// One to four gates of any kind, on any change the migration makes.
fn any_gates(d: &mut Draw) -> Value {
    let profile = brix_kb::world::transition_preview::proof_gate::decision::profile_ref();
    let mut gates = serde_json::Map::new();
    for _ in 0..1 + d.below(4) {
        let name = format!("{}{}", d.pick(&["a", "k", "z"]), d.below(100));
        let removed = d.pick(&["motif", "motif", "cons", "use"]);
        let row = |relation: &str, change: &str| json!({"kind":"row","relation":relation,"change":change});
        let (trigger, on) = match d.below(8) {
            0 => (json!({"kind":"every_unit"}), None),
            1 => (json!({"kind":"finish_integrity"}), None),
            2 => (row("use", "add"), Some("use")),
            _ => (row(removed, "remove"), Some(removed)),
        };
        // Of a removed row only the parent still has the fields.
        let parent = trigger["change"] == "remove" && d.below(4) > 0;
        let requirement = if on == Some("motif") && parent && d.below(3) == 0 {
            let (status, uses) = (d.pick(&["draft", "canonical"]), d.below(3));
            let deny = d.pick(&["propose deny() priority 2 when true = false\n", ""]);
            let from = if deny.is_empty() {
                "allow"
            } else {
                "allow, deny"
            };
            let source = format!(
                "input status: Str\ninput uses: Int\n\
                 propose allow() priority 1 when status == \"{status}\" && uses == {uses} = true\n\
                 {deny}commit c from ({from})\n"
            );
            json!({"kind":"decision_allows","source":source,"profile":profile,"inputs":{
                "status":{"ty":"str","read":{"kind":"subject","field":"status"}},
                "uses":{"ty":"int","read":{"kind":"incoming_count","relation":"use","arrow":"motif"}}}})
        } else {
            let limits = json!({"nodes":4096,"extent_rows":d.pick(&[1, 2, 3, 4, 256, 256, 256]),
                "bytes":d.pick(&[300, 65536, 65536]),"steps":d.pick(&[30, 100_000, 100_000]),"depth":64});
            json!({"kind":"kernel_holds","limits":limits,"prop":any_formula(d, on, 2, &mut 0)})
        };
        let role = if parent { "authorization" } else { "integrity" };
        gates.insert(
            name,
            json!({"on":trigger,"role":role,"requirement":requirement}),
        );
    }
    json!(gates)
}

/// Any policy gets the same answer from both, whatever its gates say, cannot
/// decide or are called, and what is published by that plan verifies.
#[test]
fn any_gates_get_the_same_plan_from_both() {
    const SEEDS: u64 = 64;
    let next = std::sync::atomic::AtomicU64::new(0);
    let answers = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    std::thread::scope(|threads| {
        for _ in 0..workers {
            threads.spawn(|| loop {
                let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if seed >= SEEDS {
                    break;
                }
                let gates = any_gates(&mut Draw(seed));
                let uses = 1 + usize::from(seed.is_multiple_of(8));
                let world = try_studio_with("any", uses, 256, |own| *own = gates.clone());
                let Ok((w, goal)) = world else { continue };
                let [production, oracle] = planned_by_both(&w, &goal);
                assert_eq!(production, oracle, "seed {seed}: {gates:#}");
                let kind = match &production {
                    Value::Object(answer) => answer.keys().next().unwrap().clone(),
                    other => other.as_str().unwrap().to_owned(),
                };
                if kind == "ready" {
                    let intent = intent_of(&goal, vec![], vec![]);
                    let (first, last) = w.migrate(&goal, &intent, &[]);
                    (first..=last).for_each(|seq| w.accept(seq));
                }
                *answers.lock().unwrap().entry(kind).or_insert(0) += 1;
            });
        }
    });
    // The comparison means little unless it covers every kind of answer.
    let answers = answers.into_inner().unwrap();
    assert!(
        answers.len() == 3 && answers.values().all(|n| *n > 4),
        "{answers:?}"
    );
}

/// A goal that needs no change has no unit to judge the finish gates on. Both
/// still ask them, on the rows as they are.
#[test]
fn any_finish_gates_get_the_same_answer_on_a_goal_already_met() {
    let answers = std::sync::Mutex::new(std::collections::BTreeMap::new());
    std::thread::scope(|threads| {
        for worker in 0..4 {
            let answers = &answers;
            threads.spawn(move || {
                for seed in (worker..64).step_by(4) {
                    let mut d = Draw(seed);
                    let mut gates = serde_json::Map::new();
                    for n in 0..1 + d.below(3) {
                        let limits = json!({"nodes":4096,"extent_rows":d.pick(&[1, 256, 256]),
                            "bytes":d.pick(&[1, 65536, 65536]),"steps":100_000,"depth":64});
                        let prop = any_formula(&mut d, None, 2, &mut 0);
                        gates.insert(
                            format!("{}{n}", d.pick(&["a", "k", "z"])),
                            json!({"on":{"kind":"finish_integrity"},"role":"integrity",
                                "requirement":{"kind":"kernel_holds","limits":limits,"prop":prop}}),
                        );
                    }
                    let gates = json!(gates);
                    let (w, _) = studio_with("met", 1, 256, |own| *own = gates.clone());
                    let same = json!([{"row":row("motif","draft"),"set":{"status":"draft"}}]);
                    let met = json!({"rewires":[],"retire":[],"revise":same});
                    let [production, oracle] = planned_by_both(&w, &goal_of(w.head(), vec![], met));
                    assert_eq!(production, oracle, "seed {seed}: {gates:#}");
                    let kind = production.as_str().unwrap_or("unfinished").to_owned();
                    *answers.lock().unwrap().entry(kind).or_insert(0) += 1;
                }
            });
        }
    });
    let answers = answers.into_inner().unwrap();
    assert!(
        answers.len() == 3 && answers.values().all(|n| *n > 4),
        "{answers:?}"
    );
}

/// What a goal still lacks is certain, whatever a finish gate cannot decide.
#[test]
fn an_undecided_finish_gate_does_not_hide_what_is_missing() {
    let (w, unmet) = studio_with("missing", 1, 256, |gates| {
        *gates = json!({"f":{"on":{"kind":"finish_integrity"},"role":"integrity","requirement":{
            "kind":"kernel_holds","prop":{"kind":"true"},
            "limits":{"nodes":64,"extent_rows":8,"bytes":1,"steps":100000,"depth":16}}}});
    });
    let same = json!([{"row":row("motif","draft"),"set":{"status":"draft"}}]);
    let met = goal_of(
        w.head(),
        vec![],
        json!({"rewires":[],"retire":[],"revise":same}),
    );
    let check = |goal: &Goal| check_goal(&w.root, goal, w.head(), &[], &mut meter()).unwrap();
    match check(&unmet) {
        Run::Finished(Finish::Remaining(items)) => {
            assert!(items.iter().any(|i| !i.satisfied));
            assert!(items.iter().all(|i| !i.item.starts_with("finish-gate:")));
        }
        other => panic!("{other:?}"),
    }
    match check(&met) {
        Run::Unfinished(stop) => assert_eq!(stop.limit, tc::Limit::Profile),
        other => panic!("{other:?}"),
    }
}

/// Too small a budget leaves the plan unfinished wherever it runs out, also
/// while a unit is tried out in a copy of the world.
#[test]
fn a_short_budget_never_reads_as_a_blocked_goal() {
    let (w, goal) = studio_world("budget", 2);
    let intent = intent_of(&goal, vec![], vec![]);
    let (mut steps, mut unfinished) = (64, 0);
    loop {
        let mut budget = budget();
        budget.max_steps = steps;
        let plot = plot_with(&w.root, &goal, w.head(), &intent, &[], &mut meter(), budget);
        match plot.unwrap() {
            Run::Finished(Plot::Ready(_)) => break,
            Run::Unfinished(stop) => assert_eq!(stop.limit, tc::Limit::Work, "{steps} steps"),
            other => panic!("{steps} steps: {other:?}"),
        }
        unfinished += 1;
        steps += steps / 5;
    }
    assert!(unfinished > 3);
}

#[test]
fn oracle_plot_observes_the_studio_extent_limit() {
    let (w, goal) = studio_with_extent("tiny", 2, 1);
    let [production, oracle] = planned_by_both(&w, &goal);
    assert_eq!(production, json!({"unfinished":"profile"}));
    assert_eq!(oracle, production);
}

#[test]
fn a_plan_without_adoptions_still_checks_the_supplied_world_and_revision() {
    let (w, goal) = studio_world("bound", 2);
    let intent = intent_of(&goal, vec![], vec![]);
    let plan = w.plan(&goal, &intent, &[]);
    let supplied = w.planned(&goal, &intent, &plan);
    let pin = json!(w.head());
    let verify = |data: &[Input]| {
        oracle_ops_support::oracle_with_roots(
            "verify_plan",
            data,
            json!({}),
            std::slice::from_ref(&pin),
        )
        .0
    };
    let result = result_of(&verify(&supplied));
    assert_eq!(result["verified"], true);
    assert_eq!(result["inputs_checked"], true);
    let refused = |bad: &[Input], reason: &str| {
        let answer = verify(bad);
        assert_eq!(answer["status"], "refused", "{reason}: {answer}");
        let detailed = json!({"refusal":reason,"detail":null});
        let detailed = object("brix.oracle.refusal@1", &detailed).0;
        assert!(
            [refusal(reason), detailed].contains(&answer["witness"]),
            "{reason}: {}",
            why(&answer)
        );
    };
    let edited = |name: &str, edit: &dyn Fn(&mut Value)| {
        let mut bad = supplied.clone();
        edit(&mut bad.iter_mut().find(|i| i.0 == name).unwrap().2);
        bad
    };
    // A plan is only as good as the rows it was derived from.
    let stray = json!({"id":{"relation":"song","key":"never"},"fields":{}});
    let add = |rows: &mut Value| rows.as_array_mut().unwrap().push(stray.clone());
    let elsewhere = "plan_rows_are_not_those_of_its_pins";
    for source in 0..goal.enrolled.len() + 1 {
        let bad = edited("plan_inputs", &|p| add(&mut p["sources"][source]["rows"]));
        refused(&bad, elsewhere);
    }
    refused(&edited("plan_inputs", &|p| add(&mut p["frame"])), elsewhere);
    refused(
        &edited("plan_inputs", &|p| add(&mut p["now"])),
        "parent_revision_mismatch",
    );
    for id in ["schema", "policy", "program", "profile"] {
        let bad = edited("plan_inputs", &|p| {
            let mut ids: Value = serde_json::to_value(
                brix_kb::world::categorical::PinnedStore::open_proof_world(&w.root)
                    .unwrap()
                    .1,
            )
            .unwrap();
            ids[id] = json!("00".repeat(32));
            p["ids"] = ids;
        });
        refused(&bad, "plan_names_other_world_identities");
    }
    // Leaving a document out is not a way around the check.
    for (missing, reason) in [
        ("world", "world_not_supplied"),
        ("revision", "missing_parent_revision"),
        ("history", "intent_pin_is_not_an_authenticated_ancestor"),
        ("policy", "world_cannot_be_checked_without_its_policy"),
    ] {
        let mut bad = supplied.clone();
        bad.retain(|i| i.0 != missing);
        refused(&bad, reason);
    }
    let (first, _) = w.migrate(&goal, &intent, &[]);
    let mut accepted = Vec::new();
    for mode in ["policy", "revision", "world"] {
        let mut bad = supplied.clone();
        let body = &mut bad.iter_mut().find(|i| i.0 == mode).unwrap().2;
        match mode {
            "policy" => {
                body["policy"]["gates"]["successor_guard"]["requirement"]["prop"] =
                    json!({"kind":"true"})
            }
            "revision" => body["revision_digest"] = json!("00".repeat(32)),
            "world" => body["world_id"] = json!("unrelated"),
            _ => unreachable!(),
        }
        let mut record = w.supplied(first);
        record.iter_mut().find(|i| i.0 == mode).unwrap().2 = body.clone();
        assert_eq!(oracle("record", &record).0["status"], "refused");
        let answer = verify(&bad);
        if answer["status"] == "completed" && result_of(&answer)["verified"] == true {
            accepted.push(mode);
        }
    }
    assert!(
        accepted.is_empty(),
        "verified with mismatched inputs {accepted:?}"
    );
}

/// Every way to change one place of `value`: another scalar, or an entry left out.
fn single_changes(value: &Value, path: &str, out: &mut Vec<(String, Value)>) {
    let mut push = |what: String, v: Value| out.push((what, v));
    match value {
        Value::Null => push(format!("{path} null"), json!("x")),
        Value::Bool(b) => push(format!("{path} flipped"), json!(!b)),
        Value::Number(n) => push(format!("{path} + 1"), json!(n.as_i64().unwrap() + 1)),
        Value::String(s) => {
            let mut chars: Vec<char> = s.chars().collect();
            match chars.last_mut() {
                Some(c) => *c = if *c == '0' { '1' } else { '0' },
                None => chars.push('0'),
            }
            push(
                format!("{path} text"),
                json!(chars.iter().collect::<String>()),
            );
        }
        Value::Array(items) => {
            for i in 0..items.len() {
                let mut less = items.clone();
                less.remove(i);
                push(format!("{path}[{i}] left out"), json!(less));
            }
            for (i, item) in items.iter().enumerate() {
                let mut inner = Vec::new();
                single_changes(item, &format!("{path}[{i}]"), &mut inner);
                for (what, v) in inner {
                    let mut all = items.clone();
                    all[i] = v;
                    out.push((what, json!(all)));
                }
            }
        }
        Value::Object(fields) => {
            for (k, field) in fields {
                let mut less = fields.clone();
                less.remove(k);
                out.push((format!("{path}.{k} left out"), json!(less)));
                let mut inner = Vec::new();
                single_changes(field, &format!("{path}.{k}"), &mut inner);
                for (what, v) in inner {
                    let mut all = fields.clone();
                    all.insert(k.clone(), v);
                    out.push((what, json!(all)));
                }
            }
        }
    }
}

/// No field of a record or a plan is there without being checked. The one that is
/// free is the caller's name for a request, which only gate reports are bound to.
#[test]
fn one_changed_field_is_enough_to_refuse_a_record_or_a_plan() {
    let (w, goal) = studio_world("single", 2);
    let intent = intent_of(&goal, vec![], vec![]);
    let plan = w.planned(&goal, &intent, &w.plan(&goal, &intent, &[]));
    let (first, last) = w.migrate(&goal, &intent, &[]);
    let name = "record.request.request_key text";
    for (op, input, good, free) in [
        ("record", "record", w.supplied(first), &[name][..]),
        ("record", "record", w.supplied(last), &[]),
        ("verify_plan", "plan", plan, &[]),
    ] {
        assert_eq!(oracle(op, &good).0["status"], "completed", "{op}");
        let at = good.iter().position(|i| i.0 == input).unwrap();
        let mut changes = Vec::new();
        single_changes(&good[at].2, input, &mut changes);
        let accepted = std::sync::Mutex::new(Vec::new());
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((what, value)) = changes.get(n) else {
                        break;
                    };
                    let mut bad = good.clone();
                    bad[at].2 = value.clone();
                    if oracle(op, &bad).0["status"] == "completed" {
                        accepted.lock().unwrap().push(what.clone());
                    }
                });
            }
        });
        let mut accepted = accepted.into_inner().unwrap();
        accepted.sort();
        assert_eq!(accepted, free, "{op}");
        assert!(changes.len() > 300, "{op}: {}", changes.len());
    }
}
