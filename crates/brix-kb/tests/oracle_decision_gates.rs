//! Finite-decision gate evidence, published by production and re-derived by
//! the independent oracle.
mod oracle_ops_support;
use brix_kb::world::categorical::execute::rows_at;
use brix_kb::world::transition_contract::{self as tc, Pin, Row, Rule2, Run};
use brix_kb::world::transition_policy as tp;
use brix_kb::world::transition_preview::{proof_publication::v2 as proof, RowId};
use brix_lower::finite_decision::{FiniteDecisionRuntime, FINITE_DECISION_PROFILE};
use brix_lower::{
    check_finite_decision_audit_input_bundle_from_source_with_inputs_v1,
    decode_audit_input_bundle_v1, finite_decision_program_id, lower_finite_decision_plan,
    produce_finite_decision_audit_input_bundle_with_limits_v1, AuditDecodeLimits, InputSnapshot,
    InputValue, PlanLimitsV1,
};
use brix_semantic::{Evidence, JudgementId, Outcome, Realizes};
use oracle_ops_support::record::{budget, inputs, meter, schema};
use oracle_ops_support::{object, oracle, oracle_with_limits, result_of, rows_json};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Two proposals allow. `first` wins at a count of zero, `second` otherwise.
const SOURCE: &str = "input uses: Int
input state: Str
input flag: Bool
propose first() priority 1 when uses == 0 && state == \"open\" = true
propose second() priority 2 when state == \"open\" && flag = true
propose no() priority 3 when true = false
commit c from (first, second, no)
";

struct World {
    root: PathBuf,
    policy: tp::Schema2,
}
impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> Row {
    Row {
        id: RowId {
            relation: relation.into(),
            key: key.into(),
        },
        fields: fields
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
    }
}

