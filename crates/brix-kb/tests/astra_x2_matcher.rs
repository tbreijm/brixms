//! Conformance cases for symbolic, ground and interrupted F1 searches.
use std::collections::{BTreeMap, BTreeSet};

use brix_canon::Digest;
use brix_kb::world::categorical::{find_ordered, verify_match, JoinOrder};
use brix_kb::world::transition_contract::*;
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Schema};

fn limits() -> MeterLimits {
    MeterLimits {
        work: 100_000,
        bytes: 1_000_000,
        matches: 1_000,
        attempts: 1_000,
        depth: 100,
        rows: 1_000,
        ..MeterLimits::default()
    }
}

fn catalogue(names: &[&str]) -> Catalogue {
    let rel = Relation {
        key_field: "id".into(),
        attributes: BTreeMap::from([("n".into(), AttrType::Int)]),
        arrows: BTreeMap::new(),
    };
    Catalogue::new(Schema {
        relations: names.iter().map(|r| (r.to_string(), rel.clone())).collect(),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    })
    .unwrap()
}

fn key_sort(r: &str) -> Sort {
    Sort::Key { relation: r.into() }
}

fn pattern(r: &str) -> Pattern {
    Pattern {
        rows: BTreeMap::from([(
            "row".into(),
            Atom {
                relation: r.into(),
                key: Term::Var("k".into()),
                fields: BTreeMap::from([("n".into(), Term::Var("n".into()))]),
            },
        )]),
        vars: BTreeMap::from([
            ("k".into(), key_sort(r)),
            ("n".into(), Sort::Attr { ty: Attr::Int }),
        ]),
        tests: BTreeSet::new(),
    }
}

fn finished<T: std::fmt::Debug>(r: Run<T>) -> T {
    match r {
        Run::Finished(x) => x,
        other => panic!("expected completion, got {other:?}"),
    }
}

fn checked(c: &Catalogue, p: Pattern) -> CheckedPattern {
    finished(check_pattern(c, p, &mut Meter::new(limits())).unwrap())
}

fn row(r: &str, k: Value, n: Value) -> SymRow {
    SymRow {
        id: RowKey {
            relation: r.into(),
            key: k,
        },
        fields: BTreeMap::from([("n".into(), n)]),
    }
}

fn ground_row(r: &str, k: &str, n: i64) -> SymRow {
    row(
        r,
        Value::Const(Const::key(r, k)),
        Value::Const(Const::int(n)),
    )
}

fn query(require: Require) -> Query {
    Query {
        mode: Mode::Arbitrary,
        require,
        seed: BTreeMap::new(),
    }
}

fn null(sort: Sort, tail: u8) -> Value {
    let mut birth = [0; 32];
    birth[31] = tail;
    Value::Null(Null {
        sort,
        birth: Digest::from_bytes(birth),
    })
}

#[test]
fn reflexive_integer_order_cannot_certify_absence_in_a_symbolic_row() {
    // Every ground replacement of this one null makes n <= n true, including
    // both i64 endpoints. A matcher may refuse the unsupported symbolic test.
    let c = catalogue(&["R"]);
    let mut body = pattern("R");
    body.tests.insert(Test::Le {
        a: Term::Var("n".into()),
        b: Term::Var("n".into()),
    });
    let Run::Finished(p) = check_pattern(&c, body, &mut Meter::new(limits())).unwrap() else {
        panic!("one-row pattern admission ran out of budget")
    };
    let q = query(Require::Absent);
    let mut certified = Vec::new();
    for engine in [Engine::Scan, Engine::Indexed] {
        for n in [i64::MIN, 0, i64::MAX] {
            let i = Instance::new(&c, vec![ground_row("R", "r", n)]).unwrap();
            assert!(matches!(
                find(&i, &p, &q, engine, &mut Meter::new(limits()))
                    .unwrap()
                    .result,
                Run::Finished(Matches::Witness(_))
            ));
        }
        let i = Instance::new(
            &c,
            vec![row(
                "R",
                Value::Const(Const::key("R", "r")),
                null(Sort::Attr { ty: Attr::Int }, 1),
            )],
        )
        .unwrap();
        let result = find(&i, &p, &q, engine, &mut Meter::new(limits()));
        if matches!(
            result,
            Ok(MatchResult {
                result: Run::Finished(Matches::NoMatch),
                ..
            })
        ) {
            certified.push(engine);
        }
    }
    assert!(
        certified.is_empty(),
        "engines reporting Finished(NoMatch) on n <= n: {certified:?}"
    );
}

