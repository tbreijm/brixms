//! Production `gate` (GatePropV1 kernel judgment) and `goal` constraint items
//! (`FinalGoal::items`) versus the independent oracle's `gate` and `goal`
//! operations, run through the oracle's executable entry point `answer_bytes`.
//! F8 ll.722-733: each oracle operation is compared with production on real
//! fixtures; negative fixtures must be refused or unresolved on both sides.

use brix_canon::Digest;
mod oracle_ops_support;
use brix_kb::world::categorical::final_goal::FinalGoal;
use brix_kb::world::transition_contract::{Limit, Meter, MeterLimits, WorldIds};
use brix_kb::world::transition_preview::proof_gate::instantiate::{self, FormulaInput};
use brix_kb::world::transition_preview::proof_gate::prop::{Formula, ProofLimits};
use brix_kb::world::transition_preview::proof_gate::wire::{GateBinding, Site};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::{Base, RowId, Rows, Schema};
use brix_kernel::Budget;
use oracle_ops_support::{oracle, result_of, rows_json};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn rid(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}

fn row(r: &str, k: &str, f: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    (
        rid(r, k),
        f.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect(),
    )
}

// ---------------------------------------------------------------------------
// gate
// ---------------------------------------------------------------------------

fn gate_schema() -> Value {
    json!({"relations": {
        "motif": {"key_field": "id", "attributes": {"approved": "bool", "rank": "int",
            "label": "str", "since": "date"}, "arrows": {}},
        "use": {"key_field": "id", "attributes": {}, "arrows": {"motif": "motif"}},
        "grant": {"key_field": "id", "attributes": {}, "arrows": {"motif": "motif"}}},
        "equations": []})
}

fn dig(n: u8) -> Digest {
    Digest::from_bytes([n; 32])
}

fn production_gate(formula: &Formula, rows: &Rows) -> Option<bool> {
    let schema: Schema = serde_json::from_value(gate_schema()).unwrap();
    let binding = GateBinding {
        ids: WorldIds {
            schema: schema.digest().unwrap(),
            policy: dig(8),
            program: dig(7),
            profile: dig(6),
        },
        parent: Base {
            manifest_digest: dig(1),
            revision_seq: 3,
            revision_digest: dig(2),
        },
        request: dig(9),
        site: Site::Step { index: 0 },
        site_before: dig(10),
        site_after: dig(11),
        unit_result: dig(12),
        action: None,
        subject: Some(rid("motif", "m1")),
        gate: "g".into(),
        role: ProofGateRole::Authorization,
        gate_program: instantiate::formula_digest(formula).unwrap(),
    };
    let input = FormulaInput {
        schema: &schema,
        binding: &binding,
        formula,
        limits: ProofLimits {
            nodes: 4096,
            extent_rows: 256,
            bytes: 65536,
            steps: 10_000,
            depth: 64,
        },
        rows,
    };
    instantiate::judge(&input, &mut Budget::new(1_000_000, 256))
        .ok()
        .map(|j| j.holds())
}

fn subj(f: &str) -> Value {
    json!({"kind":"field","var":{"kind":"subject"},"arrows":[],"field":f})
}
fn bnd(n: &str, arrows: &[&str], f: &str) -> Value {
    json!({"kind":"field","var":{"kind":"bound","name":n},"arrows":arrows,"field":f})
}
fn int(n: i64) -> Value {
    json!({"kind":"lit","value":{"kind":"int","value":n}})
}
fn strl(s: &str) -> Value {
    json!({"kind":"lit","value":{"kind":"str","value":s}})
}
fn cmp(op: &str, l: Value, r: Value) -> Value {
    json!({"kind":"cmp","op":op,"lhs":l,"rhs":r})
}
fn all(rel: &str) -> Value {
    json!({"kind":"all","relation":rel})
}
fn incoming_uses() -> Value {
    json!({"kind":"incoming","relation":"use","arrow":"motif","target":{"kind":"subject"}})
}
fn forall(v: &str, scope: Value, body: Value) -> Value {
    json!({"kind":"for_all","var":v,"scope":scope,"body":body})
}
fn exists(v: &str, scope: Value, body: Value) -> Value {
    json!({"kind":"exists","var":v,"scope":scope,"body":body})
}
fn and(a: Value, b: Value) -> Value {
    json!({"kind":"and","a":a,"b":b})
}
fn or(a: Value, b: Value) -> Value {
    json!({"kind":"or","a":a,"b":b})
}