impl World {
    /// Removing an `A` is authorized by a decision over the parent: how many
    /// `B` rows use it, its owner's state (a path) and a fixed flag. Adding one
    /// is checked by the same decision over the result.
    fn new(name: &str, a: &[&str], state: &str, flag: &str) -> Self {
        let mut doc: Value = serde_json::from_slice(&tc::encode_doc(&schema()).unwrap()).unwrap();
        let body = &mut doc["body"];
        body["catalogue"]["relations"] = json!({
            "A":{"key_field":"id","attributes":{},"arrows":{"owner":"O"}},
            "B":{"key_field":"id","attributes":{},"arrows":{"a":"A"}},
            "O":{"key_field":"id","attributes":{"state":"str"},"arrows":{}},
            "F":{"key_field":"id","attributes":{"on":"bool"},"arrows":{}},
        });
        for relation in ["B", "O", "F"] {
            for change in ["add", "remove", "update"] {
                let mut action = body["policy"]["actions"][0].clone();
                action["on"] = json!({"relation":relation,"change":change});
                body["policy"]["actions"]
                    .as_array_mut()
                    .unwrap()
                    .push(action);
            }
        }
        let profile = brix_kb::world::transition_preview::proof_gate::decision::profile_ref();
        let gate = |change: &str, role: &str| {
            json!({"on":{"kind":"row","relation":"A","change":change},"role":role,"requirement":{
            "kind":"decision_allows","source":SOURCE,"profile":profile,"inputs":{
                "uses":{"ty":"int","read":{"kind":"incoming_count","relation":"B","arrow":"a"}},
                "state":{"ty":"str","read":{"kind":"path","arrows":["owner"],"field":"state"}},
                "flag":{"ty":"bool","read":{"kind":"fixed","row":{"relation":"F","key":"f"},"field":"on"}},
            }}})
        };
        body["policy"]["gates"] =
            json!({"may_remove":gate("remove","authorization"),"may_add":gate("add","integrity")});
        for action in body["policy"]["actions"].as_array_mut().unwrap() {
            if action["on"] == json!({"relation":"A","change":"remove"}) {
                action["authorization"] = json!(["may_remove"]);
            }
            if action["on"] == json!({"relation":"A","change":"add"}) {
                action["integrity"] = json!(["may_add"]);
            }
        }
        let policy: tp::Schema2 =
            tc::decode_doc_admit(&serde_json::to_vec(&doc).unwrap(), &tc::WireLimits::V1).unwrap();
        let admitted = match tp::admit_schema2(&policy, |_| None, &mut meter()).unwrap() {
            Run::Finished(admitted) => admitted,
            _ => panic!("admission exhausted"),
        };
        let root = std::env::temp_dir().join(format!(
            "brix-oracle-decision-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        proof::init(&root, name, admitted.policy()).unwrap();
        let world = Self { root, policy };
        let mut seed = vec![
            row("O", "o", &[("state", state)]),
            row("F", "f", &[("on", flag)]),
        ];
        seed.extend(a.iter().map(|key| row("A", key, &[("owner", "o")])));
        world.apply(vec![], vec![], seed, "seed").unwrap();
        world
    }

    fn head(&self) -> Pin {
        brix_kb::world::transition_preview::current_base(&self.root).unwrap()
    }

    fn apply(
        &self,
        left: Vec<Row>,
        interface: Vec<Row>,
        right: Vec<Row>,
        key: &str,
    ) -> Result<u64, String> {
        let rule = proof::StepDto::Rule2(Rule2 {
            left,
            interface,
            right,
        });
        proof::preview_steps(
            &self.root,
            self.head(),
            vec![rule],
            key,
            proof::Purpose::Direct,
            budget(),
        )
        .and_then(|request| proof::apply_unit(&self.root, &request, budget()))
        .map(|receipt| receipt.child.revision_seq)
        .map_err(|refused| format!("{refused:?}"))
    }

    fn read(&self, name: String) -> Value {
        serde_json::from_slice(&std::fs::read(self.root.join("revisions").join(name)).unwrap())
            .unwrap()
    }

    fn supplied(&self, seq: u64) -> Vec<(&'static str, &'static str, Value)> {
        let record = self.read(format!("{seq}.transition"));
        let base = record["request"]["base"].clone();
        let pin: Pin = serde_json::from_value(base.clone()).unwrap();
        let Run::Finished(parent) = rows_at(&self.root, pin, &mut meter()).unwrap() else {
            panic!("rows exhausted")
        };
        let mut supplied = inputs(record, &self.policy, base, &self.root);
        supplied.iter_mut().find(|i| i.0 == "parent").unwrap().2 = rows_json(&parent);
        let revision = self.read(format!("{}.json", seq - 1));
        supplied.push(("revision", "brix.oracle.revision@1", revision));
        supplied
    }

    /// Verify revision `seq` and return its decision reports.
    fn accept(&self, seq: u64) -> Vec<Value> {
        let (answer, _) = oracle("record", &self.supplied(seq));
        assert_eq!(answer["status"], "completed", "{answer}");
        assert_eq!(result_of(&answer)["verification"]["verified"], true);
        let record = self.read(format!("{seq}.transition"));
        record["sites"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|site| site["reports"].as_array().unwrap().clone())
            .collect()
    }
}

fn refusal(reason: &str) -> Value {
    object("brix.oracle.refusal@1", &json!({ "refusal": reason })).0
}

fn refused(world: &World, seq: u64, reason: Option<&str>, edit: impl Fn(&mut Value)) {
    let mut supplied = world.supplied(seq);
    let record = &mut supplied.iter_mut().find(|i| i.0 == "record").unwrap().2;
    let before = record.clone();
    edit(record);
    assert_ne!(*record, before, "{reason:?}: the edit changed nothing");
    let (answer, _) = oracle("record", &supplied);
    assert_eq!(answer["status"], "refused", "{reason:?}: {answer}");
    if let Some(reason) = reason {
        assert_eq!(answer["witness"], refusal(reason), "{reason}");
    }
}

const REPORT: &str = "/sites/0/reports/0";

#[test]
fn decisions_over_parent_and_result_are_rederived() {
    let w = World::new("roles", &["a"], "open", "true");
    let seeded = w.accept(1);
    assert_eq!(seeded.len(), 2, "judged at the step and at the net change");
    assert_eq!(seeded[0]["evidence"]["proof"]["candidate"], "first");
    assert_eq!(seeded[0]["judged_at"]["side"], "result");

    // One use: the count is no longer zero, so the second proposal wins.
    let owner = || row("O", "o", &[("state", "open")]);
    let a = || row("A", "a", &[("owner", "o")]);
    let b = || row("B", "b", &[("a", "a")]);
    let kept = || vec![owner(), a()];
    let used = w
        .apply(kept(), kept(), vec![owner(), a(), b()], "use")
        .unwrap();
    assert!(w.accept(used).is_empty(), "no A row changed");
    let removed = w
        .apply(
            vec![owner(), a(), b()],
            vec![owner()],
            vec![owner()],
            "remove",
        )
        .unwrap();
    let reports = w.accept(removed);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["evidence"]["proof"]["candidate"], "second");
    assert_eq!(reports[0]["judged_at"]["side"], "parent");
    assert_eq!(reports[0]["reads"]["extents"], 1);
}

#[test]
fn altered_decision_evidence_is_refused() {
    let w = World::new("tamper", &["a"], "open", "true");
    w.accept(1);
    let zero = "0".repeat(64);
    for field in [
        "evidence/proof/binding",
        "evidence/proof/receipt",
        "evidence/proof/decision_context",
        "evidence/proof/bundle/digest",
        "evidence/proof/inputs/digest",
        "reads/footprint",
    ] {
        refused(&w, 1, Some("gate_report_mismatch"), |record| {
            *record.pointer_mut(&format!("{REPORT}/{field}")).unwrap() = json!(zero);
        });
    }
    let set = |path: &'static str, value: Value, why: &str| {
        refused(&w, 1, Some(why), move |record| {
            *record.pointer_mut(&format!("{REPORT}/{path}")).unwrap() = value.clone();
        });
    };
    set(
        "evidence/proof/candidate",
        json!("second"),
        "gate_report_mismatch",
    );
    set("blobs/inputs_hex", json!("7b7d"), "gate_report_mismatch");
    set(
        "blobs/bundle_hex",
        json!("00"),
        "gate_decision_bundle_malformed",
    );
    set(
        "evidence/proof/expected_program",
        json!(zero),
        "gate_decision_bundle_not_verified",
    );
    refused(&w, 1, Some("gate_decision_bundle_malformed"), |record| {
        let report = record.pointer_mut(REPORT).unwrap();
        report.as_object_mut().unwrap().remove("blobs");
    });
}

