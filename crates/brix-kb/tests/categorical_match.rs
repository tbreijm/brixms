//! Lane M0 acceptance tests: homomorphism matcher, template instantiation,
//! concrete DPO and sequential independence.
//!
//! Skipped (need lane O): the production-versus-O comparisons of
//! `indexed_equals_cartesian_with_empty_and_seeded_patterns` and the "run
//! O" legs of `semantic_choice_and_wire_set_have_independent_golden_order`.
//! Here the brute-force cartesian matcher in this file is the oracle.

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::{Date, Digest};
use brix_kb::world::categorical::{
    apply_rule2, find_ordered, independent_rows, instantiate_detailed, DpoRefusal, DpoStage,
    JoinOrder,
};
use brix_kb::world::transition_contract::*;
use brix_kb::world::transition_preview::{AttrType, PathEquation, Relation, RowId, Rows, Schema};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn s(x: &str) -> String {
    x.to_string()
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

fn meter() -> Meter {
    Meter::new(big())
}

fn rel(attrs: &[(&str, AttrType)], arrows: &[(&str, &str)]) -> Relation {
    Relation {
        key_field: s("id"),
        attributes: attrs.iter().map(|(a, t)| (s(a), *t)).collect(),
        arrows: arrows.iter().map(|(a, t)| (s(a), s(t))).collect(),
    }
}

fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                s("B"),
                rel(&[("n", AttrType::Int), ("s", AttrType::Str)], &[]),
            ),
            (
                s("A"),
                rel(
                    &[("n", AttrType::Int), ("d", AttrType::Date)],
                    &[("b", "B")],
                ),
            ),
            (s("C"), rel(&[], &[("a", "A")])),
            (s("R"), rel(&[("n", AttrType::Int)], &[])),
            (s("N"), rel(&[("n", AttrType::Int)], &[("b", "B")])),
        ]),
        equations: Vec::<PathEquation>::new(),
        gates: BTreeMap::new(),
    }
}

fn cat() -> Catalogue {
    Catalogue::new(schema()).unwrap()
}

fn rid(r: &str, k: &str) -> RowId {
    RowId {
        relation: s(r),
        key: s(k),
    }
}

fn fields(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
    kv.iter().map(|(a, b)| (s(a), s(b))).collect()
}

fn base_rows() -> Rows {
    let mut r = Rows::new();
    r.insert(rid("B", "b0"), fields(&[("n", "1"), ("s", "x")]));
    r.insert(rid("B", "b1"), fields(&[("n", "2"), ("s", "y")]));
    r.insert(
        rid("A", "a0"),
        fields(&[("n", "1"), ("d", "2024-01-01"), ("b", "b0")]),
    );
    r.insert(
        rid("A", "a1"),
        fields(&[("n", "2"), ("d", "2024-02-02"), ("b", "b0")]),
    );
    r.insert(rid("C", "c0"), fields(&[("a", "a0")]));
    r
}

fn dg(b: u8) -> D {
    Digest::from_bytes([b; 32])
}

fn pin(seq: u64) -> Pin {
    Pin {
        manifest_digest: dg(1),
        revision_seq: seq,
        revision_digest: dg(2),
    }
}

fn scoped() -> Scoped {
    Scoped {
        at: At {
            pin: pin(7),
            logical: dg(3),
        },
        ids: WorldIds {
            schema: cat().digest(),
            policy: dg(5),
            program: dg(6),
            profile: dg(7),
        },
    }
}

fn var(n: &str) -> Term {
    Term::Var(s(n))
}

fn kconst(r: &str, k: &str) -> Term {
    Term::Const(Const::key(r, k))
}

fn ksort(r: &str) -> Sort {
    Sort::Key { relation: s(r) }
}

fn isort() -> Sort {
    Sort::Attr { ty: Attr::Int }
}

fn atom(r: &str, key: Term, f: &[(&str, Term)]) -> Atom {
    Atom {
        relation: s(r),
        key,
        fields: f.iter().map(|(a, t)| (s(a), t.clone())).collect(),
    }
}

fn checked(p: Pattern) -> CheckedPattern {
    match check_pattern(&cat(), p, &mut meter()).unwrap() {
        Run::Finished(c) => c,
        Run::Unfinished(_) => panic!("unfinished"),
    }
}

fn query(mode: Mode, require: Require) -> Query {
    Query {
        mode,
        require,
        seed: BTreeMap::new(),
    }
}

fn run_find(i: &Instance, p: &CheckedPattern, q: &Query, e: Engine, m: &mut Meter) -> Run<Matches> {
    find(i, p, q, e, m).unwrap().result
}

fn finished(r: Run<Matches>) -> Matches {
    match r {
        Run::Finished(m) => m,
        Run::Unfinished(st) => panic!("unfinished: {:?}", st.limit),
    }
}

fn ground() -> Instance {
    Instance::from_rows(&cat(), &base_rows()).unwrap()
}

// ---------------------------------------------------------------------------
// Pattern admission
// ---------------------------------------------------------------------------

#[test]
fn pattern_admission_is_field_specific() {
    let c = cat();
    let err = |p: Pattern| check_pattern(&c, p, &mut meter()).unwrap_err();
    let mk = |vars: &[(&str, Sort)], rows: &[(&str, Atom)], tests: &[Test]| Pattern {
        vars: vars.iter().map(|(a, b)| (s(a), b.clone())).collect(),
        rows: rows.iter().map(|(a, b)| (s(a), b.clone())).collect(),
        tests: tests.iter().cloned().collect(),
    };
    // undeclared variable
    let e = err(mk(&[], &[("x", atom("B", var("k"), &[]))], &[]));
    assert_eq!(e.path, "$.rows.x.key");
    // declared but not range-bound
    let e = err(mk(&[("k", ksort("B"))], &[], &[]));
    assert_eq!(e.path, "$.vars.k");
    // wrong key sort
    let e = err(mk(
        &[("k", ksort("A"))],
        &[("x", atom("B", var("k"), &[]))],
        &[],
    ));
    assert_eq!(e.path, "$.rows.x.key");
    // unknown relation / field / wrong field sort
    let e = err(mk(&[], &[("x", atom("Z", kconst("Z", "k"), &[]))], &[]));
    assert!(e.path.starts_with("$.rows.x"), "{e}");
    let e = err(mk(
        &[("k", ksort("B"))],
        &[("x", atom("B", var("k"), &[("zzz", kconst("B", "q"))]))],
        &[],
    ));
    assert_eq!(e.path, "$.rows.x.fields.zzz");
    let e = err(mk(
        &[("k", ksort("B")), ("v", Sort::Attr { ty: Attr::Str })],
        &[("x", atom("B", var("k"), &[("n", var("v"))]))],
        &[],
    ));
    assert_eq!(e.path, "$.rows.x.fields.n");
    // reserved prefix
    let e = err(mk(&[], &[("~x", atom("B", kconst("B", "k"), &[]))], &[]));
    assert_eq!(e.path, "$.rows.~x");
    // test over an unbound variable, and mixed sorts in a test
    let e = err(mk(
        &[("k", ksort("B")), ("q", isort())],
        &[("x", atom("B", var("k"), &[]))],
        &[Test::Eq {
            a: var("q"),
            b: Term::Const(Const::int(1)),
        }],
    ));
    assert_eq!(e.path, "$.vars.q");
    let e = err(mk(
        &[("k", ksort("B")), ("v", isort())],
        &[("x", atom("B", var("k"), &[("n", var("v"))]))],
        &[Test::Lt {
            a: var("v"),
            b: Term::Const(Const::str("a")),
        }],
    ));
    assert!(e.path.starts_with("$.tests["), "{e}");
    // an unbound-in-atoms variable used only in a test
    let e = err(mk(
        &[("k", ksort("B")), ("w", isort())],
        &[("x", atom("B", var("k"), &[]))],
        &[Test::Eq {
            a: var("w"),
            b: var("w"),
        }],
    ));
    assert_eq!(e.path, "$.vars.w");
    // symmetric tests normalize to one representation
    let p = checked(mk(
        &[("k", ksort("B")), ("v", isort())],
        &[("x", atom("B", var("k"), &[("n", var("v"))]))],
        &[
            Test::Eq {
                a: var("v"),
                b: Term::Const(Const::int(1)),
            },
            Test::Eq {
                a: Term::Const(Const::int(1)),
                b: var("v"),
            },
        ],
    ));
    assert_eq!(p.pattern().tests.len(), 1);
}

