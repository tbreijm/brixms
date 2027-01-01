use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn transition(args: &[&str], expected_exit: i32) -> Value {
    let binary = std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")));
    let output = Command::new(binary)
        .args(["world", "transition"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected_exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn operator_can_preview_commit_retry_and_verify_an_exact_rule() {
    let scratch = std::env::temp_dir().join(format!(
        "brix-world-transition-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&scratch).unwrap();
    let world = scratch.join("world");
    let schema = scratch.join("schema.json");
    let base = scratch.join("base.json");
    let seed = scratch.join("seed.json");
    let proposal = scratch.join("proposal.json");
    let retirement = scratch.join("retirement.json");
    fs::write(
        &schema,
        json!({
            "relations": {
                "endpoints": {"key_field":"id", "attributes":{}, "arrows":{}},
                "bindings": {"key_field":"id", "attributes":{}, "arrows":{"endpoint":"endpoints"}},
            },
            "equations": [],
        })
        .to_string(),
    )
    .unwrap();
    let endpoint = json!({"id":{"relation":"endpoints", "key":"old"}, "fields":{}});
    let binding = json!({"id":{"relation":"bindings", "key":"kept"}, "fields":{"endpoint":"old"}});
    fs::write(
        &seed,
        json!({"left":[], "interface":[], "right":[endpoint, binding]}).to_string(),
    )
    .unwrap();
    fs::write(
        &retirement,
        json!({"left":[endpoint], "interface":[], "right":[]}).to_string(),
    )
    .unwrap();

    let base_zero = transition(&["init", path(&world), "fixture", path(&schema)], 0);
    assert_eq!(base_zero["revision_seq"], 0);
    assert_eq!(
        transition(&["status", path(&world), "--json"], 0),
        base_zero
    );
    fs::write(&base, base_zero.to_string()).unwrap();
    let ready = transition(
        &[
            "preview",
            path(&world),
            path(&schema),
            path(&base),
            path(&seed),
            "seed",
        ],
        0,
    );
    assert_eq!(ready["base"], base_zero);

    let apply = ["apply", path(&world), path(&schema), path(&proposal)];
    let mut tampered = ready.clone();
    tampered["expected_result_digest"] = json!("0".repeat(64));
    fs::write(&proposal, tampered.to_string()).unwrap();
    assert_eq!(transition(&apply, 1)["status"], "rejected");
    assert_eq!(transition(&["status", path(&world)], 0), base_zero);

    fs::write(&proposal, ready.to_string()).unwrap();
    let commit = transition(&apply, 0);
    assert_eq!(commit["status"], "committed");
    assert_eq!(commit["revision_seq"], 1);
    assert_eq!(commit["is_idempotent_replay"], false);
    let digest = commit["revision_digest"].as_str().unwrap();
    let retry = transition(&apply, 0);
    assert_eq!(retry["revision_digest"], digest);
    assert_eq!(retry["is_idempotent_replay"], true);

    let verified = transition(&["verify", path(&world), path(&schema), "1", digest], 0);
    assert_eq!(verified["status"], "verified");
    assert_eq!(verified["result_digest"], ready["expected_result_digest"]);
    let wrong = transition(
        &["verify", path(&world), path(&schema), "1", &"0".repeat(64)],
        1,
    );
    assert_eq!(wrong["status"], "rejected");

    let base_one = transition(&["status", path(&world)], 0);
    assert_eq!(base_one["revision_digest"], digest);

    let mut stale = ready;
    stale["request_key"] = json!("late-seed");
    fs::write(&proposal, stale.to_string()).unwrap();
    assert_eq!(transition(&apply, 1)["status"], "stale");
    assert_eq!(transition(&["status", path(&world)], 0), base_one);

    fs::write(&base, base_one.to_string()).unwrap();
    let blocked = transition(
        &[
            "preview",
            path(&world),
            path(&schema),
            path(&base),
            path(&retirement),
            "retirement",
        ],
        1,
    );
    assert_eq!(
        blocked,
        json!({
            "schema":"brix.cli.world-transition-result@1",
            "status":"blocked",
            "blocker":{"reason":"dangling", "detail":{
                "source":{"relation":"bindings", "key":"kept"},
                "arrow":"endpoint",
                "target":{"relation":"endpoints", "key":"old"},
            }},
        })
    );
    assert_eq!(transition(&["status", path(&world)], 0), base_one);
    fs::remove_dir_all(scratch).unwrap();
}

// ===========================================================================
// Beta 1 contract F8: `brix world transition <command>` over the production
// categorical API. Every run is a separate `brix` process.
// ===========================================================================

use brix_kb::world::categorical::plot::{Goal, MigrationSpec, Rewire};
use brix_kb::world::categorical::Catalogue;
use brix_kb::world::transition_contract::{doc_ref, encode_doc, write_canonical_value};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, ApplyError, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::Base as Pin;
use brix_kb::world::transition_preview::{
    current_base, AttrType, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

fn kb_budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn rid(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}
fn flds(f: &[(&str, &str)]) -> BTreeMap<String, String> {
    f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}
fn rel(arrows: &[(&str, &str)], attrs: &[(&str, AttrType)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn mig_schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[], &[])),
            ("song".into(), rel(&[], &[])),
            (
                "use".into(),
                rel(&[("motif", "motif"), ("song", "song")], &[]),
            ),
            ("grant".into(), rel(&[], &[("for_row", AttrType::Str)])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn limits64() -> ProofLimits {
    ProofLimits {
        nodes: 4096,
        extent_rows: 256,
        bytes: 65536,
        steps: 100_000,
        depth: 64,
    }
}
fn permissive() -> ProofPolicyV2 {
    let a = |add, remove| RelationActions {
        add,
        remove,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        mig_schema(),
        BTreeMap::from([
            ("motif".into(), a(Grant::Permit, Grant::Permit)),
            ("song".into(), a(Grant::Permit, Grant::Permit)),
            ("use".into(), a(Grant::Permit, Grant::Permit)),
            ("grant".into(), a(Grant::Permit, Grant::Permit)),
        ]),
        BTreeMap::new(),
        vec![],
    )
}
/// A motif may be removed only once a (canonical, two) use exists at the
/// parent, which forces a two-unit plan for two draft uses.
fn two_unit_policy() -> ProofPolicyV2 {
    let var = |arrow: &str| PropTerm::Field {
        var: VarRef::Bound { name: "u".into() },
        arrows: vec![arrow.into()],
        field: "id".into(),
    };
    let lit = |s: &str| PropTerm::Lit {
        value: brix_kb::world::transition_preview::proof_gate::prop::PropScalar::Str {
            value: s.into(),
        },
    };
    let eq = |a, b| Formula::Cmp {
        op: PropOp::Eq,
        lhs: a,
        rhs: b,
    };
    let f = Formula::Exists {
        var: "u".into(),
        scope: Scope::All {
            relation: "use".into(),
        },
        body: Box::new(Formula::And {
            a: Box::new(eq(var("motif"), lit("canonical"))),
            b: Box::new(eq(var("song"), lit("two"))),
        }),
    };
    let mut p = permissive();
    p.actions.get_mut("motif").unwrap().remove = Grant::RequireProof;
    p.gates.insert(
        "motif-removal".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            ProofGateRole::Authorization,
            f,
            limits64(),
        ),
    );
    p
}

struct W {
    dir: PathBuf,
    root: PathBuf,
    goal: Goal,
    seeded: Pin,
}
impl Drop for W {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn scratch_dir(tag: &str) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!(
        "brix-f8-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn add_rule(rows: Vec<(RowId, BTreeMap<String, String>)>) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.into_iter().collect(),
    }
}

/// `victims` are motifs rewired into `canonical`; `reverse` flips both the
/// seed insertion order and the order of the goal's rewires.
fn world(policy: ProofPolicyV2, uses: &[(&str, &str, &str)], victims: &[&str], reverse: bool) -> W {
    let dir = scratch_dir("w");
    let root = dir.join("world");
    let genesis = v2::init(&root, "w", &policy).unwrap();
    let mut rows = vec![
        (rid("motif", "canonical"), flds(&[])),
        (rid("song", "one"), flds(&[])),
        (rid("song", "two"), flds(&[])),
        (
            rid("use", "unrelated"),
            flds(&[("motif", "canonical"), ("song", "one")]),
        ),
    ];
    for v in victims {
        rows.push((rid("motif", v), flds(&[])));
    }
    for (k, m, s) in uses {
        rows.push((rid("use", k), flds(&[("motif", m), ("song", s)])));
    }
    if reverse {
        rows.reverse();
    }
    let req = v2::preview_unit(
        &root,
        genesis,
        vec![add_rule(rows)],
        "seed",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let seeded = v2::apply_unit(&root, &req, kb_budget()).unwrap().child;
    let mut rewires: Vec<Rewire> = victims
        .iter()
        .map(|v| Rewire {
            victim: rid("motif", v),
            into: rid("motif", "canonical"),
        })
        .collect();
    if reverse {
        rewires.reverse();
    }
    let goal = Goal {
        origin: seeded,
        dest_origin: seeded,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            rewires,
            ..Default::default()
        },
    };
    W {
        dir,
        root,
        goal,
        seeded,
    }
}

fn brix_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")))
}

struct Ran {
    code: i32,
    stdout: Vec<u8>,
    json: Value,
}
impl Ran {
    fn body(&self) -> &Value {
        &self.json["body"]
    }
    fn value(&self) -> &Value {
        &self.json["body"]["outcome"]["value"]
    }
}

/// Write `input` (as given, key order preserved by `text`) and run one command.
fn run_text(w: &W, cmd: &str, input: &str, extra: &[&str]) -> Ran {
    static N: AtomicU64 = AtomicU64::new(0);
    let file = w
        .dir
        .join(format!("in-{}.json", N.fetch_add(1, Ordering::Relaxed)));
    fs::write(&file, input).unwrap();
    let out = Command::new(brix_bin())
        .args(["world", "transition", cmd, "--world"])
        .arg(&w.root)
        .arg("--input")
        .arg(&file)
        .args(extra)
        .output()
        .unwrap();
    let json: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{cmd}: stdout is not JSON ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    Ran {
        code: out.status.code().unwrap(),
        stdout: out.stdout,
        json,
    }
}
fn run(w: &W, cmd: &str, input: &Value, extra: &[&str]) -> Ran {
    run_text(w, cmd, &input.to_string(), extra)
}

fn canon(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical_value(v, &mut out).unwrap();
    out
}
fn doc_json<T: brix_kb::world::transition_contract::WireDoc>(t: &T) -> Value {
    serde_json::from_slice(&encode_doc(t).unwrap()).unwrap()
}
fn goal_doc(w: &W) -> Value {
    doc_json(&w.goal)
}
fn intent(w: &W) -> Value {
    json!({"goal": serde_json::to_value(doc_ref(&w.goal).unwrap()).unwrap(), "bindings": [], "adoptions": []})
}
fn pin_json(p: Pin) -> Value {
    serde_json::to_value(p).unwrap()
}
fn head(w: &W) -> Vec<u8> {
    fs::read(w.root.join("HEAD")).unwrap()
}
/// Every file under the world (relative name and bytes): a refusal must leave
/// the whole tree byte-identical, not only HEAD.
fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push((
                    p.strip_prefix(base).unwrap().display().to_string(),
                    fs::read(&p).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

fn plot_input(w: &W, target: Pin) -> Value {
    json!({"goal": goal_doc(w), "target": pin_json(target), "bindings": []})
}
fn plotted(w: &W) -> (Value, Value) {
    let r = run(w, "plot", &plot_input(w, w.seeded), &[]);
    assert_eq!(r.code, 0, "{}", String::from_utf8_lossy(&r.stdout));
    assert_eq!(r.value()["kind"], "ready");
    (r.value()["plan"].clone(), r.value()["artifact"].clone())
}
fn exec_input(w: &W, target: Pin, artifact: &Value, more: usize) -> Value {
    json!({"goal": goal_doc(w), "intent": intent(w), "target": pin_json(target),
           "plan": artifact, "continue_units": more})
}

#[test]
fn f8_plot_verify_execute_finish_and_verify_completion_roundtrip() {
    let w = world(
        permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (plan_ref, artifact) = plotted(&w);
    assert_eq!(plan_ref["format"], "brix.world.migration-plan@1");
    // The success envelope is the F8 tagged document.
    let again = run(&w, "plot", &plot_input(&w, w.seeded), &[]);
    assert_eq!(again.json["format"], "brix.cli.transition-result@2");
    assert_eq!(again.body()["run"]["plan"], plan_ref);
    // verify-plan: the canonical artifact bytes at their Ref.
    let artifact_file = w.dir.join("plan.json");
    fs::write(&artifact_file, canon(&artifact)).unwrap();
    let verified = run(
        &w,
        "verify-plan",
        &json!({"goal": goal_doc(&w), "intent": intent(&w), "target": pin_json(w.seeded), "artifact": plan_ref}),
        &["--artifact", artifact_file.to_str().unwrap()],
    );
    assert_eq!(
        verified.code,
        0,
        "{}",
        String::from_utf8_lossy(&verified.stdout)
    );
    assert_eq!(verified.value()["artifact"], plan_ref);
    assert_eq!(verified.value()["verified_at"], pin_json(w.seeded));
    // execute the whole migration through repeated replotting.
    let done = run(
        &w,
        "execute-next",
        &exec_input(&w, w.seeded, &artifact, 8),
        &[],
    );
    assert_eq!(done.code, 0, "{}", String::from_utf8_lossy(&done.stdout));
    let receipts = done.value()["receipts"].as_array().unwrap().clone();
    assert!(!receipts.is_empty());
    assert_eq!(
        done.body()["run"]["committed"].as_array().unwrap().len(),
        receipts.len()
    );
    let completion = done.value()["completion"].clone();
    assert!(completion.is_object());
    // Each receipt's edge verifies in a fresh process.
    for r in &receipts {
        let v = run(&w, "verify", &json!({"edge": r["edge"]}), &[]);
        assert_eq!(v.code, 0, "{}", String::from_utf8_lossy(&v.stdout));
        assert_eq!(v.value()["verified_at"], r["edge"]["child"]);
    }
    // finish at the published HEAD, then verify the completion.
    let head_pin = current_base(&w.root).unwrap();
    let fin = run(&w, "finish", &plot_input(&w, head_pin), &[]);
    assert_eq!(fin.code, 0, "{}", String::from_utf8_lossy(&fin.stdout));
    assert_eq!(fin.value()["kind"], "satisfied");
    let vc = run(
        &w,
        "verify-completion",
        &json!({"goal": goal_doc(&w), "intent": intent(&w), "target": pin_json(head_pin),
                "completion": fin.value()["completion"]}),
        &[],
    );
    assert_eq!(vc.code, 0, "{}", String::from_utf8_lossy(&vc.stdout));
    assert_eq!(vc.value()["kind"], "verified");
    // finish BEFORE the migration is Unfinished: it never exits as success.
    let before = run(&w, "finish", &plot_input(&w, w.seeded), &[]);
    assert_eq!(before.code, 1);
    assert_eq!(before.json["format"], "brix.cli.transition-error@2");
    assert_eq!(before.body()["residual"]["kind"], "remaining");
}

#[test]
fn plan_log_and_ids_ignore_engine_budget_insertion_and_array_order() {
    let uses = [("a", "draft", "one"), ("b", "draft2", "two")];
    let w1 = world(permissive(), &uses, &["draft", "draft2"], false);
    let w2 = world(permissive(), &uses, &["draft", "draft2"], true);
    // Row insertion order does not reach the pin.
    assert_eq!(w1.seeded, w2.seeded);
    let core = |r: &Ran| {
        let art = &r.value()["artifact"]["body"];
        canon(
            &json!({"steps": art["steps"], "edges": art["edges"], "units": art["units"],
                      "chase": art["chase"], "deps": art["deps"]}),
        )
    };
    let base = run(&w1, "plot", &plot_input(&w1, w1.seeded), &[]);
    assert_eq!(base.code, 0);
    let outcome = |r: &Ran| canon(&r.body()["outcome"]);
    // Other engine, other sufficient budgets: the whole OUTCOME is byte-equal
    // (only the run report, which carries limits and counters, may differ).
    for extra in [
        vec!["--engine", "scan"],
        vec!["--engine", "indexed", "--limit", "work=9000000"],
        vec![
            "--engine",
            "scan",
            "--limit",
            "work=30000000",
            "--limit",
            "matches=500000",
        ],
    ] {
        let r = run(&w1, "plot", &plot_input(&w1, w1.seeded), &extra);
        assert_eq!(r.code, 0, "{extra:?}");
        assert_eq!(outcome(&r), outcome(&base), "{extra:?}");
    }
    // The same goal with every JSON object key reversed, in a world seeded in
    // the opposite insertion order.
    let reversed = reverse_keys(&plot_input(&w2, w2.seeded));
    let r2 = run_text(&w2, "plot", &reversed, &[]);
    assert_eq!(r2.code, 0, "{}", String::from_utf8_lossy(&r2.stdout));
    // Goal array order (rewires) is part of the goal's identity, but the plan's
    // steps, edges, units, chase and deps are not.
    assert_eq!(core(&r2), core(&base));
    // match: scan vs indexed and a larger budget: identical outcome bytes.
    let pattern = json!({"format": "brix.world.pattern@1", "body": {
        "vars": {"k": {"kind":"key","relation":"use"}, "m": {"kind":"key","relation":"motif"}},
        "rows": {"u": {"relation":"use","key":{"kind":"var","value":"k"},
                       "fields":{"motif":{"kind":"var","value":"m"}}}},
        "tests": []}});
    let q = json!({"mode":"arbitrary","require":"all","seed":{}});
    let mreq = json!({"pattern": pattern, "query": q, "pin": pin_json(w1.seeded)});
    let a = run(&w1, "match", &mreq, &["--engine", "scan"]);
    let b = run(
        &w1,
        "match",
        &mreq,
        &["--engine", "indexed", "--limit", "work=40000000"],
    );
    assert_eq!(
        (a.code, b.code),
        (0, 0),
        "{}",
        String::from_utf8_lossy(&a.stdout)
    );
    assert_eq!(outcome(&a), outcome(&b));
    assert_eq!(a.value()["result"]["kind"], "finished");
    assert_eq!(
        a.value()["result"]["value"]["value"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

fn reverse_keys(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<_> = m.keys().collect();
            keys.sort();
            keys.reverse();
            let body: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap(),
                        reverse_keys(&m[k])
                    )
                })
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(reverse_keys).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

#[test]
fn no_match_and_unfinished_match_exit_families() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let pattern = |relation: &str, key: &str| {
        json!({"format": "brix.world.pattern@1", "body": {
        "vars": {},
        "rows": {"u": {"relation":relation,"key":{"kind":"const","value":{"sort":{"kind":"key","relation":relation},"text":key}},
                       "fields":{}}},
        "tests": []}})
    };
    let q = json!({"mode":"arbitrary","require":"all","seed":{}});
    // A completed negative query exits success with an explicit no_match.
    let none = run(
        &w,
        "match",
        &json!({"pattern": pattern("motif", "absent"), "query": q, "pin": pin_json(w.seeded)}),
        &[],
    );
    assert_eq!(none.code, 0, "{}", String::from_utf8_lossy(&none.stdout));
    assert_eq!(none.value()["result"]["value"]["kind"], "no_match");
    let deps = &none.value()["deps"];
    assert_eq!(deps["complete"], true);
    assert_eq!(
        deps["loci"][0]["at"],
        json!({"kind":"published", "value":pin_json(w.seeded)})
    );
    assert_eq!(deps["scans"][0]["locus"], deps["loci"][0]);
    assert_eq!(deps["scans"][0]["mode"], "negative");
    // An exhausted budget is Unfinished, never no_match, and never success.
    let cut = run(
        &w,
        "match",
        &json!({"pattern": pattern("motif", "absent"), "query": q, "pin": pin_json(w.seeded)}),
        &["--limit", "work=1"],
    );
    assert_eq!(cut.code, 1);
    assert_eq!(cut.json["body"]["outcome"]["kind"], "unfinished");
    // Ambiguous unique selection is a refusal-family exit.
    let amb = run(
        &w,
        "match",
        &json!({"pattern": {"format":"brix.world.pattern@1","body":{
            "vars":{"s":{"kind":"key","relation":"song"}},
            "rows":{"x":{"relation":"song","key":{"kind":"var","value":"s"},"fields":{}}},
            "tests":[]}},
            "query": {"mode":"arbitrary","require":"unique","seed":{}},
            "pin": pin_json(w.seeded)}),
        &[],
    );
    assert_eq!(amb.code, 1, "{}", String::from_utf8_lossy(&amb.stdout));
}

#[test]
fn tamper_matrix_is_refused_without_publication() {
    let w = world(
        permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (plan_ref, artifact) = plotted(&w);
    let flip = |v: &mut Value| {
        let s = v.as_str().unwrap().to_string();
        let mut c: Vec<char> = s.chars().collect();
        c[0] = if c[0] == '0' { '1' } else { '0' };
        *v = Value::String(c.into_iter().collect());
    };
    let mut cases: Vec<(&str, Value)> = Vec::new();
    // pin
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    flip(&mut x["target"]["revision_digest"]);
    cases.push(("pin", x));
    // program (manifest digest of the pin)
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    flip(&mut x["target"]["manifest_digest"]);
    cases.push(("program", x));
    // site/goal reference in the expected intent
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    flip(&mut x["intent"]["goal"]["digest"]);
    cases.push(("intent_goal", x));
    // report: a plan whose step term was changed
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    let step = &mut x["plan"]["body"]["steps"][0]["body"];
    *step = json!({"tampered": true});
    cases.push(("term", x));
    // scan: the chase log with its events truncated
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    x["plan"]["body"]["chase"]["log"]["body"]["events"] = json!([]);
    cases.push(("scan", x));
    // missing frontier: every unit removed from the plan
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    x["plan"]["body"]["units"] = json!([]);
    cases.push(("missing_frontier", x));
    // deps: a dependency reference dropped
    let mut x = exec_input(&w, w.seeded, &artifact, 0);
    x["plan"]["body"]["deps"] = json!([]);
    cases.push(("deps", x));
    let before = tree(&w.root);
    let head_before = head(&w);
    for (name, input) in cases {
        let r = run(&w, "execute-next", &input, &[]);
        assert_ne!(
            r.code,
            0,
            "{name}: tampered input must not exit success: {}",
            String::from_utf8_lossy(&r.stdout)
        );
        assert_eq!(r.json["format"], "brix.cli.transition-error@2", "{name}");
        assert_eq!(head(&w), head_before, "{name}: HEAD bytes changed");
        assert_eq!(tree(&w.root), before, "{name}: the world tree changed");
    }
    // report: artifact bytes that do not match their Ref (verify-plan).
    let bad = w.dir.join("bad-plan.json");
    let mut tampered = artifact.clone();
    tampered["body"]["units"] = json!([]);
    fs::write(&bad, canon(&tampered)).unwrap();
    let r = run(
        &w,
        "verify-plan",
        &json!({"goal": goal_doc(&w), "intent": intent(&w), "target": pin_json(w.seeded), "artifact": plan_ref}),
        &["--artifact", bad.to_str().unwrap()],
    );
    assert_eq!(r.code, 1);
    assert_eq!(r.body()["error"]["reason"], "artifact_digest");
    assert_eq!(head(&w), head_before);
    assert_eq!(tree(&w.root), before);
    // The untampered plan still executes: the matrix refused each case for its
    // own reason, not because the world was unusable.
    let ok = run(
        &w,
        "execute-next",
        &exec_input(&w, w.seeded, &artifact, 0),
        &[],
    );
    assert_eq!(ok.code, 0, "{}", String::from_utf8_lossy(&ok.stdout));
    assert_ne!(head(&w), head_before);
}

#[test]
fn stale_refusal_is_not_success_and_leaves_head_unchanged() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let (_, artifact) = plotted(&w);
    // Move HEAD with an unrelated write, then try the old plan.
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(rid("song", "late"), flds(&[]))])],
        "late",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    v2::apply_unit(&w.root, &req, kb_budget()).unwrap();
    let before = tree(&w.root);
    let r = run(
        &w,
        "execute-next",
        &exec_input(&w, w.seeded, &artifact, 0),
        &[],
    );
    assert_eq!(r.code, 1, "{}", String::from_utf8_lossy(&r.stdout));
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
    assert_eq!(tree(&w.root), before);
}

#[test]
fn refused_second_unit_preserves_prefix_on_wire() {
    // Two draft uses under the two-unit policy: unit 1 commits, then the
    // shared meter runs out at the next step. The committed prefix, the
    // obligation and the unevaluated scope must all be on the wire.
    let mk = || {
        world(
            two_unit_policy(),
            &[("a", "draft", "one"), ("b", "draft", "two")],
            &["draft"],
            false,
        )
    };
    let mut found = None;
    for work in (300..60_000u64).step_by(300) {
        let w = mk();
        let (_, artifact) = plotted(&w);
        let limit = format!("work={work}");
        let r = run(
            &w,
            "execute-next",
            &exec_input(&w, w.seeded, &artifact, 8),
            &["--limit", &limit],
        );
        let committed = r.body()["run"]["committed"].as_array().map_or(0, Vec::len);
        if r.code != 0 && committed == 1 {
            found = Some((w, r));
            break;
        }
    }
    let (w, r) = found.expect("some budget commits exactly one unit and then stops");
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
    let receipts = r.body()["run"]["committed"].as_array().unwrap();
    assert_eq!(receipts.len(), 1, "the sole receipt");
    // HEAD is exactly the first child, and the receipt's edge verifies.
    assert_eq!(
        pin_json(current_base(&w.root).unwrap()),
        receipts[0]["edge"]["child"]
    );
    let v = run(&w, "verify", &json!({"edge": receipts[0]["edge"]}), &[]);
    assert_eq!(v.code, 0, "{}", String::from_utf8_lossy(&v.stdout));
    // Remaining scope: an explicit stop frontier, not an empty success.
    assert_eq!(r.body()["error"]["reason"], "unfinished");
    assert!(r.body()["run"]["stop"]["unsearched"]
        .as_array()
        .is_some_and(|u| !u.is_empty()));
    assert_eq!(r.body()["residual"]["kind"], "unevaluated");
}

#[test]
fn refused_first_unit_names_the_refusal_and_commits_nothing() {
    // A world whose policy denies the removal outright: the plan is not
    // derivable, plot says why, and nothing is committed.
    let mut p = permissive();
    p.actions.get_mut("motif").unwrap().remove = Grant::Deny;
    let w = world(p, &[("a", "draft", "one")], &["draft"], false);
    let before = tree(&w.root);
    let r = run(&w, "plot", &plot_input(&w, w.seeded), &[]);
    assert_eq!(r.code, 1, "{}", String::from_utf8_lossy(&r.stdout));
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
    assert_eq!(r.body()["run"]["committed"], json!([]));
    assert_eq!(tree(&w.root), before);
}

fn grant_policy() -> ProofPolicyV2 {
    let granted = Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "g".into() },
                arrows: vec![],
                field: "for_row".into(),
            },
            rhs: PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        }),
    };
    let mut p = permissive();
    p.actions.get_mut("motif").unwrap().remove = Grant::RequireProof;
    p.gates.insert(
        "needs-grant".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            ProofGateRole::Authorization,
            granted,
            limits64(),
        ),
    );
    p
}