/// The authoritative checker qualifies a step for any declared proposal. A
/// record must still not pass off a losing proposal's bundle as the decision.
#[test]
fn a_genuine_bundle_for_a_losing_proposal_is_refused() {
    let w = World::new("forged", &["a"], "open", "true");
    w.accept(1);
    let module = brix_syntax::parse_bounded(SOURCE, brix_syntax::ParseLimits::strict()).unwrap();
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
    let at = |uses: i64| {
        InputSnapshot::from_values(BTreeMap::from([
            ("uses".to_owned(), InputValue::Int(uses)),
            ("state".to_owned(), InputValue::Str("open".into())),
            ("flag".to_owned(), InputValue::Bool(true)),
        ]))
    };
    // `second` wins at one use. Bundle its step under the real inputs.
    let other = FiniteDecisionRuntime::build_with_inputs(&plan, &at(1))
        .unwrap()
        .run();
    let actual = FiniteDecisionRuntime::build_with_inputs(&plan, &at(0)).unwrap();
    assert_eq!(actual.run().decision.unwrap().candidate, "first");
    let (context, registry, semantics) = actual.audit_environment();
    // Restate the losing step's judgement in the real context, as a forger can.
    let mut step = other.journal.steps()[0].clone();
    step.observation.judgement_digest = JudgementId::recompute(
        context,
        Realizes::new(step.witness, step.src, step.dst).proposition_id(),
        Outcome::Derived,
        Evidence::SettlementReplay {
            body: step.decomposition.id().digest(),
        }
        .id(),
    )
    .digest();
    let mut journal = soc_core::Journal::new();
    journal.append(step);
    let forged =
        soc_core::produce_audit_input_bundle_v1(&journal, context, &registry, &semantics).unwrap();
    let limits = AuditDecodeLimits::strict();
    let bytes = forged.encode(&limits).unwrap();
    let accepted = check_finite_decision_audit_input_bundle_from_source_with_inputs_v1(
        SOURCE.as_bytes(),
        finite_decision_program_id(&plan),
        brix_syntax::ParseLimits::strict(),
        &PlanLimitsV1::generous(),
        &decode_audit_input_bundle_v1(&bytes, &limits).unwrap(),
        &limits,
        &at(0),
    )
    .expect("the bundle checker alone does not decide who won");

    for candidate in ["first", "second"] {
        refused(
            &w,
            1,
            Some("gate_decision_bundle_settles_another_proposal"),
            |record| {
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                let report = record.pointer_mut(REPORT).unwrap();
                report["blobs"]["bundle_hex"] = json!(hex);
                let proof = &mut report["evidence"]["proof"];
                proof["bundle"]["digest"] = json!(accepted.bundle_id.digest().to_hex());
                proof["receipt"] = json!(accepted.receipt_ids[0].digest().to_hex());
                proof["candidate"] = json!(candidate);
            },
        );
    }
}