fn gate_rows(with_grant: bool) -> Rows {
    let mut rows = Rows::from([
        row(
            "motif",
            "m1",
            &[
                ("approved", "false"),
                ("rank", "5"),
                ("label", "b"),
                ("since", "2024-03-01"),
            ],
        ),
        row(
            "motif",
            "m2",
            &[
                ("approved", "true"),
                ("rank", "9"),
                ("label", "z"),
                ("since", "2020-01-01"),
            ],
        ),
        row("use", "u1", &[("motif", "m1")]),
        row("use", "u2", &[("motif", "m1")]),
        row("use", "u3", &[("motif", "m2")]),
    ]);
    if with_grant {
        rows.extend([row("grant", "g1", &[("motif", "m1")])]);
    }
    rows
}

fn oracle_gate(formula: &Value, rows: &Rows) -> (Value, i32) {
    oracle(
        "gate",
        &[
            (
                "gate",
                "brix.oracle.gate@1",
                json!({"formula": formula, "schema": gate_schema(),
                       "subject": {"relation": "motif", "key": "m1"}}),
            ),
            ("rows", "brix.oracle.rows@1", rows_json(rows)),
        ],
    )
}

#[test]
fn gate_agrees_with_the_production_kernel_judgment() {
    let uses_ok = forall(
        "u",
        incoming_uses(),
        cmp("eq", bnd("u", &[], "motif"), subj("id")),
    );
    let cases: Vec<(&str, Value, bool, Option<bool>)> = vec![
        ("rank<6", cmp("lt", subj("rank"), int(6)), false, Some(true)),
        (
            "rank<5",
            cmp("lt", subj("rank"), int(5)),
            false,
            Some(false),
        ),
        (
            "rank>=5",
            cmp("ge", subj("rank"), int(5)),
            false,
            Some(true),
        ),
        (
            "rank!=5",
            cmp("ne", subj("rank"), int(5)),
            false,
            Some(false),
        ),
        (
            "since>=2024-01-01",
            cmp(
                "ge",
                subj("since"),
                json!({"kind":"lit","value":{"kind":"date","value":"2024-01-01"}}),
            ),
            false,
            Some(true),
        ),
        (
            "label=b",
            cmp("eq", subj("label"), strl("b")),
            false,
            Some(true),
        ),
        (
            "approved=false",
            cmp(
                "eq",
                subj("approved"),
                json!({"kind":"lit","value":{"kind":"bool","value":false}}),
            ),
            false,
            Some(true),
        ),
        (
            "all uses point at subject",
            uses_ok.clone(),
            false,
            Some(true),
        ),
        (
            "all uses are u1",
            forall(
                "u",
                incoming_uses(),
                cmp("eq", bnd("u", &[], "id"), strl("u1")),
            ),
            false,
            Some(false),
        ),
        (
            "some use is u2",
            exists(
                "u",
                incoming_uses(),
                cmp("eq", bnd("u", &[], "id"), strl("u2")),
            ),
            false,
            Some(true),
        ),
        (
            "exists grant (none)",
            exists(
                "g",
                all("grant"),
                cmp("eq", bnd("g", &[], "motif"), subj("id")),
            ),
            false,
            Some(false),
        ),
        (
            "exists grant (one)",
            exists(
                "g",
                all("grant"),
                cmp("eq", bnd("g", &[], "motif"), subj("id")),
            ),
            true,
            Some(true),
        ),
        (
            "forall over an empty extent",
            forall("g", all("grant"), json!({"kind": "false"})),
            false,
            Some(true),
        ),
        (
            "path read through an arrow",
            forall(
                "u",
                incoming_uses(),
                cmp("gt", bnd("u", &["motif"], "rank"), int(4)),
            ),
            false,
            Some(true),
        ),
        (
            "and",
            and(
                cmp("lt", subj("rank"), int(6)),
                cmp("gt", subj("rank"), int(7)),
            ),
            false,
            Some(false),
        ),
        (
            "or",
            or(
                cmp("lt", subj("rank"), int(1)),
                cmp("gt", subj("rank"), int(4)),
            ),
            false,
            Some(true),
        ),
        // Negative fixtures: unresolved on both sides, never a verdict.
        (
            "missing field",
            cmp("eq", subj("ghost"), strl("x")),
            false,
            None,
        ),
        (
            "unresolved is not short-circuited",
            or(json!({"kind": "true"}), cmp("eq", subj("ghost"), strl("x"))),
            false,
            None,
        ),
        (
            "bool has no order",
            cmp(
                "lt",
                subj("approved"),
                json!({"kind":"lit","value":{"kind":"bool","value":true}}),
            ),
            false,
            None,
        ),
        (
            "sorts differ",
            cmp("eq", subj("rank"), strl("5")),
            false,
            None,
        ),
    ];
    for (name, formula, grant, expect) in cases {
        let rows = gate_rows(grant);
        let production = production_gate(&serde_json::from_value(formula.clone()).unwrap(), &rows);
        assert_eq!(production, expect, "production {name}");
        let (answer, code) = oracle_gate(&formula, &rows);
        assert_eq!(code, 0, "{name}: {answer}");
        match expect {
            Some(holds) => {
                let r = result_of(&answer);
                let want = if holds { "satisfied" } else { "violated" };
                assert_eq!(r["verdict"], want, "oracle {name}: {r}");
                // A violated universal names its counterexample row.
                if name == "all uses are u1" {
                    assert_eq!(r["witness"]["row"]["key"], "u2", "{r}");
                }
            }
            None => {
                assert_eq!(answer["status"], "refused", "oracle {name}: {answer}");
                assert_eq!(answer["result"], Value::Null);
            }
        }
    }
}

