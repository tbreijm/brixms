//! Production versus the independent oracle (`brix-csets-oracle`).
//!
//! Every case is generated from one seeded RNG in *oracle* types. The oracle
//! encodes them; production reads the oracle's bytes with its strict
//! canonical decoder, re-encodes, and must reproduce the bytes and the Doc
//! digest exactly. Matching and DPO results are then compared outcome by
//! outcome. A disagreement is a finding: these tests assert agreement, and
//! any known disagreement is carried by an `#[ignore = "ORACLE-DISAGREEMENT"]`
//! test instead of a weakened assertion.

use std::collections::BTreeMap;

use brix_csets_oracle as o;
use brix_csets_oracle::json::{canon, parse, Limits, J};
use brix_csets_oracle::model as om;
use brix_kb::world::categorical::{apply_rule2, instantiate_detailed, DpoRefusal, DpoStage};
use brix_kb::world::transition_contract as tc;
use brix_kb::world::transition_contract::{Catalogue, Engine, Instance, Meter, MeterLimits, Run};
use brix_kb::world::transition_preview::proof_publication::v2 as proof_v2;
use brix_kb::world::transition_preview::{RowId, Rows, Schema};
use brix_kernel::Budget;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const SCHEMA_JSON: &str = r#"{"relations":{
 "B":{"key_field":"id","attributes":{"n":"int","s":"str"},"arrows":{}},
 "A":{"key_field":"id","attributes":{"n":"int","d":"date"},"arrows":{"b":"B"}},
 "C":{"key_field":"id","attributes":{},"arrows":{"a":"A"}},
 "R":{"key_field":"id","attributes":{"n":"int"},"arrows":{}},
 "N":{"key_field":"id","attributes":{"n":"int"},"arrows":{"b":"B","a":"A"}}},
 "equations":[{"source":"N","left":["a","b"],"right":["b"]}],"gates":{}}"#;

fn prod_schema() -> Schema {
    serde_json::from_str(SCHEMA_JSON).unwrap()
}