#[test]
fn false_recheck_reports_verified_violation_without_grade() {
    let w = world(grant_policy(), &[], &["m1"], false);
    let removal = vec![Rule {
        left: [(rid("motif", "m1"), flds(&[]))].into_iter().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }];
    // The unauthorized removal is refused and its dual retained.
    let request =
        v2::unchecked_request(&w.root, w.seeded, removal, "early", Purpose::Direct).unwrap();
    let head_before = head(&w);
    let ApplyError::Refused(refusal) = v2::apply2(&w.root, &request, kb_budget()).unwrap_err()
    else {
        panic!("a violated gate must refuse")
    };
    assert_eq!(head(&w), head_before);
    let evidence = refusal.evidence.clone().expect("retained dual");
    let site = serde_json::to_value(refusal.site.clone().unwrap()).unwrap();
    let target = |site: &Value, evidence: &Value| {
        json!({"target": {"kind": "retained_violation",
            "request": serde_json::to_value(&request).unwrap(),
            "site": site, "evidence": evidence}})
    };
    let evidence_json = serde_json::to_value(&evidence).unwrap();
    // Verified dual: Violated, no grade, exit nonzero. The proposal files are
    // not needed: the CLI is handed the request and replays from the world.
    let v = run(&w, "recheck-claim", &target(&site, &evidence_json), &[]);
    assert_eq!(v.code, 1, "{}", String::from_utf8_lossy(&v.stdout));
    assert_eq!(v.value()["kind"], "violated");
    assert_eq!(v.value()["grade"], Value::Null);
    assert_eq!(v.value()["gate"], "needs-grant");
    // Wrong site: refused, distinct from violated.
    let wrong_site = run(
        &w,
        "recheck-claim",
        &target(&json!({"kind": "step", "index": 7}), &evidence_json),
        &[],
    );
    assert_eq!(wrong_site.code, 1);
    assert_ne!(wrong_site.body()["error"]["refusal"]["kind"], Value::Null);
    // Missing target: the retained blob is absent -> a named missing_target.
    let mut absent = evidence_json.clone();
    absent["digest"] = json!("0".repeat(64));
    let m = run(&w, "recheck-claim", &target(&site, &absent), &[]);
    assert_eq!(m.code, 1);
    assert_eq!(m.body()["error"]["reason"], "missing_target");
    assert_eq!(m.body()["residual"]["state"], "missing_target");
    // Interrupted: a tiny replay budget is never reported as a violation.
    let cut = run(
        &w,
        "recheck-claim",
        &target(&site, &evidence_json),
        &["--limit", "kernel_steps=1"],
    );
    assert_eq!(cut.code, 1);
    assert_eq!(
        cut.body()["error"]["reason"],
        "interrupted",
        "{}",
        String::from_utf8_lossy(&cut.stdout)
    );
    assert_eq!(cut.body()["residual"]["state"], "interrupted");
    // A read_finish target without its exact intent document is refused by name
    // (never a fake grade); the real replay is `read_finish_replays_the_named_gate`.
    let g = run(
        &w,
        "recheck-claim",
        &json!({"target": {"kind":"read_finish","target": pin_json(w.seeded),
                           "intent": {"intent": {"format":"x@1","digest":"0".repeat(64)}}, "gate":"g"}}),
        &[],
    );
    assert_eq!(g.code, 1);
    assert_eq!(g.body()["error"]["reason"], "intent_not_supplied");
}