#[test]
fn empty_pattern_is_one_empty_match_and_no_match_encoding() {
    let p = checked(Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::new(),
        tests: BTreeSet::new(),
    });
    let inst = ground();
    for e in [Engine::Scan, Engine::Indexed] {
        let empty = Match {
            rows: BTreeMap::new(),
            bindings: BTreeMap::new(),
        };
        let w = finished(run_find(
            &inst,
            &p,
            &query(Mode::Monic, Require::Exists),
            e,
            &mut meter(),
        ));
        assert_eq!(w, Matches::Witness(empty.clone()));
        let u = finished(run_find(
            &inst,
            &p,
            &query(Mode::Monic, Require::Unique),
            e,
            &mut meter(),
        ));
        assert_eq!(u, Matches::Exhaustive(vec![empty.clone()]));
        let a = finished(run_find(
            &inst,
            &p,
            &query(Mode::Monic, Require::All),
            e,
            &mut meter(),
        ));
        assert_eq!(a, Matches::Exhaustive(vec![empty]));
    }
    // A pattern with no solution encodes as no_match.
    let p = checked(Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::from([("x".into(), atom("B", kconst("B", "nope"), &[]))]),
        tests: BTreeSet::new(),
    });
    let r = run_find(
        &inst,
        &p,
        &query(Mode::Monic, Require::Exists),
        Engine::Indexed,
        &mut meter(),
    );
    assert_eq!(
        serde_json::to_string(&r).unwrap(),
        r#"{"kind":"finished","value":{"kind":"no_match"}}"#
    );
}

// ---------------------------------------------------------------------------
// Differential oracle
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
}

type Fields = BTreeMap<String, Value>;

fn vconst(c: Const) -> Value {
    Value::Const(c)
}

fn null(sort: Sort, b: u8) -> Value {
    Value::Null(Null { sort, birth: dg(b) })
}

fn domain(rng: &mut Rng, sort: &Sort) -> Const {
    match sort {
        Sort::Attr { ty: Attr::Int } => Const::int(rng.below(3) as i64),
        Sort::Attr { ty: Attr::Str } => Const::str(["x", "y"][rng.below(2) as usize]),
        Sort::Attr { ty: Attr::Date } => Const::date(
            Date::parse_iso(["2024-01-01", "2024-02-02"][rng.below(2) as usize]).unwrap(),
        ),
        Sort::Attr { ty: Attr::Bool } => Const::bool(rng.chance(1, 2)),
        Sort::Key { relation } => {
            let k = if rng.chance(1, 8) {
                "zz".to_string()
            } else {
                format!("{}{}", relation.to_lowercase(), rng.below(4))
            };
            Const::key(relation, k)
        }
    }
}

fn gen_value(rng: &mut Rng, sort: &Sort, nulls: bool) -> Value {
    if nulls && !matches!(sort, Sort::Key { .. }) && rng.chance(1, 7) {
        return null(sort.clone(), rng.below(2) as u8 + 9);
    }
    vconst(domain(rng, sort))
}

fn gen_instance(rng: &mut Rng, c: &Catalogue) -> Vec<SymRow> {
    let mut rows = Vec::new();
    for (r, n) in [("B", 4u64), ("A", 5)] {
        let sig = c.value_fields(r).unwrap();
        for i in 0..n {
            if rng.chance(1, 8) {
                continue;
            }
            let mut f = BTreeMap::new();
            for (name, sort) in &sig {
                let v = match sort {
                    Sort::Key { .. } => vconst(Const::key("B", format!("b{}", rng.below(4)))),
                    _ => gen_value(rng, sort, true),
                };
                f.insert(name.clone(), v);
            }
            rows.push(SymRow {
                id: RowKey {
                    relation: s(r),
                    key: vconst(Const::key(r, format!("{}{}", r.to_lowercase(), i))),
                },
                fields: f,
            });
        }
    }
    rows
}

struct Gen {
    vars: BTreeMap<String, Sort>,
}

impl Gen {
    fn bound_term(&self, rng: &mut Rng, sort: &Sort) -> Term {
        let pool: Vec<&String> = self
            .vars
            .iter()
            .filter(|(_, s)| *s == sort)
            .map(|(n, _)| n)
            .collect();
        if pool.is_empty() || rng.chance(1, 5) {
            Term::Const(domain(rng, sort))
        } else {
            Term::Var(pool[rng.below(pool.len() as u64) as usize].clone())
        }
    }

    fn term(&mut self, rng: &mut Rng, sort: &Sort) -> Term {
        if rng.chance(1, 5) {
            return Term::Const(domain(rng, sort));
        }
        let code = match sort {
            Sort::Key { relation } => format!("k{relation}"),
            Sort::Attr { ty } => format!("{ty:?}"),
        };
        let name = format!("v_{code}_{}", rng.below(2));
        self.vars.insert(name.clone(), sort.clone());
        Term::Var(name)
    }
}

fn gen_pattern(rng: &mut Rng, c: &Catalogue) -> Pattern {
    let mut g = Gen {
        vars: BTreeMap::new(),
    };
    let natoms = rng.below(4);
    let mut rows = BTreeMap::new();
    for i in 0..natoms {
        let r = if rng.chance(1, 2) { "A" } else { "B" };
        let key = g.term(rng, &ksort(r));
        let mut f = BTreeMap::new();
        for (name, sort) in c.value_fields(r).unwrap() {
            if rng.chance(1, 3) {
                continue;
            }
            f.insert(name, g.term(rng, &sort));
        }
        rows.insert(
            format!("p{i}"),
            Atom {
                relation: s(r),
                key,
                fields: f,
            },
        );
    }
    let mut tests = BTreeSet::new();
    let sorts: Vec<Sort> = g.vars.values().cloned().collect();
    if !sorts.is_empty() {
        for _ in 0..rng.below(3) {
            let sort = sorts[rng.below(sorts.len() as u64) as usize].clone();
            let a = g.bound_term(rng, &sort);
            let b = g.bound_term(rng, &sort);
            tests.insert(match rng.below(5) {
                0 => Test::Eq { a, b },
                1 => Test::Ne { a, b },
                2 => Test::Lt { a, b },
                3 => Test::Le { a, b },
                _ => Test::In {
                    a,
                    choices: (0..1 + rng.below(2)).map(|_| domain(rng, &sort)).collect(),
                },
            });
        }
    }
    Pattern {
        vars: g.vars,
        rows,
        tests,
    }
}

fn lt_const(a: &Const, b: &Const) -> bool {
    match (&a.sort, &b.sort) {
        (x, y) if x != y => false,
        (Sort::Attr { ty: Attr::Int }, _) => {
            a.text.parse::<i64>().unwrap() < b.text.parse::<i64>().unwrap()
        }
        _ => a.text.as_bytes() < b.text.as_bytes(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OracleTruth {
    True,
    False,
    Unknown,
}

fn oracle_test(t: &Test, bind: &BTreeMap<String, Value>) -> OracleTruth {
    let val = |t: &Term| match t {
        Term::Var(v) => bind[v].clone(),
        Term::Const(c) => Value::Const(c.clone()),
    };
    let of = |b: bool| {
        if b {
            OracleTruth::True
        } else {
            OracleTruth::False
        }
    };
    match t {
        Test::Eq { a, b } => of(val(a) == val(b)),
        Test::Ne { a, b } => {
            let (x, y) = (val(a), val(b));
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => of(p != q),
                _ if x == y => OracleTruth::False,
                _ => OracleTruth::Unknown,
            }
        }
        Test::Lt { a, b } => {
            let (x, y) = (val(a), val(b));
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => of(lt_const(p, q)),
                _ if x == y => OracleTruth::False,
                _ => OracleTruth::Unknown,
            }
        }
        Test::Le { a, b } => {
            let (x, y) = (val(a), val(b));
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => of(!lt_const(q, p)),
                _ if x == y => OracleTruth::True,
                _ => OracleTruth::Unknown,
            }
        }
        Test::In { a, choices } => match val(a) {
            Value::Const(x) => of(choices.iter().any(|c| *c == x)),
            Value::Null(_) if choices.is_empty() => OracleTruth::False,
            Value::Null(_) => OracleTruth::Unknown,
        },
    }
}