#[test]
fn stopped_match_enumeration_names_the_unsearched_scope() {
    let c = catalogue(&["R"]);
    let p = checked(&c, pattern("R"));
    let i = Instance::new(&c, vec![ground_row("R", "a", 0), ground_row("R", "b", 0)]).unwrap();
    let q = query(Require::All);
    for engine in [Engine::Scan, Engine::Indexed] {
        let Matches::Exhaustive(all) = finished(
            find(&i, &p, &q, engine, &mut Meter::new(limits()))
                .unwrap()
                .result,
        ) else {
            panic!("expected two matches")
        };
        assert_eq!(all.len(), 2);
        let r = find(
            &i,
            &p,
            &q,
            engine,
            &mut Meter::new(MeterLimits {
                matches: 1,
                ..limits()
            }),
        )
        .unwrap();
        let Run::Unfinished(stop) = r.result else {
            panic!("expected an interrupted enumeration")
        };
        assert_eq!(stop.limit, Limit::Matches);
        assert!(stop.found.iter().all(|m| all.contains(m)));
        assert!(
            !stop.unsearched.is_empty(),
            "found {} of {} matches; unsearched={:?}",
            stop.found.len(),
            all.len(),
            stop.unsearched
        );
    }
}

#[test]
fn find_charges_each_decided_predicate_before_reporting_completeness() {
    // All eight comparisons read the row's n and the seed's n is absent.
    // The true case must inspect all of them to emit an exhaustive match.
    let c = catalogue(&["R"]);
    let mut body = pattern("R");
    for bound in 1..=8 {
        body.tests.insert(Test::Lt {
            a: Term::Var("n".into()),
            b: Term::Const(Const::int(bound)),
        });
    }
    let p = checked(&c, body);
    let i = Instance::new(&c, vec![ground_row("R", "r", 0)]).unwrap();
    let mut m = Meter::new(MeterLimits {
        work: 3,
        ..limits()
    });
    let r = find(&i, &p, &query(Require::All), Engine::Scan, &mut m)
        .unwrap()
        .result;
    let observed = match &r {
        Run::Finished(Matches::Exhaustive(v)) => format!("Finished(Exhaustive({} match))", v.len()),
        other => format!("{other:?}"),
    };
    assert!(
        matches!(
            r,
            Run::Unfinished(Stop {
                limit: Limit::Work,
                ..
            })
        ),
        "eight data-dependent predicates, three work credits: {observed}; used={}",
        m.used().work
    );
}

#[test]
fn pattern_identity_encoding_spends_the_shared_byte_allowance() {
    let c = catalogue(&["R"]);
    let mut m = Meter::new(MeterLimits {
        bytes: 0,
        ..limits()
    });
    let outcome = check_pattern(&c, pattern("R"), &mut m).unwrap();
    assert!(
        matches!(
            outcome,
            Run::Unfinished(Stop {
                limit: Limit::Bytes,
                ..
            })
        ),
        "hashed nonempty pattern with zero byte allowance: finished={}, used.bytes={}",
        matches!(outcome, Run::Finished(_)),
        m.used().bytes
    );
}

#[test]
fn empty_and_one_atom_match_use_zero_and_one_assignment_levels() {
    let c = catalogue(&["R"]);
    let i = Instance::new(&c, vec![ground_row("R", "a", 0)]).unwrap();
    let q = query(Require::Exists);
    let mut missing = Vec::new();
    for (depth, body) in [
        (
            0,
            Pattern {
                vars: BTreeMap::new(),
                rows: BTreeMap::new(),
                tests: BTreeSet::new(),
            },
        ),
        (1, pattern("R")),
    ] {
        let p = checked(&c, body);
        let mut m = Meter::new(MeterLimits { depth, ..limits() });
        let result = find(&i, &p, &q, Engine::Scan, &mut m).unwrap().result;
        if !matches!(result, Run::Finished(Matches::Witness(_))) {
            missing.push((depth, result));
        }
    }
    assert!(
        missing.is_empty(),
        "assignment-depth budgets failed: {missing:?}"
    );
}