#[test]
fn stable_values_summary_reports_source_only_receipt() {
    // `impact` over two real pins with no registered claim evaluator and no
    // declared claim source: the answer is incomplete, never "all stable".
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(rid("song", "late"), flds(&[]))])],
        "late",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let to = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
    let r = run(
        &w,
        "impact",
        &json!({"from": pin_json(w.seeded), "to": pin_json(to), "scope": {"kind": "registered_world"}}),
        &[],
    );
    assert_eq!(
        r.code,
        1,
        "an incomplete inventory is Unknown, not success: {}",
        String::from_utf8_lossy(&r.stdout)
    );
    let summary = &r.value()["summary"];
    assert_eq!(summary["all_stable"], false);
    assert_eq!(summary["registry_wide"], false);
    assert_eq!(summary["before_complete"], false);
    assert!(summary["missing_scopes"]
        .as_array()
        .is_some_and(|m| !m.is_empty()));
    // The delta itself is exact: one added row.
    assert_eq!(
        r.value()["report"]["body"]["delta"]["edits"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
}

/// Remove the last element of the first non-empty array found (depth first).
fn drop_last_listed(v: &mut Value) -> bool {
    match v {
        Value::Array(a) if !a.is_empty() => {
            a.pop();
            true
        }
        Value::Array(a) => a.iter_mut().any(drop_last_listed),
        Value::Object(m) => m.values_mut().any(drop_last_listed),
        _ => false,
    }
}

fn identity_morphism(schema: &Schema) -> (Value, Value) {
    let digest = Catalogue::new(schema.clone()).unwrap().digest().to_hex();
    let mut objects = serde_json::Map::new();
    let mut arrows = Vec::new();
    let mut attrs = Vec::new();
    for (name, r) in &schema.relations {
        objects.insert(name.clone(), json!(name));
        for a in r.arrows.keys() {
            arrows.push(json!({"source": name, "arrow": a, "path": [a]}));
        }
        for a in r.attributes.keys() {
            attrs.push(json!({"source": name, "attr": a, "path": [], "terminal_attr": a}));
        }
    }
    let m = json!({"format": "brix.world.schema-morphism@1", "body": {
        "source_schema": digest, "target_schema": digest,
        "objects": objects, "arrows": arrows, "attributes": attrs}});
    (m, serde_json::to_value(schema).unwrap())
}

#[test]
fn mapping_commands_compute_verify_and_refuse_a_tampered_row() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let (m, schema) = identity_morphism(&mig_schema());
    // morphism-check needs no world rows: the identity morphism is preserved.
    let c = run(
        &w,
        "morphism-check",
        &json!({"source_schema": schema, "target_schema": schema, "morphism": m}),
        &[],
    );
    assert_eq!(c.code, 0, "{}", String::from_utf8_lossy(&c.stdout));
    assert_eq!(c.value()["kind"], "preserved");
    let req = json!({"other_schema": schema, "morphism": m, "pin": pin_json(w.seeded)});
    for kind in ["delta", "sigma", "pi"] {
        let r = run(&w, kind, &req, &[]);
        assert_eq!(r.code, 0, "{kind}: {}", String::from_utf8_lossy(&r.stdout));
        assert_eq!(r.value()["kind"], "computed", "{kind}");
        let artifact_ref = r.value()["artifact"].clone();
        let doc = r.value()["document"].clone();
        let file = w.dir.join(format!("{kind}.json"));
        fs::write(&file, canon(&doc)).unwrap();
        let vreq = json!({"kind": kind, "other_schema": schema, "morphism": m,
                          "pin": pin_json(w.seeded), "artifact": artifact_ref});
        let ok = run(
            &w,
            "verify-view",
            &vreq,
            &["--artifact", file.to_str().unwrap()],
        );
        assert_eq!(
            ok.code,
            0,
            "{kind}: {}",
            String::from_utf8_lossy(&ok.stdout)
        );
        assert_eq!(ok.value()["verified_at"], pin_json(w.seeded));
        // A tampered artifact (one row dropped) fails its Ref; rehashed under
        // its own Ref it fails the recomputation. Neither exits success.
        let mut bad = doc.clone();
        assert!(
            drop_last_listed(&mut bad["body"]),
            "{kind}: no list to tamper in {bad}"
        );
        let bad_file = w.dir.join(format!("{kind}-bad.json"));
        fs::write(&bad_file, canon(&bad)).unwrap();
        let refused = run(
            &w,
            "verify-view",
            &vreq,
            &["--artifact", bad_file.to_str().unwrap()],
        );
        assert_eq!(refused.code, 1, "{kind}");
        let rehashed = json!({"format": artifact_ref["format"], "digest":
            brix_kb::world::transition_contract::doc_digest_of_bytes(
                artifact_ref["format"].as_str().unwrap(), &canon(&bad)).to_hex()});
        let mut vreq2 = vreq.clone();
        vreq2["artifact"] = rehashed;
        let refused = run(
            &w,
            "verify-view",
            &vreq2,
            &["--artifact", bad_file.to_str().unwrap()],
        );
        assert_eq!(refused.code, 1, "{kind} rehashed");
    }
    // A morphism between different catalogues that does not preserve the
    // target's equations is NotPreserved and never exits success.
    let mut wrong = m.clone();
    wrong["body"]["source_schema"] = json!("0".repeat(64));
    let r = run(
        &w,
        "morphism-check",
        &json!({"source_schema": schema, "target_schema": schema, "morphism": wrong}),
        &[],
    );
    assert_ne!(r.code, 0);
}

#[test]
fn independence_and_instantiate_and_preview_use_the_production_checkers() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let row = |rel: &str, key: &str, fields: Value| json!({"id": {"relation": rel, "key": key}, "fields": fields});
    let add = |rows: Vec<Value>| json!({"format": "brix.world.rule@2", "body": {"left": [], "interface": [], "right": rows}});
    let a = add(vec![row("song", "n1", json!({}))]);
    let b = add(vec![row("song", "n2", json!({}))]);
    let same = add(vec![row("song", "n1", json!({}))]);
    let ok = run(
        &w,
        "independence",
        &json!({"a": a, "b": b, "mode": "parallel", "pin": pin_json(w.seeded)}),
        &[],
    );
    assert_eq!(ok.code, 0, "{}", String::from_utf8_lossy(&ok.stdout));
    assert_eq!(ok.value()["kind"], "confirmed");
    let clash = run(
        &w,
        "independence",
        &json!({"a": a, "b": same, "mode": "parallel", "pin": pin_json(w.seeded)}),
        &[],
    );
    assert_eq!(
        clash.code,
        1,
        "a conflict never exits success: {}",
        String::from_utf8_lossy(&clash.stdout)
    );
    assert_eq!(clash.value()["kind"], "conflict");
    // preview (F8 form, flags): the exact request plus an impact answer.
    let step =
        json!({"left": [], "interface": [], "right": [[{"relation":"song","key":"n3"}, {}]]});
    let _ = step;
    let legacy = serde_json::to_value(Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: [(rid("song", "n3"), flds(&[]))].into_iter().collect(),
    })
    .unwrap();
    let p = run(
        &w,
        "preview",
        &json!({"base": pin_json(w.seeded), "request_key": "k1", "steps": [legacy]}),
        &[],
    );
    assert_eq!(p.code, 0, "{}", String::from_utf8_lossy(&p.stdout));
    assert_eq!(p.value()["request"]["request_key"], "k1");
    // Without a declared claim source the impact is incomplete, and says so.
    assert_eq!(p.value()["impact"]["kind"], "finished");
    // preview must not publish.
    assert_eq!(pin_json(current_base(&w.root).unwrap()), pin_json(w.seeded));
}

#[test]
fn usage_and_io_errors_use_the_usage_exit_family() {
    let w = world(permissive(), &[], &["draft"], false);
    let out = Command::new(brix_bin())
        .args(["world", "transition", "plot", "--world"])
        .arg(&w.root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["format"], "brix.cli.transition-error@2");
    assert_eq!(v["body"]["error"]["kind"], "usage");
    let out = Command::new(brix_bin())
        .args(["world", "transition", "plot", "--bogus"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_world_without_a_policy_is_named_as_such() {
    let mut w = world(permissive(), &[], &["draft"], false);
    let schema = w.dir.join("structural.json");
    let relations = json!({"motif": {"key_field":"id", "attributes":{}, "arrows":{}}});
    let text = json!({"relations": relations, "equations": []}).to_string();
    fs::write(&schema, text).unwrap();
    w.root = w.dir.join("structural");
    let root = w.root.clone();
    // Init answers with the pin of the empty world.
    let pin = transition(&["init", path(&root), "fixture", path(&schema)], 0);
    let pattern = json!({"format": "brix.world.pattern@1", "body": {"vars": {}, "tests": [], "rows":
        {"u": {"relation":"motif", "fields":{}, "key":{"kind":"const",
               "value":{"sort":{"kind":"key","relation":"motif"},"text":"a"}}}}}});
    let query = json!({"mode":"arbitrary","require":"all","seed":{}});
    let before = tree(&root);
    let request = json!({"pattern": pattern, "query": query, "pin": pin});
    let out = run(&w, "match", &request, &[]);
    assert_eq!(out.code, 2);
    assert_eq!(out.body()["error"]["kind"], "usage");
    let message = out.body()["error"].to_string();
    assert!(message.contains("has no proof policy"), "{message}");
    assert_eq!(tree(&root), before);
}

/// The integration manifest: each production command, the lane that owns its
/// production API, and one semantic mutation that a scenario run through the
/// CLI must reject. No fixture-only pass: every scenario drives the binary.
#[test]
fn acceptance_uses_production_entrypoint_after_its_owner() {
    let manifest: Value =
        serde_json::from_str(include_str!("fixtures/f8_integration_manifest.json")).unwrap();
    let commands = manifest["commands"].as_array().unwrap();
    // Every F8 command is listed exactly once and names a lane and a mutation.
    let mut listed: Vec<String> = commands
        .iter()
        .map(|c| c["command"].as_str().unwrap().to_string())
        .collect();
    listed.sort();
    let mut expected: Vec<String> = [
        "match",
        "instantiate",
        "independence",
        "preview",
        "plot",
        "execute-next",
        "finish",
        "verify-completion",
        "verify",
        "verify-plan",
        "verify-log",
        "verify-view",
        "morphism-check",
        "delta",
        "sigma",
        "pi",
        "impact",
        "recheck-claim",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    expected.sort();
    assert_eq!(listed, expected);
    for c in commands {
        for k in [
            "owner_lane",
            "production_entrypoint",
            "mutation",
            "scenario",
        ] {
            assert!(c[k].as_str().is_some_and(|s| !s.is_empty()), "{c}: {k}");
        }
    }
    let w = world(
        permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (plan_ref, artifact) = plotted(&w);
    let (m, schema) = identity_morphism(&mig_schema());
    let mut wrong_m = m.clone();
    wrong_m["body"]["source_schema"] = json!("0".repeat(64));
    let target = pin_json(w.seeded);
    let z = "2".repeat(64);
    let ro_spec = brix_kb::world::categorical::chase::ReadOnlySpec {
        target: Vec::new(),
        denials: Vec::new(),
        equalities: Vec::new(),
    };
    let ro_goal = json!({"format": "brix.world.read-only-goal@2", "body": {
        "pin": target,
        "ids": {"schema": z, "policy": z, "program": z, "profile": z},
        "spec": serde_json::to_value(doc_ref(&ro_spec).unwrap()).unwrap()}});
    let bad_artifact = w.dir.join("manifest-bad.json");
    fs::write(&bad_artifact, b"{}").unwrap();
    let bad = bad_artifact.to_str().unwrap();
    let mut ran = Vec::new();
    for c in commands {
        let name = c["command"].as_str().unwrap();
        let scenario = c["scenario"].as_str().unwrap();
        let before = tree(&w.root);
        let mut extra: Vec<&str> = Vec::new();
        let input = match scenario {
            "unknown_relation_pattern" => {
                json!({"pattern": {"format":"brix.world.pattern@1","body":{
                "vars":{}, "rows":{"x":{"relation":"nope","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"nope"},"text":"k"}},"fields":{}}}, "tests":[]}},
                "query": {"mode":"arbitrary","require":"all","seed":{}}, "pin": target})
            }
            "explicit_selector_names_no_member" => {
                json!({"template": {"format":"brix.world.template@1","body":{
                "left":{"vars":{},"rows":{},"tests":[]},"keep":[],"set_attrs":{},"add":{},"preserved_alias_groups":[]}},
                "query": {"mode":"arbitrary","require":"all","seed":{}},
                "selection": {"kind":"explicit","value": "0".repeat(64)}, "pin": target})
            }
            "conflicting_rules" => {
                let row = json!({"id": {"relation": "song", "key": "n1"}, "fields": {}});
                let add = json!({"format": "brix.world.rule@2", "body": {"left": [], "interface": [], "right": [row]}});
                json!({"a": add, "b": add, "mode": "parallel", "pin": target})
            }
            "unknown_step_form" => {
                json!({"base": target, "request_key": "k", "steps": [{"form": "nope"}]})
            }
            "wrong_pin_digest" => {
                let mut x = plot_input(&w, w.seeded);
                x["target"]["revision_digest"] = json!("1".repeat(64));
                x
            }
            "tampered_plan_units" => {
                let mut x = exec_input(&w, w.seeded, &artifact, 0);
                x["plan"]["body"]["units"] = json!([]);
                x
            }
            "unsatisfied_goal" => plot_input(&w, w.seeded),
            "forged_completion" => {
                let fake = json!({"format":"brix.world.completion@1","body":{"target": target,
                    "check":{"goal": plan_ref, "origin": target, "enrolled": [], "target_content": "0".repeat(64),
                             "bindings": [], "adoptions": [], "checks": "0".repeat(64)}}});
                json!({"goal": goal_doc(&w), "intent": intent(&w), "target": target, "completion": fake})
            }
            "edge_with_wrong_record" => {
                json!({"edge": {"parent": target, "child": target, "request": z, "record": z, "result": z}})
            }
            "artifact_not_at_ref" => {
                extra = vec!["--artifact", bad];
                json!({"goal": goal_doc(&w), "intent": intent(&w), "target": target, "artifact": plan_ref})
            }
            "view_artifact_not_at_ref" => {
                extra = vec!["--artifact", bad];
                json!({"kind":"delta","other_schema": schema, "morphism": m, "pin": target,
                    "artifact": {"format":"brix.world.delta-view@1","digest":"3".repeat(64)}})
            }
            "log_not_at_ref" => {
                extra = vec!["--artifact", bad];
                json!({"goal": ro_goal, "spec": doc_json(&ro_spec),
                    "artifact": {"format":"brix.world.read-only-log@2","digest":"3".repeat(64)}})
            }
            "morphism_wrong_catalogue" => {
                json!({"source_schema": schema, "target_schema": schema, "morphism": wrong_m})
            }
            "mapping_wrong_catalogue" => {
                json!({"other_schema": schema, "morphism": wrong_m, "pin": target})
            }
            "impact_incomplete_inventory" => {
                json!({"from": target, "to": target, "scope": {"kind":"registered_world"}})
            }
            "gate_target_unsupported" => json!({"target": {"kind":"read_finish","target": target,
                "intent": {"intent": {"format":"x@1","digest":"0".repeat(64)}}, "gate":"g"}}),
            other => panic!("manifest names an unknown scenario `{other}`"),
        };
        let r = run(&w, name, &input, &extra);
        assert_eq!(
            r.code,
            1,
            "{name}: the mutation `{}` must exit in the rejected family: {}",
            c["mutation"],
            String::from_utf8_lossy(&r.stdout)
        );
        let expect = &c["expect"];
        assert_eq!(
            r.json.pointer(expect["pointer"].as_str().unwrap()),
            Some(&expect["equals"]),
            "{name}: rejected for the wrong reason: {}",
            String::from_utf8_lossy(&r.stdout)
        );
        assert_eq!(
            tree(&w.root),
            before,
            "{name}: a rejected mutation must not publish"
        );
        ran.push(name.to_string());
    }
    assert_eq!(ran.len(), 18);
}

/// Gate-role tamper (matrix row `gate_role`): a retained violation whose
/// Authorization report was rewritten as Integrity and rehashed consistently
/// (valid canonical bytes, matching digest, file stored under the new name)
/// must still be refused, because the dual is REPLAYED, not trusted. Kills the
/// mutation "verify_violation accepts any well-formed retained blob" (drop the
/// `slot.into_inner() == Some(blob)` replay equality in v2::verify_violation).
#[test]
fn tamper_matrix_gate_role_swap_with_consistent_rehash_is_refused() {
    use brix_kb::world::transition_preview::proof_publication::v2::{
        GateViolation, VIOLATION_FORMAT,
    };
    let w = world(grant_policy(), &[], &["m1"], false);
    let removal = vec![Rule {
        left: [(rid("motif", "m1"), flds(&[]))].into_iter().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }];
    let request =
        v2::unchecked_request(&w.root, w.seeded, removal, "early", Purpose::Direct).unwrap();
    let ApplyError::Refused(refusal) = v2::apply2(&w.root, &request, kb_budget()).unwrap_err()
    else {
        panic!("a violated gate must refuse")
    };
    let evidence = refusal.evidence.clone().unwrap();
    let site = serde_json::to_value(refusal.site.clone().unwrap()).unwrap();
    let dir = w.root.join("violations");
    let original = fs::read(dir.join(format!("{}.json", evidence.digest.to_hex()))).unwrap();
    let blob: GateViolation = serde_json::from_slice(&original).unwrap();
    // Control: the re-encoding is byte-identical, so the forgery below differs
    // ONLY in the role.
    assert_eq!(serde_json::to_vec(&blob).unwrap(), original);
    let mut forged: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(forged["report"]["target"]["role"], "authorization");
    forged["report"]["target"]["role"] = json!("integrity");
    let forged_blob: GateViolation = serde_json::from_value(forged).unwrap();
    let digest = forged_blob.digest().unwrap();
    assert_ne!(digest, evidence.digest);
    fs::write(
        dir.join(format!("{}.json", digest.to_hex())),
        serde_json::to_vec(&forged_blob).unwrap(),
    )
    .unwrap();
    let forged_ref = json!({"format": VIOLATION_FORMAT, "digest": digest.to_hex()});
    let target = |ev: &Value| {
        json!({"target": {"kind": "retained_violation",
            "request": serde_json::to_value(&request).unwrap(), "site": site, "evidence": ev}})
    };
    let before = tree(&w.root);
    let head_before = head(&w);
    let bad = run(&w, "recheck-claim", &target(&forged_ref), &[]);
    assert_eq!(bad.code, 1, "{}", String::from_utf8_lossy(&bad.stdout));
    assert_eq!(bad.body()["error"]["kind"], "refused");
    assert_eq!(bad.body()["error"]["refusal"]["kind"], "invalid_record");
    assert_ne!(bad.value()["kind"], "violated");
    assert_eq!(head(&w), head_before);
    assert_eq!(tree(&w.root), before);
    // The genuine record still verifies as Violated with no grade.
    let ok = run(
        &w,
        "recheck-claim",
        &target(&serde_json::to_value(&evidence).unwrap()),
        &[],
    );
    assert_eq!(ok.value()["kind"], "violated");
    assert_eq!(ok.value()["grade"], Value::Null);
}

/// A foreign write through the checked writer that moves HEAD past `w.seeded`.
fn foreign_write(
    w: &W,
) -> brix_kb::world::transition_preview::proof_publication::ProofPublicationReceipt {
    let foreign = v2::preview_unit(
        &w.root,
        current_base(&w.root).unwrap(),
        vec![add_rule(vec![(rid("song", "foreign"), flds(&[]))])],
        "foreign",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    v2::apply_unit(&w.root, &foreign, kb_budget()).unwrap()
}

/// Exact retry across separate invocations after HEAD moved (G2): the first
/// unit of the ORIGINAL plan already committed, so executing it again answers
/// with the retained receipt (`replay`) and publishes nothing.
#[test]
fn exact_retry_after_foreign_write_returns_the_old_receipt_on_wire() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, artifact) = plotted(&w);
    let first = run(
        &w,
        "execute-next",
        &exec_input(&w, w.seeded, &artifact, 0),
        &[],
    );
    assert_eq!(first.code, 0, "{}", String::from_utf8_lossy(&first.stdout));
    let r1 = first.body()["run"]["committed"][0].clone();
    assert_eq!(r1["edge"]["parent"], pin_json(w.seeded));
    assert_eq!(r1["replay"], json!(false));
    let f = foreign_write(&w);
    assert_ne!(current_base(&w.root).unwrap(), w.seeded);
    let before = tree(&w.root);
    let again = run(
        &w,
        "execute-next",
        &exec_input(&w, w.seeded, &artifact, 0),
        &[],
    );
    assert_eq!(again.code, 0, "{}", String::from_utf8_lossy(&again.stdout));
    let r2 = again.body()["run"]["committed"][0].clone();
    assert_eq!(r2["edge"], r1["edge"], "the old receipt answers");
    assert_eq!(r2["replay"], json!(true));
    // HEAD is exactly the foreign write's child; nothing was published.
    assert_eq!(pin_json(current_base(&w.root).unwrap()), pin_json(f.child));
    assert_eq!(tree(&w.root), before);
    let v = run(&w, "verify", &json!({"edge": r1["edge"]}), &[]);
    assert_eq!(v.code, 0, "{}", String::from_utf8_lossy(&v.stdout));
}

/// Real refusal across separate invocations. A gate refusal is NOT reachable
/// here: the planner simulates every unit against the gates, so a plan that
/// verifies cannot be gate-refused at its own parent. The real-world refusal
/// of a stale plan is a foreign write that lands between plotting and the
/// first execution: no receipt exists for it, so nothing may be published.
#[test]
fn refused_first_unit_after_foreign_write_preserves_head_on_wire() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, artifact) = plotted(&w);
    let f = foreign_write(&w);
    let head = current_base(&w.root).unwrap();
    assert_eq!(head, f.child);
    assert_ne!(head, w.seeded);
    let before = tree(&w.root);
    let second = run(
        &w,
        "execute-next",
        &exec_input(&w, w.seeded, &artifact, 0),
        &[],
    );
    assert_eq!(
        second.code,
        1,
        "{}",
        String::from_utf8_lossy(&second.stdout)
    );
    assert_eq!(second.json["format"], "brix.cli.transition-error@2");
    assert_eq!(second.body()["run"]["committed"], json!([]));
    assert_eq!(pin_json(current_base(&w.root).unwrap()), pin_json(f.child));
    assert_eq!(tree(&w.root), before);
}

#[test]
fn missing_claim_inventory_reports_unknown_and_returns_the_committed_receipt() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let (_, plan) = plotted(&w);
    let mut request = exec_input(&w, w.seeded, &plan, 0);
    request["claims"] = json!(w.dir.join("no-inventory.json"));
    let result = run(&w, "execute-next", &request, &[]);

    assert_eq!(result.code, 0, "{:?}", result.json);
    assert_eq!(result.value()["impact"]["kind"], "unknown");
    assert_eq!(
        result.value()["impact"]["reason"],
        "claim_source_unavailable"
    );
    assert_eq!(
        result.body()["run"]["committed"],
        json!([result.value()["receipt"]])
    );
    let receipt: v2::ApplyReceipt =
        serde_json::from_value(result.value()["receipt"].clone()).unwrap();
    assert_eq!(current_base(&w.root).unwrap(), receipt.edge.child);
    v2::verify_edge(&w.root, &receipt.edge, kb_budget()).unwrap();
}

#[test]
fn gate_rechecks_separate_the_parent_and_simulated_result_from_the_publication() {
    let mut p = permissive();
    p.actions.get_mut("grant").unwrap().add = Grant::RequireProof;
    let all = Scope::All {
        relation: "grant".into(),
    };
    p.gates.insert(
        "first".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "grant".into(),
                change: Change::Add,
            },
            ProofGateRole::Authorization,
            Formula::ForAll {
                var: "g".into(),
                scope: all.clone(),
                body: Box::new(Formula::False),
            },
            limits64(),
        ),
    );
    p.gates.insert(
        "nonempty".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "grant".into(),
                change: Change::Add,
            },
            ProofGateRole::Integrity,
            Formula::Exists {
                var: "g".into(),
                scope: all,
                body: Box::new(Formula::True),
            },
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(
            rid("grant", "g"),
            flds(&[("for_row", "draft")]),
        )])],
        "first",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let file = w.dir.join("request.json");
    fs::write(&file, serde_json::to_vec(&req).unwrap()).unwrap();
    let proposed = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate","request":{"format":"brix.world.transition.request@2","digest":req.digest().unwrap().to_hex()},"site":{"kind":"step","index":0},"gate":"nonempty","subject":null}}),
        &["--artifact", file.to_str().unwrap()],
    );
    let pin = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
    let applied = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"applied_gate","edge":{"parent":pin_json(w.seeded),"child":pin_json(pin)},"site":{"kind":"step","index":0},"gate":"first","subject":null}}),
        &[],
    );
    assert_eq!(applied.code, 0, "{:?}", applied.json);
    let authorization = &applied.value()["grade"];
    assert_eq!(
        authorization["at"],
        json!({"kind": "published", "value": pin_json(w.seeded)})
    );
    assert_eq!(authorization["published_child"], pin_json(pin));
    assert_eq!(authorization["role"], "authorization");
    assert_eq!(proposed.code, 0, "{:?}", proposed.json);
    let integrity = &proposed.value()["grade"];
    assert_eq!(
        integrity["at"],
        json!({
            "kind": "candidate",
            "parent": pin_json(w.seeded),
            "logical": integrity["judged_at"]["rows"],
            "step": 0,
        })
    );
    assert_eq!(integrity["role"], "integrity");
    assert!(integrity["published_child"].is_null());
}

