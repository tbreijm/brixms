use brix_canon::Digest;
use brix_kb::world::categorical::chase::*;
use brix_kb::world::categorical::{Catalogue, PinnedStore};
use brix_kb::world::transition_contract::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn limits() -> MeterLimits {
    MeterLimits {
        work: 100_000,
        bytes: 1_000_000,
        rows: 1_000,
        matches: 10_000,
        attempts: 10_000,
        depth: 100,
        firings: 1_000,
        nulls: 1_000,
        ..Default::default()
    }
}

fn meter() -> Meter {
    Meter::new(limits())
}

fn finished<T>(run: Run<T>) -> T {
    match run {
        Run::Finished(value) => value,
        Run::Unfinished(stop) => panic!("fixture unexpectedly exhausted: {stop:?}"),
    }
}

fn expect_stop<T>(run: Run<T>, limit: Limit) {
    let Run::Unfinished(stop) = run else {
        panic!("run should exhaust {limit:?}");
    };
    assert_eq!(stop.limit, limit);
    assert!(!stop.unsearched.is_empty());
}

fn key(rel: &str, name: &str) -> Term {
    Term::Const(Const::key(rel, name))
}

fn key_sort(rel: &str) -> Sort {
    Sort::Key {
        relation: rel.into(),
    }
}

fn pattern(label: &str, relation: &str, key: Term) -> Pattern {
    let mut vars = BTreeMap::new();
    if let Term::Var(name) = &key {
        vars.insert(name.clone(), key_sort(relation));
    }
    Pattern {
        vars,
        rows: BTreeMap::from([(
            label.into(),
            Atom {
                relation: relation.into(),
                key,
                fields: BTreeMap::new(),
            },
        )]),
        tests: BTreeSet::new(),
    }
}

fn tgd(existential: bool) -> ReadOnlyTgd {
    ReadOnlyTgd {
        body: pattern("s", "s", key("s", "s")),
        head: pattern(
            "r",
            "r",
            if existential {
                Term::Var("z".into())
            } else {
                key("r", "k")
            },
        ),
        exists: if existential {
            BTreeMap::from([("z".into(), key_sort("r"))])
        } else {
            BTreeMap::new()
        },
    }
}

fn setup(rows: &[(&str, &str)]) -> (PinnedStore, Pin, WorldIds) {
    let schema = serde_json::from_value(json!({
        "relations": {
            "s": {"key_field":"id","attributes":{},"arrows":{}},
            "r": {"key_field":"id","attributes":{},"arrows":{}}
        },
        "equations": []
    }))
    .unwrap();
    let cat = Catalogue::new(schema).unwrap();
    let d = Digest::from_bytes([1; 32]);
    let pin = Pin {
        manifest_digest: d,
        revision_seq: 0,
        revision_digest: d,
    };
    let ids = WorldIds {
        schema: cat.digest(),
        program: d,
        policy: d,
        profile: d,
    };
    let rows = rows
        .iter()
        .map(|&(relation, key)| {
            (
                Id {
                    relation: relation.into(),
                    key: key.into(),
                },
                BTreeMap::new(),
            )
        })
        .collect();
    (
        PinnedStore::trusted_memory(cat, vec![(pin, rows)], ids).unwrap(),
        pin,
        ids,
    )
}

fn admit_spec(store: &PinnedStore, spec: ReadOnlySpec) -> CheckedReadOnlySpec {
    finished(admit_read_only_spec(store.catalogue(), spec, &mut meter()).unwrap())
}

fn admit(store: &PinnedStore, target: Vec<ReadOnlyTgd>) -> CheckedReadOnlySpec {
    admit_spec(
        store,
        ReadOnlySpec {
            target,
            denials: vec![],
            equalities: vec![],
        },
    )
}

fn make_goal(pin: Pin, ids: WorldIds, spec: &CheckedReadOnlySpec) -> ReadOnlyGoal {
    ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: spec.digest(),
        },
    }
}