fn big() -> MeterLimits {
    MeterLimits {
        work: 1 << 40,
        bytes: 1 << 40,
        firings: 1 << 40,
        unions: 1 << 40,
        rows: 1 << 40,
        nulls: 1 << 40,
        depth: 1 << 10,
        matches: 1 << 40,
        attempts: 1 << 40,
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.next() % den < num
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

fn s(x: &str) -> String {
    x.to_owned()
}

fn ks(r: &str) -> om::Sort {
    om::Sort::Key(s(r))
}
fn at(a: om::Attr) -> om::Sort {
    om::Sort::Attr(a)
}

fn value_fields(rel: &str) -> Vec<(String, om::Sort)> {
    let v = |f: &str, so: om::Sort| (s(f), so);
    match rel {
        "B" => vec![v("n", at(om::Attr::Int)), v("s", at(om::Attr::Str))],
        "A" => vec![
            v("b", ks("B")),
            v("d", at(om::Attr::Date)),
            v("n", at(om::Attr::Int)),
        ],
        "C" => vec![v("a", ks("A"))],
        "R" => vec![v("n", at(om::Attr::Int))],
        "N" => vec![v("a", ks("A")), v("b", ks("B")), v("n", at(om::Attr::Int))],
        _ => unreachable!(),
    }
}
const RELS: [&str; 5] = ["B", "A", "C", "R", "N"];

const STRS: [&str; 7] = ["", "a", "aa", "z", "a\"b", "caf\u{e9}\n", "\u{1f600}\\"];
const DATES: [&str; 4] = ["2024-02-29", "2023-12-31", "2024-03-01", "0001-01-01"];

fn rand_const(rng: &mut Rng, sort: &om::Sort) -> om::Const {
    let text = match sort {
        om::Sort::Key(_) => format!("k{}", rng.below(4)),
        om::Sort::Attr(om::Attr::Int) => s(rng.pick(&["-3", "0", "2", "10", "-10"])),
        om::Sort::Attr(om::Attr::Str) => s(rng.pick(&STRS)),
        om::Sort::Attr(om::Attr::Bool) => s(rng.pick(&["true", "false"])),
        om::Sort::Attr(om::Attr::Date) => s(rng.pick(&DATES)),
    };
    om::Const {
        sort: sort.clone(),
        text,
    }
}

fn rand_value(rng: &mut Rng, sort: &om::Sort, null_pct: u64) -> om::Value {
    if rng.chance(null_pct, 100) {
        om::Value::Null(om::Null {
            sort: sort.clone(),
            birth: [1 + rng.below(3) as u8; 32],
        })
    } else {
        om::Value::Const(rand_const(rng, sort))
    }
}

// ---------------------------------------------------------------------------
// Conversions: oracle -> bytes -> production
// ---------------------------------------------------------------------------

fn prod_json<T: serde::de::DeserializeOwned>(j: &J) -> T {
    serde_json::from_slice(&canon(j)).unwrap()
}

fn prod_doc<T: tc::WireDoc>(format: &str, body: &J) -> (T, Vec<u8>) {
    let bytes = om::doc_bytes(format, body);
    let t = tc::decode_doc_canonical::<T>(&bytes, &tc::WireLimits::V1).unwrap_or_else(|e| {
        panic!(
            "production rejects oracle bytes {}: {e}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (t, bytes)
}

/// Byte-for-byte and digest agreement on one document.
fn same_doc<T: tc::WireDoc>(format: &str, body: &J, stats: &mut Stats) -> T {
    let (t, bytes) = prod_doc::<T>(format, body);
    assert_eq!(
        tc::encode_doc(&t).unwrap(),
        bytes,
        "canonical bytes differ ({format})"
    );
    assert_eq!(
        *tc::doc_digest(&t).unwrap().as_bytes(),
        om::doc_digest(format, body),
        "Doc digest differs ({format})"
    );
    stats.docs += 1;
    t
}

#[derive(Default, Debug)]
struct Stats {
    docs: usize,
    find_cases: usize,
    find_prod_err: usize,
    find_skipped_admission: usize,
    outcomes: BTreeMap<&'static str, usize>,
    dpo_cases: usize,
    dpo_ok: usize,
    dup_rules: usize,
    dpo_refused: BTreeMap<String, usize>,
}

// ---------------------------------------------------------------------------
// Generators (oracle types)
// ---------------------------------------------------------------------------

fn gen_rows(rng: &mut Rng) -> Vec<om::SymRow> {
    let mut rows = Vec::new();
    for rel in RELS {
        let n = 1 + rng.below(3);
        for i in 0..n {
            let mut fields = om::Map::new();
            for (f, so) in value_fields(rel) {
                let pct = if matches!(so, om::Sort::Key(_)) {
                    4
                } else {
                    15
                };
                let v = match &so {
                    om::Sort::Key(t) => {
                        if rng.chance(pct, 100) {
                            rand_value(rng, &so, 100)
                        } else {
                            om::Value::Const(om::Const {
                                sort: so.clone(),
                                text: format!("k{}", rng.below(if t == "B" { 2 } else { 3 })),
                            })
                        }
                    }
                    _ => rand_value(rng, &so, pct),
                };
                fields.insert(f, v);
            }
            rows.push(om::SymRow {
                id: om::RowKey {
                    relation: s(rel),
                    key: om::Value::Const(om::Const {
                        sort: ks(rel),
                        text: format!("k{i}"),
                    }),
                },
                fields,
            });
        }
    }
    rows
}

fn gen_pattern(rng: &mut Rng) -> om::Pattern {
    let mut vars: om::Map<om::Sort> = om::Map::new();
    let mut rows: om::Map<om::Atom> = om::Map::new();
    let nrows = rng.below(4);
    let mut counter = 0;
    let mut term =
        |rng: &mut Rng, vars: &mut om::Map<om::Sort>, so: &om::Sort, var_pct: u64| -> om::Term {
            if rng.chance(var_pct, 100) {
                let same: Vec<String> = vars
                    .iter()
                    .filter(|(_, v)| *v == so)
                    .map(|(k, _)| k.clone())
                    .collect();
                if !same.is_empty() && rng.chance(45, 100) {
                    return om::Term::Var(rng.pick(&same).clone());
                }
                counter += 1;
                let name = format!("v{counter}");
                vars.insert(name.clone(), so.clone());
                om::Term::Var(name)
            } else {
                om::Term::Const(rand_const(rng, so))
            }
        };
    for i in 0..nrows {
        let rel = *rng.pick(&RELS);
        let key = term(rng, &mut vars, &ks(rel), 75);
        let mut fields = om::Map::new();
        for (f, so) in value_fields(rel) {
            if rng.chance(55, 100) {
                fields.insert(f, term(rng, &mut vars, &so, 65));
            }
        }
        rows.insert(
            format!("r{i}"),
            om::Atom {
                relation: s(rel),
                key,
                fields,
            },
        );
    }
    // Variables introduced but whose atom term was constant do not exist; all
    // declared vars occur in some atom by construction.
    let mut tests = Vec::new();
    for _ in 0..rng.below(3) {
        let attr_vars: Vec<(String, om::Sort)> = vars
            .iter()
            .filter(|(_, v)| matches!(v, om::Sort::Attr(_)))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if attr_vars.is_empty() {
            break;
        }
        let (v, so) = rng.pick(&attr_vars).clone();
        let other = if rng.chance(1, 3) {
            let same: Vec<&String> = attr_vars
                .iter()
                .filter(|(_, x)| *x == so)
                .map(|(k, _)| k)
                .collect();
            om::Term::Var(rng.pick(&same).to_string())
        } else {
            om::Term::Const(rand_const(rng, &so))
        };
        let a = om::Term::Var(v);
        tests.push(match rng.below(5) {
            0 => om::Test::Eq(a, other),
            1 => om::Test::Ne(a, other),
            2 => om::Test::Lt(a, other),
            3 => om::Test::Le(a, other),
            _ => {
                let mut cs = vec![rand_const(rng, &so), rand_const(rng, &so)];
                cs.dedup();
                if cs.len() == 2 && cs[0] == cs[1] {
                    cs.pop();
                }
                om::Test::In(a, cs)
            }
        });
    }
    // Set semantics: drop duplicate tests by canonical bytes.
    let mut seen = Vec::new();
    tests.retain(|t| {
        let b = canon(&om::enc_test(t));
        if seen.contains(&b) {
            false
        } else {
            seen.push(b);
            true
        }
    });
    om::Pattern { vars, rows, tests }
}

fn gen_query(rng: &mut Rng, pat: &om::Pattern) -> om::Query {
    let mode = if rng.chance(1, 2) {
        om::Mode::Monic
    } else {
        om::Mode::Arbitrary
    };
    let require = *rng.pick(&[
        om::Require::Exists,
        om::Require::Absent,
        om::Require::Unique,
        om::Require::All,
    ]);
    let mut seed = om::Map::new();
    if !pat.vars.is_empty() && rng.chance(30, 100) {
        let names: Vec<&String> = pat.vars.keys().collect();
        let name = rng.pick(&names).to_string();
        let sort = pat.vars[&name].clone();
        let v = if rng.chance(6, 100) {
            // wrong sort: an input error on both sides
            om::Value::Const(om::Const {
                sort: at(om::Attr::Bool),
                text: s("true"),
            })
        } else {
            rand_value(rng, &sort, 10)
        };
        seed.insert(name, v);
    }
    om::Query {
        mode,
        require,
        seed,
    }
}

// ---------------------------------------------------------------------------
// Matching cross-check
// ---------------------------------------------------------------------------

fn matches_name(m: &om::Matches) -> &'static str {
    match m {
        om::Matches::Witness(_) => "witness",
        om::Matches::Exhaustive(_) => "exhaustive",
        om::Matches::NoMatch => "no_match",
        om::Matches::Ambiguous { .. } => "ambiguous",
    }
}

#[test]
fn production_find_agrees_with_cartesian_oracle() {
    let mut rng = Rng(0x00C0_FFEE_1234_5678);
    let cat = Catalogue::new(prod_schema()).unwrap();
    let mut st = Stats::default();
    for case in 0..600 {
        let rows = gen_rows(&mut rng);
        let pat = gen_pattern(&mut rng);
        let q = gen_query(&mut rng, &pat);
        // Byte and digest agreement for the pattern document.
        let prod_pat: tc::Pattern = same_doc(om::F_PATTERN, &om::enc_pattern(&pat), &mut st);
        // The same bytes decode in the oracle (independent strict decoder).
        let bytes = om::doc_bytes(om::F_PATTERN, &om::enc_pattern(&pat));
        let back =
            om::decode_canonical_doc(&bytes, om::F_PATTERN, om::dec_pattern, om::enc_pattern)
                .unwrap();
        assert_eq!(
            canon(&om::enc_pattern(&back)),
            canon(&om::enc_pattern(&pat))
        );

        let prod_rows: Vec<tc::SymRow> =
            rows.iter().map(|r| prod_json(&om::enc_symrow(r))).collect();
        let inst = Instance::new(&cat, prod_rows).expect("generated instance admits");
        let prod_q: tc::Query = prod_json(&om::enc_query(&q));
        let checked = match tc::check_pattern(&cat, prod_pat, &mut Meter::new(big())) {
            Ok(Run::Finished(c)) => c,
            _ => {
                st.find_skipped_admission += 1;
                continue;
            }
        };
        st.find_cases += 1;
        let oracle = o::matcher::find_checked(&o::matcher::Inst { rows: rows.clone() }, &pat, &q);
        let mut outputs = Vec::new();
        for engine in [Engine::Scan, Engine::Indexed] {
            let r = tc::find(&inst, &checked, &prod_q, engine, &mut Meter::new(big()));
            outputs.push(r);
        }
        match (&oracle, &outputs[0], &outputs[1]) {
            (Ok(o::matcher::FindOutcome::Undecided(exp_found)), Ok(scan), Ok(idx)) => {
                assert_eq!(scan, idx, "case {case}: engines disagree");
                let Run::Unfinished(stop) = &scan.result else {
                    panic!(
                        "case {case}: expected Unfinished(Profile) for symbolic test, got {:?}",
                        scan.result
                    )
                };
                assert_eq!(stop.limit, tc::Limit::Profile);
                let want_found: Vec<tc::Match> = exp_found
                    .iter()
                    .map(|m| prod_json(&om::enc_match(m)))
                    .collect();
                assert_eq!(
                    stop.found, want_found,
                    "case {case}: partial matches differ"
                );
            }
            (Ok(o::matcher::FindOutcome::Certified(om_)), Ok(scan), Ok(idx)) => {
                assert_eq!(scan, idx, "case {case}: engines disagree");
                let Run::Finished(pm) = &scan.result else {
                    panic!("case {case}: unfinished with a huge budget")
                };
                let want = canon(&om::enc_matches(om_));
                assert_eq!(
                    tc::canonical_json(pm).unwrap(),
                    want,
                    "case {case}: outcome differs\npattern {}\nquery {}",
                    String::from_utf8_lossy(&canon(&om::enc_pattern(&pat))),
                    String::from_utf8_lossy(&canon(&om::enc_query(&q)))
                );
                *st.outcomes.entry(matches_name(om_)).or_default() += 1;
                // Match, MatchCert documents built from the oracle outcome.
                let ms: Vec<&om::Match> = match om_ {
                    om::Matches::Witness(m) => vec![m],
                    om::Matches::Exhaustive(v) => v.iter().collect(),
                    om::Matches::Ambiguous { first, second } => vec![first, second],
                    om::Matches::NoMatch => vec![],
                };
                for m in &ms {
                    same_doc::<tc::Match>(om::F_MATCH, &om::enc_match(m), &mut st);
                }
                let selection = match rng.below(3) {
                    0 => om::Selection::Unique,
                    1 => om::Selection::ForEach,
                    _ => om::Selection::Explicit(
                        ms.first()
                            .map(|m| om::doc_digest(om::F_MATCH, &om::enc_match(m)))
                            .unwrap_or([7; 32]),
                    ),
                };
                let cert = om::MatchCert {
                    view: om::At {
                        pin: om::Pin {
                            manifest_digest: [1; 32],
                            revision_seq: 3 + case as u64,
                            revision_digest: [2; 32],
                        },
                        logical: [3; 32],
                    },
                    pattern: om::Ref {
                        format: s(om::F_PATTERN),
                        digest: om::doc_digest(om::F_PATTERN, &om::enc_pattern(&pat)),
                    },
                    query: q.clone(),
                    selection,
                    selected: ms.iter().map(|m| (*m).clone()).collect(),
                    outcome: om_.clone(),
                    deps: full_deps(),
                };
                same_doc::<tc::MatchCert>(om::F_MATCH_CERT, &om::enc_match_cert(&cert), &mut st);
            }
            (Err(_), Err(_), Err(_)) => st.find_prod_err += 1,
            (a, b, c) => panic!(
                "case {case}: oracle {a:?} vs production {b:?} / {c:?}\npattern {}\nquery {}",
                String::from_utf8_lossy(&canon(&om::enc_pattern(&pat))),
                String::from_utf8_lossy(&canon(&om::enc_query(&q)))
            ),
        }
    }
    eprintln!("find stats: {st:?}");
    assert!(st.find_cases >= 300, "{st:?}");
    for k in ["witness", "exhaustive", "no_match", "ambiguous"] {
        assert!(
            st.outcomes.get(k).copied().unwrap_or(0) >= 10,
            "outcome {k} under-exercised: {st:?}"
        );
    }
    assert!(st.find_prod_err >= 5, "{st:?}");
}

// ---------------------------------------------------------------------------
// Template, Rule2 and the remaining documents
// ---------------------------------------------------------------------------

fn gen_template(rng: &mut Rng) -> om::Template {
    let left = loop {
        let p = gen_pattern(rng);
        if !p.rows.is_empty() {
            break p;
        }
    };
    let labels: Vec<String> = left.rows.keys().cloned().collect();
    let keep: Vec<String> = labels
        .iter()
        .filter(|_| rng.chance(1, 2))
        .cloned()
        .collect();
    let mut set_attrs = om::Map::new();
    for l in &keep {
        if rng.chance(1, 2) {
            let rel = &left.rows[l].relation;
            let mut m = om::Map::new();
            for (f, so) in value_fields(rel) {
                if matches!(so, om::Sort::Attr(_)) && rng.chance(1, 2) {
                    m.insert(f, om::Term::Const(rand_const(rng, &so)));
                }
            }
            if !m.is_empty() {
                set_attrs.insert(l.clone(), m);
            }
        }
    }
    let mut add = om::Map::new();
    for i in 0..rng.below(3) {
        let rel = *rng.pick(&RELS);
        let key = if rng.chance(1, 2) {
            om::KeyExpr::Fresh(format!("f{i}"))
        } else {
            om::KeyExpr::Term(om::Term::Const(rand_const(rng, &ks(rel))))
        };
        let mut fields = om::Map::new();
        for (f, so) in value_fields(rel) {
            fields.insert(f, om::Term::Const(rand_const(rng, &so)));
        }
        add.insert(
            format!("n{i}"),
            om::NewRow {
                relation: s(rel),
                key,
                fields,
            },
        );
    }
    let mut groups = Vec::new();
    for rel in RELS {
        let same: Vec<&String> = left
            .rows
            .iter()
            .filter(|(_, a)| a.relation == rel)
            .map(|(l, _)| l)
            .collect();
        if same.len() >= 2 && rng.chance(1, 2) {
            groups.push(vec![same[1].clone(), same[0].clone()]);
        }
    }
    om::Template {
        left,
        keep,
        set_attrs,
        add,
        preserved_alias_groups: groups,
    }
}

#[test]
fn template_documents_agree_byte_for_byte() {
    let mut rng = Rng(0xBEEF_0001);
    let mut st = Stats::default();
    for _ in 0..300 {
        let t = gen_template(&mut rng);
        let prod: tc::Template = same_doc(om::F_TEMPLATE, &om::enc_template(&t), &mut st);
        // Oracle canonical decode of the same bytes.
        let bytes = om::doc_bytes(om::F_TEMPLATE, &om::enc_template(&t));
        om::decode_canonical_doc(&bytes, om::F_TEMPLATE, om::dec_template, om::enc_template)
            .unwrap();
        // Production's own re-encoding is read back by the oracle.
        let pbytes = tc::encode_doc(&prod).unwrap();
        om::decode_canonical_doc(&pbytes, om::F_TEMPLATE, om::dec_template, om::enc_template)
            .unwrap();
    }
    assert!(st.docs >= 300);
}

// ---------------------------------------------------------------------------
// DPO cross-check
// ---------------------------------------------------------------------------

type G = o::dpo::GRows;

fn id(r: &str, k: &str) -> o::dpo::NodeId {
    (s(r), s(k))
}

fn gen_graph(rng: &mut Rng) -> G {
    let mut g = G::new();
    let nb = 2 + rng.below(2);
    let na = 2 + rng.below(2);
    let strv = |rng: &mut Rng| s(rng.pick(&["x", "y", "", "q\"r"]));
    let intv = |rng: &mut Rng| s(rng.pick(&["-1", "0", "5", "12"]));
    for i in 0..nb {
        g.insert(
            id("B", &format!("b{i}")),
            [(s("n"), intv(rng)), (s("s"), strv(rng))].into(),
        );
    }
    let mut a_to_b = Vec::new();
    for i in 0..na {
        let b = rng.below(nb);
        a_to_b.push(b);
        g.insert(
            id("A", &format!("a{i}")),
            [
                (s("n"), intv(rng)),
                (s("d"), s(rng.pick(&DATES))),
                (s("b"), format!("b{b}")),
            ]
            .into(),
        );
    }
    for i in 0..rng.below(3) {
        g.insert(
            id("C", &format!("c{i}")),
            [(s("a"), format!("a{}", rng.below(na)))].into(),
        );
    }
    for i in 0..rng.below(3) {
        g.insert(id("R", &format!("r{i}")), [(s("n"), intv(rng))].into());
    }
    for i in 0..rng.below(3) {
        let a = rng.below(na);
        g.insert(
            id("N", &format!("n{i}")),
            [
                (s("n"), intv(rng)),
                (s("a"), format!("a{a}")),
                (s("b"), format!("b{}", a_to_b[a])),
            ]
            .into(),
        );
    }
    g
}

fn arrows_of(rel: &str) -> Vec<(String, String)> {
    match rel {
        "A" => vec![(s("b"), s("B"))],
        "C" => vec![(s("a"), s("A"))],
        "N" => vec![(s("b"), s("B")), (s("a"), s("A"))],
        _ => vec![],
    }
}

fn row_of(id: &o::dpo::NodeId, f: &BTreeMap<String, String>) -> om::Row {
    om::Row {
        relation: id.0.clone(),
        key: id.1.clone(),
        fields: f.clone(),
    }
}

fn gen_rule(rng: &mut Rng, g: &G) -> om::Rule2 {
    let ids: Vec<o::dpo::NodeId> = g.keys().cloned().collect();
    let mut del: std::collections::BTreeSet<o::dpo::NodeId> = std::collections::BTreeSet::new();
    for _ in 0..rng.below(3) {
        del.insert(rng.pick(&ids).clone());
    }
    if rng.chance(65, 100) {
        // cascade: delete every referrer of a deleted row
        loop {
            let before = del.len();
            for (rid, f) in g {
                for (a, t) in arrows_of(&rid.0) {
                    if del.contains(&(t, f[&a].clone())) {
                        del.insert(rid.clone());
                    }
                }
            }
            if del.len() == before {
                break;
            }
        }
    }
    let mut upd: BTreeMap<o::dpo::NodeId, BTreeMap<String, String>> = BTreeMap::new();
    for _ in 0..rng.below(3) {
        let rid = rng.pick(&ids).clone();
        if del.contains(&rid) {
            continue;
        }
        let new = match rid.0.as_str() {
            "B" => [(s("n"), s(rng.pick(&["7", "8", "bad"])))].into(),
            "A" | "N" | "R" => [(s("n"), s(rng.pick(&["7", "8"])))].into(),
            _ => continue,
        };
        upd.insert(rid, new);
    }
    // Added rows.
    let mut added: BTreeMap<o::dpo::NodeId, BTreeMap<String, String>> = BTreeMap::new();
    for i in 0..rng.below(3) {
        let rel = *rng.pick(&["B", "A", "C", "R", "N"]);
        let mut key = format!("x{i}");
        if rng.chance(4, 100) {
            key = rng.pick(&ids).1.clone();
        }
        let salt = rng.next();
        let live = |rel: &str,
                    added: &BTreeMap<o::dpo::NodeId, BTreeMap<String, String>>|
         -> Vec<o::dpo::NodeId> {
            g.keys()
                .filter(|x| {
                    x.0 == rel
                        && (!del.contains(*x) || (salt >> (x.1.len() % 16)).is_multiple_of(40))
                })
                .cloned()
                .chain(added.keys().filter(|x| x.0 == rel).cloned())
                .collect()
        };
        let mut f: BTreeMap<String, String> = BTreeMap::new();
        match rel {
            "B" => {
                f.insert(s("n"), s(rng.pick(&["3", "-3", "03"])));
                f.insert(s("s"), s("new"));
            }
            "R" => {
                f.insert(s("n"), s("4"));
            }
            "A" => {
                let bs = live("B", &added);
                if bs.is_empty() {
                    continue;
                }
                f.insert(s("n"), s("1"));
                f.insert(s("d"), s("2024-02-29"));
                f.insert(s("b"), rng.pick(&bs).1.clone());
            }
            "C" => {
                let a_s = live("A", &added);
                if a_s.is_empty() {
                    continue;
                }
                f.insert(s("a"), rng.pick(&a_s).1.clone());
            }
            _ => {
                let a_s = live("A", &added);
                if a_s.is_empty() {
                    continue;
                }
                let a = rng.pick(&a_s).clone();
                let b = added
                    .get(&a)
                    .or_else(|| g.get(&a))
                    .map(|m| m[&s("b")].clone())
                    .unwrap_or_default();
                f.insert(s("n"), s("2"));
                f.insert(s("a"), a.1);
                f.insert(s("b"), if rng.chance(5, 100) { s("b0") } else { b });
            }
        }
        added.insert(id(rel, &key), f);
    }
    // Context closure: arrow targets of everything in L or R.
    let mut ctx: std::collections::BTreeSet<o::dpo::NodeId> = std::collections::BTreeSet::new();
    let mut work: Vec<BTreeMap<String, String>> = Vec::new();
    let mut seed_rows: Vec<(o::dpo::NodeId, BTreeMap<String, String>)> = Vec::new();
    for d in &del {
        seed_rows.push((d.clone(), g[d].clone()));
    }
    for u in upd.keys() {
        seed_rows.push((u.clone(), g[u].clone()));
    }
    for (a, f) in &added {
        seed_rows.push((a.clone(), f.clone()));
    }
    for (rid, f) in &seed_rows {
        work.push(f.clone());
        let mut stack = vec![(rid.0.clone(), f.clone())];
        while let Some((rel, f)) = stack.pop() {
            for (a, t) in arrows_of(&rel) {
                let tid = (t.clone(), f[&a].clone());
                if let Some(tf) = g.get(&tid) {
                    if !del.contains(&tid) && !upd.contains_key(&tid) && ctx.insert(tid.clone()) {
                        stack.push((t, tf.clone()));
                    } else if del.contains(&tid) || upd.contains_key(&tid) {
                        // in L already; its own closure is processed as a seed
                    }
                }
            }
        }
    }
    let mut left: Vec<om::Row> = Vec::new();
    let mut interface: Vec<om::Row> = Vec::new();
    let mut right: Vec<om::Row> = Vec::new();
    for d in &del {
        left.push(row_of(d, &g[d]));
    }
    for (u, newf) in &upd {
        let old = &g[u];
        left.push(row_of(u, old));
        let mut k: BTreeMap<String, String> = BTreeMap::new();
        let mut r = old.clone();
        for (a, _) in arrows_of(&u.0) {
            k.insert(a.clone(), old[&a].clone());
        }
        for (f, v) in old {
            if !newf.contains_key(f) && !k.contains_key(f) {
                k.insert(f.clone(), v.clone()); // unchanged attributes stay in K
            }
        }
        for (f, v) in newf {
            r.insert(f.clone(), v.clone());
        }
        interface.push(om::Row {
            relation: u.0.clone(),
            key: u.1.clone(),
            fields: k,
        });
        right.push(row_of(u, &r));
    }
    for c in &ctx {
        left.push(row_of(c, &g[c]));
        interface.push(row_of(c, &g[c]));
        right.push(row_of(c, &g[c]));
    }
    for (a, f) in &added {
        right.push(row_of(a, f));
    }
    // Faults.
    if rng.chance(20, 100) {
        match rng.below(4) {
            0 if !left.is_empty() => {
                let i = rng.below(left.len());
                if let Some(v) = left[i].fields.values_mut().next() {
                    v.push('9');
                }
            }
            1 if !interface.is_empty() => {
                let i = rng.below(interface.len());
                let first = interface[i].fields.keys().next().cloned();
                if let Some(k) = first {
                    interface[i].fields.remove(&k);
                }
            }
            2 if !interface.is_empty() => {
                let i = rng.below(interface.len());
                let first = interface[i].fields.keys().next().cloned();
                if let Some(k) = first {
                    interface[i].fields.insert(k, s("zz"));
                }
            }
            _ => {
                if !left.is_empty() && !right.is_empty() {
                    let i = rng.below(right.len());
                    right.remove(i);
                }
            }
        }
    }
    om::Rule2 {
        left,
        interface,
        right,
    }
}

fn class_of(r: &DpoRefusal) -> &'static str {
    match r {
        DpoRefusal::DuplicateId { .. } => "DuplicateId",
        DpoRefusal::InvalidInterface { .. } => "InterfaceInvalid",
        DpoRefusal::LeftMismatch(_) => "LeftMismatch",
        DpoRefusal::KeyOccupied(_) => "KeyOccupied",
        DpoRefusal::Dangling { stage, .. } | DpoRefusal::Invalid { stage, .. } => match stage {
            DpoStage::Base => "BaseInvalid",
            DpoStage::Fragment => "FragmentInvalid",
            DpoStage::Complement => "ComplementDangling",
            DpoStage::Glue => "GlueInvalid",
            _ => "OtherStage",
        },
        _ => "Other",
    }
}

fn oclass(r: &o::dpo::Refusal) -> &'static str {
    use o::dpo::Refusal as R;
    match r {
        R::BaseInvalid => "BaseInvalid",
        R::DuplicateId => "DuplicateId",
        R::FragmentInvalid => "FragmentInvalid",
        R::InterfaceInvalid => "InterfaceInvalid",
        R::LeftMismatch(_) => "LeftMismatch",
        R::KeyOccupied(_) => "KeyOccupied",
        R::ComplementDangling => "ComplementDangling",
        R::GlueInvalid => "GlueInvalid",
    }
}

fn prod_rows(g: &G) -> Rows {
    g.iter()
        .map(|((r, k), f)| {
            (
                RowId {
                    relation: r.clone(),
                    key: k.clone(),
                },
                f.clone(),
            )
        })
        .collect()
}

#[test]
fn production_apply_rule2_agrees_with_set_theoretic_oracle() {
    let mut rng = Rng(0xD905_EED0_0042);
    let schema = prod_schema();
    let oschema = o::dpo::OSchema::from_json(SCHEMA_JSON.as_bytes()).unwrap();
    let mut st = Stats::default();
    for case in 0..600 {
        let g = gen_graph(&mut rng);
        let rule = gen_rule(&mut rng, &g);
        st.dpo_cases += 1;
        let dup = [&rule.left, &rule.interface, &rule.right]
            .iter()
            .any(|side| {
                side.iter().enumerate().any(|(i, a)| {
                    side[..i]
                        .iter()
                        .any(|b| (&a.relation, &a.key) == (&b.relation, &b.key))
                })
            });
        if dup {
            // A side with a repeated id has no wire form: both decoders refuse it.
            let bytes = om::doc_bytes(om::F_RULE2, &om::enc_rule2(&rule));
            assert!(tc::decode_doc_admit::<tc::Rule2>(&bytes, &tc::WireLimits::V1).is_err());
            assert!(om::decode_admit_doc(&bytes, om::F_RULE2, om::dec_rule2).is_err());
            st.dup_rules += 1;
            continue;
        }
        let prule: tc::Rule2 = same_doc(om::F_RULE2, &om::enc_rule2(&rule), &mut st);
        let oracle = o::dpo::apply(&oschema, &g, &rule);
        let prod = apply_rule2(&schema, &prod_rows(&g), &prule);
        match (&oracle, &prod) {
            (Ok(a), Ok(b)) => {
                assert_eq!(
                    prod_rows(a),
                    *b,
                    "case {case}: result rows differ\nrule {}",
                    String::from_utf8_lossy(&canon(&om::enc_rule2(&rule)))
                );
                st.dpo_ok += 1;
            }
            (Err(a), Err(b)) => {
                assert_eq!(oclass(a), class_of(b), "case {case}: refusal class differs: oracle {a:?}, production {b:?}\nrule {}\nrows {g:?}", String::from_utf8_lossy(&canon(&om::enc_rule2(&rule))));
                *st.dpo_refused.entry(oclass(a).to_owned()).or_default() += 1;
            }
            _ => panic!(
                "case {case}: oracle {oracle:?} vs production {prod:?}\nrule {}\nrows {g:?}",
                String::from_utf8_lossy(&canon(&om::enc_rule2(&rule)))
            ),
        }
    }
    eprintln!("dpo stats: {st:?}");
    assert!(st.dpo_ok >= 80, "{st:?}");
    assert!(st.dpo_refused.len() >= 4, "{st:?}");
}

// ---------------------------------------------------------------------------
// AR-17
// ---------------------------------------------------------------------------

fn sample_cert(deps: J) -> om::MatchCert {
    let m = |k: &str| om::Match {
        rows: [(
            s("a"),
            om::RowKey {
                relation: s("R"),
                key: om::Value::Const(om::Const {
                    sort: ks("R"),
                    text: s(k),
                }),
            },
        )]
        .into(),
        bindings: [(
            s("k"),
            om::Value::Const(om::Const {
                sort: ks("R"),
                text: s(k),
            }),
        )]
        .into(),
    };
    om::MatchCert {
        view: om::At {
            pin: om::Pin {
                manifest_digest: [1; 32],
                revision_seq: 4,
                revision_digest: [2; 32],
            },
            logical: [3; 32],
        },
        pattern: om::Ref {
            format: s(om::F_PATTERN),
            digest: [5; 32],
        },
        query: om::Query {
            mode: om::Mode::Monic,
            require: om::Require::All,
            seed: om::Map::new(),
        },
        selection: om::Selection::Explicit(om::doc_digest(om::F_MATCH, &om::enc_match(&m("aa")))),
        selected: vec![m("aa")],
        outcome: om::Matches::Exhaustive(vec![m("aa"), m("z")]),
        deps,
    }
}

fn full_deps() -> J {
    let d = "11".repeat(32);
    let locus = format!(
        r#"{{"side":"source","at":{{"kind":"simulated","base":{{"manifest_digest":"{d}","revision_seq":1,"revision_digest":"{d}"}},"unit":2,"step":null,"logical":"{d}"}}}}"#
    );
    parse(
        format!(r#"{{"subject":"{d}","loci":[{locus}],"extractor":{{"format":"brix.x@1","digest":"{d}"}},"rows":[{{"locus":{locus},"row":{{"relation":"R","key":"k"}}}}],"scans":[{{"locus":{locus},"extent":{{"kind":"incoming","relation":"R","arrow":"a","key":"k"}},"mode":"negative"}}],"idents":[{{"dimension":"schema","name":"R","value":"{d}"}}],"gaps":["missing"],"complete":false}}"#).as_bytes(),
        &Limits::BETA1,
    ).unwrap()
}

fn oracle_admit_cert(
    doc: &serde_json::Value,
) -> Result<om::MatchCert, brix_csets_oracle::json::OErr> {
    let body = serde_json::to_vec(&doc["body"]).unwrap();
    let parsed = parse(&body, &Limits::BETA1).unwrap();
    om::dec_match_cert(&parsed, "$.body")
}

fn assert_bad_cert(doc: &serde_json::Value) {
    assert!(oracle_admit_cert(doc).is_err());
    assert!(tc::decode_doc_admit::<tc::MatchCert>(
        &serde_json::to_vec(doc).unwrap(),
        &tc::WireLimits::V1
    )
    .is_err());
}

#[test]
fn production_rejects_empty_deps_in_match_cert() {
    let empty = om::doc_bytes(
        om::F_MATCH_CERT,
        &om::enc_match_cert(&sample_cert(J::Obj(vec![]))),
    );
    let value = serde_json::from_slice(&empty).unwrap();
    assert_bad_cert(&value);
}

#[test]
fn full_match_cert_vector_and_strict_deps_admission() {
    let empty = om::doc_bytes(
        om::F_MATCH_CERT,
        &om::enc_match_cert(&sample_cert(J::Obj(vec![]))),
    );
    let full = om::doc_bytes(
        om::F_MATCH_CERT,
        &om::enc_match_cert(&sample_cert(full_deps())),
    );
    let odec = |b: &[u8]| {
        om::decode_canonical_doc(b, om::F_MATCH_CERT, om::dec_match_cert, om::enc_match_cert)
    };
    assert!(odec(&empty).is_err());
    assert!(odec(&full).is_ok());
    assert!(tc::decode_doc_admit::<tc::MatchCert>(&empty, &tc::WireLimits::V1).is_err());
    let mut st = Stats::default();
    same_doc::<tc::MatchCert>(
        om::F_MATCH_CERT,
        &om::enc_match_cert(&sample_cert(full_deps())),
        &mut st,
    );
    let base: serde_json::Value = serde_json::from_slice(&full).unwrap();
    for field in [
        "subject",
        "loci",
        "extractor",
        "rows",
        "scans",
        "idents",
        "gaps",
        "complete",
    ] {
        let mut bad = base.clone();
        bad["body"]["deps"].as_object_mut().unwrap().remove(field);
        assert_bad_cert(&bad);
    }
    let mut bad = base.clone();
    bad["body"]["deps"]["subject"] = serde_json::json!("bad");
    assert_bad_cert(&bad);
    for field in ["loci", "rows", "scans", "idents", "gaps"] {
        let mut bad = base.clone();
        let items = bad["body"]["deps"][field].as_array_mut().unwrap();
        items.push(items[0].clone());
        assert_bad_cert(&bad);
    }
    for field in ["unit", "step"] {
        let mut bad = base.clone();
        bad["body"]["deps"]["loci"][0]["at"][field] = serde_json::json!(4294967296u64);
        assert_bad_cert(&bad);
    }
    let mut missing_step = base.clone();
    missing_step["body"]["deps"]["loci"][0]["at"]
        .as_object_mut()
        .unwrap()
        .remove("step");
    assert_bad_cert(&missing_step);

    for field in ["loci", "rows", "scans", "idents", "gaps"] {
        let mut unsorted = base.clone();
        let items = unsorted["body"]["deps"][field].as_array_mut().unwrap();
        let mut second = items[0].clone();
        match field {
            "loci" => second["side"] = serde_json::json!("world"),
            "rows" => second["row"]["key"] = serde_json::json!("z"),
            "scans" => second["mode"] = serde_json::json!("positive"),
            "idents" => second["name"] = serde_json::json!("z"),
            "gaps" => second = serde_json::json!("z"),
            _ => unreachable!(),
        }
        items.push(second);
        items.sort_by_cached_key(|v| serde_json::to_vec(v).unwrap());
        let expected = items.clone();
        items.reverse();
        let input = serde_json::to_vec(&unsorted).unwrap();
        let oracle = oracle_admit_cert(&unsorted).unwrap();
        let admitted = tc::decode_doc_admit::<tc::MatchCert>(&input, &tc::WireLimits::V1).unwrap();
        let encoded = tc::encode_doc(&admitted).unwrap();
        assert_eq!(
            encoded,
            om::doc_bytes(om::F_MATCH_CERT, &om::enc_match_cert(&oracle))
        );
        let normalized: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(
            normalized["body"]["deps"][field],
            serde_json::json!(expected),
            "order {field}"
        );
        assert!(tc::decode_doc_canonical::<tc::MatchCert>(&input, &tc::WireLimits::V1).is_err());
        assert!(tc::decode_doc_canonical::<tc::MatchCert>(&encoded, &tc::WireLimits::V1).is_ok());
    }
}

#[test]
fn public_schema_policy_round_trip_issues_no_capability() {
    let schema = prod_schema();
    let schema_bytes = serde_json::to_vec(&schema).unwrap();
    let schema_round_trip = Schema::from_json(&schema_bytes).unwrap();
    assert_eq!(
        serde_json::to_vec(&schema_round_trip).unwrap(),
        schema_bytes
    );

    let actions = schema
        .relations
        .keys()
        .map(|relation| {
            let grant = if relation == "B" {
                proof_v2::Grant::Deny
            } else {
                proof_v2::Grant::Permit
            };
            (
                relation.clone(),
                proof_v2::RelationActions {
                    add: grant,
                    remove: grant,
                    update: grant,
                },
            )
        })
        .collect();
    let policy = proof_v2::ProofPolicyV2::new(schema.clone(), actions, BTreeMap::new(), vec![]);
    let policy_bytes = serde_json::to_vec(&policy).unwrap();
    let decoded = proof_v2::ProofPolicyV2::from_json(&policy_bytes).unwrap();
    assert_eq!(serde_json::to_vec(&decoded).unwrap(), policy_bytes);
    assert_eq!(decoded.digest().unwrap(), policy.digest().unwrap());
    let mut forged = serde_json::to_value(&decoded).unwrap();
    forged["capability"] = serde_json::json!({"checked": true});
    assert!(proof_v2::ProofPolicyV2::from_json(&serde_json::to_vec(&forged).unwrap()).is_err());
    let mut forged = serde_json::to_value(&schema_round_trip).unwrap();
    forged["capability"] = serde_json::json!({"checked": true});
    assert!(Schema::from_json(&serde_json::to_vec(&forged).unwrap()).is_err());

    // The public admission path creates a managed world from the policy. A
    // caller can construct a proposed rule, but the denied action never gets
    // a publication receipt or advances the world head.
    let root = std::env::temp_dir().join(format!(
        "brix-oracle-public-policy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let base = proof_v2::init(&root, "public-policy-round-trip", &decoded).unwrap();
    let row = RowId {
        relation: "B".into(),
        key: "blocked".into(),
    };
    let rule = brix_kb::world::transition_preview::Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: [(
            row.clone(),
            BTreeMap::from([("n".into(), "1".into()), ("s".into(), "x".into())]),
        )]
        .into(),
    };
    let result = proof_v2::preview_unit(
        &root,
        base,
        vec![rule],
        "denied-add",
        proof_v2::Purpose::Direct,
        Budget::new(1_000_000, 32),
    );
    assert!(matches!(
        result,
        Err(brix_kb::world::transition_preview::PreviewError::PolicyDenied {
            subject,
            change: "add"
        }) if subject == row
    ));
    assert_eq!(
        brix_kb::world::transition_preview::current_base(&root).unwrap(),
        base
    );

    let permitted_row = RowId {
        relation: "R".into(),
        key: "allowed".into(),
    };
    let permitted_rule = brix_kb::world::transition_preview::Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: [(permitted_row, BTreeMap::from([("n".into(), "2".into())]))].into(),
    };
    let request = proof_v2::preview_unit(
        &root,
        brix_kb::world::transition_preview::current_base(&root).unwrap(),
        vec![permitted_rule],
        "permitted-add",
        proof_v2::Purpose::Direct,
        Budget::new(1_000_000, 32),
    )
    .unwrap();
    let receipt = proof_v2::apply_unit(&root, &request, Budget::new(1_000_000, 32)).unwrap();
    assert_eq!(receipt.child.revision_seq, 1);
    assert_eq!(
        brix_kb::world::transition_preview::current_base(&root)
            .unwrap()
            .revision_seq,
        1
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn fresh_arrow_slot_round_trips_and_resolves() {
    let tmpl = om::Template {
        left: om::Pattern {
            vars: [(s("k"), ks("B"))].into(),
            rows: [(
                s("x"),
                om::Atom {
                    relation: s("B"),
                    key: om::Term::Var(s("k")),
                    fields: om::Map::new(),
                },
            )]
            .into(),
            tests: vec![],
        },
        keep: vec![s("x")],
        set_attrs: om::Map::new(),
        add: [
            (
                s("nb"),
                om::NewRow {
                    relation: s("B"),
                    key: om::KeyExpr::Fresh(s("f")),
                    fields: [
                        (
                            s("n"),
                            om::Term::Const(om::Const {
                                sort: at(om::Attr::Int),
                                text: s("5"),
                            }),
                        ),
                        (
                            s("s"),
                            om::Term::Const(om::Const {
                                sort: at(om::Attr::Str),
                                text: s("z"),
                            }),
                        ),
                    ]
                    .into(),
                },
            ),
            (
                s("na"),
                om::NewRow {
                    relation: s("A"),
                    key: om::KeyExpr::Term(om::Term::Const(om::Const {
                        sort: ks("A"),
                        text: s("anew"),
                    })),
                    fields: [
                        (
                            s("n"),
                            om::Term::Const(om::Const {
                                sort: at(om::Attr::Int),
                                text: s("5"),
                            }),
                        ),
                        (
                            s("d"),
                            om::Term::Const(om::Const {
                                sort: at(om::Attr::Date),
                                text: s("2024-01-01"),
                            }),
                        ),
                        (s("b"), om::Term::Var(s("f"))),
                    ]
                    .into(),
                },
            ),
        ]
        .into(),
        preserved_alias_groups: vec![],
    };
    let mut st = Stats::default();
    let ptmpl: tc::Template = same_doc(om::F_TEMPLATE, &om::enc_template(&tmpl), &mut st);
    let obytes = om::doc_bytes(om::F_TEMPLATE, &om::enc_template(&tmpl));
    om::decode_canonical_doc(&obytes, om::F_TEMPLATE, om::dec_template, om::enc_template).unwrap();

    let cat = Catalogue::new(prod_schema()).unwrap();
    let ct = match tc::check_template(&cat, ptmpl, &mut Meter::new(big())).unwrap() {
        Run::Finished(c) => c,
        _ => panic!("unfinished"),
    };
    let base: G = [
        (id("B", "b0"), [(s("n"), s("1")), (s("s"), s("x"))].into()),
        (id("B", "b1"), [(s("n"), s("2")), (s("s"), s("y"))].into()),
    ]
    .into();
    let rows = prod_rows(&base);
    let inst = Instance::from_rows(&cat, &rows).unwrap();
    let oq = om::Query {
        mode: om::Mode::Monic,
        require: om::Require::Unique,
        seed: [(
            s("k"),
            om::Value::Const(om::Const {
                sort: ks("B"),
                text: s("b0"),
            }),
        )]
        .into(),
    };
    let pq: tc::Query = prod_json(&om::enc_query(&oq));
    let found = tc::find(
        &inst,
        ct.left(),
        &pq,
        Engine::Indexed,
        &mut Meter::new(big()),
    )
    .unwrap();
    // The oracle's own match for the same query.
    let orows: Vec<om::SymRow> = base
        .iter()
        .map(|((r, k), f)| om::SymRow {
            id: om::RowKey {
                relation: r.clone(),
                key: om::Value::Const(om::Const {
                    sort: ks(r),
                    text: k.clone(),
                }),
            },
            fields: f
                .iter()
                .map(|(n, v)| {
                    let sort = value_fields(r).into_iter().find(|(x, _)| x == n).unwrap().1;
                    (
                        n.clone(),
                        om::Value::Const(om::Const {
                            sort,
                            text: v.clone(),
                        }),
                    )
                })
                .collect(),
        })
        .collect();
    let omatch = match o::matcher::find(&o::matcher::Inst { rows: orows }, &tmpl.left, &oq).unwrap()
    {
        om::Matches::Exhaustive(mut v) if v.len() == 1 => v.remove(0),
        other => panic!("{other:?}"),
    };
    let pin = tc::Pin {
        manifest_digest: brix_canon::Digest::from_bytes([1; 32]),
        revision_seq: 7,
        revision_digest: brix_canon::Digest::from_bytes([2; 32]),
    };
    let scoped = tc::Scoped {
        at: tc::At {
            pin,
            logical: brix_canon::Digest::from_bytes([3; 32]),
        },
        ids: tc::WorldIds {
            schema: cat.digest(),
            policy: brix_canon::Digest::from_bytes([5; 32]),
            program: brix_canon::Digest::from_bytes([6; 32]),
            profile: brix_canon::Digest::from_bytes([7; 32]),
        },
    };
    let out = instantiate_detailed(
        &scoped,
        &rows,
        &ct,
        &pq,
        &tc::Selection::Unique,
        &found,
        &mut Meter::new(big()),
    )
    .expect("fresh arrow slot resolves");
    let Run::Finished(rules) = out else {
        panic!("unfinished")
    };
    assert_eq!(rules.len(), 1);
    let want_key = om::fresh_key(
        &om::Pin {
            manifest_digest: [1; 32],
            revision_seq: 7,
            revision_digest: [2; 32],
        },
        &omatch,
        "B",
        "f",
        &om::doc_digest(om::F_TEMPLATE, &om::enc_template(&tmpl)),
    );
    let rule = &rules[0];
    let fresh_b = rule
        .right
        .iter()
        .find(|r| r.id.relation == "B" && r.id.key != "b0")
        .expect("fresh B row");
    assert_eq!(
        fresh_b.id.key, want_key,
        "fresh key differs from the oracle's independent derivation"
    );
    let anew = rule
        .right
        .iter()
        .find(|r| r.id.relation == "A")
        .expect("added A row");
    assert_eq!(
        anew.fields["b"], want_key,
        "the arrow field resolves to the generated key"
    );
    // The produced Rule2 round trips through both codecs and both DPOs agree.
    let rbody = serde_json::to_value(rule).unwrap();
    let rj = parse(rbody.to_string().as_bytes(), &Limits::BETA1).unwrap();
    let orule = om::dec_rule2(&rj, "$").unwrap();
    same_doc::<tc::Rule2>(om::F_RULE2, &om::enc_rule2(&orule), &mut st);
    let prod_out = apply_rule2(&prod_schema(), &rows, rule).unwrap();
    let oracle_out = o::dpo::apply(
        &o::dpo::OSchema::from_json(SCHEMA_JSON.as_bytes()).unwrap(),
        &base,
        &orule,
    )
    .unwrap();
    assert_eq!(prod_rows(&oracle_out), prod_out);
    assert!(prod_out.contains_key(&RowId {
        relation: s("A"),
        key: s("anew")
    }));
}

// ---------------------------------------------------------------------------
// F3 obligations
// ---------------------------------------------------------------------------

const BETA: Limits = Limits::BETA1;

fn od(b: u8) -> om::Digest32 {
    [b; 32]
}

fn pd(b: u8) -> brix_canon::Digest {
    brix_canon::Digest::from_bytes([b; 32])
}

fn opin(seq: u64) -> om::Pin {
    om::Pin {
        manifest_digest: od(1),
        revision_seq: seq,
        revision_digest: od(2),
    }
}

fn ppin(seq: u64) -> tc::Pin {
    tc::Pin {
        manifest_digest: pd(1),
        revision_seq: seq,
        revision_digest: pd(2),
    }
}

fn oid(r: &str, k: &str) -> om::Id {
    om::Id {
        relation: s(r),
        key: s(k),
    }
}

fn pid(r: &str, k: &str) -> tc::Id {
    tc::Id {
        relation: s(r),
        key: s(k),
    }
}

fn oconst(t: &str) -> om::Const {
    om::Const {
        sort: at(om::Attr::Str),
        text: s(t),
    }
}

fn onull() -> om::Null {
    om::Null {
        sort: at(om::Attr::Str),
        birth: od(9),
    }
}

fn pnull() -> tc::Null {
    tc::Null {
        sort: tc::Sort::Attr { ty: tc::Attr::Str },
        birth: pd(9),
    }
}

fn okey(r: &str, k: &str) -> om::RowKey {
    om::RowKey {
        relation: s(r),
        key: om::Value::Const(om::Const {
            sort: ks(r),
            text: s(k),
        }),
    }
}

fn pkey(r: &str, k: &str) -> tc::RowKey {
    tc::RowKey {
        relation: s(r),
        key: tc::Value::Const(tc::Const::key(r, k)),
    }
}

fn oref() -> om::Ref {
    om::Ref {
        format: s("f"),
        digest: od(4),
    }
}

fn pref() -> tc::Ref {
    tc::Ref {
        format: s("f"),
        digest: pd(4),
    }
}

fn otrigger(source: Option<om::Pin>) -> om::TriggerId {
    om::TriggerId {
        constraint: od(3),
        binding: BTreeMap::from([(s("x"), om::Value::Null(onull()))]),
        source,
    }
}

fn ptrigger(source: Option<tc::Pin>) -> tc::TriggerId {
    tc::TriggerId {
        constraint: pd(3),
        binding: BTreeMap::from([(s("x"), tc::Value::Null(pnull()))]),
        source,
    }
}

fn osource(k: &str) -> om::SourceRow {
    om::SourceRow {
        pin: opin(2),
        id: oid("R", k),
    }
}

fn psource(k: &str) -> tc::SourceRow {
    tc::SourceRow {
        pin: ppin(2),
        id: pid("R", k),
    }
}

fn causes() -> Vec<(om::Cause, tc::Cause)> {
    vec![
        (
            om::Cause::Frame {
                pin: opin(1),
                row: oid("R", "k"),
            },
            tc::Cause::Frame {
                pin: ppin(1),
                row: pid("R", "k"),
            },
        ),
        (
            om::Cause::Trigger(otrigger(None)),
            tc::Cause::Trigger(ptrigger(None)),
        ),
        (
            om::Cause::KeyFd {
                relation: s("R"),
                field: s("f"),
            },
            tc::Cause::KeyFd {
                relation: s("R"),
                field: s("f"),
            },
        ),
        (
            om::Cause::Equation {
                schema: od(5),
                equation: od(6),
            },
            tc::Cause::Equation {
                schema: pd(5),
                equation: pd(6),
            },
        ),
        (om::Cause::Prior { event: 7 }, tc::Cause::Prior { event: 7 }),
        (
            om::Cause::SourceObligation { obligation: oref() },
            tc::Cause::SourceObligation { obligation: pref() },
        ),
    ]
}

fn oconflict(scope: om::ConflictScope) -> om::Conflict {
    om::Conflict {
        cause: om::Cause::Prior { event: 7 },
        trigger: Some(otrigger(Some(opin(3)))),
        a: oconst("a"),
        b: oconst("b"),
        origins: causes().into_iter().map(|(o, _)| o).collect(),
        // Deliberately not in wire order.
        events: vec![2, 10],
        support: vec![osource("z"), osource("a")],
        scope,
    }
}

fn pconflict(scope: tc::ConflictScope) -> tc::Conflict {
    tc::Conflict {
        cause: tc::Cause::Prior { event: 7 },
        trigger: Some(ptrigger(Some(ppin(3)))),
        a: tc::Const::str("a"),
        b: tc::Const::str("b"),
        origins: causes().into_iter().map(|(_, p)| p).collect(),
        events: [2, 10].into_iter().collect(),
        support: vec![psource("z"), psource("a")],
        scope,
    }
}

fn under_inputs() -> (om::ConflictScope, tc::ConflictScope) {
    (
        om::ConflictScope::UnderInputs {
            goal: oref(),
            target: opin(4),
            bindings: vec![om::Bind {
                null: onull(),
                value: oconst("a"),
            }],
            adoptions: vec![oref()],
        },
        tc::ConflictScope::UnderInputs {
            goal: pref(),
            target: ppin(4),
            bindings: vec![tc::Bind {
                null: pnull(),
                value: tc::Const::str("a"),
            }],
            adoptions: vec![pref()],
        },
    )
}

fn obligation_pairs() -> Vec<(om::Obligation, tc::Obligation)> {
    use om::Obligation as O;
    use tc::Obligation as P;
    let ogate = |subject| O::Gate {
        name: s("g"),
        subject,
        role: om::Role::Authorization,
    };
    let pgate = |subject| P::Gate {
        name: s("g"),
        subject,
        role: tc::Role::Authorization,
    };
    let head_atom = om::Atom {
        relation: s("B"),
        key: om::Term::Var(s("z")),
        fields: BTreeMap::from([(s("s"), om::Term::Const(oconst("v")))]),
    };
    let phead_atom = tc::Atom {
        relation: s("B"),
        key: tc::Term::Var(s("z")),
        fields: BTreeMap::from([(s("s"), tc::Term::Const(tc::Const::str("v")))]),
    };
    let (oscope, pscope) = under_inputs();
    vec![
        (O::Tgd(otrigger(None)), P::Tgd(ptrigger(None))),
        (
            O::Unify {
                cause: om::Cause::Prior { event: 1 },
                a: om::Value::Null(onull()),
                b: om::Value::Const(oconst("v")),
            },
            P::Unify {
                cause: tc::Cause::Prior { event: 1 },
                a: tc::Value::Null(pnull()),
                b: tc::Value::Const(tc::Const::str("v")),
            },
        ),
        (
            O::Egd(Box::new(oconflict(oscope))),
            P::Egd(pconflict(pscope)),
        ),
        (
            O::Egd(Box::new(oconflict(om::ConflictScope::OriginalGoal))),
            P::Egd(pconflict(tc::ConflictScope::OriginalGoal)),
        ),
        (
            O::Denial(otrigger(Some(opin(1)))),
            P::Denial(ptrigger(Some(ppin(1)))),
        ),
        (O::Frame(osource("k")), P::Frame(psource("k"))),
        (
            O::Dangling {
                row: okey("A", "a"),
                field: s("b"),
                target: okey("B", "b"),
            },
            P::Dangling {
                row: pkey("A", "a"),
                field: s("b"),
                target: pkey("B", "b"),
            },
        ),
        (O::Retire(oid("R", "k")), P::Retire(pid("R", "k"))),
        (
            O::Successor {
                old: osource("k"),
                required: om::Head {
                    exists: BTreeMap::from([(s("z"), ks("B"))]),
                    rows: BTreeMap::from([(s("h"), head_atom)]),
                },
            },
            P::Successor {
                old: psource("k"),
                required: tc::Head {
                    exists: BTreeMap::from([(s("z"), tc::Sort::Key { relation: s("B") })]),
                    rows: BTreeMap::from([(s("h"), phead_atom)]),
                },
            },
        ),
        (
            O::Binding {
                null: onull(),
                uses: vec![okey("B", "b"), okey("A", "a")],
            },
            P::Binding {
                null: pnull(),
                uses: vec![pkey("B", "b"), pkey("A", "a")],
            },
        ),
        (O::ForeignEdit(oid("R", "k")), P::ForeignEdit(pid("R", "k"))),
        (ogate(Some(oid("R", "k"))), pgate(Some(pid("R", "k")))),
        (ogate(None), pgate(None)),
        (
            O::Premise {
                name: s("p"),
                scope: s("unit"),
            },
            P::Premise {
                name: s("p"),
                scope: s("unit"),
            },
        ),
        (
            O::Unit {
                reason: s("cycle"),
                rows: vec![oid("B", "a"), oid("A", "z")],
            },
            P::Unit {
                reason: s("cycle"),
                rows: [pid("B", "a"), pid("A", "z")].into_iter().collect(),
            },
        ),
        (
            O::FutureParent {
                template: oref(),
                prerequisite_steps: vec![od(8), od(7)],
                slot: s("s1"),
            },
            P::FutureParent {
                template: pref(),
                prerequisite_steps: vec![pd(8), pd(7)],
                slot: s("s1"),
            },
        ),
    ]
}

fn oracle_admits(bytes: &[u8]) -> bool {
    parse(bytes, &BETA).is_ok_and(|j| om::dec_obligation(&j, "$").is_ok())
}

fn prod_admits(bytes: &[u8]) -> bool {
    tc::decode_admit::<tc::Obligation>(bytes, &tc::WireLimits::V1).is_ok()
}

#[test]
fn obligation_bytes_agree_for_every_variant() {
    for (oracle, prod) in obligation_pairs() {
        let bytes = canon(&om::enc_obligation(&oracle));
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert_eq!(tc::canonical_json(&prod).unwrap(), bytes, "{text}");
        let read: tc::Obligation = tc::decode_canonical(&bytes, &tc::WireLimits::V1).expect(&text);
        // Set members stored in a `Vec` are normalized on admission.
        assert_eq!(tc::canonical_json(&read).unwrap(), bytes, "{text}");
        let again = om::dec_obligation(&parse(&bytes, &BETA).unwrap(), "$").expect(&text);
        assert_eq!(canon(&om::enc_obligation(&again)), bytes, "{text}");
    }
}

#[test]
fn obligation_malformed_inputs_are_rejected_by_both() {
    let mut bad: Vec<Vec<u8>> = vec![
        b"{}".to_vec(),
        br#"{"kind":"later","value":{"key":"k","relation":"R"}}"#.to_vec(),
        br#"{"kind":"retire","kind":"retire","value":{"key":"k","relation":"R"}}"#.to_vec(),
        br#"{"kind":"unit","reason":"r","rows":[{"key":"k","relation":"R"},{"key":"k","relation":"R"}]}"#.to_vec(),
        br#"{"kind":"gate","name":"g","role":"owner","subject":null}"#.to_vec(),
        br#"{"kind":"gate","name":"g","role":"integrity"}"#.to_vec(),
    ];
    for (oracle, _) in obligation_pairs() {
        let bytes = canon(&om::enc_obligation(&oracle));
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for (_, changed) in field_mutations(&v, false) {
            bad.push(serde_json::to_vec(&changed).unwrap());
        }
    }
    // Duplicate members of the two sets inside a conflict.
    let (oracle, _) = &obligation_pairs()[2];
    let v: serde_json::Value = serde_json::from_slice(&canon(&om::enc_obligation(oracle))).unwrap();
    for set in ["events", "support"] {
        let mut dup = v.clone();
        let members = dup["value"][set].as_array_mut().unwrap();
        members.push(members[0].clone());
        bad.push(serde_json::to_vec(&dup).unwrap());
    }
    for bytes in bad {
        let text = String::from_utf8_lossy(&bytes);
        assert!(!oracle_admits(&bytes), "oracle admitted {text}");
        assert!(!prod_admits(&bytes), "production admitted {text}");
    }
}

#[test]
fn obligation_literal_vectors() {
    let z = |b: &str| b.repeat(32);
    let cases = [
        (
            0,
            format!(
                r#"{{"kind":"tgd","value":{{"binding":{{"x":{{"kind":"null","value":{{"birth":"{}","sort":{{"kind":"attr","ty":"str"}}}}}}}},"constraint":"{}","source":null}}}}"#,
                z("09"),
                z("03")
            ),
        ),
        (
            12,
            s(r#"{"kind":"gate","name":"g","role":"authorization","subject":null}"#),
        ),
        (
            15,
            format!(
                r#"{{"kind":"future_parent","prerequisite_steps":["{}","{}"],"slot":"s1","template":{{"digest":"{}","format":"f"}}}}"#,
                z("08"),
                z("07"),
                z("04")
            ),
        ),
    ];
    let pairs = obligation_pairs();
    for (i, want) in cases {
        let (oracle, prod) = &pairs[i];
        assert_eq!(canon(&om::enc_obligation(oracle)), want.as_bytes());
        assert_eq!(tc::canonical_json(prod).unwrap(), want.as_bytes());
    }
}

#[test]
fn template_obligation_is_the_contract_obligation() {
    use brix_kb::world::categorical::template_plot::TemplateObligation;
    let (oracle, _) = &obligation_pairs()[15];
    let prod = TemplateObligation::FutureParent {
        template: pref(),
        prerequisite_steps: vec![pd(8), pd(7)],
        slot: s("s1"),
    };
    assert_eq!(
        tc::canonical_json(&prod).unwrap(),
        canon(&om::enc_obligation(oracle))
    );
}

/// Every copy of `v` with one declared field removed or one unknown field
/// added, at any depth. Objects under `binding`, `exists`, `fields` and a
/// `rows` object are maps: their keys are data, so only their values mutate.
fn field_mutations(v: &serde_json::Value, is_map: bool) -> Vec<(String, serde_json::Value)> {
    use serde_json::Value as J;
    let mut out = Vec::new();
    match v {
        J::Object(o) => {
            if !is_map {
                for k in o.keys() {
                    let mut m = o.clone();
                    m.remove(k);
                    out.push((format!("-{k}"), J::Object(m)));
                }
                let mut m = o.clone();
                m.insert("zzz".into(), J::Null);
                out.push(("+zzz".into(), J::Object(m)));
            }
            for (k, child) in o {
                let map = !is_map && matches!(k.as_str(), "binding" | "exists" | "rows" | "fields");
                for (name, changed) in field_mutations(child, map) {
                    let mut m = o.clone();
                    m.insert(k.clone(), changed);
                    out.push((format!("{k}.{name}"), J::Object(m)));
                }
            }
        }
        J::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                for (name, changed) in field_mutations(child, false) {
                    let mut a = items.clone();
                    a[i] = changed;
                    out.push((format!("{i}.{name}"), J::Array(a)));
                }
            }
        }
        _ => {}
    }
    out
}
