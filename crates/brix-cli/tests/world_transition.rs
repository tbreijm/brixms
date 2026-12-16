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