#[test]
fn gate_rejects_malformed_inputs() {
    // No gate document: malformed, exit 2.
    let (a, code) = oracle(
        "gate",
        &[("rows", "brix.oracle.rows@1", rows_json(&gate_rows(false)))],
    );
    assert_eq!(code, 2, "{a}");
    assert_eq!(a["status"], "invalid");
    // A subject-less gate that reads the subject is unresolved, not satisfied.
    let (a, code) = oracle(
        "gate",
        &[
            (
                "gate",
                "brix.oracle.gate@1",
                json!({"formula": cmp("lt", subj("rank"), int(6)), "schema": gate_schema(),
                       "subject": null}),
            ),
            ("rows", "brix.oracle.rows@1", rows_json(&gate_rows(false))),
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(a["status"], "refused", "{a}");
}

// ---------------------------------------------------------------------------
// goal
// ---------------------------------------------------------------------------

fn goal_schema() -> Value {
    json!({"relations": {
        "person": {"key_field": "id", "attributes": {"age": "int", "name": "str"},
                   "arrows": {"boss": "person"}},
        "team": {"key_field": "id", "attributes": {}, "arrows": {"lead": "person"}}}})
}

fn sort_of(rel: &str, field: &str) -> Value {
    match (rel, field) {
        (_, "boss") | ("team", "lead") => json!({"kind":"key","relation":"person"}),
        (_, "age") => json!({"kind":"attr","ty":"int"}),
        _ => json!({"kind":"attr","ty":"str"}),
    }
}

type Atom<'a> = (&'a str, &'a str, Vec<(&'a str, &'a str)>);

/// Production `PAtom`s and the oracle pattern for one spec; `?x` is a variable.
fn atoms(spec: &[Atom]) -> (Value, Value) {
    let mut vars = serde_json::Map::new();
    let mut prod = Vec::new();
    let mut rows = serde_json::Map::new();
    for (i, (rel, key, fields)) in spec.iter().enumerate() {
        let mut term = |t: &str, sort: Value| -> (Value, Value) {
            match t.strip_prefix('?') {
                Some(v) => {
                    vars.entry(v.to_owned()).or_insert(sort);
                    (
                        json!({"kind":"var","name":v}),
                        json!({"kind":"var","value":v}),
                    )
                }
                None => (
                    json!({"kind":"const","value":t}),
                    json!({"kind":"const","value":{"sort":sort,"text":t}}),
                ),
            }
        };
        let (pk, ok) = term(key, json!({"kind":"key","relation":rel}));
        let mut pf = serde_json::Map::new();
        let mut of = serde_json::Map::new();
        for (f, t) in fields {
            let (p, o) = term(t, sort_of(rel, f));
            pf.insert((*f).to_owned(), p);
            of.insert((*f).to_owned(), o);
        }
        prod.push(json!({"relation": rel, "key": pk, "fields": pf}));
        rows.insert(
            format!("a{i}"),
            json!({"relation": rel, "key": ok, "fields": of}),
        );
    }
    (
        json!(prod),
        json!({"vars": vars, "rows": rows, "tests": []}),
    )
}

fn goal_rows() -> Rows {
    Rows::from([
        row(
            "person",
            "p1",
            &[("age", "30"), ("name", "ann"), ("boss", "p2")],
        ),
        row(
            "person",
            "p2",
            &[("age", "40"), ("name", "bob"), ("boss", "p2")],
        ),
        row(
            "person",
            "p3",
            &[("age", "20"), ("name", "cy"), ("boss", "p9")],
        ),
        row("team", "t1", &[("lead", "p1")]),
    ])
}

fn term_pair(t: &str, sort: Value) -> (Value, Value) {
    match t.strip_prefix('?') {
        Some(v) => (
            json!({"kind":"var","name":v}),
            json!({"kind":"var","value":v}),
        ),
        None => (
            json!({"kind":"const","value":t}),
            json!({"kind":"const","value":{"sort":sort,"text":t}}),
        ),
    }
}

/// `(production FinalGoal JSON, oracle goal JSON)` for the whole item set.
fn goal_pair() -> (Value, Value) {
    let mut p_tgds = vec![];
    let mut o_tgds = vec![];
    for (name, body, head) in [
        (
            "boss-exists",
            vec![("person", "?x", vec![("boss", "?b")])],
            vec![("person", "?b", vec![("age", "?a")])],
        ),
        (
            "lead-exists",
            vec![("team", "?t", vec![("lead", "?p")])],
            vec![("person", "?p", vec![("age", "?a")])],
        ),
    ] {
        let (pb, ob) = atoms(&body);
        let (ph, oh) = atoms(&head);
        p_tgds.push(json!({"name": name, "body": pb, "head": ph}));
        o_tgds.push(json!({"name": name, "body": ob, "head": oh}));
    }
    let mut p_egds = vec![];
    let mut o_egds = vec![];
    for (name, b) in [("boss-is-bob", "bob"), ("boss-is-ann", "ann")] {
        let body = vec![
            ("person", "?x", vec![("boss", "?b")]),
            ("person", "?b", vec![("name", "?n")]),
        ];
        let (pb, ob) = atoms(&body);
        let (pa, oa) = term_pair("?n", sort_of("person", "name"));
        let (pbt, obt) = term_pair(b, sort_of("person", "name"));
        p_egds.push(json!({"name": name, "body": pb, "a": pa, "b": pbt}));
        o_egds.push(json!({"name": name, "body": ob, "a": oa, "b": obt}));
    }
    let mut p_den = vec![];
    let mut o_den = vec![];
    for (name, body) in [
        ("no-twenty", vec![("person", "?x", vec![("age", "20")])]),
        ("no-zed", vec![("person", "?x", vec![("name", "zed")])]),
    ] {
        let (pb, ob) = atoms(&body);
        p_den.push(json!({"name": name, "body": pb}));
        o_den.push(json!({"name": name, "body": ob}));
    }
    let prod = json!({
        "tgds": p_tgds, "egds": p_egds, "denials": p_den,
        "revisions": [
            {"relation":"person","key":"p1","fields":{"age":"30","name":"ann","boss":"p2"}},
            {"relation":"person","key":"p2","fields":{"age":"41","name":"bob","boss":"p2"}},
            {"relation":"person","key":"p7","fields":null}],
        "st": [
            {"item":"st-one","relation":"person","key":"p1","head":{"name":"ann"}},
            {"item":"st-two","relation":"team","head":{"lead":"p9"}},
            {"item":"st-three","relation":"person","key":"p2","head":{"name":"ann"}}]});
    let oracle = json!({
        "schema": goal_schema(), "tgds": o_tgds, "egds": o_egds, "denials": o_den,
        "revisions": [
            {"row":{"relation":"person","key":"p1"},"fields":{"age":"30","name":"ann","boss":"p2"}},
            {"row":{"relation":"person","key":"p2"},"fields":{"age":"41","name":"bob","boss":"p2"}},
            {"row":{"relation":"person","key":"p7"},"fields":null}],
        "st": [
            {"item":"st-one","relation":"person","key":"p1","head":{"name":"ann"}},
            {"item":"st-two","relation":"team","key":null,"head":{"lead":"p9"}},
            {"item":"st-three","relation":"person","key":"p2","head":{"name":"ann"}}]});
    (prod, oracle)
}

fn production_items(goal: &Value, rows: &Rows) -> BTreeMap<String, bool> {
    let fg: FinalGoal = serde_json::from_value(goal.clone()).unwrap();
    let mut m = Meter::new(MeterLimits {
        work: 10_000_000,
        bytes: 10_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls: 1000,
        depth: 256,
        matches: 10_000_000,
        attempts: 100_000,
    });
    let _ = Limit::Work;
    fg.items(rows, &mut m).unwrap().into_iter().collect()
}

fn oracle_items(goal: &Value, rows: &Rows) -> (Value, BTreeMap<String, bool>) {
    let (a, code) = oracle(
        "goal",
        &[
            ("goal", "brix.oracle.goal@1", goal.clone()),
            ("rows", "brix.oracle.rows@1", rows_json(rows)),
        ],
    );
    assert_eq!(code, 0, "{a}");
    let r = result_of(&a);
    let items = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["item"].as_str().unwrap().to_owned(),
                i["satisfied"].as_bool().unwrap(),
            )
        })
        .collect();
    (r.clone(), items)
}