/// Brute-force cartesian matcher: every assignment of one row per label.
/// Returns `Ok(matches)` when certified, or `Err(found)` when a symbolic
/// test prevented certifying absence/uniqueness/exhaustiveness.
fn oracle(rows: &BTreeMap<RowKey, Fields>, p: &Pattern, q: &Query) -> Result<Matches, Vec<Match>> {
    let labels: Vec<&String> = p.rows.keys().collect();
    let mut found: BTreeSet<Match> = BTreeSet::new();
    let mut undecided = false;
    let mut pick: Vec<RowKey> = Vec::new();
    #[allow(clippy::too_many_arguments)]
    fn go(
        depth: usize,
        labels: &[&String],
        rows: &BTreeMap<RowKey, Fields>,
        p: &Pattern,
        q: &Query,
        pick: &mut Vec<RowKey>,
        found: &mut BTreeSet<Match>,
        undecided: &mut bool,
    ) {
        if depth == labels.len() {
            let mut bind: BTreeMap<String, Value> = q.seed.clone();
            let mut ok = true;
            let eq = |t: &Term, v: &Value, bind: &mut BTreeMap<String, Value>| match t {
                Term::Const(c) => matches!(v, Value::Const(x) if x == c),
                Term::Var(n) => match bind.get(n) {
                    Some(b) => b == v,
                    None => {
                        bind.insert(n.clone(), v.clone());
                        true
                    }
                },
            };
            for (l, rk) in labels.iter().zip(pick.iter()) {
                let atom = &p.rows[*l];
                ok &= eq(&atom.key, &rk.key, &mut bind);
                for (f, t) in &atom.fields {
                    ok &= eq(t, &rows[rk][f], &mut bind);
                }
            }
            if q.mode == Mode::Monic {
                let set: BTreeSet<&RowKey> = pick.iter().collect();
                ok &= set.len() == pick.len();
            }
            if !ok {
                return;
            }
            let mut any_unknown = false;
            for t in &p.tests {
                match oracle_test(t, &bind) {
                    OracleTruth::True => {}
                    OracleTruth::False => return,
                    OracleTruth::Unknown => any_unknown = true,
                }
            }
            if any_unknown {
                *undecided = true;
                return;
            }
            found.insert(Match {
                rows: labels
                    .iter()
                    .zip(pick.iter())
                    .map(|(l, r)| ((*l).clone(), r.clone()))
                    .collect(),
                bindings: bind,
            });
            return;
        }
        let rel = &p.rows[labels[depth]].relation;
        for rk in rows.keys().filter(|k| &k.relation == rel) {
            pick.push(rk.clone());
            go(depth + 1, labels, rows, p, q, pick, found, undecided);
            pick.pop();
        }
    }
    go(
        0,
        &labels,
        rows,
        p,
        q,
        &mut pick,
        &mut found,
        &mut undecided,
    );
    let all: Vec<Match> = found.into_iter().collect();
    let certified = match q.require {
        Require::Exists | Require::Absent => !all.is_empty(),
        Require::Unique => all.len() >= 2,
        Require::All => false,
    };
    if undecided && !certified {
        return Err(all);
    }
    Ok(match (q.require, all.len()) {
        (_, 0) => Matches::NoMatch,
        (Require::Exists | Require::Absent, _) => Matches::Witness(all[0].clone()),
        (Require::Unique, 1) | (Require::All, _) => Matches::Exhaustive(all),
        (Require::Unique, _) => Matches::Ambiguous {
            first: all[0].clone(),
            second: all[1].clone(),
        },
    })
}

#[test]
fn indexed_equals_cartesian_with_empty_and_seeded_patterns() {
    let c = cat();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut cases, mut empty, mut seeded, mut nonempty, mut ambiguous, mut nulls) =
        (0, 0, 0, 0, 0, 0);
    while cases < 900 {
        let sym = gen_instance(&mut rng, &c);
        nulls += sym
            .iter()
            .filter(|r| r.fields.values().any(|v| matches!(v, Value::Null(_))))
            .count();
        let raw: BTreeMap<RowKey, Fields> = sym
            .iter()
            .map(|r| (r.id.clone(), r.fields.clone()))
            .collect();
        let mut shuffled = sym.clone();
        for i in (1..shuffled.len()).rev() {
            shuffled.swap(i, rng.below(i as u64 + 1) as usize);
        }
        let inst = Instance::new(&c, shuffled).unwrap();
        let pat = gen_pattern(&mut rng, &c);
        let Ok(Run::Finished(cp)) = check_pattern(&c, pat.clone(), &mut meter()) else {
            panic!("generator produced an invalid pattern: {pat:?}");
        };
        let p = cp.pattern().clone();
        let mut seed = BTreeMap::new();
        if !p.vars.is_empty() && rng.chance(1, 3) {
            let names: Vec<&String> = p.vars.keys().collect();
            let n = names[rng.below(names.len() as u64) as usize];
            seed.insert(n.clone(), gen_value(&mut rng, &p.vars[n], true));
        }
        let q = Query {
            mode: if rng.chance(1, 2) {
                Mode::Monic
            } else {
                Mode::Arbitrary
            },
            require: [
                Require::Exists,
                Require::Absent,
                Require::Unique,
                Require::All,
            ][rng.below(4) as usize],
            seed,
        };
        let expect = oracle(&raw, &p, &q);
        cases += 1;
        empty += usize::from(p.rows.is_empty());
        seeded += usize::from(!q.seed.is_empty());
        nonempty += usize::from(!matches!(expect, Ok(Matches::NoMatch)));
        ambiguous += usize::from(matches!(expect, Ok(Matches::Ambiguous { .. })));
        let assert_outcome = |got: Run<Matches>, ctx: &str| match (&expect, got) {
            (Ok(exp), Run::Finished(actual)) => {
                assert_eq!(&actual, exp, "{ctx} pattern {p:?} query {q:?}");
            }
            (Err(exp_found), Run::Unfinished(st)) => {
                assert_eq!(st.limit, Limit::Profile, "{ctx} pattern {p:?} query {q:?}");
                assert_eq!(&st.found, exp_found, "{ctx} pattern {p:?} query {q:?}");
            }
            (exp, got) => panic!("{ctx} mismatch: expected {exp:?}, got {got:?}"),
        };
        for e in [Engine::Scan, Engine::Indexed] {
            let got = run_find(&inst, &cp, &q, e, &mut meter());
            assert_outcome(got, &format!("engine {e:?}"));
            // reversed and rotated join orders
            let labels: Vec<String> = p.rows.keys().cloned().collect();
            let mut rev = labels.clone();
            rev.reverse();
            for ord in [rev, {
                let mut r = labels.clone();
                let n = 1.min(r.len());
                r.rotate_left(n);
                r
            }] {
                let got = find_ordered(&inst, &cp, &q, e, &JoinOrder::Custom(ord), &mut meter())
                    .unwrap()
                    .result;
                assert_outcome(got, &format!("custom order {e:?}"));
            }
        }
    }
    eprintln!(
        "differential: cases={cases} empty_patterns={empty} seeded={seeded} \
         with_matches={nonempty} ambiguous={ambiguous} null_rows={nulls}"
    );
    assert!(cases >= 200 && empty >= 20 && seeded >= 100 && nonempty >= 100 && ambiguous >= 10);
}

// ---------------------------------------------------------------------------
// Budget, seed, join order
// ---------------------------------------------------------------------------

