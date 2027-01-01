//! Beta 1 acceptance scenarios that only mean something through the `brix`
//! binary: every `brix world transition` call here is a separate process.

use brix_kb::world::categorical::chase::{ReadOnlyGoal, ReadOnlySpec};
use brix_kb::world::categorical::plot::{Goal, MigrationSpec, Rewire};
use brix_kb::world::categorical::PinnedStore;
use brix_kb::world::transition_contract::{
    doc_digest_of_bytes, doc_ref, encode_doc, write_canonical_value, Atom, Attr, Const, Mode,
    Pattern, Query, Require, Selection, Sort, Template, Term,
};
use brix_kb::world::transition_preview::proof_gate::decision::{
    self, DecisionInput, DecisionRequirement,
};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, ApplyError, ApplyReceipt, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose,
    RelationActions, TemplateGuard, UnitRequest,
};
use brix_kb::world::transition_preview::Base as Pin;
use brix_kb::world::transition_preview::{
    current_base, AttrType, GateSource, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[], &[("label", AttrType::Str)])),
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
    let all = || RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        schema(),
        ["motif", "song", "use", "grant"]
            .into_iter()
            .map(|r| (r.to_owned(), all()))
            .collect(),
        BTreeMap::new(),
        vec![],
    )
}
fn remove_motif() -> GateOn {
    GateOn::Row {
        relation: "motif".into(),
        change: Change::Remove,
    }
}
fn gated(name: &str, gate: GateV2) -> ProofPolicyV2 {
    let mut p = permissive();
    p.actions.get_mut("motif").unwrap().remove = Grant::RequireProof;
    p.gates.insert(name.into(), gate);
    p
}
fn eq(lhs: PropTerm, rhs: PropTerm) -> Formula {
    Formula::Cmp {
        op: PropOp::Eq,
        lhs,
        rhs,
    }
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
        value: PropScalar::Str { value: s.into() },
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
    gated(
        "motif-removal",
        GateV2::kernel(remove_motif(), ProofGateRole::Authorization, f, limits64()),
    )
}
/// Removal needs a grant row naming the motif (a kernel formula).
fn grant_policy() -> ProofPolicyV2 {
    let field = |var, field: &str| PropTerm::Field {
        var,
        arrows: vec![],
        field: field.into(),
    };
    let f = Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(eq(
            field(VarRef::Bound { name: "g".into() }, "for_row"),
            field(VarRef::Subject, "id"),
        )),
    };
    gated(
        "needs-grant",
        GateV2::kernel(remove_motif(), ProofGateRole::Authorization, f, limits64()),
    )
}
/// Removal needs a finite decision to allow the motif's label `a`.
fn label_policy() -> ProofPolicyV2 {
    const SOURCE: &str = "input name: Str\n\
propose allow() priority 1 when name == \"a\" = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";
    let req = DecisionRequirement {
        source: SOURCE.into(),
        inputs: BTreeMap::from([(
            "name".to_owned(),
            DecisionInput {
                read: GateSource::Subject {
                    field: "label".into(),
                },
                ty: AttrType::Str,
            },
        )]),
        profile: decision::profile_ref(),
    };
    gated(
        "label-a",
        GateV2::decision(remove_motif(), ProofGateRole::Authorization, req),
    )
}

// ---------------------------------------------------------------------------
// Worlds and processes
// ---------------------------------------------------------------------------

struct W {
    dir: PathBuf,
    root: PathBuf,
    goal: Goal,
    genesis: Pin,
    seeded: Pin,
}
impl Drop for W {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn scratch_dir() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!(
        "brix-acc-cli-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn rule(left: &[RowId], right: Vec<(RowId, BTreeMap<String, String>)>) -> Rule {
    Rule {
        left: left
            .iter()
            .map(|id| {
                let label = if id.relation == "motif" {
                    flds(&[("label", label_of(&id.key))])
                } else {
                    flds(&[])
                };
                (id.clone(), label)
            })
            .collect(),
        interface: Rows::new(),
        right: right.into_iter().collect(),
    }
}
fn label_of(motif: &str) -> &'static str {
    if motif == "canonical" || motif == "m1" {
        "a"
    } else {
        "b"
    }
}
fn motif(k: &str) -> (RowId, BTreeMap<String, String>) {
    (rid("motif", k), flds(&[("label", label_of(k))]))
}

fn write(root: &Path, base: Pin, steps: Vec<Rule>, key: &str) -> Pin {
    let req = v2::preview_unit(root, base, steps, key, Purpose::Direct, kb_budget()).unwrap();
    v2::apply_unit(root, &req, kb_budget()).unwrap().child
}

/// `uses` are `(key, motif, song)`; `extra` are further motifs.
fn world(policy: ProofPolicyV2, uses: &[(&str, &str, &str)], extra: &[&str]) -> W {
    let dir = scratch_dir();
    let root = dir.join("world");
    let genesis = v2::init(&root, "w", &policy).unwrap();
    let mut rows = vec![
        motif("canonical"),
        (rid("song", "one"), flds(&[])),
        (rid("song", "two"), flds(&[])),
        (
            rid("use", "unrelated"),
            flds(&[("motif", "canonical"), ("song", "one")]),
        ),
    ];
    rows.extend(extra.iter().map(|m| motif(m)));
    for (k, m, s) in uses {
        rows.push((rid("use", k), flds(&[("motif", m), ("song", s)])));
    }
    let seeded = write(&root, genesis, vec![rule(&[], rows)], "seed");
    let goal = Goal {
        origin: seeded,
        dest_origin: seeded,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            rewires: extra
                .iter()
                .map(|v| Rewire {
                    victim: rid("motif", v),
                    into: rid("motif", "canonical"),
                })
                .collect(),
            ..Default::default()
        },
    };
    W {
        dir,
        root,
        goal,
        genesis,
        seeded,
    }
}