/// A request that production refuses must not verify with allowed evidence.
#[test]
fn a_denied_decision_cannot_borrow_evidence() {
    let w = World::new("denied", &["a"], "open", "true");
    w.accept(1);
    refused(&w, 1, None, |record| {
        let rows = record["request"]["steps"][0]["rule"]["right"]
            .as_array_mut()
            .unwrap();
        let owner = rows.iter_mut().find(|r| r["id"]["key"] == "o").unwrap();
        owner["fields"]["state"] = json!("closed");
    });
    let closed = World::new("closed", &[], "closed", "true");
    let owner = || vec![row("O", "o", &[("state", "closed")])];
    let added = closed.apply(
        owner(),
        owner(),
        [owner(), vec![row("A", "a", &[("owner", "o")])]].concat(),
        "add",
    );
    assert!(added.is_err(), "production denies it");
}

#[test]
fn an_exhausted_budget_is_not_a_decision() {
    let w = World::new("budget", &["a"], "open", "true");
    let supplied = w.supplied(1);
    let status = |work: u64| oracle_with_limits("record", &supplied, json!({ "work": work })).0;
    let enough = (0..)
        .step_by(97)
        .find(|work| status(*work)["status"] != "unfinished")
        .unwrap();
    assert!(enough > 500, "bundle checking is charged for: {enough}");
    assert_eq!(status(enough)["status"], "completed");
}

/// A genuine settlement of `source` at `inputs`, as the authoritative checker
/// accepts it there, in the form a gate report retains.
struct Genuine {
    candidate: String,
    program: String,
    context: String,
    bundle: String,
    receipt: String,
    bundle_hex: String,
    inputs_hex: String,
}