fn pair_pattern() -> Pattern {
    // two A rows sharing a B (a0,a1 share b0)
    Pattern {
        vars: BTreeMap::from([
            (s("kb"), ksort("B")),
            (s("k1"), ksort("A")),
            (s("k2"), ksort("A")),
        ]),
        rows: BTreeMap::from([
            (s("x"), atom("A", var("k1"), &[("b", var("kb"))])),
            (s("y"), atom("A", var("k2"), &[("b", var("kb"))])),
        ]),
        tests: BTreeSet::new(),
    }
}

type Knob = Box<dyn Fn(&mut MeterLimits)>;

#[test]
fn budget_exhaustion_is_never_no_match() {
    let inst = ground();
    let p = checked(pair_pattern());
    let q = query(Mode::Monic, Require::All);
    let full = finished(run_find(&inst, &p, &q, Engine::Indexed, &mut meter()));
    assert!(matches!(&full, Matches::Exhaustive(v) if v.len() == 2));
    let knobs: Vec<Knob> = vec![
        Box::new(|l| l.matches = 0),
        Box::new(|l| l.matches = 1),
        Box::new(|l| l.attempts = 0),
        Box::new(|l| l.attempts = 2),
        Box::new(|l| l.work = 1),
        Box::new(|l| l.work = 4),
        Box::new(|l| l.depth = 1),
    ];
    for e in [Engine::Scan, Engine::Indexed] {
        for k in &knobs {
            let mut l = big();
            k(&mut l);
            let r = run_find(&inst, &p, &q, e, &mut Meter::new(l));
            match r {
                Run::Unfinished(st) => {
                    // never an exhaustive claim; partial finds are verified matches
                    for m in &st.found {
                        assert!(matches!(&full, Matches::Exhaustive(v) if v.contains(m)));
                    }
                    assert!(st.found.windows(2).all(|w| w[0] < w[1]));
                }
                other => panic!("expected Unfinished, got {other:?}"),
            }
        }
    }
    // A search that really has no solution still reports Unfinished when the
    // budget cannot establish it, and NoMatch once it can.
    let none = checked(Pattern {
        vars: BTreeMap::from([(s("v"), isort()), (s("k"), ksort("B"))]),
        rows: BTreeMap::from([(s("x"), atom("B", var("k"), &[("n", var("v"))]))]),
        tests: BTreeSet::from([Test::In {
            a: var("v"),
            choices: BTreeSet::from([Const::int(99)]),
        }]),
    });
    for e in [Engine::Scan, Engine::Indexed] {
        let mut l = big();
        l.attempts = 1;
        assert!(matches!(
            run_find(
                &inst,
                &none,
                &query(Mode::Monic, Require::Exists),
                e,
                &mut Meter::new(l)
            ),
            Run::Unfinished(_)
        ));
        assert_eq!(
            finished(run_find(
                &inst,
                &none,
                &query(Mode::Monic, Require::Exists),
                e,
                &mut meter()
            )),
            Matches::NoMatch
        );
    }
    // Unique with one solution found and no budget to look for a second.
    let uq = query(Mode::Monic, Require::Unique);
    let mut l = big();
    l.matches = 1;
    let r = run_find(&inst, &p, &uq, Engine::Scan, &mut Meter::new(l));
    assert!(matches!(
        r,
        Run::Unfinished(Stop {
            limit: Limit::Matches,
            ..
        })
    ));
}

#[test]
fn two_witness_selection_independent_of_join_order() {
    let c = cat();
    let p = checked(pair_pattern());
    let rows = base_rows();
    let mut sym = Vec::new();
    for (id, f) in &rows {
        let sig = c.value_fields(&id.relation).unwrap();
        sym.push(SymRow {
            id: RowKey {
                relation: id.relation.clone(),
                key: vconst(Const::key(&id.relation, &id.key)),
            },
            fields: f
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        vconst(Const::new(sig[k].clone(), v.clone()).unwrap()),
                    )
                })
                .collect(),
        });
    }
    let mut reversed = sym.clone();
    reversed.reverse();
    let insts = [
        Instance::new(&c, sym).unwrap(),
        Instance::new(&c, reversed).unwrap(),
    ];
    let orders = [vec!["x", "y"], vec!["y", "x"]];
    let mut seen: Vec<Matches> = Vec::new();
    for inst in &insts {
        for e in [Engine::Scan, Engine::Indexed] {
            for o in &orders {
                let o = JoinOrder::Custom(o.iter().map(|x| s(x)).collect());
                for req in [Require::Exists, Require::Unique, Require::All] {
                    let q = query(Mode::Monic, req);
                    let r = find_ordered(inst, &p, &q, e, &o, &mut meter())
                        .unwrap()
                        .result;
                    seen.push(finished(r));
                }
            }
            for req in [Require::Exists, Require::Unique, Require::All] {
                let q = query(Mode::Monic, req);
                seen.push(finished(run_find(inst, &p, &q, e, &mut meter())));
            }
        }
    }
    // Three requirements; every variant of a requirement agrees.
    for i in 0..seen.len() {
        assert_eq!(seen[i], seen[i % 3]);
    }
    let least = match &seen[0] {
        Matches::Witness(m) => m.clone(),
        o => panic!("{o:?}"),
    };
    assert_eq!(least.rows["x"].key, vconst(Const::key("A", "a0")));
    assert_eq!(least.rows["y"].key, vconst(Const::key("A", "a1")));
    match &seen[1] {
        Matches::Ambiguous { first, second } => {
            assert_eq!(first, &least);
            assert_eq!(second.rows["x"].key, vconst(Const::key("A", "a1")));
        }
        o => panic!("{o:?}"),
    }
}

#[test]
fn wrong_sort_seed_is_invalid_before_search() {
    let inst = ground();
    let p = checked(Pattern {
        vars: BTreeMap::from([(s("v"), isort()), (s("k"), ksort("B"))]),
        rows: BTreeMap::from([(s("x"), atom("B", var("k"), &[("n", var("v"))]))]),
        tests: BTreeSet::new(),
    });
    let mut zero_match = big();
    zero_match.matches = 0;
    zero_match.attempts = 0;
    let bad: Vec<(&str, Value, &str)> = vec![
        ("v", vconst(Const::str("1")), "$.query.seed.v"),
        ("v", null(Sort::Attr { ty: Attr::Str }, 1), "$.query.seed.v"),
        (
            "v",
            Value::Const(Const {
                sort: isort(),
                text: s("01"),
            }),
            "$.query.seed.v",
        ),
        ("k", vconst(Const::key("A", "a0")), "$.query.seed.k"),
        ("nope", vconst(Const::int(1)), "$.query.seed.nope"),
    ];
    for e in [Engine::Scan, Engine::Indexed] {
        for (name, value, path) in &bad {
            let q = Query {
                mode: Mode::Monic,
                require: Require::Exists,
                seed: BTreeMap::from([(s(name), value.clone())]),
            };
            let err = find(&inst, &p, &q, e, &mut Meter::new(zero_match)).unwrap_err();
            assert_eq!(&err.path, path, "{err}");
        }
        // a well-sorted seed with zero match allowance is Unfinished, not invalid
        let ok = Query {
            mode: Mode::Monic,
            require: Require::Exists,
            seed: BTreeMap::from([(s("v"), vconst(Const::int(1)))]),
        };
        let r = find(&inst, &p, &ok, e, &mut Meter::new(zero_match)).unwrap();
        assert!(matches!(r.result, Run::Unfinished(_)));
    }
}

// ---------------------------------------------------------------------------
// Golden orders
// ---------------------------------------------------------------------------

