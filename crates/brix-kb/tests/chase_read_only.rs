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

// ---------------------------------------------------------------------------
// A stopped run reports what it already knows.
// ---------------------------------------------------------------------------

fn fact_world() -> (PinnedStore, Pin, WorldIds) {
    let schema = serde_json::from_value(json!({
        "relations": {
            "s": {"key_field":"id","attributes":{"v":"str"},"arrows":{"f":"r"}},
            "r": {"key_field":"id","attributes":{"v":"str"},"arrows":{}}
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
    let row = |relation: &str, key: &str, fields: &[(&str, &str)]| {
        (
            Id {
                relation: relation.into(),
                key: key.into(),
            },
            fields
                .iter()
                .map(|(f, v)| (f.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
        )
    };
    let rows = [
        row("r", "a", &[("v", "1")]),
        row("r", "b", &[("v", "2")]),
        row("s", "s1", &[("v", "x"), ("f", "a")]),
    ]
    .into_iter()
    .collect();
    (
        PinnedStore::trusted_memory(cat, vec![(pin, rows)], ids).unwrap(),
        pin,
        ids,
    )
}

fn roomy() -> MeterLimits {
    MeterLimits {
        unions: 1_000,
        ..limits()
    }
}

fn text() -> Sort {
    Sort::Attr { ty: Attr::Str }
}

fn var(name: &str) -> Term {
    Term::Var(name.into())
}

fn text_const(value: &str) -> Term {
    Term::Const(Const::str(value))
}

/// `(label, relation, key, fields)`.
type AtomSpec<'a> = (&'a str, &'a str, Term, &'a [(&'a str, Term)]);

fn rows_pattern(vars: &[(&str, Sort)], atoms: &[AtomSpec]) -> Pattern {
    Pattern {
        vars: vars
            .iter()
            .map(|(n, s)| (n.to_string(), s.clone()))
            .collect(),
        rows: atoms
            .iter()
            .map(|(label, relation, key, fields)| {
                (
                    label.to_string(),
                    Atom {
                        relation: relation.to_string(),
                        key: key.clone(),
                        fields: fields
                            .iter()
                            .map(|(f, t)| (f.to_string(), t.clone()))
                            .collect(),
                    },
                )
            })
            .collect(),
        tests: BTreeSet::new(),
    }
}

fn r_values(left: &str, right: &str) -> ReadOnlyEgd {
    ReadOnlyEgd {
        body: rows_pattern(
            &[("p", text()), ("q", text())],
            &[
                ("x", "r", key("r", left), &[("v", var("p"))]),
                ("y", "r", key("r", right), &[("v", var("q"))]),
            ],
        ),
        a: var("p"),
        b: var("q"),
    }
}

const SWEPT: [Limit; 8] = [
    Limit::Work,
    Limit::Bytes,
    Limit::Firings,
    Limit::Unions,
    Limit::Rows,
    Limit::Nulls,
    Limit::Matches,
    Limit::Attempts,
];

fn slot(l: &mut MeterLimits, dim: Limit) -> &mut u64 {
    match dim {
        Limit::Work => &mut l.work,
        Limit::Bytes => &mut l.bytes,
        Limit::Firings => &mut l.firings,
        Limit::Unions => &mut l.unions,
        Limit::Rows => &mut l.rows,
        Limit::Nulls => &mut l.nulls,
        Limit::Matches => &mut l.matches,
        Limit::Attempts => &mut l.attempts,
        other => panic!("not swept: {other:?}"),
    }
}

/// Every stop of `run` under each budget below what it needs, and a check that
/// a sufficient budget still finishes with `want`.
fn sweep<T: PartialEq + std::fmt::Debug>(
    run: impl Fn(&mut Meter) -> Run<T>,
    want: &T,
) -> Vec<Stop> {
    assert_eq!(&finished(run(&mut Meter::new(roomy()))), want);
    let mut stops = Vec::new();
    for dim in SWEPT {
        for n in 0.. {
            let mut caps = roomy();
            *slot(&mut caps, dim) = n;
            match run(&mut Meter::new(caps)) {
                Run::Finished(value) => {
                    assert_eq!(&value, want);
                    break;
                }
                Run::Unfinished(stop) => {
                    assert!(!stop.unsearched.is_empty(), "{stop:?}");
                    let bytes = canonical_json(&stop).unwrap();
                    let read: Stop = decode_canonical(&bytes, &WireLimits::V1).unwrap();
                    assert_eq!(read, stop);
                    stops.push(stop);
                }
            }
        }
    }
    stops
}

#[test]
fn a_clash_stays_reported_when_a_later_charge_stops() {
    let (store, pin, ids) = fact_world();
    let spec = admit_spec(
        &store,
        ReadOnlySpec {
            target: vec![],
            denials: vec![],
            equalities: vec![r_values("a", "b")],
        },
    );
    let goal = make_goal(pin, ids, &spec);
    let done = finished(read_only_chase(&store, &goal, &spec, &mut Meter::new(roomy())).unwrap());
    let Some(ReadOnlyEvent::Conflict {
        scope,
        cause:
            ReadOnlyEqualityCause::Egd {
                constraint,
                witness,
                support,
            },
        a,
        b,
    }) = done.log.events.last()
    else {
        panic!("{:?}", done.log.events)
    };
    let id = TriggerId {
        constraint: *constraint,
        binding: witness.bindings.clone(),
        source: Some(pin),
    };
    let rows: Vec<Id> = support
        .iter()
        .map(|o| match &done.log.events[o.event as usize] {
            ReadOnlyEvent::Keep { row, .. } => row.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    let mut events: BTreeSet<u64> = support.iter().map(|o| o.event).collect();
    events.insert(done.log.events.len() as u64 - 1);
    let want = Conflict {
        cause: Cause::Trigger(id.clone()),
        trigger: Some(id),
        a: a.clone(),
        b: b.clone(),
        origins: rows
            .iter()
            .map(|row| Cause::Frame {
                pin,
                row: row.clone(),
            })
            .collect(),
        events,
        support: rows
            .iter()
            .map(|id| SourceRow {
                pin,
                id: id.clone(),
            })
            .collect(),
        scope: ConflictScope::UnderInputs {
            goal: scope.goal.clone(),
            target: pin,
            bindings: vec![],
            adoptions: vec![],
        },
    };
    let produce = sweep(|m| read_only_chase(&store, &goal, &spec, m).unwrap(), &done);
    let replay = sweep(
        |m| verify_read_only_log(&store, &goal, &spec, &done.log, m).unwrap(),
        &done,
    );
    for stops in [produce, replay] {
        // Every byte charge after admission follows the clash: encoding the log.
        let late: Vec<_> = stops.iter().filter(|s| s.limit == Limit::Bytes).collect();
        assert!(!late.is_empty());
        assert!(late
            .iter()
            .any(|s| s.contradicted == vec![want.clone()] && s.outstanding.is_empty()));
        for stop in &stops {
            for found in &stop.contradicted {
                assert_eq!((&found.a, &found.b), (&want.a, &want.b));
                assert_eq!(found.scope, want.scope);
            }
        }
    }
}

#[test]
fn pending_firings_and_merges_are_reported_as_obligations() {
    let (store, pin, ids) = fact_world();
    let spec = admit_spec(
        &store,
        ReadOnlySpec {
            target: vec![ReadOnlyTgd {
                body: rows_pattern(&[], &[("b", "r", key("r", "a"), &[])]),
                head: rows_pattern(
                    &[("n", text())],
                    &[(
                        "h",
                        "s",
                        key("s", "made"),
                        &[("v", var("n")), ("f", key("r", "gone"))],
                    )],
                ),
                exists: BTreeMap::from([("n".into(), text())]),
            }],
            denials: vec![],
            equalities: vec![ReadOnlyEgd {
                body: rows_pattern(
                    &[("p", text()), ("q", text())],
                    &[
                        ("x", "s", key("s", "made"), &[("v", var("p"))]),
                        ("y", "r", key("r", "a"), &[("v", var("q"))]),
                    ],
                ),
                a: var("p"),
                b: var("q"),
            }],
        },
    );
    let goal = make_goal(pin, ids, &spec);
    let done = finished(read_only_chase(&store, &goal, &spec, &mut Meter::new(roomy())).unwrap());
    let fire = done.log.events.iter().find_map(|e| match e {
        ReadOnlyEvent::Fire { rule, witness, .. } => Some(Obligation::Tgd(TriggerId {
            constraint: *rule,
            binding: witness.bindings.clone(),
            source: Some(pin),
        })),
        _ => None,
    });
    let merge = done.log.events.iter().find_map(|e| match e {
        ReadOnlyEvent::Merge {
            cause:
                ReadOnlyEqualityCause::Egd {
                    constraint,
                    witness,
                    ..
                },
            a,
            b,
            ..
        } => Some(Obligation::Unify {
            cause: Cause::Trigger(TriggerId {
                constraint: *constraint,
                binding: witness.bindings.clone(),
                source: Some(pin),
            }),
            a: a.clone(),
            b: b.clone(),
        }),
        _ => None,
    });
    let (fire, merge) = (fire.unwrap(), merge.unwrap());
    let dangling = Obligation::Dangling {
        row: row_key("s", "made"),
        field: "f".into(),
        target: row_key("r", "gone"),
    };
    let expected = [fire.clone(), merge.clone(), dangling];
    for replay in [false, true] {
        let stops = sweep(
            |m| {
                if replay {
                    verify_read_only_log(&store, &goal, &spec, &done.log, m).unwrap()
                } else {
                    read_only_chase(&store, &goal, &spec, m).unwrap()
                }
            },
            &done,
        );
        for stop in &stops {
            for o in &stop.outstanding {
                assert!(expected.contains(o), "unexpected {o:?}");
            }
        }
        for (dim, want) in [(Limit::Nulls, &fire), (Limit::Unions, &merge)] {
            assert!(
                stops
                    .iter()
                    .any(|s| s.limit == dim && s.outstanding == vec![want.clone()]),
                "{dim:?} {replay}"
            );
        }
        // Once the merge is applied it is no longer owed.
        let dangling = &expected[2];
        assert!(stops
            .iter()
            .any(|s| s.outstanding == std::slice::from_ref(dangling)));
    }
}

fn row_key(relation: &str, key: &str) -> RowKey {
    RowKey {
        relation: relation.into(),
        key: Value::Const(Const::key(relation, key)),
    }
}

#[test]
fn finish_issues_stay_reported_when_the_finish_is_interrupted() {
    let (store, pin, ids) = fact_world();
    let spec = admit_spec(
        &store,
        ReadOnlySpec {
            target: vec![ReadOnlyTgd {
                body: rows_pattern(&[], &[("b", "r", key("r", "a"), &[])]),
                head: rows_pattern(
                    &[],
                    &[(
                        "h",
                        "s",
                        key("s", "made"),
                        &[("v", text_const("y")), ("f", key("r", "gone"))],
                    )],
                ),
                exists: BTreeMap::new(),
            }],
            denials: vec![
                rows_pattern(&[], &[("d", "r", key("r", "a"), &[])]),
                rows_pattern(&[], &[("d", "r", key("r", "b"), &[])]),
            ],
            equalities: vec![],
        },
    );
    let goal = make_goal(pin, ids, &spec);
    let done = finished(read_only_chase(&store, &goal, &spec, &mut Meter::new(roomy())).unwrap());
    let ReadOnlyFinish::Remaining(issues) = &done.finish else {
        panic!("{:?}", done.finish)
    };
    assert_eq!(issues.len(), 3);
    let firing = done
        .log
        .events
        .iter()
        .find_map(|e| match e {
            ReadOnlyEvent::Fire { rule, witness, .. } => Some(Obligation::Tgd(TriggerId {
                constraint: *rule,
                binding: witness.bindings.clone(),
                source: Some(pin),
            })),
            _ => None,
        })
        .unwrap();
    let denial = |index: usize| {
        let witness = issues
            .iter()
            .find_map(|i| match i {
                ReadOnlyIssue::Denial { index: i, witness } if *i == index => Some(witness),
                _ => None,
            })
            .unwrap();
        // The admitted order is that of the specification's canonical bytes.
        let relation_key = &witness.rows["d"].key;
        let name = match relation_key {
            Value::Const(c) => c.text.clone(),
            other => panic!("{other:?}"),
        };
        let body = rows_pattern(&[], &[("d", "r", key("r", &name), &[])]);
        let doc = json!({
            "format": "brix.world.constraint@1",
            "body": {"kind": "denial", "body": body},
        });
        Obligation::Denial(TriggerId {
            constraint: doc_digest_of_bytes(
                "brix.world.constraint@1",
                &canonical_json(&doc).unwrap(),
            ),
            binding: witness.bindings.clone(),
            source: Some(pin),
        })
    };
    let dangling = Obligation::Dangling {
        row: row_key("s", "made"),
        field: "f".into(),
        target: row_key("r", "gone"),
    };
    let expected = [dangling.clone(), denial(0), denial(1)];
    for replay in [false, true] {
        let stops = sweep(
            |m| {
                if replay {
                    verify_read_only_log(&store, &goal, &spec, &done.log, m).unwrap()
                } else {
                    read_only_chase(&store, &goal, &spec, m).unwrap()
                }
            },
            &done,
        );
        for stop in &stops {
            for o in &stop.outstanding {
                assert!(expected.contains(o) || *o == firing, "unexpected {o:?}");
            }
        }
        assert!(stops
            .iter()
            .any(|s| expected.iter().all(|o| s.outstanding.contains(o))));
        // Missing targets are known before the denials are evaluated, and the
        // first denial before the second.
        // The firing is owed until it is applied, and only until then.
        assert!(stops.iter().any(|s| s.outstanding == [firing.clone()]));
        for partial in [&expected[..1], &expected[..2]] {
            assert!(
                stops.iter().any(|s| s.outstanding == partial),
                "{partial:?} {replay}"
            );
        }
    }
}

#[test]
fn an_interrupted_pinned_check_reports_violations_found_so_far() {
    let (store, pin, ids) = fact_world();
    let spec = admit_spec(
        &store,
        ReadOnlySpec {
            target: vec![ReadOnlyTgd {
                body: rows_pattern(&[], &[("b", "r", key("r", "a"), &[])]),
                head: rows_pattern(
                    &[],
                    &[(
                        "h",
                        "s",
                        key("s", "made"),
                        &[("v", text_const("y")), ("f", key("r", "a"))],
                    )],
                ),
                exists: BTreeMap::new(),
            }],
            denials: vec![rows_pattern(&[], &[("d", "r", key("r", "b"), &[])])],
            equalities: vec![r_values("a", "b")],
        },
    );
    let goal = make_goal(pin, ids, &spec);
    let done =
        finished(check_read_only_goal(&store, &goal, &spec, &mut Meter::new(roomy())).unwrap());
    let ReadOnlyFinish::Remaining(issues) = &done else {
        panic!("{done:?}")
    };
    assert_eq!(issues.len(), 3);
    let stops = sweep(
        |m| check_read_only_goal(&store, &goal, &spec, m).unwrap(),
        &done,
    );
    let last = stops
        .iter()
        .max_by_key(|s| s.outstanding.len())
        .unwrap()
        .outstanding
        .clone();
    assert!(
        matches!(&last[..], [Obligation::Tgd(_), Obligation::Denial(_), ..]),
        "{last:?}"
    );
    for stop in &stops {
        assert!(stop.outstanding.iter().all(|o| last.contains(o)));
    }
    assert!(stops.iter().any(|s| s.outstanding.len() == 1));
}