fn hexed(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn genuine(source: &str, uses: i64, state: &str, flag: bool) -> Genuine {
    let module = brix_syntax::parse_bounded(source, brix_syntax::ParseLimits::strict()).unwrap();
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
    let snapshot = InputSnapshot::from_values(BTreeMap::from([
        ("uses".to_owned(), InputValue::Int(uses)),
        ("state".to_owned(), InputValue::Str(state.into())),
        ("flag".to_owned(), InputValue::Bool(flag)),
    ]));
    let runtime = FiniteDecisionRuntime::build_with_inputs(&plan, &snapshot).unwrap();
    let run = runtime.run();
    let limits = AuditDecodeLimits::strict();
    let bundle =
        produce_finite_decision_audit_input_bundle_with_limits_v1(&runtime, &run, &limits).unwrap();
    let program = finite_decision_program_id(&plan);
    let checked = check_finite_decision_audit_input_bundle_from_source_with_inputs_v1(
        source.as_bytes(),
        program,
        brix_syntax::ParseLimits::strict(),
        &PlanLimitsV1::generous(),
        &bundle,
        &limits,
        &snapshot,
    )
    .expect("genuine where it was made");
    let shard = json!({"flag":format!("Bool:{flag}"),"state":format!("Str:{state}"),"uses":format!("Int:{uses}")});
    Genuine {
        candidate: run.decision.unwrap().candidate.to_string(),
        program: program.digest().to_hex(),
        context: checked.context.digest().to_hex(),
        bundle: checked.bundle_id.digest().to_hex(),
        receipt: checked.receipt_ids[0].digest().to_hex(),
        bundle_hex: hexed(&bundle.encode(&limits).unwrap()),
        inputs_hex: hexed(shard.to_string().as_bytes()),
    }
}

impl Genuine {
    /// Everything this settlement commits to. The report's own binding and the
    /// inputs it claims are left as they are.
    fn graft(&self, report: &mut Value) {
        report["blobs"]["bundle_hex"] = json!(self.bundle_hex);
        let proof = &mut report["evidence"]["proof"];
        proof["expected_program"] = json!(self.program);
        proof["bundle"]["digest"] = json!(self.bundle);
        proof["decision_context"] = json!(self.context);
        proof["candidate"] = json!(self.candidate);
        proof["receipt"] = json!(self.receipt);
    }

    fn graft_inputs(&self, report: &mut Value) {
        report["blobs"]["inputs_hex"] = json!(self.inputs_hex);
        let shard: Vec<u8> = (0..self.inputs_hex.len() / 2)
            .map(|i| u8::from_str_radix(&self.inputs_hex[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let digest = brix_canon::Digest::of(brix_canon::Domain::Value, &shard);
        report["evidence"]["proof"]["inputs"]["digest"] = json!(digest.to_hex());
    }
}

/// The verifier relies on the shared checker for the program, the inputs and
/// the settlement itself, so evidence that is genuine somewhere else must not
/// be accepted here, even when the same proposal wins in both places.
#[test]
fn genuine_evidence_from_elsewhere_is_refused() {
    let w = World::new("elsewhere", &["a"], "open", "true");
    let honest = w.accept(1).remove(0);

    // The helper reproduces the published evidence exactly, so what follows
    // differs from an honest report only where it says so.
    let here = genuine(SOURCE, 0, "open", true);
    let mut rebuilt = honest.clone();
    here.graft(&mut rebuilt);
    here.graft_inputs(&mut rebuilt);
    assert_eq!(rebuilt, honest);

    // `first` does not read the flag, so it wins at the other input as well.
    let other_inputs = genuine(SOURCE, 0, "open", false);
    // The same names, inputs and winner, in a program with a laxer rule.
    let laxer = SOURCE.replace(" && flag", "");
    assert_ne!(laxer, SOURCE);
    let other_program = genuine(&laxer, 0, "open", true);
    for elsewhere in [&other_inputs, &other_program] {
        assert_eq!(elsewhere.candidate, "first");
        assert_ne!(elsewhere.receipt, here.receipt);
        for claim_inputs in [false, true] {
            refused(&w, 1, Some("gate_decision_bundle_not_verified"), |record| {
                let report = record.pointer_mut(REPORT).unwrap();
                elsewhere.graft(report);
                if claim_inputs {
                    elsewhere.graft_inputs(report);
                }
            });
        }
        // Keeping the policy's own program identity does not help either.
        refused(&w, 1, Some("gate_decision_bundle_not_verified"), |record| {
            let report = record.pointer_mut(REPORT).unwrap();
            elsewhere.graft(report);
            report["evidence"]["proof"]["expected_program"] = json!(here.program);
        });
    }
}

/// Two rows judged on equal inputs share a settlement but not a report: each
/// names the row and the place it was judged for.
#[test]
fn a_report_cannot_answer_for_another_row_or_place() {
    let w = World::new("place", &["a", "b"], "open", "true");
    let reports = w.accept(1);
    let distinct: std::collections::BTreeSet<_> = reports
        .iter()
        .map(|r| r["evidence"]["proof"]["binding"].to_string())
        .collect();
    assert_eq!(distinct.len(), 4, "two rows, each at the step and the net");
    let settled: std::collections::BTreeSet<_> = reports
        .iter()
        .map(|r| r["evidence"]["proof"]["receipt"].to_string())
        .collect();
    assert_eq!(settled.len(), 1, "equal inputs settle alike");
    for (other, evidence) in [(1, "the other row"), (2, "the net change")] {
        for whole in [false, true] {
            let from = reports[other].clone();
            assert_ne!(from, reports[0], "{evidence}");
            refused(&w, 1, Some("gate_report_mismatch"), |record| {
                let report = record.pointer_mut(REPORT).unwrap();
                if whole {
                    *report = from.clone();
                } else {
                    report["evidence"] = from["evidence"].clone();
                }
            });
        }
    }
}

/// A bundle carries one settlement. A second step beside the winner's, though
/// the shared checker accepts both, is not the decision that was made.
#[test]
fn a_bundle_with_a_second_settlement_is_refused() {
    let w = World::new("padded", &["a"], "open", "true");
    w.accept(1);
    let module = brix_syntax::parse_bounded(SOURCE, brix_syntax::ParseLimits::strict()).unwrap();
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
    let inputs = InputSnapshot::from_values(BTreeMap::from([
        ("uses".to_owned(), InputValue::Int(0)),
        ("state".to_owned(), InputValue::Str("open".into())),
        ("flag".to_owned(), InputValue::Bool(true)),
    ]));
    let runtime = FiniteDecisionRuntime::build_with_inputs(&plan, &inputs).unwrap();
    let (context, registry, semantics) = runtime.audit_environment();
    let mut journal = soc_core::Journal::new();
    let step = runtime.run().journal.steps()[0].clone();
    journal.append(step.clone());
    journal.append(step);
    let limits = AuditDecodeLimits::strict();
    let padded =
        soc_core::produce_audit_input_bundle_v1(&journal, context, &registry, &semantics).unwrap();
    let accepted = check_finite_decision_audit_input_bundle_from_source_with_inputs_v1(
        SOURCE.as_bytes(),
        finite_decision_program_id(&plan),
        brix_syntax::ParseLimits::strict(),
        &PlanLimitsV1::generous(),
        &padded,
        &limits,
        &inputs,
    )
    .expect("the shared checker takes any number of steps");
    assert_eq!(accepted.receipt_ids.len(), 2);
    for receipt in &accepted.receipt_ids {
        refused(&w, 1, Some("gate_decision_bundle_not_verified"), |record| {
            let report = record.pointer_mut(REPORT).unwrap();
            report["blobs"]["bundle_hex"] = json!(hexed(&padded.encode(&limits).unwrap()));
            let proof = &mut report["evidence"]["proof"];
            proof["bundle"]["digest"] = json!(accepted.bundle_id.digest().to_hex());
            proof["receipt"] = json!(receipt.digest().to_hex());
        });
    }
}
