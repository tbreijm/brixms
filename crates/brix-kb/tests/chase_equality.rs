use brix_canon::Digest;
use brix_kb::world::{
    categorical::{chase::*, Catalogue, PinnedStore},
    transition_contract::*,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 1000000,
        bytes: 1000000,
        rows: 10000,
        matches: 10000,
        attempts: 10000,
        depth: 100,
        firings: 1000,
        unions: 1000,
        nulls: 1000,
        ..Default::default()
    })
}
fn done<T>(r: Run<T>) -> T {
    match r {
        Run::Finished(v) => v,
        Run::Unfinished(s) => panic!("{s:?}"),
    }
}
fn k(rel: &str, key: &str) -> Term {
    Term::Const(Const::key(rel, key))
}
fn v(n: &str) -> Term {
    Term::Var(n.into())
}
fn str_sort() -> Sort {
    Sort::Attr { ty: Attr::Str }
}
fn key_sort() -> Sort {
    Sort::Key {
        relation: "r".into(),
    }
}
fn c(s: &str) -> Term {
    Term::Const(Const::new(str_sort(), s).unwrap())
}
fn pat(vars: Vec<(&str, Sort)>, rows: Vec<(&str, Atom)>) -> Pattern {
    Pattern {
        vars: vars.into_iter().map(|(n, s)| (n.into(), s)).collect(),
        rows: rows.into_iter().map(|(n, a)| (n.into(), a)).collect(),
        tests: BTreeSet::new(),
    }
}
fn atom(rel: &str, key: Term, fields: Vec<(&str, Term)>) -> Atom {
    Atom {
        relation: rel.into(),
        key,
        fields: fields.into_iter().map(|(n, v)| (n.into(), v)).collect(),
    }
}
fn body() -> Pattern {
    pat(vec![], vec![("s", atom("s", k("s", "s"), vec![]))])
}
fn schema() -> Catalogue {
    Catalogue::new(serde_json::from_value(json!({"relations":{"s":{"key_field":"id","attributes":{},"arrows":{}},"r":{"key_field":"id","attributes":{"x":"str"},"arrows":{}}},"equations":[]})).unwrap()).unwrap()
}
fn setup(spec: ReadOnlySpec) -> (PinnedStore, ReadOnlyGoal, CheckedReadOnlySpec) {
    let cat = schema();
    let d = Digest::from_bytes([1; 32]);
    let pin = Pin {
        manifest_digest: d,
        revision_seq: 0,
        revision_digest: d,
    };
    let ids = WorldIds {
        schema: cat.digest(),
        program: d,
        profile: d,
        policy: d,
    };
    let store = PinnedStore::trusted_memory(
        cat,
        vec![(
            pin,
            BTreeMap::from([(
                Id {
                    relation: "s".into(),
                    key: "s".into(),
                },
                BTreeMap::new(),
            )]),
        )],
        ids,
    )
    .unwrap();
    let checked = done(admit_read_only_spec(store.catalogue(), spec, &mut meter()).unwrap());
    let goal = ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: checked.digest(),
        },
    };
    (store, goal, checked)
}
fn rule(value: Term, exists: BTreeMap<String, Sort>) -> ReadOnlyTgd {
    ReadOnlyTgd {
        body: body(),
        head: pat(
            exists
                .iter()
                .map(|(v, s)| (v.as_str(), s.clone()))
                .collect(),
            vec![("r", atom("r", k("r", "k"), vec![("x", value)]))],
        ),
        exists,
    }
}
fn spec(target: Vec<ReadOnlyTgd>, equalities: Vec<ReadOnlyEgd>) -> ReadOnlySpec {
    ReadOnlySpec {
        target,
        equalities,
        denials: vec![],
    }
}
#[test]
fn incompatible_same_key_heads_produce_replayable_conflict() {
    let (store, goal, spec) = setup(spec(
        vec![rule(c("a"), BTreeMap::new()), rule(c("b"), BTreeMap::new())],
        vec![],
    ));
    let out = done(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    let Some(ReadOnlyEvent::Conflict {
        cause: ReadOnlyEqualityCause::KeyFd { support, .. },
        a,
        b,
        ..
    }) = out.log.events.last()
    else {
        panic!("{:?}", out.log)
    };
    assert_eq!((&a.text, &b.text), (&"a".to_string(), &"b".to_string()));
    assert_eq!(support.len(), 2);
    assert!(matches!(out.finish, ReadOnlyFinish::Contradicted { .. }));
    assert!(matches!(
        verify_read_only_log(&store, &goal, &spec, &out.log, &mut meter()).unwrap(),
        Run::Finished(_)
    ));
    let mut log = out.log.clone();
    log.events.pop();
    assert!(verify_read_only_log(&store, &goal, &spec, &log, &mut meter()).is_err());
}
#[test]
fn egd_substitutes_typed_null_and_replay_rejects_omission() {
    let egd = ReadOnlyEgd {
        body: pat(
            vec![("x", str_sort())],
            vec![("r", atom("r", k("r", "k"), vec![("x", v("x"))]))],
        ),
        a: v("x"),
        b: c("fixed"),
    };
    let (store, goal, spec) = setup(spec(
        vec![rule(v("x"), BTreeMap::from([("x".into(), str_sort())]))],
        vec![egd],
    ));
    let out = done(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert!(out.log.events.iter().any(|e|matches!(e,ReadOnlyEvent::Merge {cause:ReadOnlyEqualityCause::Egd{..},representative:Value::Const(x),..} if x.text=="fixed")));
    assert!(out
        .target
        .iter()
        .any(|r| matches!(r.fields.get("x"),Some(Value::Const(x)) if x.text=="fixed")));
    assert_eq!(out.finish, ReadOnlyFinish::Satisfied);
    let mut log = out.log.clone();
    log.events
        .retain(|e| !matches!(e, ReadOnlyEvent::Merge { .. }));
    assert!(verify_read_only_log(&store, &goal, &spec, &log, &mut meter()).is_err());
    assert!(matches!(
        verify_read_only_log(&store, &goal, &spec, &out.log, &mut meter()).unwrap(),
        Run::Finished(_)
    ));
}
#[test]
fn rekeying_two_nulls_induces_secondary_fd_conflict() {
    let head = pat(
        vec![("a", key_sort()), ("b", key_sort())],
        vec![
            ("a", atom("r", v("a"), vec![("x", c("a"))])),
            ("b", atom("r", v("b"), vec![("x", c("b"))])),
        ],
    );
    let tgd = ReadOnlyTgd {
        body: body(),
        head,
        exists: BTreeMap::from([("a".into(), key_sort()), ("b".into(), key_sort())]),
    };
    let egd = ReadOnlyEgd {
        body: pat(
            vec![("a", key_sort()), ("b", key_sort())],
            vec![
                ("a", atom("r", v("a"), vec![("x", c("a"))])),
                ("b", atom("r", v("b"), vec![("x", c("b"))])),
            ],
        ),
        a: v("a"),
        b: v("b"),
    };
    let (store, goal, spec) = setup(spec(vec![tgd], vec![egd]));
    let out = done(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert!(out.log.events.iter().any(|e| matches!(
        e,
        ReadOnlyEvent::Merge {
            cause: ReadOnlyEqualityCause::Egd { .. },
            ..
        }
    )));
    assert!(matches!(
        out.log.events.last(),
        Some(ReadOnlyEvent::Conflict {
            cause: ReadOnlyEqualityCause::KeyFd { .. },
            ..
        })
    ));
    assert!(matches!(
        verify_read_only_log(&store, &goal, &spec, &out.log, &mut meter()).unwrap(),
        Run::Finished(_)
    ));
}

#[test]
fn fd_merges_null_into_constant_and_respects_union_budget() {
    let full = rule(c("fixed"), BTreeMap::new());
    let mut existential = rule(v("x"), BTreeMap::from([("x".into(), str_sort())]));
    existential.head.rows.insert(
        "other".into(),
        atom("r", k("r", "q"), vec![("x", c("other"))]),
    );
    let (store, goal, spec) = setup(spec(vec![existential, full], vec![]));
    let out = done(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    assert!(out.log.events.iter().any(|e|matches!(e,ReadOnlyEvent::Merge{cause:ReadOnlyEqualityCause::KeyFd{support,..},representative:Value::Const(c),..} if c.text=="fixed" && support.len()==2)));
    assert_eq!(out.finish, ReadOnlyFinish::Satisfied);
    let mut m = Meter::new(MeterLimits {
        work: 1000000,
        bytes: 1000000,
        rows: 10000,
        matches: 10000,
        attempts: 10000,
        depth: 100,
        firings: 1000,
        unions: 0,
        nulls: 1000,
        ..Default::default()
    });
    let Run::Unfinished(stop) = read_only_chase(&store, &goal, &spec, &mut m).unwrap() else {
        panic!("zero union budget must stop")
    };
    assert_eq!(stop.limit, Limit::Unions);
    assert!(!stop.unsearched.is_empty());
    assert!(matches!(
        verify_read_only_log(&store, &goal, &spec, &out.log, &mut meter()).unwrap(),
        Run::Finished(_)
    ));
}

#[test]
fn three_same_key_occurrences_choose_one_canonical_conflict_and_reject_tampering() {
    let mut t = rule(c("c"), BTreeMap::new());
    t.head
        .rows
        .insert("first".into(), atom("r", k("r", "k"), vec![("x", c("a"))]));
    t.head
        .rows
        .insert("second".into(), atom("r", k("r", "k"), vec![("x", c("b"))]));
    let (store, goal, spec) = setup(spec(vec![t], vec![]));
    let out = done(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
    let Some(ReadOnlyEvent::Conflict {
        a,
        b,
        cause: ReadOnlyEqualityCause::KeyFd { support, .. },
        ..
    }) = out.log.events.last()
    else {
        panic!("{:?}", out.log)
    };
    assert_eq!((a.text.as_str(), b.text.as_str()), ("a", "b"));
    assert_eq!(
        support.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
    let mut forged = out.log.clone();
    let ReadOnlyEvent::Conflict { b, .. } = forged.events.last_mut().unwrap() else {
        unreachable!()
    };
    b.text = "c".into();
    assert!(verify_read_only_log(&store, &goal, &spec, &forged, &mut meter()).is_err());
    assert!(matches!(
        verify_read_only_log(&store, &goal, &spec, &out.log, &mut meter()).unwrap(),
        Run::Finished(_)
    ));
}
