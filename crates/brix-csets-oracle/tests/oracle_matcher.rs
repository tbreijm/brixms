//! Oracle matcher tests: Cartesian enumeration with empty and non-monic
//! patterns, null semantics and the outcome classes.

mod common;

use brix_csets_oracle::matcher::{all_matches, find, find_checked, FindOutcome, Inst};
use brix_csets_oracle::model::*;
use common::*;

fn keys(m: &Match, label: &str) -> String {
    match &m.rows[label].key {
        Value::Const(c) => c.text.clone(),
        Value::Null(_) => "null".to_owned(),
    }
}

fn two_r() -> Inst {
    inst(vec![
        row("R", "z", &[("n", iv(2))]),
        row("R", "aa", &[("n", iv(10))]),
    ])
}

#[test]
fn oracle_cartesian_empty_and_nonmonic() {
    // Empty conjunction: exactly one empty match, whatever the instance.
    let empty = pat(&[], &[], vec![]);
    for i in [inst(vec![]), two_r()] {
        let all = all_matches(&i, &empty, &query(Mode::Arbitrary, Require::All)).unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].rows.is_empty() && all[0].bindings.is_empty());
        assert_eq!(
            find(&i, &empty, &query(Mode::Monic, Require::Unique)).unwrap(),
            Matches::Exhaustive(all.clone())
        );
        assert_eq!(
            find(&i, &empty, &query(Mode::Arbitrary, Require::Absent)).unwrap(),
            Matches::Witness(all[0].clone())
        );
        assert_eq!(
            find(&i, &empty, &query(Mode::Arbitrary, Require::Exists)).unwrap(),
            Matches::Witness(all[0].clone())
        );
    }
    // A nonempty pattern over an instance with no row of the relation: no match.
    let one = pat(
        &[("k", ksort("R"))],
        &[("a", atom("R", var("k"), &[]))],
        vec![],
    );
    for require in [
        Require::Exists,
        Require::Absent,
        Require::Unique,
        Require::All,
    ] {
        assert_eq!(
            find(&inst(vec![]), &one, &query(Mode::Arbitrary, require)).unwrap(),
            Matches::NoMatch
        );
    }
    // Non-monic: two labels over one relation. Arbitrary admits both labels
    // on the same row (n*n tuples), Monic only the n*(n-1) injective ones.
    let two = pat(
        &[("x", ksort("R")), ("y", ksort("R"))],
        &[
            ("a", atom("R", var("x"), &[])),
            ("b", atom("R", var("y"), &[])),
        ],
        vec![],
    );
    let i = inst(vec![
        row("R", "k1", &[("n", iv(1))]),
        row("R", "k2", &[("n", iv(1))]),
        row("R", "k3", &[("n", iv(1))]),
    ]);
    let arb = all_matches(&i, &two, &query(Mode::Arbitrary, Require::All)).unwrap();
    let mon = all_matches(&i, &two, &query(Mode::Monic, Require::All)).unwrap();
    assert_eq!(arb.len(), 9);
    assert_eq!(mon.len(), 6);
    assert!(arb.iter().any(|m| keys(m, "a") == keys(m, "b")));
    assert!(mon.iter().all(|m| keys(m, "a") != keys(m, "b")));
    // Sorted ascending in F1 order, no duplicates.
    for w in arb.windows(2) {
        assert_eq!(cmp_match(&w[0], &w[1]), std::cmp::Ordering::Less);
    }
    // One row only: Arbitrary has the diagonal match, Monic has none.
    let single = inst(vec![row("R", "k1", &[("n", iv(1))])]);
    assert_eq!(
        all_matches(&single, &two, &query(Mode::Arbitrary, Require::All))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        find(&single, &two, &query(Mode::Monic, Require::Exists)).unwrap(),
        Matches::NoMatch
    );
    // Same variable on both rows: forced equal keys; monic then excludes all.
    let same = pat(
        &[("x", ksort("R"))],
        &[
            ("a", atom("R", var("x"), &[])),
            ("b", atom("R", var("x"), &[])),
        ],
        vec![],
    );
    assert_eq!(
        all_matches(&i, &same, &query(Mode::Arbitrary, Require::All))
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        all_matches(&i, &same, &query(Mode::Monic, Require::All))
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn outcome_classes_and_literal_order() {
    let p = pat(
        &[("k", ksort("R")), ("v", isort())],
        &[("a", atom("R", var("k"), &[("n", var("v"))]))],
        vec![],
    );
    let i = two_r();
    // z and aa: least aa; ambiguity (aa, z); All [aa, z].
    let m = |k: &str, n: i64| Match {
        rows: [(s("a"), rk("R", k))].into_iter().collect(),
        bindings: [(s("k"), kv("R", k)), (s("v"), iv(n))]
            .into_iter()
            .collect(),
    };
    let (aa, z) = (m("aa", 10), m("z", 2));
    assert_eq!(
        find(&i, &p, &query(Mode::Monic, Require::Exists)).unwrap(),
        Matches::Witness(aa.clone())
    );
    assert_eq!(
        find(&i, &p, &query(Mode::Monic, Require::Absent)).unwrap(),
        Matches::Witness(aa.clone())
    );
    assert_eq!(
        find(&i, &p, &query(Mode::Monic, Require::Unique)).unwrap(),
        Matches::Ambiguous {
            first: aa.clone(),
            second: z.clone()
        }
    );
    assert_eq!(
        find(&i, &p, &query(Mode::Monic, Require::All)).unwrap(),
        Matches::Exhaustive(vec![aa.clone(), z.clone()])
    );
    // A unique singleton is Exhaustive of one.
    let mut q = query(Mode::Monic, Require::Unique);
    q.seed.insert(s("k"), kv("R", "z"));
    assert_eq!(find(&i, &p, &q).unwrap(), Matches::Exhaustive(vec![z]));
    // A wrong-sort or unknown seed is an input error, not a search outcome.
    let mut bad = query(Mode::Monic, Require::All);
    bad.seed.insert(s("v"), sv("2"));
    assert_eq!(find(&i, &p, &bad).unwrap_err().path, "$.query.seed.v");
    let mut unknown = query(Mode::Monic, Require::All);
    unknown.seed.insert(s("nope"), iv(1));
    assert!(find(&i, &p, &unknown).is_err());
}

#[test]
fn test_semantics_with_labelled_nulls() {
    // Rows with a constant, a null and an equal null.
    let n1 = nullv(isort(), 1);
    let n2 = nullv(isort(), 2);
    let i = inst(vec![
        row("R", "c", &[("n", iv(5))]),
        row("R", "d", &[("n", iv(6))]),
        row("R", "n1", &[("n", n1.clone())]),
        row("R", "n1b", &[("n", n1.clone())]),
        row("R", "n2", &[("n", n2)]),
    ]);
    let count = |tests: Vec<Test>| {
        let p = pat(
            &[("x", ksort("R")), ("v", isort())],
            &[("a", atom("R", var("x"), &[("n", var("v"))]))],
            tests,
        );
        match find_checked(&i, &p, &query(Mode::Arbitrary, Require::All)).unwrap() {
            FindOutcome::Undecided(matches)
            | FindOutcome::Certified(Matches::Exhaustive(matches)) => matches.len(),
            FindOutcome::Certified(Matches::NoMatch) => 0,
            other => panic!("unexpected outcome: {other:?}"),
        }
    };
    assert_eq!(count(vec![]), 5);
    // Eq is identity: only the constant 5 (one row); and nulls by identity.
    assert_eq!(count(vec![Test::Eq(var("v"), Term::Const(ic(5)))]), 1);
    // Ne: true only for two distinct constants: null rows never pass.
    assert_eq!(count(vec![Test::Ne(var("v"), Term::Const(ic(5)))]), 1);
    // Lt/Le: constants only.
    assert_eq!(count(vec![Test::Lt(var("v"), Term::Const(ic(6)))]), 1);
    assert_eq!(count(vec![Test::Le(var("v"), Term::Const(ic(6)))]), 2);
    assert_eq!(count(vec![Test::Lt(Term::Const(ic(2)), var("v"))]), 2);
    // In: constants only.
    assert_eq!(
        count(vec![Test::In(var("v"), vec![ic(5), ic(6), ic(7)])]),
        2
    );
    // Two variables over the same null: Eq identity holds, Ne does not.
    let p2 = pat(
        &[
            ("x", ksort("R")),
            ("y", ksort("R")),
            ("u", isort()),
            ("w", isort()),
        ],
        &[
            ("a", atom("R", var("x"), &[("n", var("u"))])),
            ("b", atom("R", var("y"), &[("n", var("w"))])),
        ],
        vec![Test::Eq(var("u"), var("w"))],
    );
    let eq = all_matches(&i, &p2, &query(Mode::Monic, Require::All)).unwrap();
    // monic pairs with equal values: (n1,n1b) and (n1b,n1) only.
    assert_eq!(eq.len(), 2);
}

#[test]
fn constants_in_atoms_and_missing_fields() {
    let i = inst(vec![
        row("R", "k", &[("n", iv(1))]),
        row("R", "j", &[("n", iv(2))]),
    ]);
    // A constant key selects one row; a constant field filters.
    let p = pat(
        &[],
        &[(
            "a",
            atom("R", Term::Const(kc("R", "k")), &[("n", Term::Const(ic(1)))]),
        )],
        vec![],
    );
    assert_eq!(
        match find_checked(&i, &p, &query(Mode::Arbitrary, Require::All)).unwrap() {
            FindOutcome::Undecided(matches)
            | FindOutcome::Certified(Matches::Exhaustive(matches)) => matches.len(),
            FindOutcome::Certified(Matches::NoMatch) => 0,
            other => panic!("unexpected outcome: {other:?}"),
        },
        1
    );
    let p = pat(
        &[],
        &[(
            "a",
            atom("R", Term::Const(kc("R", "k")), &[("n", Term::Const(ic(2)))]),
        )],
        vec![],
    );
    assert_eq!(
        match find_checked(&i, &p, &query(Mode::Arbitrary, Require::All)).unwrap() {
            FindOutcome::Undecided(matches)
            | FindOutcome::Certified(Matches::Exhaustive(matches)) => matches.len(),
            FindOutcome::Certified(Matches::NoMatch) => 0,
            other => panic!("unexpected outcome: {other:?}"),
        },
        0
    );
    // A field the row does not carry never matches.
    let p = pat(
        &[("v", isort())],
        &[("a", atom("R", var("x"), &[("zzz", var("v"))]))],
        vec![],
    );
    assert!(all_matches(&i, &p, &query(Mode::Arbitrary, Require::All))
        .unwrap()
        .is_empty());
}