struct Ran {
    code: i32,
    json: Value,
    text: String,
}
impl Ran {
    fn body(&self) -> &Value {
        &self.json["body"]
    }
    fn value(&self) -> &Value {
        &self.json["body"]["outcome"]["value"]
    }
}

fn run(w: &W, cmd: &str, input: &Value, extra: &[&str]) -> Ran {
    static N: AtomicU64 = AtomicU64::new(0);
    let file = w
        .dir
        .join(format!("in-{}.json", N.fetch_add(1, Ordering::Relaxed)));
    fs::write(&file, input.to_string()).unwrap();
    let binary = std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_brix").into());
    let out = Command::new(binary)
        .args(["world", "transition", cmd, "--world"])
        .arg(&w.root)
        .arg("--input")
        .arg(&file)
        .args(extra)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let json = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{cmd}: stdout is not JSON ({e}): {text}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    Ran {
        code: out.status.code().unwrap(),
        json,
        text,
    }
}

fn canon(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical_value(v, &mut out).unwrap();
    out
}
fn goal_doc(w: &W) -> Value {
    serde_json::from_slice(&encode_doc(&w.goal).unwrap()).unwrap()
}
fn intent(w: &W) -> Value {
    json!({"goal": serde_json::to_value(doc_ref(&w.goal).unwrap()).unwrap(), "bindings": [], "adoptions": []})
}
fn pin_json(p: Pin) -> Value {
    serde_json::to_value(p).unwrap()
}
/// Every file under the world: a refusal must leave all of it byte-identical.
fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                let bytes = fs::read(&p).unwrap();
                out.push((p, bytes));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}
fn plot_input(w: &W) -> Value {
    json!({"goal": goal_doc(w), "target": pin_json(w.seeded), "bindings": []})
}
/// The Ready plot of the goal at the seeded pin: (plan ref, plan document).
fn plotted(w: &W) -> (Value, Value) {
    let r = run(w, "plot", &plot_input(w), &[]);
    assert_eq!(r.code, 0, "{}", r.text);
    assert_eq!(r.value()["kind"], "ready");
    (r.value()["plan"].clone(), r.value()["artifact"].clone())
}
fn exec_input(w: &W, plan: &Value, more: usize) -> Value {
    json!({"goal": goal_doc(w), "intent": intent(w), "target": pin_json(w.seeded),
           "plan": plan, "continue_units": more})
}
/// `doc` written as a canonical artifact file, with the Ref of those bytes.
fn artifact_at(w: &W, name: &str, doc: &Value) -> (Value, String) {
    let format = doc["format"].as_str().unwrap();
    let bytes = canon(doc);
    let file = w.dir.join(name);
    fs::write(&file, &bytes).unwrap();
    (
        json!({"format": format, "digest": doc_digest_of_bytes(format, &bytes).to_hex()}),
        file.to_str().unwrap().to_owned(),
    )
}

/// The retained violation `evidence` with `from` replaced by `to` in its exact
/// bytes, stored under the Ref of the new bytes. Still a well-formed violation.
fn forge_violation(w: &W, evidence: &Value, from: &str, to: &str) -> (Value, PathBuf) {
    let digest = evidence["digest"].as_str().unwrap();
    let dir = w.root.join("violations");
    let text = fs::read_to_string(dir.join(format!("{digest}.json"))).unwrap();
    assert!(text.contains(from), "{from} not in {text}");
    let bytes = text.replace(from, to).into_bytes();
    v2::GateViolation::from_json(&bytes).expect("the forged violation is well formed");
    let forged = doc_digest_of_bytes(v2::VIOLATION_FORMAT, &bytes).to_hex();
    let path = dir.join(format!("{forged}.json"));
    fs::write(&path, &bytes).unwrap();
    (
        json!({"format": v2::VIOLATION_FORMAT, "digest": forged}),
        path,
    )
}

// ---------------------------------------------------------------------------
// V-19: value, historical receipt and destination grade stay separate
// ---------------------------------------------------------------------------