#[test]
fn full_rule_preempts_existential_and_replay_rejects_wrong_priority() {
    let (store, pin, ids) = setup(&[("s", "s")]);
    let spec = admit(&store, vec![tgd(true), tgd(false)]);
    let goal = make_goal(pin, ids, &spec);
    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert_eq!(result.log.events.len(), 2);
    assert!(
        matches!(&result.log.events[1], ReadOnlyEvent::Fire { births, .. } if births.is_empty())
    );
    assert_eq!(result.target.len(), 2);
    assert_eq!(
        verify_read_only_log(&store, &goal, &spec, &result.log, &mut meter()).unwrap(),
        Run::Finished(result.clone())
    );
    assert!(matches!(
        check_read_only_goal(&store, &goal, &spec, &mut meter()).unwrap(),
        Run::Finished(ReadOnlyFinish::Remaining(_))
    ));
    let existential = admit(&store, vec![tgd(true)]);
    let eg = make_goal(pin, ids, &existential);
    let er = finished(read_only_chase(&store, &eg, &existential, &mut meter()).unwrap());
    let mut wrong = result.log.clone();
    wrong.events.insert(1, er.log.events[1].clone());
    assert!(verify_read_only_log(&store, &goal, &spec, &wrong, &mut meter()).is_err());
    let mut forged = goal;
    forged.pin.revision_seq += 1;
    assert!(read_only_chase(&store, &forged, &spec, &mut meter()).is_err());
}

#[test]
fn joint_head_keeps_existing_identical_row_and_adds_missing_row() {
    let (store, pin, ids) = setup(&[("s", "s"), ("r", "k")]);
    let mut rule = tgd(false);
    rule.head.rows.insert(
        "second".into(),
        Atom {
            relation: "r".into(),
            key: key("r", "q"),
            fields: BTreeMap::new(),
        },
    );
    let spec = admit(&store, vec![rule]);
    let goal = make_goal(pin, ids, &spec);
    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert_eq!(result.target.len(), 3);
    assert!(
        matches!(result.log.events.last(), Some(ReadOnlyEvent::Fire { produced, .. }) if produced.len() == 2)
    );
    assert_eq!(
        verify_read_only_log(&store, &goal, &spec, &result.log, &mut meter()).unwrap(),
        Run::Finished(result.clone())
    );
}

#[test]
fn pinned_finish_checks_without_firing_and_scope_is_attested() {
    let (store, pin, ids) = setup(&[("s", "s")]);
    let spec = admit(&store, vec![tgd(true)]);
    let goal = make_goal(pin, ids, &spec);
    assert!(matches!(
        check_read_only_goal(
            &store,
            &goal,
            &spec,
            &mut Meter::new(MeterLimits {
                firings: 0,
                nulls: 0,
                ..limits()
            })
        )
        .unwrap(),
        Run::Finished(ReadOnlyFinish::Remaining(issues))
            if matches!(issues.as_slice(), [ReadOnlyIssue::Tgd { .. }])
    ));
    let bad = Digest::from_bytes([9; 32]);
    for changed in [
        WorldIds { policy: bad, ..ids },
        WorldIds {
            profile: bad,
            ..ids
        },
        WorldIds {
            program: bad,
            ..ids
        },
    ] {
        let wrong = make_goal(pin, changed, &spec);
        assert!(read_only_chase(&store, &wrong, &spec, &mut meter()).is_err());
        assert!(check_read_only_goal(&store, &wrong, &spec, &mut meter()).is_err());
    }
    let legacy = PinnedStore::in_memory(store.catalogue().clone(), vec![(pin, BTreeMap::new())]);
    assert!(read_only_chase(&legacy, &goal, &spec, &mut meter()).is_err());
}

#[test]
fn chained_rules_recompute_activeness_and_respect_global_firing_budget() {
    let (store, pin, ids) = setup(&[("s", "s")]);
    let chained = |from, to| ReadOnlyTgd {
        body: pattern("body", "r", key("r", from)),
        head: pattern("head", "r", key("r", to)),
        exists: BTreeMap::new(),
    };
    let spec = admit(
        &store,
        vec![chained("q", "z"), chained("k", "q"), tgd(false)],
    );
    let goal = make_goal(pin, ids, &spec);
    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert_eq!(result.target.len(), 4);
    assert_eq!(result.log.events.len(), 4);
    assert_eq!(
        verify_read_only_log(&store, &goal, &spec, &result.log, &mut meter()).unwrap(),
        Run::Finished(result.clone())
    );
    let capped = MeterLimits {
        firings: 2,
        ..limits()
    };
    expect_stop(
        read_only_chase(&store, &goal, &spec, &mut Meter::new(capped)).unwrap(),
        Limit::Firings,
    );
    expect_stop(
        verify_read_only_log(&store, &goal, &spec, &result.log, &mut Meter::new(capped)).unwrap(),
        Limit::Firings,
    );
}