#[test]
fn semantic_choice_and_wire_set_have_independent_golden_order() {
    // Two R keys z and aa.
    let c = cat();
    let mut rows = Rows::new();
    rows.insert(rid("R", "z"), fields(&[("n", "2")]));
    rows.insert(rid("R", "aa"), fields(&[("n", "10")]));
    let inst = Instance::from_rows(&c, &rows).unwrap();
    let p = checked(Pattern {
        vars: BTreeMap::from([(s("k"), ksort("R"))]),
        rows: BTreeMap::from([(s("r"), atom("R", var("k"), &[]))]),
        tests: BTreeSet::new(),
    });
    let m = |k: &str| Match {
        rows: BTreeMap::from([(
            s("r"),
            RowKey {
                relation: s("R"),
                key: vconst(Const::key("R", k)),
            },
        )]),
        bindings: BTreeMap::from([(s("k"), vconst(Const::key("R", k)))]),
    };
    for e in [Engine::Scan, Engine::Indexed] {
        assert_eq!(
            finished(run_find(
                &inst,
                &p,
                &query(Mode::Monic, Require::Exists),
                e,
                &mut meter()
            )),
            Matches::Witness(m("aa"))
        );
        assert_eq!(
            finished(run_find(
                &inst,
                &p,
                &query(Mode::Monic, Require::Unique),
                e,
                &mut meter()
            )),
            Matches::Ambiguous {
                first: m("aa"),
                second: m("z")
            }
        );
        let all = finished(run_find(
            &inst,
            &p,
            &query(Mode::Monic, Require::All),
            e,
            &mut meter(),
        ));
        assert_eq!(all, Matches::Exhaustive(vec![m("aa"), m("z")]));
        assert_eq!(
            serde_json::to_string(&all)
                .unwrap()
                .matches("\"text\":\"")
                .count(),
            4
        );
    }

    // Semantic Value order: 2 < 10, but the same-sort JSON In.choices set is [10, 2].
    assert!(Const::int(2) < Const::int(10));
    assert!(Const::int(-5) < Const::int(2));
    let t = Test::In {
        a: var("v"),
        choices: BTreeSet::from([Const::int(2), Const::int(10)]),
    };
    let json = String::from_utf8(canonical_json(&t).unwrap()).unwrap();
    let ten = json.find("\"10\"").unwrap();
    let two = json.find("\"2\"").unwrap();
    assert!(ten < two, "{json}");
    // mixed sort / null / strings / dates / birth ids
    let key_a = vconst(Const::key("A", "k"));
    let key_b = vconst(Const::key("B", "k"));
    let int1 = vconst(Const::int(1));
    let str_a = vconst(Const::str("a"));
    assert!(key_a < key_b && key_b < str_a && str_a < int1);
    assert!(vconst(Const::key("B", "k")) < vconst(Const::str("a")));
    let sorts_in_order = [
        Sort::Key { relation: s("A") },
        Sort::Key { relation: s("B") },
        Sort::Attr { ty: Attr::Str },
        Sort::Attr { ty: Attr::Int },
        Sort::Attr { ty: Attr::Bool },
        Sort::Attr { ty: Attr::Date },
    ];
    assert!(sorts_in_order.windows(2).all(|w| w[0] < w[1]));
    assert!(vconst(Const::str("ab")) > vconst(Const::str("a")));
    assert!(vconst(Const::str("a\"b")) < vconst(Const::str("a\\")));
    let d1 = Const::date(Date::parse_iso("2024-02-29").unwrap());
    let d2 = Const::date(Date::parse_iso("2024-03-01").unwrap());
    assert!(d1 < d2);
    assert!(vconst(Const::str("zz")) < null(Sort::Attr { ty: Attr::Str }, 0));
    assert!(null(isort(), 1) < null(isort(), 2));
    let mut hi = [0u8; 32];
    hi[0] = 1;
    let mut lo = [0u8; 32];
    lo[31] = 255;
    let n_hi = Value::Null(Null {
        sort: isort(),
        birth: Digest::from_bytes(hi),
    });
    let n_lo = Value::Null(Null {
        sort: isort(),
        birth: Digest::from_bytes(lo),
    });
    assert!(n_lo < n_hi);

    // Fresh keys: different selected Match, different key; identical Match, same key.
    let ct = match check_template(
        &c,
        Template {
            left: Pattern {
                vars: BTreeMap::from([(s("kb"), ksort("B"))]),
                rows: BTreeMap::from([(s("b"), atom("B", var("kb"), &[]))]),
                tests: BTreeSet::new(),
            },
            keep: BTreeSet::from([s("b")]),
            set_attrs: BTreeMap::new(),
            add: BTreeMap::from([(
                s("n"),
                NewRow {
                    relation: s("N"),
                    key: KeyExpr::Fresh { slot: s("sl") },
                    fields: BTreeMap::from([
                        (s("n"), Term::Const(Const::int(7))),
                        (s("b"), var("kb")),
                    ]),
                },
            )]),
            preserved_alias_groups: vec![],
        },
        &mut meter(),
    )
    .unwrap()
    {
        Run::Finished(t) => t,
        _ => panic!(),
    };
    let rows = base_rows();
    let inst = Instance::from_rows(&c, &rows).unwrap();
    let q = query(Mode::Monic, Require::All);
    let found = find(&inst, ct.left(), &q, Engine::Indexed, &mut meter()).unwrap();
    let rules = |found: &MatchResult, sel: &Selection| match instantiate_detailed(
        &scoped(),
        &rows,
        &ct,
        &q,
        sel,
        found,
        &mut meter(),
    )
    .unwrap()
    {
        Run::Finished(v) => v,
        _ => panic!(),
    };
    let both = rules(&found, &Selection::ForEach);
    assert_eq!(both.len(), 2);
    let fresh = |r: &Rule2| {
        r.right
            .iter()
            .find(|x| x.id.relation == "N")
            .unwrap()
            .id
            .key
            .clone()
    };
    assert_ne!(fresh(&both[0]), fresh(&both[1]));
    assert_eq!(fresh(&both[0]).len(), 64);
    assert_eq!(rules(&found, &Selection::ForEach), both);
    let Run::Finished(Matches::Exhaustive(list)) = &found.result else {
        panic!()
    };
    let id1 = brix_kb::world::categorical::template::match_id(&list[1]).unwrap();
    let one = rules(&found, &Selection::Explicit(id1));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0], both[1]);
    // interface rows never carry the new row; left is the matched row only
    assert!(both[0].interface.iter().all(|r| r.id.relation == "B"));
}

// ---------------------------------------------------------------------------
// DPO
// ---------------------------------------------------------------------------

fn template_of(
    vars: &[(&str, Sort)],
    rows: &[(&str, Atom)],
    keep: &[&str],
    groups: Vec<Vec<&str>>,
) -> CheckedTemplate {
    let t = Template {
        left: Pattern {
            vars: vars.iter().map(|(a, b)| (s(a), b.clone())).collect(),
            rows: rows.iter().map(|(a, b)| (s(a), b.clone())).collect(),
            tests: BTreeSet::new(),
        },
        keep: keep.iter().map(|x| s(x)).collect(),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::new(),
        preserved_alias_groups: groups
            .into_iter()
            .map(|g| g.into_iter().map(s).collect())
            .collect(),
    };
    match check_template(&cat(), t, &mut meter()).unwrap() {
        Run::Finished(c) => c,
        _ => panic!(),
    }
}

#[allow(clippy::result_large_err)]
fn expand(
    ct: &CheckedTemplate,
    rows: &Rows,
    q: &Query,
    sel: Selection,
) -> Result<Vec<Rule2>, DpoRefusal> {
    let inst = Instance::from_rows(&cat(), rows).unwrap();
    let found = find(&inst, ct.left(), q, Engine::Indexed, &mut meter()).unwrap();
    match instantiate_detailed(&scoped(), rows, ct, q, &sel, &found, &mut meter())? {
        Run::Finished(v) => Ok(v),
        Run::Unfinished(_) => panic!("unfinished"),
    }
}