#[test]
fn goal_items_agree_with_production_final_goal() {
    let (prod, orc) = goal_pair();
    let rows = goal_rows();
    let want = production_items(&prod, &rows);
    let (value, got) = oracle_items(&orc, &rows);
    assert_eq!(got, want, "{value}");
    // The fixture is built so each item kind is both satisfied and violated.
    for (item, expect) in [
        ("denial:no-twenty", false),
        ("denial:no-zed", true),
        ("egd:boss-is-bob", true),
        ("egd:boss-is-ann", false),
        ("tgd:boss-exists", false),
        ("tgd:lead-exists", true),
        ("revised:person/p1", true),
        ("revised:person/p2", false),
        ("revised:person/p7", false),
        ("st-one", true),
        ("st-two", false),
        ("st-three", false),
    ] {
        assert_eq!(got[item], expect, "{item}");
    }
    assert_eq!(value["satisfied"], false);
    // Repairing the rows flips exactly the repaired items, on both sides.
    let mut fixed = rows.clone();
    fixed.remove(&rid("person", "p3"));
    fixed.insert(
        rid("person", "p2"),
        BTreeMap::from([
            ("age".into(), "41".into()),
            ("name".into(), "bob".into()),
            ("boss".into(), "p2".into()),
        ]),
    );
    let (_, got2) = oracle_items(&orc, &fixed);
    assert_eq!(got2, production_items(&prod, &fixed));
    assert!(got2["denial:no-twenty"] && got2["tgd:boss-exists"] && got2["revised:person/p2"]);
}