#[test]
fn review_read_finish_false_gate() {
    let mut p = permissive();
    p.gates.insert(
        "always-false".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::False,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let at_seed = run(&w, "plot", &plot_input(&w, w.seeded), &[]);
    eprintln!(
        "plot before removing draft: exit {} error={}",
        at_seed.code,
        at_seed.body()["error"]
    );
    let removal = vec![Rule {
        left: [(rid("motif", "draft"), flds(&[]))].into_iter().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }];
    let direct = v2::preview_unit(
        &w.root,
        w.seeded,
        removal,
        "independent-update",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let pin = v2::apply_unit(&w.root, &direct, kb_budget()).unwrap().child;
    let before = head(&w);
    let zero = run(&w, "plot", &plot_input(&w, pin), &[]);
    let fin = run(&w, "finish", &plot_input(&w, pin), &[]);
    let vc = run(
        &w,
        "verify-completion",
        &json!({"goal": goal_doc(&w), "intent":intent(&w),"target":pin_json(pin),"completion":fin.value()["completion"]}),
        &[],
    );
    let recheck = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"read_finish","target":pin_json(pin),"intent": {"intent": doc_ref(&w.goal).unwrap()}, "gate":"always-false"}}),
        &[],
    );
    eprintln!(
        "zero-step plot {}={} | finish {}={} | verify-completion {}={} | recheck-claim {}={}",
        zero.code,
        zero.value()["kind"],
        fin.code,
        fin.value()["kind"],
        vc.code,
        vc.value()["kind"],
        recheck.code,
        recheck.body()["error"]
    );
    assert_eq!(head(&w), before);
    assert_ne!(fin.code, 0, "FinishIntegrity false");
}

#[test]
fn review_claims_failure_after_commit() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let (_, art) = plotted(&w);
    let mut req = exec_input(&w, w.seeded, &art, 0);
    req["claims"] = json!(w.dir.join("no-inventory.json"));
    let exec = run(&w, "execute-next", &req, &[]);
    let pin = current_base(&w.root).unwrap();
    eprintln!(
        "claims unreadable: exit {} head {}->{} committed={} error={}",
        exec.code,
        w.seeded.revision_seq,
        pin.revision_seq,
        exec.body()["run"]["committed"],
        exec.body()["error"]
    );
    assert!(pin == w.seeded || exec.body()["run"]["committed"].as_array().unwrap().len() == 1);
}

#[test]
fn review_grade_locus() {
    let mut p = permissive();
    p.actions.get_mut("grant").unwrap().add = Grant::RequireProof;
    let all = Scope::All {
        relation: "grant".into(),
    };
    p.gates.insert(
        "first".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "grant".into(),
                change: Change::Add,
            },
            ProofGateRole::Authorization,
            Formula::ForAll {
                var: "g".into(),
                scope: all.clone(),
                body: Box::new(Formula::False),
            },
            limits64(),
        ),
    );
    p.gates.insert(
        "nonempty".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "grant".into(),
                change: Change::Add,
            },
            ProofGateRole::Integrity,
            Formula::Exists {
                var: "g".into(),
                scope: all,
                body: Box::new(Formula::True),
            },
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(
            rid("grant", "g"),
            flds(&[("for_row", "draft")]),
        )])],
        "first",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let file = w.dir.join("request.json");
    fs::write(&file, serde_json::to_vec(&req).unwrap()).unwrap();
    let proposed = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate","request":{"format":"brix.world.transition.request@2","digest":req.digest().unwrap().to_hex()},"site":{"kind":"step","index":0},"gate":"nonempty","subject":null}}),
        &["--artifact", file.to_str().unwrap()],
    );
    let pin = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
    let applied = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"applied_gate","edge":{"parent":pin_json(w.seeded),"child":pin_json(pin)},"site":{"kind":"step","index":0},"gate":"first","subject":null}}),
        &[],
    );
    eprintln!("proposal integrity nonempty at parent with zero rows {}={} | applied authorization empty at child with one row {}={}",proposed.code,proposed.value(),applied.code,applied.value());
    // Authorization is judged at the exact parent; the unpublished proposal is a
    // candidate locus and never a published judgment (review #4, PR-1).
    assert_eq!(
        applied.value()["grade"]["at"],
        json!({"kind": "published", "value": pin_json(w.seeded)})
    );
    assert_eq!(proposed.value()["grade"]["at"]["kind"], "candidate");
}

/// Blocker 2 (Astra 6.3): the zero-step plot, finish and the explicit
/// ReadFinish recheck all replay policy FinishIntegrity gates at the published
/// target through one verifier. A false gate is never a satisfied finish.
#[test]
fn read_finish_replays_the_named_gate_and_a_false_gate_blocks_every_path() {
    let mut p = permissive();
    for (name, f) in [
        ("always-false", Formula::False),
        ("always-true", Formula::True),
    ] {
        p.gates.insert(
            name.into(),
            GateV2::kernel(
                GateOn::FinishIntegrity,
                ProofGateRole::Integrity,
                f,
                limits64(),
            ),
        );
    }
    let w = world(p, &[], &["draft"], false);
    let removal = vec![Rule {
        left: [(rid("motif", "draft"), flds(&[]))].into_iter().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }];
    let direct = v2::preview_unit(
        &w.root,
        w.seeded,
        removal,
        "independent-update",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let pin = v2::apply_unit(&w.root, &direct, kb_budget()).unwrap().child;
    let before = head(&w);
    // Zero-step plot and finish: nonzero, never satisfied.
    let zero = run(&w, "plot", &plot_input(&w, pin), &[]);
    assert_ne!(zero.code, 0);
    assert_ne!(zero.value()["kind"], "satisfied");
    let fin = run(&w, "finish", &plot_input(&w, pin), &[]);
    assert_ne!(fin.code, 0);
    assert!(
        String::from_utf8_lossy(&fin.stdout).contains("finish-gate:always-false"),
        "the refusal names the false gate: {}",
        String::from_utf8_lossy(&fin.stdout)
    );
    // Explicit ReadFinish with the exact intent document.
    let bound: brix_kb::world::categorical::execute::BoundIntent =
        serde_json::from_value(intent(&w)).unwrap();
    let file = w.dir.join("intent.json");
    fs::write(&file, canon(&intent(&w))).unwrap();
    let named = serde_json::to_value(bound.intent_ref().unwrap()).unwrap();
    let target = |gate: &str, intent_ref: &Value| {
        json!({"target":{"kind":"read_finish","target":pin_json(pin),
                         "intent":{"intent": intent_ref}, "gate":gate}})
    };
    let arg = ["--artifact", file.to_str().unwrap()];
    let bad = run(&w, "recheck-claim", &target("always-false", &named), &arg);
    assert_eq!(bad.code, 1, "{}", String::from_utf8_lossy(&bad.stdout));
    assert_eq!(bad.value()["kind"], "violated");
    assert_eq!(bad.value()["locus"]["at"]["kind"], "published");
    assert_eq!(bad.value()["locus"]["at"]["value"], pin_json(pin));
    let good = run(&w, "recheck-claim", &target("always-true", &named), &arg);
    assert_eq!(good.code, 0, "{}", String::from_utf8_lossy(&good.stdout));
    assert_eq!(good.value()["kind"], "established");
    assert_eq!(good.value()["grade"]["at"]["value"], pin_json(pin));
    // A different intent reference is refused, never judged.
    let other = json!({"format":"brix.world.bound-intent@1","digest":"0".repeat(64)});
    let wrong = run(&w, "recheck-claim", &target("always-false", &other), &arg);
    assert_ne!(wrong.code, 0);
    assert_ne!(wrong.value()["kind"], "violated");
    assert_eq!(head(&w), before);
}

#[test]
fn review2_read_finish_distinguishes_goals() {
    use brix_kb::world::categorical::execute::BoundIntent;
    let mut p = permissive();
    p.gates.insert(
        "ok".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::True,
            limits64(),
        ),
    );
    let w = world(p, &[], &["a", "b"], false);
    let mut a = w.goal.clone();
    a.spec.rewires.remove(0);
    let mut b = w.goal.clone();
    b.spec.rewires.pop();
    let bind = |goal: &Goal| BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };
    let (a, b) = (bind(&a), bind(&b));
    assert_ne!(a.intent_ref().unwrap(), b.intent_ref().unwrap());
    let file = w.dir.join("intent.json");
    let recheck = |named: &BoundIntent, supplied: &BoundIntent| {
        fs::write(&file, serde_json::to_vec(supplied).unwrap()).unwrap();
        run(
            &w,
            "recheck-claim",
            &json!({"target":{"kind":"read_finish","target":w.seeded,
            "intent":{"intent":named.intent_ref().unwrap()},"gate":"ok"}}),
            &["--artifact", path(&file)],
        )
    };
    assert_ne!(recheck(&a, &b).code, 0);
    let (x, y) = (recheck(&a, &a), recheck(&b, &b));
    for r in [&x, &y] {
        assert_eq!(r.code, 0, "{}", r.json);
        assert_eq!(r.value()["grade"]["at"]["value"], pin_json(w.seeded));
        eprintln!(
            "target={} context={} evidence={}",
            r.value()["grade"]["target"],
            r.value()["grade"]["context"],
            r.value()["grade"]["evidence"]
        );
    }
    assert_ne!(
        x.value()["grade"]["target"],
        y.value()["grade"]["target"],
        "two different named goals must have distinct GateBindings"
    );
    assert_ne!(x.value()["grade"]["context"], y.value()["grade"]["context"]);
}