/// A gate every unit result must satisfy.
fn standing(prop: Formula) -> GateV2 {
    GateV2::kernel(
        GateOn::EveryUnit,
        ProofGateRole::Integrity,
        prop,
        limits64(),
    )
}
fn every(relation: &str, field: &str, value: &str) -> Formula {
    Formula::ForAll {
        var: "x".into(),
        scope: Scope::All {
            relation: relation.into(),
        },
        body: Box::new(eq(
            PropTerm::Field {
                var: VarRef::Bound { name: "x".into() },
                arrows: vec![],
                field: field.into(),
            },
            PropTerm::Lit {
                value: PropScalar::Str {
                    value: value.into(),
                },
            },
        )),
    }
}
/// No motif may be labelled `bad`.
fn no_bad_label() -> Pattern {
    Pattern {
        vars: BTreeMap::from([(
            "m".to_owned(),
            Sort::Key {
                relation: "motif".into(),
            },
        )]),
        rows: BTreeMap::from([(
            "x".to_owned(),
            Atom {
                relation: "motif".into(),
                key: Term::Var("m".into()),
                fields: BTreeMap::from([(
                    "label".to_owned(),
                    Term::Const(Const {
                        sort: Sort::Attr { ty: Attr::Str },
                        text: "bad".into(),
                    }),
                )]),
            },
        )]),
        tests: BTreeSet::new(),
    }
}
/// Removing motifs labelled `bad` must use exactly this template.
fn retire_bad_guard() -> TemplateGuard {
    TemplateGuard {
        relation: "motif".into(),
        change: Change::Remove,
        template: Template {
            left: no_bad_label(),
            keep: BTreeSet::new(),
            set_attrs: BTreeMap::new(),
            add: BTreeMap::new(),
            preserved_alias_groups: Vec::new(),
        },
        query: Query {
            mode: Mode::Arbitrary,
            require: Require::All,
            seed: BTreeMap::new(),
        },
        selection: Selection::ForEach,
    }
}
/// Two standing gates (one over an extent that is empty at the seed) and one
/// denial.
fn standing_policy() -> ProofPolicyV2 {
    let mut p = permissive();
    p.gates.insert(
        "uses-canonical".into(),
        standing(every("use", "motif", "canonical")),
    );
    p.gates.insert(
        "grants-canonical".into(),
        standing(every("grant", "for_row", "canonical")),
    );
    p.denials.push(no_bad_label());
    p
}

fn add(w: &W, row: (RowId, BTreeMap<String, String>), key: &str) -> Pin {
    // A new row's arrow targets are carried unchanged through the rule.
    let mut kept = Rows::new();
    if row.0.relation == "use" {
        kept.extend([
            motif(&row.1["motif"]),
            (rid("song", &row.1["song"]), flds(&[])),
        ]);
    }
    let step = Rule {
        left: kept.clone(),
        interface: kept.clone(),
        right: kept.into_iter().chain([row]).collect(),
    };
    write(&w.root, w.seeded, vec![step], key)
}
fn impact(w: &W, from: Pin, to: Pin, claims: Option<&Path>) -> Ran {
    let mut input = json!({"from": pin_json(from), "to": pin_json(to),
                           "scope": {"kind": "registered_world"}});
    if let Some(c) = claims {
        input["claims"] = json!(c);
    }
    run(w, "impact", &input, &[])
}
fn claims_of(r: &Ran) -> Vec<Value> {
    r.value()["report"]["body"]["claims"]
        .as_array()
        .unwrap_or_else(|| panic!("no claims: {}", r.text))
        .clone()
}
fn named<'a>(claims: &'a [Value], prefix: &str) -> &'a Value {
    claims
        .iter()
        .find(|c| c["key"]["name"].as_str().unwrap().starts_with(prefix))
        .unwrap_or_else(|| panic!("no claim {prefix}: {claims:?}"))
}
fn recheck(w: &W, at: Pin, key: &Value) -> Ran {
    run(
        w,
        "recheck-claim",
        &json!({"target": {"kind": "claim", "at": pin_json(at), "key": key}}),
        &[],
    )
}
/// What a user does to retain evidence: recheck every claim of `pin`, file
/// each returned record under its digest, and name the claims in a claim
/// source. Returns the claims file and the record paths by claim name.
fn retain(w: &W, pin: Pin) -> (PathBuf, Vec<Value>, BTreeMap<String, PathBuf>) {
    let dir = w.dir.join("records");
    fs::create_dir_all(&dir).unwrap();
    let listed = impact(w, pin, pin, None);
    let mut claims = Vec::new();
    let mut files = BTreeMap::new();
    for c in claims_of(&listed) {
        let r = recheck(w, pin, &c["key"]);
        assert_eq!(r.code, 0, "{}", r.text);
        assert_eq!(r.value()["kind"], "established", "{}", r.text);
        assert_eq!(r.value()["grade"]["grade"], "replayed", "{}", r.text);
        let kept = &r.value()["retain"];
        let claim = kept["claim"].clone();
        let digest = claim["evidence"]["digest"].as_str().unwrap().to_owned();
        let file = dir.join(format!("{digest}.json"));
        fs::write(&file, kept["record"].as_str().unwrap()).unwrap();
        files.insert(c["key"]["name"].as_str().unwrap().to_owned(), file);
        claims.push(claim);
    }
    let source = claim_file(w, "claims.json", &claims);
    (source, claims, files)
}
fn claim_file(w: &W, name: &str, claims: &[Value]) -> PathBuf {
    let inventories: Vec<Value> = claims
        .first()
        .map(|c| c["origin"].clone())
        .into_iter()
        .map(|at| {
            json!({"at": at, "inventory": {"scope": {"kind": "registered_world"},
                   "claims": claims, "complete": true, "missing_scopes": []}})
        })
        .collect();
    let path = w.dir.join(name);
    fs::write(
        &path,
        json!({"records": "records", "inventories": inventories}).to_string(),
    )
    .unwrap();
    path
}