#[test]
fn deleted_alias_cannot_collapse_into_interface() {
    let rows = base_rows();
    let vars = [("k1", ksort("B")), ("k2", ksort("B"))];
    let atoms = [
        ("x", atom("B", var("k1"), &[])),
        ("y", atom("B", var("k2"), &[])),
    ];
    let q = Query {
        mode: Mode::Arbitrary,
        require: Require::Unique,
        seed: BTreeMap::from([
            (s("k1"), vconst(Const::key("B", "b0"))),
            (s("k2"), vconst(Const::key("B", "b0"))),
        ]),
    };
    // x deleted, y kept: collapse of a deleted alias into the interface.
    let t = template_of(&vars, &atoms, &["y"], vec![]);
    match expand(&t, &rows, &q, Selection::Unique) {
        Err(DpoRefusal::Identification { rows, .. }) => {
            assert_eq!(rows, BTreeSet::from([rid("B", "b0")]));
        }
        other => panic!("{other:?}"),
    }
    // both deleted, no declared group
    let t = template_of(&vars, &atoms, &[], vec![]);
    assert!(matches!(
        expand(&t, &rows, &q, Selection::Unique),
        Err(DpoRefusal::Identification { .. })
    ));
    // both kept but undeclared
    let t = template_of(&vars, &atoms, &["x", "y"], vec![]);
    assert!(matches!(
        expand(&t, &rows, &q, Selection::Unique),
        Err(DpoRefusal::Identification { .. })
    ));
    // a declared exact fiber of preserved, unmodified labels is the only quotient;
    // the atoms are not fully specified (no n/s), so it is still refused.
    let t = template_of(&vars, &atoms, &["x", "y"], vec![vec!["x", "y"]]);
    assert!(matches!(
        expand(&t, &rows, &q, Selection::Unique),
        Err(DpoRefusal::Identification { .. })
    ));
    // fully specified declared group works and collapses to one preserved row
    let full = |k: &str, n: &str, sv: &str| atom("B", var(k), &[("n", var(n)), ("s", var(sv))]);
    let vars2 = [
        ("k1", ksort("B")),
        ("k2", ksort("B")),
        ("n1", isort()),
        ("n2", isort()),
        ("s1", Sort::Attr { ty: Attr::Str }),
        ("s2", Sort::Attr { ty: Attr::Str }),
    ];
    let atoms2 = [("x", full("k1", "n1", "s1")), ("y", full("k2", "n2", "s2"))];
    let t = template_of(&vars2, &atoms2, &["x", "y"], vec![vec!["x", "y"]]);
    let out = expand(&t, &rows, &q, Selection::Unique).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].left.len(), 1);
    assert_eq!(out[0].interface, out[0].left);
    // a group naming a modified or deleted label is invalid at admission
    let bad = Template {
        left: Pattern {
            vars: vars.iter().map(|(a, b)| (s(a), b.clone())).collect(),
            rows: atoms.iter().map(|(a, b)| (s(a), b.clone())).collect(),
            tests: BTreeSet::new(),
        },
        keep: BTreeSet::from([s("y")]),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::new(),
        preserved_alias_groups: vec![BTreeSet::from([s("x"), s("y")])],
    };
    let e = check_template(&cat(), bad, &mut meter()).unwrap_err();
    assert!(e.path.starts_with("$.preserved_alias_groups[0]"), "{e}");
    // same-key alias produced by the matcher under Monic cannot occur at all
    let monic = Query {
        mode: Mode::Monic,
        ..q.clone()
    };
    let t = template_of(&vars, &atoms, &["y"], vec![]);
    let inst = Instance::from_rows(&cat(), &rows).unwrap();
    let r = find(&inst, t.left(), &monic, Engine::Scan, &mut meter()).unwrap();
    assert_eq!(finished(r.result), Matches::NoMatch);
}

#[test]
fn context_closure_cannot_resurrect_victim() {
    let rows = base_rows();
    // delete b, keep the a that points at it
    let t = template_of(
        &[("kb", ksort("B")), ("ka", ksort("A"))],
        &[
            ("b", atom("B", var("kb"), &[])),
            ("a", atom("A", var("ka"), &[("b", var("kb"))])),
        ],
        &["a"],
        vec![],
    );
    let q = Query {
        mode: Mode::Monic,
        require: Require::All,
        seed: BTreeMap::from([(s("ka"), vconst(Const::key("A", "a0")))]),
    };
    match expand(&t, &rows, &q, Selection::ForEach) {
        Err(DpoRefusal::Dangling { stage, target, .. }) => {
            assert_eq!(stage, DpoStage::Closure);
            assert_eq!(target, rid("B", "b0"));
        }
        other => panic!("{other:?}"),
    }
    // a context row reached by closure (c0 -> a0) that points at a deleted row
    let t = template_of(
        &[("kc", ksort("C")), ("ka", ksort("A")), ("kb", ksort("B"))],
        &[
            ("c", atom("C", var("kc"), &[("a", var("ka"))])),
            ("a", atom("A", var("ka"), &[("b", var("kb"))])),
            ("b", atom("B", var("kb"), &[])),
        ],
        &["c"],
        vec![],
    );
    let q = query(Mode::Monic, Require::Unique);
    assert!(matches!(
        expand(&t, &rows, &q, Selection::Unique),
        Err(DpoRefusal::Dangling { .. })
    ));
    // deleting the whole chain is fine, and the victim is in no interface/right
    let t = template_of(
        &[("kc", ksort("C")), ("ka", ksort("A")), ("kb", ksort("B"))],
        &[
            ("c", atom("C", var("kc"), &[("a", var("ka"))])),
            ("a", atom("A", var("ka"), &[("b", var("kb"))])),
            ("b", atom("B", var("kb"), &[])),
        ],
        &[],
        vec![],
    );
    let out = expand(&t, &rows, &q, Selection::Unique);
    // a1 still points at b0 outside the match: complement dangling
    assert!(matches!(
        out,
        Err(DpoRefusal::Dangling {
            stage: DpoStage::Complement,
            ..
        })
    ));
    // closure of a deleted row's targets stays preserved on both sides
    let t = template_of(
        &[("ka", ksort("A")), ("kb", ksort("B"))],
        &[("a", atom("A", var("ka"), &[("b", var("kb"))]))],
        &[],
        vec![],
    );
    let mut r = base_rows();
    r.remove(&rid("C", "c0"));
    r.remove(&rid("A", "a1"));
    let out = expand(&t, &r, &q, Selection::Unique).unwrap();
    assert_eq!(
        out[0]
            .interface
            .iter()
            .map(|x| x.id.clone())
            .collect::<Vec<_>>(),
        vec![rid("B", "b0")]
    );
    assert_eq!(out[0].left.len(), 2);
    assert_eq!(out[0].right.len(), 1);
}

#[test]
fn complement_rejects_dangling_before_glue() {
    let schema = schema();
    let rows = base_rows();
    let row = |r: &str, k: &str, f: &[(&str, &str)]| Row {
        id: rid(r, k),
        fields: fields(f),
    };
    // delete b1? nothing points at it -> fine. delete b0 -> a0, a1 dangle.
    let b0 = row("B", "b0", &[("n", "1"), ("s", "x")]);
    // The rule also adds a row with a bad Int, which would fail at glue; the
    // dangling complement must be reported first.
    let bad_add = row("R", "r9", &[("n", "not-an-int")]);
    let rule = Rule2 {
        left: vec![b0.clone()],
        interface: vec![],
        right: vec![],
    };
    match apply_rule2(&schema, &rows, &rule) {
        Err(DpoRefusal::Dangling { stage, target, .. }) => {
            assert_eq!(stage, DpoStage::Complement);
            assert_eq!(target, rid("B", "b0"));
        }
        other => panic!("{other:?}"),
    }
    // The bad addition is invalid as a fragment, so make it a well-typed
    // addition that only a (non-existent) repair could justify: the complement
    // check does not depend on R at all.
    let ok_add = row("R", "r9", &[("n", "5")]);
    let rule2 = Rule2 {
        left: vec![b0.clone()],
        interface: vec![],
        right: vec![ok_add],
    };
    assert!(matches!(
        apply_rule2(&schema, &rows, &rule2),
        Err(DpoRefusal::Dangling {
            stage: DpoStage::Complement,
            ..
        })
    ));
    let rule3 = Rule2 {
        left: vec![b0],
        interface: vec![],
        right: vec![bad_add],
    };
    assert!(matches!(
        apply_rule2(&schema, &rows, &rule3),
        Err(DpoRefusal::Invalid {
            stage: DpoStage::Fragment,
            ..
        })
    ));
    // Deleting an unreferenced row glues fine.
    let rule4 = Rule2 {
        left: vec![row("B", "b1", &[("n", "2"), ("s", "y")])],
        interface: vec![],
        right: vec![row("R", "r9", &[("n", "5")])],
    };
    let out = apply_rule2(&schema, &rows, &rule4).unwrap();
    assert!(out.contains_key(&rid("R", "r9")) && !out.contains_key(&rid("B", "b1")));
}