#[test]
fn review2_read_finish_dual_at_new_pin() {
    use brix_kb::world::categorical::execute::BoundIntent;
    let mut p = permissive();
    let empty = Formula::ForAll {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::False),
    };
    p.gates.insert(
        "empty".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            empty,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let bound: BoundIntent = serde_json::from_value(intent(&w)).unwrap();
    let file = w.dir.join("intent.json");
    fs::write(&file, canon(&intent(&w))).unwrap();
    let recheck = |at| {
        run(
            &w,
            "recheck-claim",
            &json!({"target":{"kind":"read_finish","target":at,
        "intent":{"intent":bound.intent_ref().unwrap()},"gate":"empty"}}),
            &["--artifact", path(&file)],
        )
    };
    let direct = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![
            add_rule(vec![(rid("grant", "g"), flds(&[("for_row", "draft")]))]),
            Rule {
                left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
                interface: Rows::new(),
                right: Rows::new(),
            },
        ],
        "change",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&w.root, &direct, kb_budget()).unwrap().child;
    let old = recheck(w.seeded);
    assert_eq!(old.code, 0);
    assert_eq!(old.value()["grade"]["at"]["value"], pin_json(w.seeded));
    let before = tree(&w.root);
    let bad = recheck(q);
    assert_eq!(bad.code, 1);
    assert_eq!(bad.value()["kind"], "violated");
    assert_eq!(bad.value()["locus"]["at"]["value"], pin_json(q));
    assert!(bad.value()["gate_judgment"]["grade"].is_null());
    assert_ne!(run(&w, "finish", &plot_input(&w, q), &[]).code, 0);
    assert_eq!(current_base(&w.root).unwrap(), q);
    eprintln!(
        "witness={} world unchanged={}",
        bad.value()["witness"],
        before == tree(&w.root)
    );
    assert_eq!(
        bad.value()["witness"]["format"],
        "brix.world.gate-violation@1",
        "retain a replayable violation, not just the digest of a synthetic request"
    );
}

#[test]
fn review2_finish_honors_kernel_limit() {
    use brix_kb::world::categorical::execute::BoundIntent;
    let mut p = permissive();
    p.gates.insert(
        "ok".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::True,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let applied = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 0), &[]);
    assert_eq!(applied.code, 0);
    let q = current_base(&w.root).unwrap();
    let valid = run(&w, "finish", &plot_input(&w, q), &[]);
    assert_eq!(valid.code, 0);
    let limited = ["--limit", "kernel_steps=1"];
    let zero = run(&w, "plot", &plot_input(&w, q), &limited);
    let fin = run(&w, "finish", &plot_input(&w, q), &limited);
    let verify = run(
        &w,
        "verify-completion",
        &json!({"goal":goal_doc(&w),"intent":intent(&w),
        "target":q, "completion":valid.value()["completion"]}),
        &limited,
    );
    let bound: BoundIntent = serde_json::from_value(intent(&w)).unwrap();
    let file = w.dir.join("intent.json");
    fs::write(&file, canon(&intent(&w))).unwrap();
    let recheck = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"read_finish","target":q,
        "intent":{"intent":bound.intent_ref().unwrap()},"gate":"ok"}}),
        &["--artifact", path(&file), "--limit", "kernel_steps=1"],
    );
    assert_eq!(recheck.code, 1);
    assert_eq!(recheck.body()["outcome"]["kind"], "unfinished");
    assert_eq!(
        [zero.code, fin.code, verify.code],
        [1, 1, 1],
        "plot/finish/verify-completion must honor the same kernel limit as ReadFinish"
    );
}

#[test]
fn review2_managed_writer_mints_own_grant() {
    let w = world(grant_policy(), &[], &["draft"], false);
    let remove = Rule {
        left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let first = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![remove.clone()],
        "early",
        Purpose::Direct,
    )
    .unwrap();
    assert!(matches!(
        v2::apply2(&w.root, &first, kb_budget()),
        Err(ApplyError::Refused(_))
    ));
    let issue = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(
            rid("grant", "mine"),
            flds(&[("for_row", "draft")]),
        )])],
        "self-issue",
        Purpose::Direct,
    )
    .unwrap();
    if let Ok(one) = v2::apply2(&w.root, &issue, kb_budget()) {
        v2::verify_edge(&w.root, &one.edge, kb_budget()).unwrap();
        let second = v2::unchecked_request(
            &w.root,
            one.edge.child,
            vec![remove],
            "consume",
            Purpose::Direct,
        )
        .unwrap();
        if let Ok(two) = v2::apply2(&w.root, &second, kb_budget()) {
            v2::verify_edge(&w.root, &two.edge, kb_budget()).unwrap();
            panic!(
                "ordinary grant write at {} authorized previously denied removal at {}",
                one.edge.child.revision_seq, two.edge.child.revision_seq
            );
        }
    }
}

#[test]
fn review2_continue_keeps_intent_and_retries() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, artifact) = plotted(&w);
    assert_eq!(artifact["body"]["units"].as_array().unwrap().len(), 2);
    let first = exec_input(&w, w.seeded, &artifact, 0);
    let r = run(&w, "execute-next", &first, &[]);
    assert_eq!(r.code, 0, "{}", r.json);
    let q = current_base(&w.root).unwrap();
    let foreign = v2::preview_unit(
        &w.root,
        q,
        vec![add_rule(vec![(
            rid("grant", "foreign"),
            flds(&[("for_row", "x")]),
        )])],
        "foreign",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let newer = v2::apply_unit(&w.root, &foreign, kb_budget())
        .unwrap()
        .child;
    assert_eq!(newer.revision_seq, q.revision_seq + 1);
    let before = tree(&w.root);
    let retry = run(&w, "execute-next", &first, &[]);
    assert_eq!(retry.code, 0, "{}", retry.json);
    assert_eq!(retry.value()["receipt"]["replay"], true);
    assert_eq!(
        retry.value()["receipt"]["edge"],
        r.value()["receipt"]["edge"]
    );
    assert_eq!(tree(&w.root), before);
    let bytes = fs::read(
        w.root
            .join(format!("revisions/{}.transition", q.revision_seq)),
    )
    .unwrap();
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(record["finish"].is_null());
    assert_eq!(record["request"]["purpose"]["kind"], "continue");
    assert_eq!(record["request"]["purpose"]["goal"], intent(&w)["goal"]);
}

#[test]
fn review2_execute_reports_step_impacts() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let (_, plan) = plotted(&w);
    let steps = plan["body"]["units"][0]["steps"].as_array().unwrap().len();
    let mut req = exec_input(&w, w.seeded, &plan, 0);
    req["scope"] = json!({"kind":"explicit","keys":[]});
    let r = run(&w, "execute-next", &req, &[]);
    assert_eq!(r.code, 0, "{}", r.json);
    assert_eq!(r.body()["run"]["committed"], json!([r.value()["receipt"]]));
    let retry = run(&w, "execute-next", &req, &[]);
    assert_eq!(retry.code, 0);
    assert_eq!(retry.value()["receipt"]["replay"], true);
    eprintln!(
        "fresh={} retry={}",
        r.value()["impact"],
        retry.value()["impact"]["kind"]
    );
    assert_eq!(retry.value()["impact"]["kind"], "finished");
    let sites = retry.value()["impact"]["value"]["sites"]
        .as_array()
        .unwrap();
    assert_eq!(sites.last().unwrap()["site"]["kind"], "net");
    assert_eq!(sites.len(), steps + 1, "need all step sites plus net");
}

#[test]
fn review2_preview_unfinished_exit() {
    let w = world(permissive(), &[], &["draft"], false);
    let r = run(
        &w,
        "preview",
        &json!({"base":w.seeded,"request_key":"propose","steps":[
        add_rule(vec![(rid("grant","g"),flds(&[("for_row","draft")]))])]}),
        &["--limit", "work=0"],
    );
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
    assert!(
        r.code != 0 || r.value()["impact"]["kind"] != "unfinished",
        "unfinished preview reported success: {}",
        r.value()["impact"]
    );
}

#[test]
fn review2_independent_must_respect_denied_order() {
    // A grant and the draft motif must never coexist at a step result.
    use brix_kb::world::transition_contract::{Atom, Const, Pattern, Row, Rule2, Term};
    let mut p = permissive();
    let cat = Catalogue::new(p.schema.clone()).unwrap();
    let atom = |rel: &str, key: &str| Atom {
        relation: rel.into(),
        key: Term::Const(Const::new(cat.key_sort(rel), key).unwrap()),
        fields: BTreeMap::new(),
    };
    p.denials.push(Pattern {
        vars: BTreeMap::new(),
        tests: Default::default(),
        rows: BTreeMap::from([
            ("a".into(), atom("motif", "draft")),
            ("b".into(), atom("grant", "g")),
        ]),
    });
    let w = world(p, &[], &["draft"], false);
    let a = Rule2 {
        left: vec![Row {
            id: rid("motif", "draft"),
            fields: flds(&[]),
        }],
        interface: vec![],
        right: vec![],
    };
    let b = Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![Row {
            id: rid("grant", "g"),
            fields: flds(&[("for_row", "draft")]),
        }],
    };
    let preview = |x, y| {
        v2::preview_steps(
            &w.root,
            w.seeded,
            vec![v2::StepDto::Rule2(x), v2::StepDto::Rule2(y)],
            "order",
            Purpose::Direct,
            kb_budget(),
        )
    };
    preview(a.clone(), b.clone()).unwrap();
    assert!(preview(b.clone(), a.clone()).is_err());
    let result = run(
        &w,
        "independence",
        &json!({"pin":w.seeded,"mode":"sequential",
        "a":doc_json(&a),"b":doc_json(&b)}),
        &[],
    );
    assert_eq!(result.code, 1, "only A then B is legal: {}", result.value());
}

#[test]
fn review2_duplicate_scope_rejected_before_publication() {
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let mut req = exec_input(&w, w.seeded, &plan, 0);
    let key = json!({"kind":"data_claim","name":"read","entity":"draft","params":"0".repeat(64)});
    req["scope"] = json!({"kind":"explicit","keys":[key,key]});
    let r = run(&w, "execute-next", &req, &[]);
    let q = current_base(&w.root).unwrap();
    assert!(
        r.code != 0 && q == w.seeded,
        "duplicate set member: exit {} HEAD {} -> {}",
        r.code,
        w.seeded.revision_seq,
        q.revision_seq
    );
}

#[test]
fn review2_malformed_claims_preserve_prefix() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, plan) = plotted(&w);
    let mut req = exec_input(&w, w.seeded, &plan, 3);
    let file = w.dir.join("claims.json");
    fs::write(&file, b"{\"inventories\":[],\"inventories\":[]}").unwrap();
    req["claims"] = json!(file);
    let r = run(&w, "execute-next", &req, &[]);
    assert_eq!(r.code, 0, "{}", r.json);
    assert_eq!(r.value()["impact"]["kind"], "unknown");
    let receipts = r.body()["run"]["committed"].as_array().unwrap();
    assert_eq!(receipts.len(), 2);
    assert_eq!(
        receipts[1]["edge"]["child"],
        pin_json(current_base(&w.root).unwrap())
    );
    for receipt in receipts {
        let rec: v2::ApplyReceipt = serde_json::from_value(receipt.clone()).unwrap();
        v2::verify_edge(&w.root, &rec.edge, kb_budget()).unwrap();
    }
}

#[test]
fn review2_role_and_site_matrix() {
    let mut p = permissive();
    p.actions.get_mut("grant").unwrap().add = Grant::RequireProof;
    let add = GateOn::Row {
        relation: "grant".into(),
        change: Change::Add,
    };
    for (name, on, role) in [
        ("row-a", add.clone(), ProofGateRole::Authorization),
        ("row-i", add, ProofGateRole::Integrity),
        ("unit-a", GateOn::EveryUnit, ProofGateRole::Authorization),
        ("unit-i", GateOn::EveryUnit, ProofGateRole::Integrity),
        ("finish", GateOn::FinishIntegrity, ProofGateRole::Integrity),
    ] {
        p.gates.insert(
            name.into(),
            GateV2::kernel(on, role, Formula::True, limits64()),
        );
    }
    let w = world(p, &[], &["draft"], false);
    let make = |k| add_rule(vec![(rid("grant", k), flds(&[("for_row", "draft")]))]);
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![make("a"), make("b")],
        "sites",
        Purpose::Finish {
            spec: brix_kb::world::categorical::chase::ReadOnlySpec {
                target: vec![],
                denials: vec![],
                equalities: vec![],
            },
            goal: Default::default(),
        },
        kb_budget(),
    )
    .unwrap();
    let file = w.dir.join("sites.json");
    fs::write(&file, serde_json::to_vec(&req).unwrap()).unwrap();
    let receipt = v2::apply2(&w.root, &req, kb_budget()).unwrap();
    let child = receipt.edge.child;
    let bytes = fs::read(
        w.root
            .join(format!("revisions/{}.transition", child.revision_seq)),
    )
    .unwrap();
    let rec = v2::RecordV2::from_json(&bytes).unwrap();
    assert_eq!(rec.sites.len(), 4);
    assert_ne!(rec.sites[0].after, rec.sites[1].after);
    v2::verify_edge(&w.root, &receipt.edge, kb_budget()).unwrap();
    let counts: Vec<_> = rec.sites.iter().map(|s| s.reports.len()).collect();
    let mut checks = 0;
    for site in rec.sites {
        for report in site.reports {
            let b = report.target;
            for applied in [false, true] {
                let mut target = json!({"gate":b.gate,"subject":b.subject,"site":site.site});
                let args = if applied {
                    target["kind"] = json!("applied_gate");
                    target["edge"] = json!({"parent":w.seeded,"child":child});
                    vec![]
                } else {
                    target["kind"] = json!("proposed_gate");
                    target["request"] = json!({"format":"brix.world.transition.request@2",
                        "digest":req.digest().unwrap().to_hex()});
                    vec!["--artifact", path(&file)]
                };
                let result = run(&w, "recheck-claim", &json!({"target":target}), &args);
                assert_eq!(result.code, 0, "{}", result.json);
                let j = &result.value()["grade"];
                checks += 1;
                assert_eq!(j["judged_at"], json!(report.judged_at));
                assert_eq!(j["trusted_components"], json!(["brix-kernel", "inst"]));
                assert_eq!(
                    j["published_child"],
                    if applied {
                        pin_json(child)
                    } else {
                        Value::Null
                    }
                );
                if b.gate.ends_with("-a") {
                    assert_eq!(j["at"], json!({"kind":"published","value":w.seeded}));
                } else {
                    assert_eq!(j["judged_at"]["rows"], site.after.to_hex());
                    if !applied || site.after != receipt.edge.result {
                        assert_eq!(j["at"]["kind"], "candidate");
                    }
                    if j["at"]["kind"] == "published" {
                        assert_eq!(j["at"]["value"], pin_json(child));
                    } else {
                        assert_eq!(j["at"]["parent"], pin_json(w.seeded));
                        assert_eq!(j["at"]["logical"], site.after.to_hex());
                        assert_eq!(j["at"]["step"], json!(site.site)["index"]);
                    }
                }
            }
        }
    }
    eprintln!("checked {checks} proposed and applied judgments");
    // Two changes each require row authorization and integrity again at Net.
    // The two EveryUnit gates and one FinishIntegrity gate are independent.
    assert_eq!(counts, [2, 2, 6, 1]);
    assert_eq!(checks, 22);
}