#[test]
fn replay_requires_complete_canonical_frame_and_firings() {
    let (store, pin, ids) = setup(&[("s", "s"), ("s", "other")]);
    let first = tgd(false);
    let mut second = first.clone();
    second.head = pattern("r", "r", key("r", "q"));
    let spec = admit(&store, vec![first.clone(), second.clone()]);
    let reversed = admit(&store, vec![second, first]);
    assert_eq!(spec.digest(), reversed.digest());
    let goal = make_goal(pin, ids, &spec);
    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert_eq!(
        read_only_chase(&store, &goal, &reversed, &mut meter()).unwrap(),
        Run::Finished(result.clone())
    );
    let [ReadOnlyEvent::Keep { row: a, .. }, ReadOnlyEvent::Keep { row: b, .. }, ReadOnlyEvent::Fire { rule: x, .. }, ReadOnlyEvent::Fire { rule: y, .. }] =
        result.log.events.as_slice()
    else {
        panic!("expected two keeps followed by two independent firings");
    };
    assert!(a < b);
    assert!(x < y);
    assert_eq!(
        verify_read_only_log(&store, &goal, &spec, &result.log, &mut meter()).unwrap(),
        Run::Finished(result.clone())
    );
    for (name, edit) in [("reordered keeps", (0, 1)), ("reordered firings", (2, 3))] {
        let mut wrong = result.log.clone();
        wrong.events.swap(edit.0, edit.1);
        assert!(
            verify_read_only_log(&store, &goal, &spec, &wrong, &mut meter()).is_err(),
            "{name}"
        );
    }
    for index in 0..result.log.events.len() {
        let mut wrong = result.log.clone();
        wrong.events.remove(index);
        assert!(
            verify_read_only_log(&store, &goal, &spec, &wrong, &mut meter()).is_err(),
            "omitted event {index}"
        );
    }
    let mut extra = result.log.clone();
    extra.events.push(result.log.events[3].clone());
    assert!(verify_read_only_log(&store, &goal, &spec, &extra, &mut meter()).is_err());
}

#[test]
fn canonical_denials_and_distinct_egd_bodies_are_checked_at_finish() {
    let (store, pin, ids) = setup(&[("s", "s"), ("r", "k")]);
    let rk = Value::Const(Const::key("r", "k"));
    let expected_key = Value::Const(Const::key("r", "expected"));
    let r_witness = Match {
        rows: BTreeMap::from([(
            "z_present".into(),
            RowKey {
                relation: "r".into(),
                key: rk.clone(),
            },
        )]),
        bindings: BTreeMap::from([("y".into(), rk.clone())]),
    };
    let x = Term::Var("x".into());
    let y = Term::Var("y".into());
    let mut present = pattern("z_present", "r", y.clone());
    let equal = Test::Eq {
        a: key("r", "k"),
        b: y.clone(),
    };
    present.tests.insert(equal);
    let mut absent = present.clone();
    absent.rows = BTreeMap::from([("a_absent".into(), present.rows["z_present"].clone())]);
    absent.tests = BTreeSet::from([Test::Eq {
        a: y.clone(),
        b: key("r", "missing"),
    }]);
    let mut rule = tgd(false);
    rule.head = pattern("head", "r", key("r", "new"));
    let mut raw = ReadOnlySpec {
        target: vec![rule],
        denials: vec![present.clone(), absent],
        equalities: vec![
            ReadOnlyEgd {
                body: present.clone(),
                a: y.clone(),
                b: key("r", "k"),
            },
            ReadOnlyEgd {
                body: present,
                a: y,
                b: key("r", "expected"),
            },
            ReadOnlyEgd {
                body: pattern("source", "s", x.clone()),
                a: x,
                b: key("s", "s"),
            },
        ],
    };
    let spec = admit_spec(&store, raw.clone());
    raw.denials.reverse();
    raw.equalities.reverse();
    let reversed = admit_spec(&store, raw);
    assert_eq!(spec.digest(), reversed.digest());
    let goal = make_goal(pin, ids, &spec);
    let issues = vec![
        ReadOnlyIssue::Denial {
            index: 1,
            witness: r_witness.clone(),
        },
        ReadOnlyIssue::Equality {
            index: 1,
            witness: r_witness,
            a: rk,
            b: expected_key,
        },
    ];

    let ReadOnlyFinish::Remaining(pinned) =
        finished(check_read_only_goal(&store, &goal, &spec, &mut meter()).unwrap())
    else {
        panic!("the pinned rows violate a TGD, denial, and EGD");
    };
    assert!(matches!(pinned[0], ReadOnlyIssue::Tgd { .. }));
    assert_eq!(pinned[1..], issues);

    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    // A rigid EGD clash is now detected during closure before denials or
    // later TGD firings; the pinned finish above still reports every issue.
    assert!(matches!(result.finish, ReadOnlyFinish::Contradicted { .. }));
    assert_eq!(
        verify_read_only_log(&store, &goal, &reversed, &result.log, &mut meter()).unwrap(),
        Run::Finished(result.clone())
    );
    assert_eq!(
        check_read_only_goal(&store, &goal, &reversed, &mut meter()).unwrap(),
        Run::Finished(ReadOnlyFinish::Remaining(pinned))
    );
}