#[test]
fn stable_values_summary_reports_source_only_receipt_full() {
    let w = world(standing_policy(), &[], &[]);
    let p = w.seeded;
    let q = add(&w, (rid("song", "late"), flds(&[])), "late");
    let (source, claims, _) = retain(&w, p);
    assert_eq!(claims.len(), 3);

    let r = impact(&w, p, q, Some(&source));
    assert_eq!(r.code, 0, "{}", r.text);
    let summary = &r.value()["summary"];
    for (column, want) in [
        ("before_claims", 3),
        ("after_claims", 3),
        ("stable", 3),
        ("source_only_receipts", 3),
        ("pending_destinations", 3),
        ("newly_established", 0),
    ] {
        assert_eq!(summary[column], want, "{column}: {}", r.text);
    }
    for column in [
        "before_complete",
        "after_complete",
        "registry_wide",
        "all_stable",
    ] {
        assert_eq!(summary[column], true, "{column}: {}", r.text);
    }
    for c in claims_of(&r) {
        assert_eq!(c["value_impact"]["kind"], "stable", "{}", r.text);
        assert_eq!(c["receipt_valid_at"]["kind"], "exact_pin", "{}", r.text);
        assert_eq!(c["receipt_valid_at"]["value"], pin_json(p), "{}", r.text);
        assert_eq!(c["source_grade"]["grade"], "replayed", "{}", r.text);
        assert_eq!(c["destination"]["kind"], "pending", "{}", r.text);
        assert_eq!(
            c["destination"]["reason"], "destination_check_required",
            "{}",
            r.text
        );
    }

    // The receipt of p, offered as evidence at q, fails there; a genuine
    // record of q verifies and still issues no grade.
    let at_q = claims_of(&r)[0]["after"].clone();
    let name = at_q["key"]["name"].as_str().unwrap().to_owned();
    let old = claims.iter().find(|c| c["key"] == at_q["key"]).unwrap();
    let fresh = recheck(&w, q, &at_q["key"]).value()["retain"].clone();
    let digest = fresh["claim"]["evidence"]["digest"].as_str().unwrap();
    fs::write(
        w.dir.join("records").join(format!("{digest}.json")),
        fresh["record"].as_str().unwrap(),
    )
    .unwrap();
    let mut stale = at_q.clone();
    stale["evidence"] = old["evidence"].clone();
    for (claim, reason) in [
        (
            stale,
            "destination_evidence_unverified:invalid_deps:record diverges from independent extraction",
        ),
        (fresh["claim"].clone(), "standing_value_issues_no_grade"),
    ] {
        let mut file: Value = serde_json::from_slice(&fs::read(&source).unwrap()).unwrap();
        file["inventories"].as_array_mut().unwrap().push(json!({
            "at": claim["origin"], "inventory": {"scope": {"kind": "registered_world"},
            "claims": [claim], "complete": true, "missing_scopes": []}}));
        let both = w.dir.join("both.json");
        fs::write(&both, file.to_string()).unwrap();
        let r = impact(&w, p, q, Some(&both));
        let claims = claims_of(&r);
        let c = named(&claims, &name);
        assert_eq!(c["destination"]["kind"], "pending", "{}", r.text);
        assert_eq!(c["destination"]["reason"], reason, "{}", r.text);
        assert_eq!(r.value()["summary"]["newly_established"], 0, "{}", r.text);
    }
}

#[test]
fn standing_claim_is_never_stable_across_an_edit_it_reads() {
    for (row, key, touched) in [
        (
            (
                rid("use", "more"),
                flds(&[("motif", "canonical"), ("song", "two")]),
            ),
            "use",
            "gate/uses-canonical",
        ),
        // The grant extent is empty at the source.
        (
            (rid("grant", "g1"), flds(&[("for_row", "canonical")])),
            "grant",
            "gate/grants-canonical",
        ),
        (motif("m2"), "motif", "denial/"),
    ] {
        let w = world(standing_policy(), &[], &[]);
        let q = add(&w, row, key);
        let (source, _, _) = retain(&w, w.seeded);
        let r = impact(&w, w.seeded, q, Some(&source));
        let claims = claims_of(&r);
        for prefix in ["gate/uses-canonical", "gate/grants-canonical", "denial/"] {
            let want = if prefix == touched {
                "may_change"
            } else {
                "stable"
            };
            assert_eq!(
                named(&claims, prefix)["value_impact"]["kind"],
                want,
                "{key}/{prefix}: {}",
                r.text
            );
        }
        assert_eq!(r.value()["summary"]["all_stable"], false, "{}", r.text);
        assert_eq!(r.value()["summary"]["may_change"], 1, "{}", r.text);
    }
}