#[test]
fn update_leaves_attribute_out_of_interface() {
    let c = cat();
    let t = Template {
        left: Pattern {
            vars: BTreeMap::from([(s("kb"), ksort("B"))]),
            rows: BTreeMap::from([(s("b"), atom("B", var("kb"), &[]))]),
            tests: BTreeSet::new(),
        },
        keep: BTreeSet::from([s("b")]),
        set_attrs: BTreeMap::from([(
            s("b"),
            BTreeMap::from([(s("n"), Term::Const(Const::int(42)))]),
        )]),
        add: BTreeMap::new(),
        preserved_alias_groups: vec![],
    };
    let ct = match check_template(&c, t.clone(), &mut meter()).unwrap() {
        Run::Finished(x) => x,
        _ => panic!(),
    };
    let rows = base_rows();
    let q = Query {
        mode: Mode::Monic,
        require: Require::Unique,
        seed: BTreeMap::from([(s("kb"), vconst(Const::key("B", "b1")))]),
    };
    let out = expand(&ct, &rows, &q, Selection::Unique).unwrap();
    assert_eq!(out[0].interface[0].fields, fields(&[("s", "y")]));
    assert_eq!(out[0].right[0].fields["n"], "42");
    assert_eq!(out[0].left[0].fields["n"], "2");
    let res = apply_rule2(&schema(), &rows, &out[0]).unwrap();
    assert_eq!(res[&rid("B", "b1")]["n"], "42");
    // updating an arrow, a deleted label, or with an ill-sorted term is refused
    let mut bad = t.clone();
    bad.set_attrs = BTreeMap::from([(
        s("b"),
        BTreeMap::from([(s("n"), Term::Const(Const::str("x")))]),
    )]);
    assert!(check_template(&c, bad, &mut meter()).is_err());
    let mut bad = t;
    bad.keep.clear();
    assert!(check_template(&c, bad, &mut meter()).is_err());
}

#[test]
fn instantiate_refuses_forged_or_incompatible_proposals() {
    let rows = base_rows();
    let ct = template_of(
        &[("kb", ksort("B"))],
        &[("b", atom("B", var("kb"), &[]))],
        &["b"],
        vec![],
    );
    let inst = Instance::from_rows(&cat(), &rows).unwrap();
    let all = query(Mode::Monic, Require::All);
    let found = find(&inst, ct.left(), &all, Engine::Scan, &mut meter()).unwrap();
    // Unique over an All query
    assert!(matches!(
        instantiate_detailed(
            &scoped(),
            &rows,
            &ct,
            &all,
            &Selection::Unique,
            &found,
            &mut meter()
        ),
        Err(DpoRefusal::SelectionMismatch(_))
    ));
    // a forged list that drops a member
    let Run::Finished(Matches::Exhaustive(list)) = found.result.clone() else {
        panic!()
    };
    let forged = MatchResult {
        result: Run::Finished(Matches::Exhaustive(list[..1].to_vec())),
        deps: found.deps.clone(),
    };
    assert!(matches!(
        instantiate_detailed(
            &scoped(),
            &rows,
            &ct,
            &all,
            &Selection::ForEach,
            &forged,
            &mut meter()
        ),
        Err(DpoRefusal::SelectionMismatch(_))
    ));
    // unknown explicit id
    assert!(matches!(
        instantiate_detailed(
            &scoped(),
            &rows,
            &ct,
            &all,
            &Selection::Explicit(dg(9)),
            &found,
            &mut meter()
        ),
        Err(DpoRefusal::SelectionMismatch(_))
    ));
    // unfinished proposal cannot authorize
    let unfinished = MatchResult {
        result: Run::Unfinished(Stop {
            limit: Limit::Work,
            checkpoint: None,
            outstanding: vec![],
            contradicted: vec![],
            found: vec![],
            unsearched: vec![],
        }),
        deps: found.deps.clone(),
    };
    assert!(matches!(
        instantiate_detailed(
            &scoped(),
            &rows,
            &ct,
            &all,
            &Selection::ForEach,
            &unfinished,
            &mut meter()
        ),
        Ok(Run::Unfinished(st)) if st.limit == Limit::Work
    ));
    // the contract-shaped entry point maps refusals to Refusal
    assert!(instantiate(
        &scoped(),
        &rows,
        &ct,
        &all,
        &Selection::Unique,
        &found,
        &mut meter()
    )
    .is_err());
}

// ---------------------------------------------------------------------------
// Independence (A-1)
// ---------------------------------------------------------------------------

fn r_row(k: &str, n: &str) -> Row {
    Row {
        id: rid("R", k),
        fields: fields(&[("n", n)]),
    }
}

#[test]
fn sequential_swap_rejects_reuse_of_freed_key() {
    let mut rows = base_rows();
    rows.insert(rid("R", "k"), fields(&[("n", "1")]));
    let sc = schema();
    let delete_k = Rule2 {
        left: vec![r_row("k", "1")],
        interface: vec![],
        right: vec![],
    };
    let insert_k = Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![r_row("k", "9")],
    };
    // delete then reinsert: sequentially valid, but the swap reuses a freed key
    match independent_rows(&sc, &rows, &delete_k, &insert_k, OrderMode::Sequential) {
        Indep::Conflict { reason, rows } => {
            assert_eq!(reason, "freed_key_reuse");
            assert!(rows.contains(&rid("R", "k")));
        }
        o => panic!("{o:?}"),
    }
    // reinsert then delete does not even apply in the given order
    assert!(matches!(
        independent_rows(&sc, &rows, &insert_k, &delete_k, OrderMode::Sequential),
        Indep::Conflict { .. }
    ));
    for mode in [OrderMode::Parallel, OrderMode::Sequential] {
        assert!(matches!(
            independent_rows(&sc, &rows, &delete_k, &insert_k, mode),
            Indep::Conflict { .. }
        ));
    }
    // a rule that needs the key present is also not independent of its deletion
    let update_k = Rule2 {
        left: vec![r_row("k", "1")],
        interface: vec![Row {
            id: rid("R", "k"),
            fields: BTreeMap::new(),
        }],
        right: vec![r_row("k", "5")],
    };
    assert!(matches!(
        independent_rows(&sc, &rows, &delete_k, &update_k, OrderMode::Sequential),
        Indep::Conflict { .. }
    ));
    // genuinely disjoint rules are confirmed in both modes
    let add_other = Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![r_row("other", "3")],
    };
    for mode in [OrderMode::Parallel, OrderMode::Sequential] {
        assert_eq!(
            independent_rows(&sc, &rows, &delete_k, &add_other, mode),
            Indep::Confirmed
        );
    }
    // two writers of the same key conflict
    let add_other_2 = Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![r_row("other", "4")],
    };
    assert!(matches!(
        independent_rows(&sc, &rows, &add_other, &add_other_2, OrderMode::Sequential),
        Indep::Conflict { .. }
    ));
    // through the store entry point, with the meter charged
    let store = PinnedStore::in_memory(cat(), vec![(pin(3), rows.clone())]);
    let r = independent(
        &store,
        pin(3),
        &delete_k,
        &insert_k,
        OrderMode::Sequential,
        &mut meter(),
    )
    .unwrap();
    assert!(matches!(r, Run::Finished(Indep::Conflict { .. })));
    let mut l = big();
    l.work = 1;
    let r = independent(
        &store,
        pin(3),
        &delete_k,
        &insert_k,
        OrderMode::Sequential,
        &mut Meter::new(l),
    )
    .unwrap();
    assert!(matches!(r, Run::Unfinished(_)));
    assert!(independent(
        &store,
        pin(99),
        &delete_k,
        &insert_k,
        OrderMode::Sequential,
        &mut meter()
    )
    .is_err());
}