#[test]
fn review2_finish_policy_inconclusive() {
    use brix_kb::world::categorical::execute::BoundIntent;
    let mut p = permissive();
    let mut cap = limits64();
    cap.extent_rows = 1;
    p.gates.insert(
        "all-songs".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::ForAll {
                var: "s".into(),
                scope: Scope::All {
                    relation: "song".into(),
                },
                body: Box::new(Formula::True),
            },
            cap,
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![Rule {
            left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
            interface: Rows::new(),
            right: Rows::new(),
        }],
        "direct",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
    let bound: BoundIntent = serde_json::from_value(intent(&w)).unwrap();
    let file = w.dir.join("intent.json");
    fs::write(&file, canon(&intent(&w))).unwrap();
    let before = tree(&w.root);
    for cmd in ["plot", "finish"] {
        let r = run(&w, cmd, &plot_input(&w, q), &[]);
        eprintln!("{cmd}: {}", r.json);
        assert_ne!(r.code, 0);
        assert!(r.value()["completion"].is_null());
    }
    let r = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"read_finish","target":q,
        "intent":{"intent":bound.intent_ref().unwrap()},"gate":"all-songs"}}),
        &["--artifact", path(&file)],
    );
    assert_eq!(before, tree(&w.root));
    assert_ne!(r.code, 0);
    assert_eq!(r.value()["kind"], "pending", "{}", r.json);
}

#[test]
fn review2_plot_ignores_simulation_key_in_history() {
    for key in ["control", "sim/4"] {
        let w = world(
            two_unit_policy(),
            &[("b", "draft", "two")],
            &["draft"],
            false,
        );
        let req = v2::preview_unit(
            &w.root,
            w.seeded,
            vec![add_rule(vec![(
                rid("grant", "g"),
                flds(&[("for_row", "unrelated")]),
            )])],
            key,
            Purpose::Direct,
            kb_budget(),
        )
        .unwrap();
        let base = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
        let before = tree(&w.root);
        let r = run(&w, "plot", &plot_input(&w, base), &[]);
        assert_eq!(tree(&w.root), before);
        assert_eq!(r.code, 0, "{}", r.json);
        assert_eq!(r.value()["kind"], "ready");
        assert_eq!(
            r.value()["artifact"]["body"]["units"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn review2_verify_log_accepts_migration_contract() {
    use brix_kb::world::categorical::migrate_chase::{HeadVal, KeyPolicy, MigrateLog, StTgd};
    let mut w = world(permissive(), &[], &[], false);
    w.goal.spec.st.push(StTgd {
        name: "copy-songs".into(),
        source_relation: "song".into(),
        head_relation: "grant".into(),
        slot: "k".into(),
        key: KeyPolicy::Source { field: None },
        fields: BTreeMap::from([("for_row".into(), HeadVal::SourceKey)]),
    });
    let (plan_ref, plan) = plotted(&w);
    let log: MigrateLog = serde_json::from_value(plan["body"]["migration"]["log"].clone()).unwrap();
    assert_eq!(log.current, w.seeded);
    assert_eq!(log.goal, doc_ref(&w.goal).unwrap());
    assert!(!log.events.is_empty());
    let file = w.dir.join("artifact.json");
    let check = |command, artifact: &Value| {
        run(
            &w,
            command,
            &json!({"goal":goal_doc(&w),"intent":intent(&w),
        "target":w.seeded,"artifact":artifact}),
            &["--artifact", path(&file)],
        )
    };
    fs::write(&file, canon(&plan)).unwrap();
    assert_eq!(check("verify-plan", &plan_ref).code, 0);
    fs::write(&file, encode_doc(&log).unwrap()).unwrap();
    let r = check("verify-log", &json!(doc_ref(&log).unwrap()));
    assert_eq!(r.code, 0, "{}", r.json);
    assert_eq!(r.value()["verified_at"], pin_json(w.seeded));
}

#[test]
fn review2_continue_checks_policy_but_spec_is_final() {
    use brix_kb::world::categorical::migrate_chase::{KeyPolicy, StTgd};
    use brix_kb::world::categorical::migrate_constraints::{Denial, PAtom, PTerm};
    use brix_kb::world::transition_contract::{Atom, Const, Pattern, Term};
    let setup = |p| {
        let mut w = world(
            p,
            &[("a", "draft", "one"), ("b", "draft", "two")],
            &["draft"],
            false,
        );
        w.goal.spec.st.push(StTgd {
            name: "keep".into(),
            source_relation: "song".into(),
            head_relation: "song".into(),
            slot: "k".into(),
            key: KeyPolicy::Source { field: None },
            fields: BTreeMap::new(),
        });
        let k = |s: &str| PTerm::Const { value: s.into() };
        w.goal.spec.denials.push(Denial {
            name: "temporary".into(),
            body: vec![
                PAtom {
                    relation: "motif".into(),
                    key: k("draft"),
                    fields: BTreeMap::new(),
                },
                PAtom {
                    relation: "use".into(),
                    key: PTerm::Var { name: "u".into() },
                    fields: BTreeMap::from([
                        ("motif".into(), k("canonical")),
                        ("song".into(), k("two")),
                    ]),
                },
            ],
        });
        w
    };
    let w = setup(two_unit_policy());
    let (_, plan) = plotted(&w);
    assert_eq!(plan["body"]["units"].as_array().unwrap().len(), 2);
    let r = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 0), &[]);
    assert_eq!(r.code, 0, "{}", r.json);
    let middle = current_base(&w.root).unwrap();
    let f = run(&w, "finish", &plot_input(&w, middle), &[]);
    assert_eq!(f.code, 1);
    assert!(f.body()["residual"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["item"] == "denial:temporary" && i["satisfied"] == false));
    let end = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 4), &[]);
    if end.code != 0 {
        assert_eq!(
            end.body()["run"]["committed"][0]["edge"],
            r.value()["receipt"]["edge"]
        );
        assert_eq!(
            end.body()["residual"]["blockers"][0]["constraint"],
            "temporary"
        );
        assert_eq!(current_base(&w.root).unwrap(), middle);
    }
    let mut p = two_unit_policy();
    let cat = Catalogue::new(p.schema.clone()).unwrap();
    let key = |rel: &str, k: &str| Term::Const(Const::new(cat.key_sort(rel), k).unwrap());
    p.denials.push(Pattern {
        vars: BTreeMap::from([("u".into(), cat.key_sort("use"))]),
        tests: Default::default(),
        rows: BTreeMap::from([
            (
                "draft".into(),
                Atom {
                    relation: "motif".into(),
                    key: key("motif", "draft"),
                    fields: BTreeMap::new(),
                },
            ),
            (
                "use".into(),
                Atom {
                    relation: "use".into(),
                    key: Term::Var("u".into()),
                    fields: BTreeMap::from([
                        ("motif".into(), key("motif", "canonical")),
                        ("song".into(), key("song", "two")),
                    ]),
                },
            ),
        ]),
    });
    let locked = setup(p);
    let r = run(&locked, "plot", &plot_input(&locked, locked.seeded), &[]);
    assert_eq!(r.code, 1, "{}", r.json);
    assert_eq!(current_base(&locked.root).unwrap(), locked.seeded);
    assert_eq!(end.code, 0, "{}", end.json);
    let last = current_base(&w.root).unwrap();
    assert_eq!(last.revision_seq, middle.revision_seq + 1);
    assert_eq!(run(&w, "finish", &plot_input(&w, last), &[]).code, 0);
}

#[test]
fn review2_multi_unit_execute_reports_every_edge_impact() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, plan) = plotted(&w);
    let units = plan["body"]["units"].as_array().unwrap().len();
    assert!(units >= 2, "need a multi-unit plan, got {units}");
    let mut req = exec_input(&w, w.seeded, &plan, units - 1);
    req["scope"] = json!({"kind":"explicit","keys":[]});
    let r = run(&w, "execute-next", &req, &[]);
    assert_eq!(r.code, 0, "{}", r.json);
    let receipts = r.value()["receipts"].as_array().unwrap();
    let impacts = r.value()["impacts"].as_array().unwrap();
    assert!(receipts.len() >= 2);
    assert_eq!(
        impacts.len(),
        receipts.len(),
        "one impact per committed edge"
    );
    for (receipt, impact) in receipts.iter().zip(impacts) {
        assert_eq!(impact["kind"], "finished", "{impact}");
        let v = &impact["value"];
        assert_eq!(v["parent"], receipt["edge"]["parent"]);
        assert_eq!(v["child"]["kind"], "published");
        let sites = v["sites"].as_array().unwrap();
        assert!(sites.len() >= 2, "steps plus net: {v}");
        assert_eq!(sites.last().unwrap()["site"]["kind"], "net");
    }
    assert_eq!(&r.value()["impact"], impacts.last().unwrap());
}

#[test]
fn review2_stdout_failure_after_commit() {
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let request = exec_input(&w, w.seeded, &plan, 0);
    let file = w.dir.join("delivery.json");
    fs::write(&file, canon(&request)).unwrap();
    // Deterministic output I/O failure, independent of pipe buffer size or scheduling.
    let sink = w.dir.join("closed-output");
    fs::write(&sink, b"").unwrap();
    let out = Command::new(brix_bin())
        .args(["world", "transition", "execute-next", "--world"])
        .arg(&w.root)
        .arg("--input")
        .arg(&file)
        .stdout(fs::File::open(&sink).unwrap())
        .output()
        .unwrap();
    let child = current_base(&w.root).unwrap();
    assert_eq!(child.revision_seq, w.seeded.revision_seq + 1);
    assert!(fs::read(&sink).unwrap().is_empty());
    let retry = run(&w, "execute-next", &request, &[]);
    assert_eq!(retry.code, 0);
    assert_eq!(retry.value()["receipt"]["replay"], true);
    assert_eq!(retry.value()["receipt"]["edge"]["child"], pin_json(child));
    assert_eq!(current_base(&w.root).unwrap(), child);
    let key = retry.value()["receipt"]["request_key"].as_str().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && error.contains(key),
        "lost delivery of {key} at revision {}, exit {}, stderr {error:?}",
        child.revision_seq,
        out.status
    );
}

#[test]
fn review2_cli_edge_impact() {
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let (_, plan) = plotted(&w);
    let applied = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 0), &[]);
    assert_eq!(applied.code, 0);
    let edge = &applied.value()["receipt"]["edge"];
    assert_eq!(run(&w, "verify", &json!({"edge":edge}), &[]).code, 0);
    let scope = json!({"kind":"explicit","keys":[]});
    let pins = run(
        &w,
        "impact",
        &json!({"from":edge["parent"],"to":edge["child"],"scope":scope}),
        &[],
    );
    assert_eq!(pins.code, 0, "{}", pins.json);
    let published = run(&w, "impact", &json!({"edge":edge,"scope":scope}), &[]);
    assert_eq!(published.code, 0, "{}", published.json);
}

#[test]
fn review2_net_integrity_must_run_after_last_step() {
    use brix_kb::world::transition_preview::proof_gate::prop::PropScalar;
    let mut p = permissive();
    let draft_exists = Formula::Exists {
        var: "m".into(),
        scope: Scope::All {
            relation: "motif".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "m".into() },
                arrows: vec![],
                field: "id".into(),
            },
            rhs: PropTerm::Lit {
                value: PropScalar::Str {
                    value: "draft".into(),
                },
            },
        }),
    };
    p.actions.get_mut("grant").unwrap().add = Grant::RequireProof;
    p.gates.insert(
        "issue".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "grant".into(),
                change: Change::Add,
            },
            ProofGateRole::Authorization,
            Formula::True,
            limits64(),
        ),
    );
    p.gates.insert(
        "draft-exists".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "grant".into(),
                change: Change::Add,
            },
            ProofGateRole::Integrity,
            draft_exists,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let insert = add_rule(vec![(rid("grant", "g"), flds(&[("for_row", "draft")]))]);
    let remove = Rule {
        left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let request =
        |steps, key| v2::unchecked_request(&w.root, w.seeded, steps, key, Purpose::Direct).unwrap();
    let reversed = request(vec![remove.clone(), insert.clone()], "reversed");
    assert!(matches!(v2::apply_unit(&w.root,&reversed,kb_budget()),Err(
        brix_kb::world::transition_preview::PreviewError::ProofViolated{ref gate,..}) if gate=="draft-exists"));
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
    let forward = request(vec![insert, remove], "forward");
    if let Ok(receipt) = v2::apply2(&w.root, &forward, kb_budget()) {
        v2::verify_edge(&w.root, &receipt.edge, kb_budget()).unwrap();
        let data = fs::read(w.root.join(format!(
            "revisions/{}.transition",
            receipt.edge.child.revision_seq
        )))
        .unwrap();
        let record = v2::RecordV2::from_json(&data).unwrap();
        assert!(record.sites[0]
            .reports
            .iter()
            .any(|r| r.target.gate == "draft-exists"));
        assert_eq!(record.sites[2].site, v2::Site::Net);
        panic!(
            "same final rows verified at {}, Net reports {:?}",
            receipt.edge.child.revision_seq, record.sites[2].reports
        );
    }
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
}

#[test]
fn review2_rule2_preview_has_impact_sites() {
    use brix_kb::world::transition_contract::{Row, Rule2};
    let w = world(permissive(), &[], &["draft"], false);
    let insert = v2::StepDto::Rule2(Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![Row {
            id: rid("grant", "g"),
            fields: flds(&[("for_row", "draft")]),
        }],
    });
    let r = run(
        &w,
        "preview",
        &json!({"base":w.seeded,"request_key":"rule2-preview",
        "scope":{"kind":"explicit","keys":[]},"steps":[insert]}),
        &[],
    );
    assert_eq!(r.code, 0, "{}", r.json);
    assert_eq!(r.value()["request"]["steps"][0]["form"], "rule2");
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
    let impact = &r.value()["impact"];
    assert_eq!(impact["kind"], "finished", "{impact}");
    assert_eq!(impact["value"].as_array().unwrap().len(), 2);
}

#[test]
fn review3_keyed_issued_approval() {
    use brix_kb::world::transition_preview::proof_gate::prop::PropScalar;
    // One approval row per motif, with an explicit issuance condition.
    let mut p = permissive();
    p.schema.relations.get_mut("grant").unwrap().attributes =
        BTreeMap::from([("issued".into(), AttrType::Str)]);
    let field = |var, f: &str| PropTerm::Field {
        var,
        arrows: vec![],
        field: f.into(),
    };
    let g = VarRef::Bound { name: "g".into() };
    p.actions.get_mut("motif").unwrap().remove = Grant::RequireProof;
    p.gates.insert(
        "needs-issued-approval".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            ProofGateRole::Authorization,
            Formula::Exists {
                var: "g".into(),
                scope: Scope::All {
                    relation: "grant".into(),
                },
                body: Box::new(Formula::And {
                    a: Box::new(Formula::Cmp {
                        op: PropOp::Eq,
                        lhs: field(g.clone(), "id"),
                        rhs: field(VarRef::Subject, "id"),
                    }),
                    b: Box::new(Formula::Cmp {
                        op: PropOp::Eq,
                        lhs: field(g, "issued"),
                        rhs: PropTerm::Lit {
                            value: PropScalar::Str {
                                value: "yes".into(),
                            },
                        },
                    }),
                }),
            },
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let remove = |at| {
        v2::unchecked_request(
            &w.root,
            at,
            vec![Rule {
                left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
                interface: Rows::new(),
                right: Rows::new(),
            }],
            "retire",
            Purpose::Direct,
        )
        .unwrap()
    };
    assert!(matches!(
        v2::apply2(&w.root, &remove(w.seeded), kb_budget()),
        Err(ApplyError::Refused(_))
    ));
    let grant = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(
            rid("grant", "draft"),
            flds(&[("issued", "yes")]),
        )])],
        "mine",
        Purpose::Direct,
    )
    .unwrap();
    if let Ok(a) = v2::apply2(&w.root, &grant, kb_budget()) {
        v2::verify_edge(&w.root, &a.edge, kb_budget()).unwrap();
        if let Ok(b) = v2::apply2(&w.root, &remove(a.edge.child), kb_budget()) {
            v2::verify_edge(&w.root, &b.edge, kb_budget()).unwrap();
            panic!(
                "ordinary grant at {} authorized removal at {}",
                a.edge.child.revision_seq, b.edge.child.revision_seq
            );
        }
    }
}

#[test]
fn review3_preview_reserves_issue_key() {
    let w = world(grant_policy(), &[], &["draft"], false);
    let step = add_rule(vec![(rid("grant", "mine"), flds(&[("for_row", "draft")]))]);
    let req = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![step.clone()],
        "issue:mine",
        Purpose::Direct,
    )
    .unwrap();
    assert!(matches!(
        v2::apply2(&w.root, &req, kb_budget()),
        Err(ApplyError::Refused(_))
    ));
    assert!(v2::preview_unit(
        &w.root,
        w.seeded,
        vec![step],
        "mine",
        Purpose::Direct,
        kb_budget()
    )
    .is_err());
    let r = run(
        &w,
        "preview",
        &json!({"base":w.seeded,"request_key":"issue:mine","steps":req.steps,"scope":{"kind":"explicit","keys":[]}}),
        &[],
    );
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
    assert_ne!(
        r.code,
        0,
        "ordinary CLI preview entered issuance mode, key={} impact={}",
        r.value()["request"]["request_key"],
        r.value()["impact"]["kind"]
    );
}