#[test]
fn tampered_missing_or_misfiled_record_is_a_named_unknown() {
    let w = world(standing_policy(), &[], &[]);
    let p = w.seeded;
    let q = add(&w, (rid("song", "late"), flds(&[])), "late");
    let (source, mut claims, files) = retain(&w, p);
    let names: Vec<String> = files.keys().cloned().collect();

    let tampered = &files[&names[0]];
    let text = fs::read_to_string(tampered).unwrap();
    fs::write(
        tampered,
        text.replacen("\"complete\":true", "\"complete\":false", 1),
    )
    .unwrap();
    fs::remove_file(&files[&names[1]]).unwrap();
    // A genuine record filed, and referenced, under a digest that is not its
    // own.
    let third = claims
        .iter_mut()
        .find(|c| c["key"]["name"] == names[2].as_str())
        .unwrap();
    let wrong = "00".repeat(32);
    third["evidence"]["digest"] = json!(wrong);
    fs::copy(
        &files[&names[2]],
        files[&names[2]].with_file_name(format!("{wrong}.json")),
    )
    .unwrap();
    claim_file(&w, "claims.json", &claims);

    let r = impact(&w, p, q, Some(&source));
    let out = claims_of(&r);
    let mismatch = "invalid_deps:retained bytes do not match their reference";
    for (name, reason) in [
        (&names[0], mismatch),
        (&names[1], "missing_deps"),
        (&names[2], mismatch),
    ] {
        let c = named(&out, name);
        assert_eq!(c["value_impact"]["kind"], "unknown", "{}", r.text);
        assert_eq!(c["value_impact"]["reasons"], json!([reason]), "{}", r.text);
        assert!(c["source_grade"].is_null(), "{}", r.text);
    }
    assert_eq!(
        r.value()["summary"]["source_only_receipts"],
        0,
        "{}",
        r.text
    );
    assert_eq!(r.value()["summary"]["all_stable"], false, "{}", r.text);
}

#[test]
fn gates_without_a_standing_value_leave_the_inventory_incomplete_and_named() {
    let standing_gate = || standing(every("use", "motif", "canonical"));
    let mut row = grant_policy();
    row.gates.insert("uses-canonical".into(), standing_gate());
    let mut authorization = permissive();
    authorization.gates.insert(
        "every-unit-auth".into(),
        GateV2::kernel(
            GateOn::EveryUnit,
            ProofGateRole::Authorization,
            Formula::True,
            limits64(),
        ),
    );
    authorization
        .gates
        .insert("uses-canonical".into(), standing_gate());
    authorization.gates.insert(
        "finish-integrity".into(),
        GateV2::kernel(
            GateOn::FinishIntegrity,
            ProofGateRole::Integrity,
            Formula::True,
            limits64(),
        ),
    );
    let w = world(authorization, &[], &[]);
    let r = impact(&w, w.seeded, w.seeded, None);
    let summary = &r.value()["summary"];
    assert_eq!(summary["before_complete"], true, "{}", r.text);
    assert_eq!(summary["after_complete"], true, "{}", r.text);
    assert_eq!(summary["before_claims"], 3, "{}", r.text);
    assert_eq!(summary["missing_scopes"], json!([]), "{}", r.text);
    let mut guarded = permissive().with_guards(vec![retire_bad_guard()]);
    guarded
        .gates
        .insert("uses-canonical".into(), standing_gate());
    for (policy, missing, claims) in [
        (row, "uncovered_gate:needs-grant", 1),
        (guarded, "uncovered_guard:motif/Remove", 1),
        (permissive(), "empty_claim_registry", 0),
    ] {
        let w = world(policy, &[], &[]);
        let r = impact(&w, w.seeded, w.seeded, None);
        assert_eq!(r.code, 1, "{}", r.text);
        let summary = &r.value()["summary"];
        assert_eq!(summary["before_complete"], false, "{}", r.text);
        assert_eq!(summary["after_complete"], false, "{}", r.text);
        assert_eq!(summary["registry_wide"], false, "{}", r.text);
        assert_eq!(summary["missing_scopes"], json!([missing]), "{}", r.text);
        assert_eq!(summary["before_claims"], claims, "{}", r.text);
    }
}

#[test]
fn recheck_claim_reports_a_violated_standing_claim_without_grade() {
    let mut p = permissive();
    p.gates.insert(
        "has-use".into(),
        standing(Formula::Exists {
            var: "u".into(),
            scope: Scope::All {
                relation: "use".into(),
            },
            body: Box::new(Formula::True),
        }),
    );
    let w = world(p, &[], &[]);
    let listed = impact(&w, w.genesis, w.seeded, None);
    let key = claims_of(&listed)[0]["key"].clone();
    let at_genesis = recheck(&w, w.genesis, &key);
    assert_eq!(at_genesis.code, 1, "{}", at_genesis.text);
    assert_eq!(
        at_genesis.value()["kind"],
        "violated",
        "{}",
        at_genesis.text
    );
    assert!(at_genesis.value()["grade"].is_null(), "{}", at_genesis.text);
    let seeded = recheck(&w, w.seeded, &key);
    assert_eq!(seeded.code, 0, "{}", seeded.text);
    assert_eq!(seeded.value()["kind"], "established", "{}", seeded.text);
}

/// Run a two-unit execution while a second writer publishes right after the
/// first unit, so the second unit is refused by the writer (not by a meter).
/// Returns `None` when the foreign write lost the race.
fn refuse_second_unit() -> Option<(W, Ran, ApplyReceipt, Value)> {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
    );
    let (_, plan) = plotted(&w);
    let done = AtomicBool::new(false);
    let head_file = w.root.join("HEAD");
    let seeded_head = fs::read(&head_file).unwrap();
    let (r, foreign) = std::thread::scope(|s| {
        let writer = s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if fs::read(&head_file).is_ok_and(|h| h != seeded_head) {
                    let first = current_base(&w.root).ok()?;
                    let req = v2::unchecked_request(
                        &w.root,
                        first,
                        vec![rule(&[], vec![(rid("song", "foreign"), flds(&[]))])],
                        "foreign",
                        Purpose::Direct,
                    )
                    .ok()?;
                    return v2::apply2(&w.root, &req, kb_budget()).ok();
                }
                std::thread::sleep(std::time::Duration::from_micros(100));
            }
            None
        });
        let r = run(&w, "execute-next", &exec_input(&w, &plan, 8), &[]);
        done.store(true, Ordering::Release);
        (r, writer.join().unwrap())
    });
    let foreign = foreign?;
    // A success means the foreign write landed after both units.
    (r.code != 0).then_some((w, r, foreign, plan))
}