#[test]
fn scan_at_verifies_schema_and_rows() {
    let store = PinnedStore::in_memory(cat(), vec![(pin(3), base_rows())]);
    let mut ids = scoped().ids;
    ids.schema = cat().digest();
    let v = scan_at(&store, pin(3), &ids, &mut meter()).unwrap();
    let Run::Finished(vi) = v else { panic!() };
    assert_eq!(vi.instance().len(), 5);
    ids.schema = dg(0);
    assert!(scan_at(&store, pin(3), &ids, &mut meter()).is_err());
    ids.schema = cat().digest();
    let mut l = big();
    l.rows = 1;
    assert!(matches!(
        scan_at(&store, pin(3), &ids, &mut Meter::new(l)).unwrap(),
        Run::Unfinished(_)
    ));
}

#[test]
fn match_dependencies_bind_request_and_revision_and_leave_unpinned_reads_incomplete() {
    let store = PinnedStore::in_memory(cat(), vec![(pin(3), base_rows()), (pin(4), base_rows())]);
    let pattern = checked(Pattern {
        vars: BTreeMap::from([(s("k"), ksort("B"))]),
        rows: BTreeMap::from([(s("row"), atom("B", var("k"), &[]))]),
        tests: BTreeSet::new(),
    });
    let pinned = |seq| {
        let Run::Finished(v) = scan_at(&store, pin(seq), &scoped().ids, &mut meter()).unwrap()
        else {
            panic!()
        };
        v
    };
    let v = pinned(3);
    let mut q = query(Mode::Monic, Require::All);
    let search = |i: &Instance, q: &Query| {
        find(i, &pattern, q, Engine::Indexed, &mut meter())
            .unwrap()
            .deps
    };
    let deps = search(v.instance(), &q);
    assert!(deps.complete);
    assert_eq!(
        deps.loci,
        vec![Locus {
            side: ReadSide::Source,
            at: Point::Published(pin(3))
        }]
    );
    assert_eq!(deps.scans[0].locus, deps.loci[0]);
    assert_eq!(deps.scans[0].mode, ReadMode::Positive);
    assert_eq!(
        deps,
        find(v.instance(), &pattern, &q, Engine::Scan, &mut meter())
            .unwrap()
            .deps
    );
    assert_ne!(deps.subject, search(pinned(4).instance(), &q).subject);
    q.seed.insert(s("k"), vconst(Const::key("B", "missing")));
    let absent = search(v.instance(), &q);
    assert_ne!(deps.subject, absent.subject);
    assert_eq!(absent.scans[0].mode, ReadMode::Negative);
    let symbolic = search(&ground(), &q);
    assert!(!symbolic.complete && symbolic.loci.is_empty() && !symbolic.gaps.is_empty());
    let partial = find(
        v.instance(),
        &pattern,
        &q,
        Engine::Scan,
        &mut Meter::new(MeterLimits { work: 0, ..big() }),
    )
    .unwrap();
    assert!(matches!(partial.result, Run::Unfinished(_)));
    assert!(!partial.deps.complete && !partial.deps.gaps.is_empty());
}

#[test]
fn scan_refusal_is_a_closed_record_with_explicit_options() {
    let store = PinnedStore::in_memory(cat(), vec![(pin(3), base_rows())]);
    let mut ids = scoped().ids;
    ids.schema = dg(0);
    let refusal = scan_at(&store, pin(3), &ids, &mut meter()).unwrap_err();
    assert_eq!(refusal.kind, FailureKind::Invalid);
    assert!(!refusal.detail.is_empty());
    let bytes = canonical_json(&refusal).unwrap();
    assert_eq!(
        decode_canonical::<Refusal>(&bytes, &WireLimits::V1).unwrap(),
        *refusal
    );
    assert!(decode_admit::<Refusal>(b"{}", &WireLimits::V1).is_err());
    let wire = serde_json::to_value(&refusal).unwrap();
    for field in ["site", "gate", "evidence"] {
        let mut bad = wire.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(decode_admit::<Refusal>(&canonical_json(&bad).unwrap(), &WireLimits::V1).is_err());
    }
}

#[test]
fn review2_match_seed_sort_and_empty_frontier() {
    let p = checked(Pattern {
        vars: BTreeMap::from([(s("k"), ksort("B"))]),
        rows: BTreeMap::from([(s("row"), atom("B", var("k"), &[]))]),
        tests: BTreeSet::new(),
    });
    let i = ground();
    for e in [Engine::Scan, Engine::Indexed] {
        let mut q = query(Mode::Monic, Require::All);
        q.seed.insert(s("k"), vconst(Const::key("A", "a0")));
        assert!(find(&i, &p, &q, e, &mut meter()).is_err());
        q.seed.insert(s("k"), vconst(Const::key("B", "absent")));
        assert!(matches!(
            finished(run_find(&i, &p, &q, e, &mut meter())),
            Matches::NoMatch
        ));
        let res = run_find(
            &i,
            &p,
            &q,
            e,
            &mut Meter::new(MeterLimits { work: 0, ..big() }),
        );
        assert!(
            matches!(res,Run::Unfinished(ref stop) if !stop.unsearched.is_empty()),
            "{res:?}"
        );
    }
}

#[test]
fn instantiate_refusal_names_its_kind_and_exactly_the_implicated_rows() {
    let refused = |ct: &CheckedTemplate, rows: &Rows, q: &Query| {
        let inst = Instance::from_rows(&cat(), rows).unwrap();
        let found = find(&inst, ct.left(), q, Engine::Indexed, &mut meter()).unwrap();
        brix_kb::world::categorical::template::instantiate(
            &scoped(),
            rows,
            ct,
            q,
            &Selection::Unique,
            &found,
            &mut meter(),
        )
        .unwrap_err()
    };
    let at_b1 = Query {
        mode: Mode::Monic,
        require: Require::Unique,
        seed: BTreeMap::from([(s("kb"), vconst(Const::key("B", "b1")))]),
    };

    // Deleting b0 would leave a row pointing at nothing.
    let delete = template_of(
        &[("kb", ksort("B"))],
        &[("b", atom("B", var("kb"), &[]))],
        &[],
        vec![],
    );
    let at_b0 = Query {
        seed: BTreeMap::from([(s("kb"), vconst(Const::key("B", "b0")))]),
        ..at_b1.clone()
    };
    let mut rows = base_rows();
    rows.remove(&rid("A", "a1"));
    let refusal = refused(&delete, &rows, &at_b0);
    assert_eq!(serde_json::to_value(refusal.kind).unwrap(), "structural");
    assert_eq!(
        refusal.rows,
        BTreeSet::from([rid("A", "a0"), rid("B", "b0")])
    );

    // Adding a row under a key that is already taken.
    let add = match check_template(
        &cat(),
        Template {
            left: Pattern {
                vars: BTreeMap::from([(s("kb"), ksort("B"))]),
                rows: BTreeMap::from([(s("b"), atom("B", var("kb"), &[]))]),
                tests: BTreeSet::new(),
            },
            keep: BTreeSet::from([s("b")]),
            set_attrs: BTreeMap::new(),
            add: BTreeMap::from([(
                s("r"),
                NewRow {
                    relation: s("R"),
                    key: KeyExpr::Fresh { slot: s("sl") },
                    fields: BTreeMap::from([(s("n"), Term::Const(Const::int(1)))]),
                },
            )]),
            preserved_alias_groups: vec![],
        },
        &mut meter(),
    )
    .unwrap()
    {
        Run::Finished(t) => t,
        _ => panic!(),
    };
    let mut rows = base_rows();
    let taken = expand(&add, &rows, &at_b1, Selection::Unique).unwrap()[0]
        .right
        .iter()
        .find(|r| r.id.relation == "R")
        .unwrap()
        .id
        .clone();
    rows.insert(taken.clone(), fields(&[("n", "2")]));
    let refusal = refused(&add, &rows, &at_b1);
    assert_eq!(serde_json::to_value(refusal.kind).unwrap(), "key_conflict");
    assert_eq!(refusal.rows, BTreeSet::from([taken]));
}