#[test]
fn review3_proposed_dual_must_replay() {
    let w = world(grant_policy(), &[], &["draft"], false);
    let req = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![Rule {
            left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
            interface: Rows::new(),
            right: Rows::new(),
        }],
        "proposal",
        Purpose::Direct,
    )
    .unwrap();
    let file = w.dir.join("proposed.json");
    fs::write(&file, serde_json::to_vec(&req).unwrap()).unwrap();
    let site = json!({"kind":"step","index":0});
    let res = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate","request":{"format":"brix.world.transition.request@2","digest":req.digest().unwrap().to_hex()},"site":site,"gate":"needs-grant","subject":null}}),
        &["--artifact", path(&file)],
    );
    assert_eq!(res.value()["kind"], "violated");
    let retry = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"retained_violation","request":req,"site":site,"evidence":res.value()["witness"]}}),
        &[],
    );
    assert_eq!(
        retry.value()["kind"],
        "violated",
        "witness={} replay={}",
        res.value()["witness"],
        retry.json
    );
}

#[test]
fn review3_proposed_finish_requires_retained_intent() {
    use brix_kb::world::categorical::chase::ReadOnlySpec;
    use brix_kb::world::categorical::execute::BoundIntent;
    use brix_kb::world::categorical::final_goal::FinalGoal;
    let mut p = permissive();
    p.gates.insert(
        "final".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::True,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let bound: BoundIntent = serde_json::from_value(intent(&w)).unwrap();
    let req = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![add_rule(vec![(
            rid("grant", "g"),
            flds(&[("for_row", "draft")]),
        )])],
        "incomplete",
        Purpose::Finish {
            spec: ReadOnlySpec {
                target: vec![],
                denials: vec![],
                equalities: vec![],
            },
            goal: FinalGoal {
                intent: Some(bound),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert!(v2::apply2(&w.root, &req, kb_budget()).is_err());
    let file = w.dir.join("bad-finish.json");
    fs::write(&file, serde_json::to_vec(&req).unwrap()).unwrap();
    let r = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate","request":{"format":"brix.world.transition.request@2","digest":req.digest().unwrap().to_hex()},"site":{"kind":"finish"},"gate":"final","subject":null}}),
        &["--artifact", path(&file)],
    );
    assert_ne!(
        r.value()["kind"],
        "established",
        "graded a named Finish without its goal or the required retirement: {}",
        r.value()["grade"]
    );
}

#[test]
fn review3_cli_unbound_finish_cannot_complete() {
    use brix_kb::world::categorical::chase::ReadOnlySpec;
    let w = world(permissive(), &[], &["draft"], false);
    let req = v2::preview_unit(
        &w.root,
        w.seeded,
        vec![Rule {
            left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
            interface: Rows::new(),
            right: Rows::new(),
        }],
        "low-level",
        Purpose::Finish {
            spec: ReadOnlySpec {
                target: vec![],
                denials: vec![],
                equalities: vec![],
            },
            goal: Default::default(),
        },
        kb_budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
    assert_eq!(
        v2::finish_binding(&w.root, q).unwrap(),
        v2::FinishBinding::Unbound
    );
    let mut emitted = vec![];
    for cmd in ["finish", "plot"] {
        let r = run(&w, cmd, &plot_input(&w, q), &[]);
        if r.code == 0 && r.value()["kind"] == "satisfied" {
            let completion = &r.value()["completion"];
            assert!(!completion.is_null());
            let v = run(
                &w,
                "verify-completion",
                &json!({"goal":goal_doc(&w),"target":q,"intent":intent(&w),"completion":completion}),
                &[],
            );
            emitted.push((cmd, v.code, v.body()["error"].clone()));
        }
    }
    assert!(
        emitted.is_empty(),
        "issued named completions on an unbound target: {emitted:?}"
    );
}

#[test]
fn review3_continue_preserves_adopted_intent() {
    use brix_kb::world::categorical::execute::{plot_with, BoundIntent, Plot};
    use brix_kb::world::categorical::migrate_chase::{
        birth_of, AdoptionDoc, HeadVal, KeyPolicy, StTgd,
    };
    use brix_kb::world::transition_contract::{Meter, MeterLimits, Run};
    let mut w = world(permissive(), &[], &[], false);
    let st = StTgd {
        name: "copy".into(),
        source_relation: "song".into(),
        head_relation: "grant".into(),
        slot: "k".into(),
        key: KeyPolicy::Skolem {
            prefix: "copy/".into(),
        },
        fields: BTreeMap::from([("for_row".into(), HeadVal::SourceKey)]),
    };
    let birth = birth_of(st.id().unwrap(), "k", &rid("song", "one")).unwrap();
    w.goal.spec.st.push(st);
    let mut it: BoundIntent = serde_json::from_value(intent(&w)).unwrap();
    let plan_for = |i: &BoundIntent, docs: &[AdoptionDoc]| {
        let mut m = Meter::new(MeterLimits {
            work: 50_000_000,
            bytes: 64_000_000,
            rows: 100_000,
            depth: 256,
            attempts: 100_000,
            firings: 100_000,
            unions: 100_000,
            nulls: 100_000,
            matches: 100_000,
        });
        let Run::Finished(Plot::Ready(p)) =
            plot_with(&w.root, &w.goal, w.seeded, i, docs, &mut m, kb_budget()).unwrap()
        else {
            panic!()
        };
        p
    };
    let p = plan_for(&it, &[]);
    let adoption = AdoptionDoc {
        goal: it.goal.clone(),
        base: w.seeded,
        prior_bindings: vec![],
        prior_adoptions: vec![],
        log: doc_ref(&p.migration.unwrap().log).unwrap(),
        birth,
        requested_value: "assigned".into(),
    };
    it.adoptions.push(doc_ref(&adoption).unwrap());
    let docs = [adoption];
    let adopted = plan_for(&it, &docs);
    assert_eq!(adopted.units.len(), 1);
    let mut req = exec_input(&w, w.seeded, &doc_json(&adopted), 1);
    req["intent"] = json!(it);
    let run_result = run(&w, "execute-next", &req, &[]);
    assert_eq!(run_result.code, 0, "{}", run_result.body()["error"]);
    let q = current_base(&w.root).unwrap();
    let record = v2::RecordV2::from_json(
        &fs::read(
            w.root
                .join(format!("revisions/{}.transition", q.revision_seq)),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        record.request.intent.unwrap().adoption_docs.to_vec(),
        docs.to_vec()
    );
    let c = &run_result.value()["completion"];
    let check = run(
        &w,
        "verify-completion",
        &json!({"goal":goal_doc(&w),"intent":it,"target":q,"completion":c}),
        &[],
    );
    assert_eq!(
        check.code,
        0,
        "retained one adoption, continuation completion has {}. verification={}",
        c["body"]["check"]["adoptions"],
        check.body()["error"]
    );
}

#[test]
fn review3_preview_real_retained_request() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, plan) = plotted(&w);
    let r = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 1), &[]);
    assert_eq!(r.code, 0, "{}", r.body()["error"]);
    let mut failures = vec![];
    for seq in [2, 3] {
        let record = v2::RecordV2::from_json(
            &fs::read(w.root.join(format!("revisions/{seq}.transition"))).unwrap(),
        )
        .unwrap();
        let req = record.request;
        assert!(req.intent.is_some());
        let again = v2::preview_steps_with_intent(
            &w.root,
            req.base,
            req.steps.clone(),
            &req.request_key,
            req.purpose.clone(),
            req.intent.clone(),
            kb_budget(),
        )
        .unwrap();
        assert_eq!(again.digest().unwrap(), req.digest().unwrap());
        let cli = run(
            &w,
            "preview",
            &json!({"base":req.base,"steps":req.steps,"purpose":req.purpose,"intent":req.intent,
            "request_key":req.request_key,"scope":{"kind":"explicit","keys":[]}}),
            &[],
        );
        if cli.code != 0 {
            failures.push((seq, cli.body()["error"].clone()));
        }
    }
    assert!(
        failures.is_empty(),
        "library previews both, CLI errors {failures:?}"
    );
}

#[test]
fn review3_independence_compares_judgments() {
    use brix_kb::world::transition_contract::{Row, Rule2};
    let mut p = permissive();
    p.actions.get_mut("grant").unwrap().add = Grant::RequireProof;
    let on = GateOn::Row {
        relation: "grant".into(),
        change: Change::Add,
    };
    p.gates.insert(
        "allow".into(),
        GateV2::kernel(
            on.clone(),
            ProofGateRole::Authorization,
            Formula::True,
            limits64(),
        ),
    );
    p.gates.insert(
        "songs".into(),
        GateV2::kernel(
            on,
            ProofGateRole::Integrity,
            Formula::ForAll {
                var: "s".into(),
                scope: Scope::All {
                    relation: "song".into(),
                },
                body: Box::new(Formula::Cmp {
                    op: PropOp::Eq,
                    lhs: PropTerm::Field {
                        var: VarRef::Bound { name: "s".into() },
                        arrows: vec![],
                        field: "id".into(),
                    },
                    rhs: PropTerm::Field {
                        var: VarRef::Bound { name: "s".into() },
                        arrows: vec![],
                        field: "id".into(),
                    },
                }),
            },
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let add = |id, fields| Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![Row { id, fields }],
    };
    let a = add(rid("grant", "g"), flds(&[("for_row", "draft")]));
    let b = add(rid("song", "three"), flds(&[]));
    let proposition = |x, y, index| {
        let req = v2::preview_steps(
            &w.root,
            w.seeded,
            vec![v2::StepDto::Rule2(x), v2::StepDto::Rule2(y)],
            "order",
            Purpose::Direct,
            kb_budget(),
        )
        .unwrap();
        let v2::ProposedGate::Holds(j) = v2::recheck_proposed_gate(
            &w.root,
            &req,
            &v2::Site::Step { index },
            "songs",
            None,
            kb_budget(),
        )
        .unwrap() else {
            panic!()
        };
        j.proposition.unwrap()
    };
    let ab = proposition(a.clone(), b.clone(), 0);
    let ba = proposition(b.clone(), a.clone(), 1);
    assert_ne!(ab, ba);
    let r = run(
        &w,
        "independence",
        &json!({"pin":w.seeded,"mode":"sequential","a":doc_json(&a),"b":doc_json(&b)}),
        &[],
    );
    assert_ne!(
        r.code,
        0,
        "distinct integrity judgments {ab} vs {ba}: {}",
        r.value()
    );
}

#[test]
#[allow(clippy::nonminimal_bool)] // Astra round-3 test, kept verbatim
fn review3_standalone_impact_frontier() {
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let r = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 0), &[]);
    assert_eq!(r.code, 0);
    let e = &r.value()["receipt"]["edge"];
    let mut missing = vec![];
    for (name, mut q) in [
        ("edge", json!({"edge":e})),
        ("pins", json!({"from":e["parent"],"to":e["child"]})),
    ] {
        q["scope"] = json!({"kind":"explicit","keys":[]});
        let x = run(&w, "impact", &q, &["--limit", "work=0"]);
        assert_eq!(x.code, 1, "{}", x.json);
        let stop = &x.body()["run"]["stop"];
        if !stop["unsearched"].as_array().is_some_and(|v| !v.is_empty()) {
            missing.push((name, stop.clone()));
        }
    }
    assert!(missing.is_empty(), "no scope: {missing:?}");
}

#[test]
fn review3_unknown_scope_fields_cannot_reach_publication() {
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let mut req = exec_input(&w, w.seeded, &plan, 0);
    req["scope"] = json!({"kind":"registered_world","keys":[{"kind":"data_claim","name":"read","entity":"draft","params":"0".repeat(64)}]});
    let r = run(&w, "execute-next", &req, &[]);
    let q = current_base(&w.root).unwrap();
    assert!(
        r.code != 0 && q == w.seeded,
        "keys on a unit variant ignored: exit {} HEAD {} -> {}",
        r.code,
        w.seeded.revision_seq,
        q.revision_seq
    );
}

#[test]
fn review3_reserved_credentials_across_retained_units() {
    let fresh = || {
        world(
            two_unit_policy().with_credentials(vec!["grant".into()]),
            &[("a", "draft", "one"), ("b", "draft", "two")],
            &["draft"],
            false,
        )
    };
    let w = fresh();
    let twin = fresh();
    assert_eq!(twin.seeded, w.seeded);
    let (_, plan) = plotted(&w);
    let r = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 1), &[]);
    assert_eq!(r.code, 0, "{}", r.body()["error"]);
    let head = current_base(&w.root).unwrap();
    let row = (rid("grant", "mine"), flds(&[("for_row", "draft")]));
    for seq in [2, 3] {
        let rec = v2::RecordV2::from_json(
            &fs::read(w.root.join(format!("revisions/{seq}.transition"))).unwrap(),
        )
        .unwrap();
        let req = rec.request;
        assert!(req.intent.is_some());
        let mut attempt = req.clone();
        attempt.request_key = "ordinary".into();
        attempt.steps.splice(
            0..0,
            [
                v2::StepDto::Rule(add_rule(vec![row.clone()])),
                v2::StepDto::Rule(Rule {
                    left: Rows::from([row.clone()]),
                    interface: Rows::new(),
                    right: Rows::new(),
                }),
            ],
        );
        assert!(v2::preview_steps_with_intent(
            &w.root,
            req.base,
            attempt.steps.clone(),
            "ordinary",
            req.purpose.clone(),
            req.intent.clone(),
            kb_budget()
        )
        .is_err());
        // A second deterministic world is still at this exact parent.
        assert_eq!(current_base(&twin.root).unwrap(), req.base);
        assert!(v2::apply2(&twin.root, &attempt, kb_budget()).is_err());
        assert_eq!(current_base(&twin.root).unwrap(), req.base);
        let good = v2::apply2(&twin.root, &req, kb_budget()).unwrap();
        v2::verify_edge(&twin.root, &good.edge, kb_budget()).unwrap();
        assert!(v2::issue_credentials(
            &w.root,
            head,
            vec![add_rule(vec![(rid("motif", "ordinary"), flds(&[]))])],
            "mixed",
            kb_budget()
        )
        .is_err());
        assert_eq!(current_base(&w.root).unwrap(), head);
    }
}

#[test]
fn review3_multicommit_delivery_retry() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
        false,
    );
    let (_, plan) = plotted(&w);
    let request = exec_input(&w, w.seeded, &plan, 1);
    let file = w.dir.join("delivery.json");
    fs::write(&file, canon(&request)).unwrap();
    let sink = w.dir.join("closed-output");
    fs::write(&sink, b"").unwrap();
    let out = Command::new(brix_bin())
        .args(["world", "transition", "execute-next", "--world"])
        .arg(&w.root)
        .arg("--input")
        .arg(&file)
        .stdout(fs::File::open(&sink).unwrap())
        .output()
        .unwrap();
    let q = current_base(&w.root).unwrap();
    assert_eq!(q.revision_seq, w.seeded.revision_seq + 2);
    assert!(!out.status.success());
    let retry = run(&w, "execute-next", &request, &[]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(current_base(&w.root).unwrap(), q);
    assert!(error.contains("delivery_indeterminate"));
    for seq in [q.revision_seq - 1, q.revision_seq] {
        let rec = v2::RecordV2::from_json(
            &fs::read(w.root.join(format!("revisions/{seq}.transition"))).unwrap(),
        )
        .unwrap();
        assert!(error.contains(&rec.request.request_key));
        let replay = v2::apply2(&w.root, &rec.request, kb_budget()).unwrap();
        assert_eq!(replay.edge.child.revision_seq, seq);
        v2::verify_edge(&w.root, &replay.edge, kb_budget()).unwrap();
    }
    assert_eq!(retry.code, 0);
    assert_eq!(retry.value()["receipts"][0]["replay"], true);
    assert_eq!(current_base(&w.root).unwrap(), q);
}