#[test]
fn refused_second_unit_preserves_prefix_on_wire_full() {
    let (w, r, foreign, plan) = (0..40)
        .find_map(|_| refuse_second_unit())
        .expect("the foreign writer never landed between the two units");
    assert_eq!(r.code, 1, "{}", r.text);
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
    // Not a meter stop: a structural refusal by the writer.
    assert_eq!(r.body()["run"]["stop"], Value::Null, "{}", r.text);
    assert_eq!(r.body()["error"]["kind"], "refused", "{}", r.text);
    // On a slow machine the other writer can hold the lock for longer than a
    // commit waits. That refusal publishes nothing either, so the rest of this
    // test applies to both.
    let refusal = &r.body()["error"]["refusal"];
    let locked = refusal["kind"] == "store_error"
        && refusal["detail"]
            .as_str()
            .is_some_and(|d| d.starts_with("world locked: "));
    assert!(refusal["kind"] == "stale_base" || locked, "{}", r.text);
    // The sole confirmed receipt is the genuine first unit, and it verifies.
    let committed = r.body()["run"]["committed"].as_array().unwrap();
    assert_eq!(committed.len(), 1, "{}", r.text);
    let receipt = &committed[0];
    assert_eq!(receipt["edge"]["parent"], pin_json(w.seeded));
    let v = run(&w, "verify", &json!({"edge": receipt["edge"]}), &[]);
    assert_eq!(v.code, 0, "{}", v.text);
    assert_eq!(v.value()["verified_at"], receipt["edge"]["child"]);
    // The refused obligation is the plan's second unit, and the remaining
    // scope is named.
    let residual = &r.body()["residual"];
    assert_eq!(residual["kind"], "refused_unit", "{}", r.text);
    let second = plan["body"]["units"][1]["steps"].as_array().unwrap();
    let obligation = residual["obligation"].as_array().unwrap();
    assert_eq!(obligation.len(), second.len(), "{}", r.text);
    assert!(!obligation.is_empty());
    assert!(residual["remaining_units"]
        .as_array()
        .is_some_and(|u| !u.is_empty()));
    // The CLI published nothing after unit 1: HEAD is the foreign writer's
    // revision, built directly on unit 1.
    let first_child: Pin = serde_json::from_value(receipt["edge"]["child"].clone()).unwrap();
    assert_eq!(foreign.edge.parent, first_child);
    assert_eq!(current_base(&w.root).unwrap(), foreign.edge.child);
}

// ---------------------------------------------------------------------------
// AR-2: verified violations, on the wire and without a grade
// ---------------------------------------------------------------------------

/// No member called `grade` anywhere may hold a value.
fn assert_no_grade(v: &Value) {
    match v {
        Value::Object(m) => {
            for (k, child) in m {
                if k == "grade" {
                    assert!(child.is_null(), "a violation carried a grade: {child}");
                }
                assert_no_grade(child);
            }
        }
        Value::Array(a) => a.iter().for_each(assert_no_grade),
        _ => {}
    }
}

struct Refused {
    request: UnitRequest,
    site: Value,
    evidence: Value,
}

/// A two-step unit (a harmless add, then the forbidden removal of `victim`),
/// refused by the writer with its dual retained.
fn refused_removal(w: &W, victim: &str, key: &str) -> Refused {
    let steps = vec![
        rule(&[], vec![(rid("song", key), flds(&[]))]),
        rule(&[rid("motif", victim)], vec![]),
    ];
    let request = v2::unchecked_request(&w.root, w.seeded, steps, key, Purpose::Direct).unwrap();
    let ApplyError::Refused(refusal) = v2::apply2(&w.root, &request, kb_budget()).unwrap_err()
    else {
        panic!("a violated gate must refuse")
    };
    Refused {
        request,
        site: serde_json::to_value(refusal.site.expect("site")).unwrap(),
        evidence: serde_json::to_value(refusal.evidence.expect("retained dual")).unwrap(),
    }
}
fn retained(request: &UnitRequest, site: &Value, evidence: &Value) -> Value {
    json!({"target": {"kind": "retained_violation",
        "request": serde_json::to_value(request).unwrap(),
        "site": site, "evidence": evidence}})
}