#[test]
fn dropping_a_verified_scan_releases_its_live_row_allowance() {
    let c = catalogue(&["R"]);
    let digest = |b| Digest::from_bytes([b; 32]);
    let pin = Pin {
        manifest_digest: digest(1),
        revision_seq: 2,
        revision_digest: digest(3),
    };
    let ids = WorldIds {
        schema: c.digest(),
        policy: digest(4),
        program: digest(5),
        profile: digest(6),
    };
    let rows = Rows::from([(
        RowId {
            relation: "R".into(),
            key: "a".into(),
        },
        BTreeMap::from([("n".into(), "1".into())]),
    )]);
    let store = PinnedStore::in_memory(c, vec![(pin, rows)]);
    let mut m = Meter::new(MeterLimits {
        rows: 8,
        ..limits()
    });
    // The store and meter are identical in all iterations. Only the cumulative
    // budget dims can grow without bound; the result of each scan is dropped.
    for pass in 1..=16 {
        let result = scan_at(&store, pin, &ids, &mut m).unwrap();
        assert!(matches!(result, Run::Finished(_)),
            "sequential scan {pass} stopped with {:?}; previous instances dropped; rows high-water={}",
            match result { Run::Unfinished(ref stop) => Some(stop.limit), _ => None }, m.used().rows);
        drop(result);
    }
}

#[test]
fn public_match_verification_agrees_with_find_on_catalogue_identity() {
    let left_catalogue = catalogue(&["R"]);
    let right_catalogue = catalogue(&["R", "Extra"]);
    assert_ne!(left_catalogue.digest(), right_catalogue.digest());
    let p = checked(&left_catalogue, pattern("R"));
    let rows = vec![ground_row("R", "a", 1)];
    let left = Instance::new(&left_catalogue, rows.clone()).unwrap();
    let right = Instance::new(&right_catalogue, rows).unwrap();
    let q = query(Require::Exists);
    let Matches::Witness(w) = finished(
        find(&left, &p, &q, Engine::Scan, &mut Meter::new(limits()))
            .unwrap()
            .result,
    ) else {
        panic!("expected one witness")
    };
    verify_match(&left, &p, &q, &w).unwrap();
    assert_eq!(
        find(&right, &p, &q, Engine::Scan, &mut Meter::new(limits()))
            .unwrap_err()
            .path,
        "$.pattern"
    );
    let result = verify_match(&right, &p, &q, &w);
    assert!(
        result.is_err(),
        "catalogue mismatch: find rejected $.pattern; verify_match returned {result:?}"
    );
}

#[test]
fn empty_negative_search_records_its_extent_or_an_explicit_dependency_gap() {
    let c = catalogue(&["R"]);
    let p = checked(&c, pattern("R"));
    let i = Instance::new(&c, vec![]).unwrap();
    let r = find(
        &i,
        &p,
        &query(Require::Absent),
        Engine::Indexed,
        &mut Meter::new(limits()),
    )
    .unwrap();
    assert_eq!(r.result, Run::Finished(Matches::NoMatch));
    let deps = serde_json::to_value(&r.deps).unwrap();
    let negative_r = deps["scans"].as_array().is_some_and(|scans| {
        scans.iter().any(|s| {
            s["mode"] == "negative"
                && s["extent"]["kind"] == "all"
                && s["extent"]["relation"] == "R"
        })
    });
    let incomplete =
        deps["complete"] == false && deps["gaps"].as_array().is_some_and(|g| !g.is_empty());
    assert!(
        negative_r || incomplete,
        "NoMatch for R has neither its negative extent nor an explicit gap: {deps}"
    );
}