#[test]
fn review3_impact_replay_budget_is_not_invalid() {
    let mut p = permissive();
    p.gates.insert(
        "ok".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::True,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let applied = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 0), &[]);
    assert_eq!(applied.code, 0);
    let request =
        json!({"edge":applied.value()["receipt"]["edge"],"scope":{"kind":"explicit","keys":[]}});
    assert_eq!(run(&w, "impact", &request, &[]).code, 0);
    let limited = run(&w, "impact", &request, &["--limit", "kernel_steps=1"]);
    assert_eq!(limited.code, 1, "{}", limited.json);
    assert!(
        limited.body()["outcome"]["kind"] == "unfinished"
            || limited.body()["run"]["stop"].is_object(),
        "{}",
        limited.json
    );
}

#[test]
fn review3_read_finish_dual_pins_and_intents() {
    let mut p = permissive();
    p.gates.insert(
        "deny".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::False,
            limits64(),
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let at = w.seeded;
    let goal = doc_ref(&w.goal).unwrap();
    let expected = v2::FinishIntent::new(goal.clone(), at, &[], &[]);
    let evidence =
        match v2::recheck_finish_gates(&w.root, &expected, Some("deny"), &mut kb_budget()).unwrap()
        {
            v2::FinishGates::Violated(v) => v.evidence.clone(),
            other => panic!("{other:?}"),
        };
    let loaded = v2::load_finish_intent(&w.root, &expected.digest().unwrap()).unwrap();
    assert_eq!(loaded.digest().unwrap(), expected.digest().unwrap());
    v2::verify_finish_violation(&w.root, &loaded, &evidence, &mut kb_budget()).unwrap();
    let mut wrong = loaded.clone();
    wrong.goal.digest = at.revision_digest;
    assert!(v2::verify_finish_violation(&w.root, &wrong, &evidence, &mut kb_budget()).is_err());
    let req = v2::preview_unit(
        &w.root,
        at,
        vec![add_rule(vec![(
            rid("grant", "g"),
            flds(&[("for_row", "draft")]),
        )])],
        "head",
        Purpose::Direct,
        kb_budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&w.root, &req, kb_budget()).unwrap().child;
    let later = v2::FinishIntent::new(goal, q, &[], &[]);
    assert!(v2::verify_finish_violation(&w.root, &later, &evidence, &mut kb_budget()).is_err());
    v2::verify_finish_violation(&w.root, &loaded, &evidence, &mut kb_budget()).unwrap();
}

#[test]
fn review3_dense_simulation_history_and_retry() {
    let w = world(
        two_unit_policy(),
        &[("b", "draft", "two")],
        &["draft"],
        false,
    );
    let mut q = w.seeded;
    for n in 1..=6 {
        let r = v2::preview_unit(
            &w.root,
            q,
            vec![add_rule(vec![(
                rid("grant", &format!("g{n}")),
                flds(&[("for_row", "unrelated")]),
            )])],
            &format!("sim/{n}"),
            Purpose::Direct,
            kb_budget(),
        )
        .unwrap();
        q = v2::apply_unit(&w.root, &r, kb_budget()).unwrap().child;
    }
    let before = tree(&w.root);
    let r = run(&w, "plot", &plot_input(&w, q), &[]);
    assert_eq!(r.code, 0, "{}", r.body()["error"]);
    assert_eq!(tree(&w.root), before);
    let plan = &r.value()["artifact"];
    assert_eq!(plan["body"]["units"].as_array().unwrap().len(), 2);
    let request = exec_input(&w, q, plan, 0);
    let applied = run(&w, "execute-next", &request, &[]);
    assert_eq!(applied.code, 0, "{}", applied.body()["error"]);
    let after = tree(&w.root);
    let exact = run(&w, "execute-next", &request, &[]);
    assert_eq!(exact.code, 0);
    assert_eq!(exact.value()["receipt"]["replay"], true);
    assert_eq!(
        exact.value()["receipt"]["edge"],
        applied.value()["receipt"]["edge"]
    );
    assert_eq!(tree(&w.root), after);
}

#[test]
fn review3_proposed_policy_cap_stays_pending() {
    let mut p = permissive();
    let mut cap = limits64();
    cap.extent_rows = 1;
    p.gates.insert(
        "all-songs".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::ForAll {
                var: "s".into(),
                scope: Scope::All {
                    relation: "song".into(),
                },
                body: Box::new(Formula::True),
            },
            cap,
        ),
    );
    let w = world(p, &[], &["draft"], false);
    let req = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![Rule {
            left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
            interface: Rows::new(),
            right: Rows::new(),
        }],
        "cap",
        Purpose::Finish {
            spec: brix_kb::world::categorical::chase::ReadOnlySpec {
                target: vec![],
                denials: vec![],
                equalities: vec![],
            },
            goal: Default::default(),
        },
    )
    .unwrap();
    let file = w.dir.join("proposed.json");
    fs::write(&file, serde_json::to_vec(&req).unwrap()).unwrap();
    let before = tree(&w.root);
    let r = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate","request":{"format":"brix.world.transition.request@2","digest":req.digest().unwrap().to_hex()},"site":{"kind":"finish"},"gate":"all-songs","subject":null}}),
        &["--artifact", path(&file)],
    );
    assert_eq!(r.code, 1, "{}", r.json);
    assert_eq!(r.value()["kind"], "pending", "{}", r.json);
    assert!(r.value()["grade"].is_null());
    assert_eq!(tree(&w.root), before);
}

#[test]
fn review3_finish_loses_mandatory_successor() {
    use brix_kb::world::categorical::execute::{self as ex, BoundIntent};
    use brix_kb::world::transition_contract::{Meter, MeterLimits, Run};
    let w = world(permissive(), &[("a", "draft", "one")], &["draft"], false);
    let mut m = Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 64_000_000,
        rows: 100_000,
        depth: 256,
        attempts: 100_000,
        firings: 100_000,
        unions: 100_000,
        nulls: 100_000,
        matches: 100_000,
    });
    let bound: BoundIntent = serde_json::from_value(intent(&w)).unwrap();
    let Run::Finished((spec, mut goal)) =
        ex::derive_finish(&w.root, &w.goal, w.seeded, &bound, &[], &mut m).unwrap()
    else {
        panic!()
    };
    assert!(!spec.target.is_empty());
    goal.intent = Some(bound);
    let Run::Finished(left) = ex::rows_at(&w.root, w.seeded, &mut m).unwrap() else {
        panic!()
    };
    let songs: Rows = left
        .iter()
        .filter(|(k, _)| k.relation == "song")
        .map(|(k, f)| (k.clone(), f.clone()))
        .collect();
    let step = Rule {
        left,
        interface: songs.clone(),
        right: songs,
    };
    let request = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![step],
        "drop-both-motifs",
        Purpose::Finish { spec, goal },
    )
    .unwrap()
    .with_intent(Some(Box::new(v2::RetainedIntent {
        goal: w.goal.clone(),
        adoption_docs: vec![],
    })));
    if let Ok(receipt) = v2::apply2(&w.root, &request, kb_budget()) {
        let q = receipt.edge.child;
        let edge = v2::verify_edge(&w.root, &receipt.edge, kb_budget()).is_ok();
        let check = ex::check_goal(&w.root, &w.goal, q, &[], &mut m);
        panic!(
            "lost all uses and their replacement at {}, verified={edge}, goal={check:?}",
            q.revision_seq
        );
    }
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
}

/// R18 class: a unit-variant sibling field is refused with its path, in every
/// request document (not only the scope), and publication never runs.
#[test]
fn r3_cli_extra_field_on_unit_variant_is_path_named() {
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let mut req = exec_input(&w, w.seeded, &plan, 0);
    req["scope"] = json!({"kind":"registered_world","keys":[]});
    let r = run(&w, "execute-next", &req, &[]);
    assert_ne!(r.code, 0);
    assert!(
        r.body()["error"].to_string().contains("$.scope.keys"),
        "{}",
        r.body()["error"]
    );
    let r = run(
        &w,
        "preview",
        &json!({"base":w.seeded,"steps":[],"request_key":"k",
            "purpose":{"kind":"direct","stray":1}}),
        &[],
    );
    assert_ne!(r.code, 0);
    assert!(
        r.body()["error"].to_string().contains("$.purpose.stray"),
        "{}",
        r.body()["error"]
    );
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
}

/// R20 class: a stopped preview-free impact names the pair and the scope.
#[test]
fn r3_cli_impact_stop_names_pair_and_scope() {
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let r = run(&w, "execute-next", &exec_input(&w, w.seeded, &plan, 0), &[]);
    assert_eq!(r.code, 0);
    let e = &r.value()["receipt"]["edge"];
    let q = json!({"from":e["parent"],"to":e["child"],"scope":{"kind":"registered_world"}});
    let x = run(&w, "impact", &q, &["--limit", "work=0"]);
    assert_eq!(x.code, 1);
    let c = x.body()["run"]["stop"]["unsearched"].to_string();
    assert!(
        c.contains("impact:pins:") && c.contains("registered_world"),
        "{c}"
    );
}

/// R18 class, every CLI input decoder: a sibling field that serde would drop
/// is refused with its path, and HEAD is unchanged.
#[test]
fn r3_cli_decoders_refuse_dropped_members() {
    let w = world(grant_policy(), &[], &["draft"], false);
    let req = v2::unchecked_request(
        &w.root,
        w.seeded,
        vec![Rule {
            left: Rows::from([(rid("motif", "draft"), flds(&[]))]),
            interface: Rows::new(),
            right: Rows::new(),
        }],
        "proposal",
        Purpose::Direct,
    )
    .unwrap();
    let refused = |what: &str, r: &Ran, needle: &str| {
        assert_ne!(r.code, 0, "{what}: accepted");
        assert!(
            r.body()["error"].to_string().contains(needle),
            "{what}: want `{needle}` in {}",
            r.body()["error"]
        );
        assert_eq!(
            current_base(&w.root).unwrap(),
            w.seeded,
            "{what}: HEAD moved"
        );
    };
    // recheck target (retained violation): unit-variant site with a stray field.
    let r = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"retained_violation","request":req,
            "site":{"kind":"net","stray":1},
            "evidence":{"format":"brix.world.transition.request@2","digest":"0".repeat(64)}}}),
        &[],
    );
    refused("retained_violation target", &r, "$.target.site.stray");
    // recheck target (proposed gate): same, through the enum target.
    let digest = req.digest().unwrap().to_hex();
    let r = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate",
            "request":{"format":"brix.world.transition.request@2","digest":digest},
            "site":{"kind":"net","stray":1},"gate":"needs-grant","subject":null}}),
        &[],
    );
    refused("proposed_gate target", &r, "$.target.site.stray");
    // the request document supplied as an artifact.
    let mut doc = serde_json::to_value(&req).unwrap();
    doc["purpose"] = json!({"kind":"direct","stray":1});
    let file = w.dir.join("stray-request.json");
    fs::write(&file, doc.to_string()).unwrap();
    let r = run(
        &w,
        "recheck-claim",
        &json!({"target":{"kind":"proposed_gate",
            "request":{"format":"brix.world.transition.request@2","digest":digest},
            "site":{"kind":"step","index":0},"gate":"needs-grant","subject":null}}),
        &["--artifact", path(&file)],
    );
    refused("request document", &r, "$.request.purpose.stray");
    // the claims file: an invalid scope variant inside a declared inventory.
    let claims = w.dir.join("stray-claims.json");
    fs::write(
        &claims,
        json!({"inventories":[{"at":{"kind":"published","value":w.seeded},
            "inventory":{"scope":{"kind":"registered_world","keys":[]},
                "claims":[],"complete":true,"missing_scopes":[]}}]})
        .to_string(),
    )
    .unwrap();
    let r = run(
        &w,
        "impact",
        &json!({"from":w.seeded,"to":w.seeded,"claims":claims,"scope":{"kind":"registered_world"}}),
        &[],
    );
    refused("claims file", &r, "keys");
}

/// R18 class, `doc()` bodies: a stray member on an adjacently tagged step
/// owner inside an embedded plan document (serde ignores it) is refused by the
/// document admission's wire-shape check, with the path, and HEAD is unchanged.
#[test]
fn r3_cli_doc_body_refuses_dropped_member() {
    fn stray(v: &mut Value) -> bool {
        match v {
            Value::Object(m) => {
                if matches!(m.get("kind").and_then(Value::as_str), Some("event" | "row"))
                    && m.contains_key("value")
                {
                    m.insert("stray".into(), json!(1));
                    return true;
                }
                m.values_mut().any(stray)
            }
            Value::Array(a) => a.iter_mut().any(stray),
            _ => false,
        }
    }
    let w = world(permissive(), &[], &["draft"], false);
    let (_, plan) = plotted(&w);
    let mut req = exec_input(&w, w.seeded, &plan, 0);
    assert!(stray(&mut req["plan"]["body"]), "plan has no step owner");
    let r = run(&w, "execute-next", &req, &[]);
    assert_ne!(r.code, 0, "accepted");
    assert!(
        r.body()["error"]
            .to_string()
            .contains("$.body.steps[0].body.owner.stray"),
        "{}",
        r.body()["error"]
    );
    assert_eq!(current_base(&w.root).unwrap(), w.seeded);
}

#[test]
fn execute_continuation_completes_the_published_target_binding() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::categorical::execute::Plan;
    use brix_kb::world::categorical::migrate_chase::{KeyPolicy, MEvent, StTgd};
    use brix_kb::world::categorical::migrate_constraints::{
        PAtom, PTerm, TargetBirthProfile, TargetTgd,
    };
    use brix_kb::world::transition_contract::{Const, Null, Sort};

    let mut w = world(permissive(), &[], &[], false);
    w.goal.spec.target_births = TargetBirthProfile::TypedV1;
    w.goal.spec.st.push(StTgd {
        name: "song-from-motif".into(),
        source_relation: "motif".into(),
        head_relation: "song".into(),
        slot: "key".into(),
        key: KeyPolicy::Source { field: None },
        fields: BTreeMap::new(),
    });
    w.goal.spec.target_tgds.push(TargetTgd {
        name: "grant-from-song".into(),
        body: vec![PAtom {
            relation: "song".into(),
            key: PTerm::Const {
                value: "canonical".into(),
            },
            fields: BTreeMap::new(),
        }],
        head: vec![PAtom {
            relation: "grant".into(),
            key: PTerm::Var { name: "g".into() },
            fields: BTreeMap::from([(
                "for_row".into(),
                PTerm::Const {
                    value: "canonical".into(),
                },
            )]),
        }],
        exists: flds(&[("g", "grant-")]),
    });
    let (_, unbound) = plotted(&w);
    let original: Plan = serde_json::from_value(unbound["body"].clone()).unwrap();
    let birth = original
        .migration
        .unwrap()
        .log
        .events
        .into_iter()
        .find_map(|e| match e {
            MEvent::TgdFire { births, .. } => Some(births[0].birth),
            _ => None,
        })
        .expect("a target birth to bind");
    let binding = Bind {
        null: Null {
            sort: Sort::Key {
                relation: "grant".into(),
            },
            birth,
        },
        value: Const::key("grant", "approved"),
    };
    let bindings = json!([binding]);
    let mut bound_plot = plot_input(&w, w.seeded);
    bound_plot["bindings"] = bindings.clone();
    let ready = run(&w, "plot", &bound_plot, &[]);
    assert_eq!(ready.code, 0, "{}", ready.json);
    let bound_artifact = &ready.value()["artifact"];
    assert_eq!(bound_artifact["body"]["units"].as_array().unwrap().len(), 1);
    let mut request = exec_input(&w, w.seeded, bound_artifact, 2);
    request["intent"]["bindings"] = bindings.clone();
    let applied = run(&w, "execute-next", &request, &[]);
    assert_eq!(applied.code, 0, "{}", applied.json);
    assert_eq!(applied.value()["receipts"].as_array().unwrap().len(), 1);
    let child = current_base(&w.root).unwrap();
    let completion = &applied.value()["completion"];
    assert!(completion.is_object(), "{}", applied.json);
    let verified = run(
        &w,
        "verify-completion",
        &json!({"goal": goal_doc(&w),
        "target": child, "intent": request["intent"], "completion": completion}),
        &[],
    );
    assert_eq!(verified.code, 0, "{}", verified.json);
    let mut replot = plot_input(&w, child);
    replot["bindings"] = bindings;
    let finished = run(&w, "plot", &replot, &[]);
    assert_eq!(finished.code, 0, "{}", finished.json);
    assert_eq!(finished.value()["kind"], "satisfied");
    assert_eq!(&finished.value()["completion"], completion);
    assert_eq!(current_base(&w.root).unwrap(), child);
}