#[test]
fn goal_rejects_malformed_inputs() {
    let rows = goal_rows();
    // No goal document.
    let (a, code) = oracle("goal", &[("rows", "brix.oracle.rows@1", rows_json(&rows))]);
    assert_eq!(code, 2, "{a}");
    // A goal naming a malformed pattern is refused, never "satisfied".
    let (a, code) = oracle(
        "goal",
        &[
            (
                "goal",
                "brix.oracle.goal@1",
                json!({"schema": goal_schema(), "denials": [{"name": "bad", "body": {"vars": 3}}]}),
            ),
            ("rows", "brix.oracle.rows@1", rows_json(&rows)),
        ],
    );
    assert_eq!(code, 2, "{a}");
    assert_eq!(a["status"], "invalid");
}

#[test]
fn review5_oracle_fixed_key_needs_an_actual_row() {
    let rows = gate_rows(false);
    assert!(!rows.contains_key(&rid("motif", "m3")));
    let term = json!({"kind":"fixed","row":{"relation":"motif","key":"m3"},"field":"id"});
    let (a, code) = oracle(
        "gate",
        &[
            (
                "gate",
                "brix.oracle.gate@1",
                json!({
                    "formula": cmp("eq",term,strl("m3")),
                    "schema":gate_schema(),
                    "subject":null
                }),
            ),
            ("rows", "brix.oracle.rows@1", rows_json(&rows)),
        ],
    );
    assert_eq!(code, 0);
    if a["status"] == "completed" {
        panic!("oracle resolved a missing field: {}", result_of(&a));
    }
    assert_eq!(a["status"], "refused");
}