#[test]
fn least_two_witnesses_survive_row_order_join_order_and_sufficient_budget_variation() {
    let c = catalogue(&["R"]);
    let mut body = pattern("R");
    // Omit both n fields: omission must not invent a shared variable or show
    // up in the public binding. Monic requires distinct row keys only.
    body.rows.get_mut("row").unwrap().fields.clear();
    body.vars.remove("n");
    body.rows.insert(
        "z".into(),
        Atom {
            relation: "R".into(),
            key: Term::Var("j".into()),
            fields: BTreeMap::new(),
        },
    );
    body.vars.insert("j".into(), key_sort("R"));
    let p = checked(&c, body);
    let q = Query {
        mode: Mode::Monic,
        ..query(Require::Unique)
    };
    let ks = [
        Value::Const(Const::key("R", "aa")),
        Value::Const(Const::key("R", "z")),
        null(key_sort("R"), 0),
        null(key_sort("R"), 1),
    ];
    let permutations: [[usize; 4]; 3] = [[3, 1, 0, 2], [0, 1, 2, 3], [3, 2, 1, 0]];
    let mut wire = None;
    for permutation in permutations {
        let rows = permutation
            .iter()
            .map(|&idx| {
                row(
                    "R",
                    ks[idx].clone(),
                    Value::Const(Const::int((idx / 2) as i64)),
                )
            })
            .collect();
        let i = Instance::new(&c, rows).unwrap();
        for order in [
            JoinOrder::Semantic,
            JoinOrder::Custom(vec!["row".into(), "z".into()]),
            JoinOrder::Custom(vec!["z".into(), "row".into()]),
        ] {
            for engine in [Engine::Scan, Engine::Indexed] {
                for work in [500, 5_000] {
                    let mut m = Meter::new(MeterLimits { work, ..limits() });
                    let r = find_ordered(&i, &p, &q, engine, &order, &mut m).unwrap();
                    let Matches::Ambiguous { first, second } = finished(r.result.clone()) else {
                        panic!("expected ambiguity")
                    };
                    for (w, right_key) in [(first, &ks[1]), (second, &ks[2])] {
                        assert_eq!(w.rows["row"].key, ks[0]);
                        assert_eq!(&w.rows["z"].key, right_key);
                        assert_eq!(
                            w.bindings,
                            BTreeMap::from([
                                ("k".into(), ks[0].clone()),
                                ("j".into(), right_key.clone())
                            ])
                        );
                    }
                    let bytes = canonical_json(&r.result).unwrap();
                    assert_eq!(bytes, *wire.get_or_insert_with(|| bytes.clone()));
                }
            }
        }
    }
}

#[test]
fn budget_cuts_preserve_verified_partial_matches_and_ground_absence() {
    let c = catalogue(&["R"]);
    let i = Instance::new(&c, vec![ground_row("R", "a", 0), ground_row("R", "b", 0)]).unwrap();
    let mut unsatisfiable = pattern("R");
    unsatisfiable.tests.insert(Test::In {
        a: Term::Var("n".into()),
        choices: BTreeSet::new(),
    });
    for body in [pattern("R"), unsatisfiable] {
        let p = checked(&c, body);
        let q = query(Require::All);
        for engine in [Engine::Scan, Engine::Indexed] {
            let full = finished(
                find(&i, &p, &q, engine, &mut Meter::new(limits()))
                    .unwrap()
                    .result,
            );
            assert!(
                matches!(&full, Matches::Exhaustive(ms) if ms.len() == 2)
                    || (!p.pattern().tests.is_empty() && full == Matches::NoMatch)
            );
            for matches in 0..=2 {
                for attempts in 0..=2 {
                    for work in 0..=8 {
                        let caps = MeterLimits {
                            matches,
                            attempts,
                            work,
                            ..limits()
                        };
                        let mut m = Meter::new(caps);
                        match find(&i, &p, &q, engine, &mut m).unwrap().result {
                            Run::Finished(result) => assert_eq!(result, full),
                            Run::Unfinished(stop) => {
                                for mt in stop.found {
                                    assert!(
                                        matches!(&full, Matches::Exhaustive(ms) if ms.contains(&mt))
                                    );
                                    verify_match(&i, &p, &q, &mt).unwrap();
                                }
                            }
                        }
                        assert!(
                            m.used().matches <= caps.matches
                                && m.used().attempts <= caps.attempts
                                && m.used().work <= caps.work
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn identity_equality_matches_only_the_seeded_null_and_unique_requires_exhaustive_singleton() {
    let c = catalogue(&["R"]);
    let ty = Sort::Attr { ty: Attr::Int };
    let mut p = pattern("R");
    p.tests.insert(Test::Eq {
        a: Term::Var("n".into()),
        b: Term::Var("n".into()),
    });
    let p = checked(&c, p);
    let i = Instance::new(
        &c,
        vec![
            row("R", Value::Const(Const::key("R", "x")), null(ty.clone(), 1)),
            row("R", Value::Const(Const::key("R", "y")), null(ty.clone(), 2)),
        ],
    )
    .unwrap();
    let q = Query {
        seed: BTreeMap::from([("n".into(), null(ty, 2))]),
        ..query(Require::Unique)
    };
    for engine in [Engine::Scan, Engine::Indexed] {
        let result = finished(
            find(&i, &p, &q, engine, &mut Meter::new(limits()))
                .unwrap()
                .result,
        );
        assert!(
            matches!(result, Matches::Exhaustive(ms) if ms.len() == 1 && ms[0].rows["row"].key == Value::Const(Const::key("R", "y")))
        );
    }
}