#[test]
fn producer_and_replay_report_exhausted_budgets_as_unfinished() {
    let (store, pin, ids) = setup(&[("s", "s")]);
    let spec = admit(&store, vec![tgd(true)]);
    let goal = make_goal(pin, ids, &spec);
    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    for (limit, capped) in [
        (
            Limit::Work,
            MeterLimits {
                work: 0,
                ..limits()
            },
        ),
        (
            Limit::Bytes,
            MeterLimits {
                bytes: 0,
                ..limits()
            },
        ),
        (
            Limit::Rows,
            MeterLimits {
                rows: 0,
                ..limits()
            },
        ),
        (
            Limit::Nulls,
            MeterLimits {
                nulls: 0,
                ..limits()
            },
        ),
        (
            Limit::Depth,
            MeterLimits {
                depth: 0,
                ..limits()
            },
        ),
        (
            Limit::Matches,
            MeterLimits {
                matches: 0,
                ..limits()
            },
        ),
        (
            Limit::Attempts,
            MeterLimits {
                attempts: 0,
                ..limits()
            },
        ),
    ] {
        expect_stop(
            read_only_chase(&store, &goal, &spec, &mut Meter::new(capped)).unwrap(),
            limit,
        );
        expect_stop(
            verify_read_only_log(&store, &goal, &spec, &result.log, &mut Meter::new(capped))
                .unwrap(),
            limit,
        );
    }
}

#[test]
fn replay_work_budget_counts_rows_skipped_by_finish_patterns() {
    let keys: Vec<_> = (0..32).map(|i| format!("s{i}")).collect();
    let rows: Vec<_> = keys.iter().map(|key| ("s", key.as_str())).collect();
    let (store, pin, ids) = setup(&rows);
    let make_spec = |denials| {
        admit_spec(
            &store,
            ReadOnlySpec {
                target: vec![],
                denials,
                equalities: vec![],
            },
        )
    };
    let base = make_spec(vec![]);
    let base_goal = make_goal(pin, ids, &base);
    let base_result = finished(read_only_chase(&store, &base_goal, &base, &mut meter()).unwrap());
    let mut baseline = meter();
    assert_eq!(
        verify_read_only_log(&store, &base_goal, &base, &base_result.log, &mut baseline).unwrap(),
        Run::Finished(base_result.clone())
    );

    let spec = make_spec(
        (0..8)
            .map(|i| pattern("absent", "r", key("r", &format!("r{i}"))))
            .collect(),
    );
    let goal = make_goal(pin, ids, &spec);
    let result = finished(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert_eq!(result.finish, ReadOnlyFinish::Satisfied);
    let mut capped = Meter::new(MeterLimits {
        work: baseline.used().work + rows.len() as u64,
        ..limits()
    });
    expect_stop(
        verify_read_only_log(&store, &goal, &spec, &result.log, &mut capped).unwrap(),
        Limit::Work,
    );
    assert_eq!(
        capped.used().attempts,
        0,
        "no row had the required relation"
    );
}