fn false_recheck(policy: ProofPolicyV2, gate: &str, victim: &str, other: &str, polarity: &str) {
    let w = world(policy, &[], &["m2", "m3"]);
    let head = current_base(&w.root).unwrap();
    let mine = refused_removal(&w, victim, "early");
    let theirs = refused_removal(&w, other, "other");
    assert_eq!(current_base(&w.root).unwrap(), head);
    assert_eq!(mine.site, json!({"kind": "step", "index": 1}));
    let before = tree(&w.root);
    let check = |input: &Value, extra: &[&str]| {
        let r = run(&w, "recheck-claim", input, extra);
        assert_eq!(r.code, 1, "{}", r.text);
        assert_no_grade(&r.json);
        r
    };
    let refused = |input: &Value| {
        let r = check(input, &[]);
        assert_eq!(
            r.json["format"], "brix.cli.transition-error@2",
            "{}",
            r.text
        );
        assert_eq!(
            r.body()["error"]["refusal"]["kind"],
            "invalid_record",
            "{}",
            r.text
        );
    };

    // The retained refusal reopens in a fresh process with no proposal file.
    let ok = check(&retained(&mine.request, &mine.site, &mine.evidence), &[]);
    assert_eq!(ok.value()["kind"], "violated", "{}", ok.text);
    assert_eq!(ok.value()["gate"], gate);
    assert_eq!(
        ok.value()["subject"],
        json!({"relation": "motif", "key": victim})
    );
    assert_eq!(ok.value()["evidence"], mine.evidence);
    assert_eq!(ok.value()["site"], mine.site);
    // Positive control for the other subject's own evidence.
    let ok2 = check(
        &retained(&theirs.request, &theirs.site, &theirs.evidence),
        &[],
    );
    assert_eq!(
        ok2.value()["subject"],
        json!({"relation": "motif", "key": other})
    );

    // Subject mutation: another subject's request with this evidence.
    refused(&retained(&theirs.request, &theirs.site, &mine.evidence));
    // Subject mutation inside the retained report, correctly rehashed.
    let (forged_ref, forged_path) = forge_violation(
        &w,
        &mine.evidence,
        &format!("\"key\":\"{victim}\""),
        &format!("\"key\":\"{other}\""),
    );
    refused(&retained(&mine.request, &mine.site, &forged_ref));
    fs::remove_file(&forged_path).unwrap();
    // A different REAL site of the same revision.
    refused(&retained(
        &mine.request,
        &json!({"kind": "step", "index": 0}),
        &mine.evidence,
    ));
    refused(&retained(
        &mine.request,
        &json!({"kind": "net"}),
        &mine.evidence,
    ));

    // The same refusal as a contextual gate target over the request document.
    let request_file = w.dir.join("request.json");
    fs::write(&request_file, serde_json::to_vec(&mine.request).unwrap()).unwrap();
    let request_ref = json!({"format": "brix.world.transition.request@2",
        "digest": mine.request.digest().unwrap().to_hex()});
    let proposed = |site: &Value, subject: &str| {
        check(
            &json!({"target": {"kind": "proposed_gate", "request": request_ref, "site": site,
                "gate": gate, "subject": {"relation": "motif", "key": subject}}}),
            &["--artifact", request_file.to_str().unwrap()],
        )
    };
    let v = proposed(&mine.site, victim);
    assert_eq!(v.value()["kind"], "violated", "{}", v.text);
    assert_eq!(v.value()["polarity"], polarity, "{}", v.text);
    // Another subject, or another real site: a missing contextual target,
    // never this violation.
    for wrong in [
        proposed(&mine.site, other),
        proposed(&json!({"kind": "step", "index": 0}), victim),
    ] {
        assert_eq!(wrong.value()["kind"], "pending", "{}", wrong.text);
    }
    // An interrupted check is neither violated nor pending.
    let cut = check(
        &retained(&mine.request, &mine.site, &mine.evidence),
        &["--limit", "kernel_steps=1"],
    );
    assert_eq!(cut.body()["error"]["reason"], "interrupted", "{}", cut.text);
    assert_eq!(cut.body()["residual"]["state"], "interrupted");

    assert_eq!(current_base(&w.root).unwrap(), head);
    // Retention in the refusal store is outside HEAD; nothing else may move.
    let published = |t: Vec<(PathBuf, Vec<u8>)>| -> Vec<(PathBuf, Vec<u8>)> {
        let refusals = w.root.join("violations");
        t.into_iter()
            .filter(|f| !f.0.starts_with(&refusals))
            .collect()
    };
    assert_eq!(published(tree(&w.root)), published(before));
}

#[test]
fn false_recheck_reports_verified_violation_without_grade_full() {
    // A verified false proof: no grant names the motif.
    false_recheck(grant_policy(), "needs-grant", "m2", "m3", "dual_holds");
    // A verified false decision: the label is not `a`.
    false_recheck(label_policy(), "label-a", "m2", "m3", "decision_denied");
}

/// The semantic refusal of a plan whose retained chase log does not replay.
fn assert_replay_refusal(r: &Ran) {
    assert_eq!(r.body()["error"]["reason"], "refused", "{}", r.text);
    assert_eq!(
        r.body()["error"]["message"],
        "chase log rejected by replay",
        "{}",
        r.text
    );
}

// ---------------------------------------------------------------------------
// AR-18: conformance scenarios through the production entry points
// ---------------------------------------------------------------------------

#[test]
fn acceptance_uses_production_entrypoint_after_its_owner_full() {
    let w = world(
        two_unit_policy(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
        &["draft"],
    );
    let (plan_ref, plan) = plotted(&w);
    let before = tree(&w.root);

    // C: a wrong, well-formed, rehashed log is refused.
    let log = json!({"format": "brix.world.read-only-log@2", "body": plan["body"]["chase"]["log"]});
    let spec: ReadOnlySpec = serde_json::from_value(plan["body"]["chase"]["spec"].clone()).unwrap();
    let (_, ids) = PinnedStore::open_proof_world(&w.root).unwrap();
    let read_goal = ReadOnlyGoal {
        pin: w.seeded,
        ids,
        spec: doc_ref(&spec).unwrap(),
    };
    let events = log["body"]["events"].as_array().expect("chase log events");
    assert!(events.len() >= 2, "{log}");
    let mut wrong_log = log.clone();
    wrong_log["body"]["events"].as_array_mut().unwrap().pop();
    let verify_log = |doc: &Value, name: &str| {
        let (reference, file) = artifact_at(&w, name, doc);
        let goal: Value = serde_json::from_slice(&encode_doc(&read_goal).unwrap()).unwrap();
        let spec: Value = serde_json::from_slice(&encode_doc(&spec).unwrap()).unwrap();
        run(
            &w,
            "verify-log",
            &json!({"goal": goal, "spec": spec, "artifact": reference}),
            &["--artifact", &file],
        )
    };
    let ok = verify_log(&log, "log.json");
    assert_eq!(ok.code, 0, "{}", ok.text);
    let bad = verify_log(&wrong_log, "wrong-log.json");
    assert_eq!(bad.code, 1, "{}", bad.text);
    assert_eq!(
        bad.body()["error"]["reason"],
        "invalid_input",
        "{}",
        bad.text
    );
    assert!(
        bad.body()["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("missing, incorrect or out-of-priority firing")),
        "{}",
        bad.text
    );

    // E: the plan carrying that log is refused, by verification and execution.
    let mut wrong_plan = plan.clone();
    wrong_plan["body"]["chase"]["log"] = wrong_log["body"].clone();
    let verify_plan = |doc: &Value, name: &str| {
        let (reference, file) = artifact_at(&w, name, doc);
        run(
            &w,
            "verify-plan",
            &json!({"goal": goal_doc(&w), "intent": intent(&w), "target": pin_json(w.seeded),
                    "artifact": reference}),
            &["--artifact", &file],
        )
    };
    let ok = verify_plan(&plan, "plan.json");
    assert_eq!(ok.code, 0, "{}", ok.text);
    assert_eq!(ok.value()["artifact"], plan_ref);
    let bad = verify_plan(&wrong_plan, "wrong-plan.json");
    assert_eq!(bad.code, 1, "{}", bad.text);
    assert_replay_refusal(&bad);
    let exec = run(&w, "execute-next", &exec_input(&w, &wrong_plan, 0), &[]);
    assert_eq!(exec.code, 1, "{}", exec.text);
    assert_replay_refusal(&exec);
    assert_eq!(exec.body()["run"]["committed"], json!([]));
    assert_eq!(tree(&w.root), before);

    // Q: an actual error after one commit decodes and keeps that receipt.
    // Run first on copies of the world until a meter stop falls between units.
    let mut after_commit = None;
    for work in (300..60_000u64).step_by(300) {
        let w = world(
            two_unit_policy(),
            &[("a", "draft", "one"), ("b", "draft", "two")],
            &["draft"],
        );
        let (_, plan) = plotted(&w);
        let limit = format!("work={work}");
        let r = run(
            &w,
            "execute-next",
            &exec_input(&w, &plan, 8),
            &["--limit", &limit],
        );
        if r.code != 0 && r.body()["run"]["committed"].as_array().map(Vec::len) == Some(1) {
            after_commit = Some((w, r));
            break;
        }
    }
    let (stopped, r) = after_commit.expect("an error after exactly one commit");
    assert_eq!(r.json["format"], "brix.cli.transition-error@2");
    let failure: brix_kb::world::transition_contract::RunFailure =
        serde_json::from_value(r.body().clone()).expect("the error body decodes");
    assert_eq!(failure.run.committed.len(), 1);
    assert_eq!(
        current_base(&stopped.root).unwrap(),
        failure.run.committed[0].edge.child
    );
    let edge = serde_json::to_value(&failure.run.committed[0].edge).unwrap();
    let v = run(&stopped, "verify", &json!({"edge": edge}), &[]);
    assert_eq!(v.code, 0, "{}", v.text);

    // G/K: a mutated but well-formed certificate is refused.
    let g = world(grant_policy(), &[], &["m2"]);
    let refused = refused_removal(&g, "m2", "early");
    let digest = refused.evidence["digest"].as_str().unwrap();
    let path = g.root.join("violations").join(format!("{digest}.json"));
    let blob: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let cert = blob["report"]["evidence"]["proof"]["certificate"]
        .as_str()
        .expect("certificate digest");
    let first = if cert.starts_with('0') { "1" } else { "0" };
    let (forged, _) = forge_violation(
        &g,
        &refused.evidence,
        cert,
        &format!("{first}{}", &cert[1..]),
    );
    let genuine = run(
        &g,
        "recheck-claim",
        &retained(&refused.request, &refused.site, &refused.evidence),
        &[],
    );
    assert_eq!(genuine.value()["kind"], "violated", "{}", genuine.text);
    let mutated = run(
        &g,
        "recheck-claim",
        &retained(&refused.request, &refused.site, &forged),
        &[],
    );
    assert_eq!(mutated.code, 1, "{}", mutated.text);
    assert_eq!(
        mutated.body()["error"]["refusal"]["kind"],
        "invalid_record",
        "{}",
        mutated.text
    );
}
