//! Semantic conformance of rule construction and concrete two-order application.
use std::collections::{BTreeMap, BTreeSet};

use brix_canon::Digest;
use brix_kb::world::categorical::{
    apply_rule2, independent_rows, instantiate_detailed, DpoRefusal, DpoStage,
};
use brix_kb::world::transition_contract::*;
use brix_kb::world::transition_preview::{AttrType, PathEquation, Relation, Rows, Schema};

fn map<K: Ord, V, const N: usize>(entries: [(K, V); N]) -> BTreeMap<K, V> {
    BTreeMap::from(entries)
}

fn relation(arrows: &[(&str, &str)], attrs: &[(&str, AttrType)]) -> Relation {
    Relation {
        key_field: "id".into(),
        arrows: arrows
            .iter()
            .map(|(f, r)| (f.to_string(), r.to_string()))
            .collect(),
        attributes: attrs.iter().map(|(f, t)| (f.to_string(), *t)).collect(),
    }
}

fn catalogue() -> Catalogue {
    Catalogue::new(Schema {
        relations: map([
            ("Node".into(), relation(&[], &[("n", AttrType::Int)])),
            (
                "Link".into(),
                relation(&[("a", "Node"), ("b", "Node")], &[]),
            ),
        ]),
        equations: vec![PathEquation {
            source: "Link".into(),
            left: vec!["a".into()],
            right: vec!["b".into()],
        }],
        gates: map([]),
    })
    .unwrap()
}

fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> Row {
    Row {
        id: Id {
            relation: relation.into(),
            key: key.into(),
        },
        fields: fields
            .iter()
            .map(|(f, v)| (f.to_string(), v.to_string()))
            .collect(),
    }
}

fn node(key: &str, n: &str) -> Row {
    row("Node", key, &[("n", n)])
}
fn link(key: &str, a: &str, b: &str) -> Row {
    row("Link", key, &[("a", a), ("b", b)])
}
fn rows(items: &[Row]) -> Rows {
    items
        .iter()
        .map(|r| (r.id.clone(), r.fields.clone()))
        .collect()
}
fn rule(left: &[Row], interface: &[Row], right: &[Row]) -> Rule2 {
    Rule2 {
        left: left.to_vec(),
        interface: interface.to_vec(),
        right: right.to_vec(),
    }
}
fn limits() -> MeterLimits {
    MeterLimits {
        work: 10000,
        bytes: 1000000,
        firings: 100,
        unions: 100,
        rows: 100,
        nulls: 100,
        depth: 100,
        matches: 100,
        attempts: 100,
    }
}
fn meter() -> Meter {
    Meter::new(limits())
}
fn scope(c: &Catalogue) -> Scoped {
    let d = Digest::from_bytes([0x3c; 32]);
    Scoped {
        at: At {
            pin: Pin {
                revision_seq: 2,
                revision_digest: d,
                manifest_digest: d,
            },
            logical: d,
        },
        ids: WorldIds {
            schema: c.digest(),
            policy: d,
            program: d,
            profile: d,
        },
    }
}
fn node_template() -> Template {
    let label = "node".to_string();
    Template {
        left: Pattern {
            vars: map([(
                "k".into(),
                Sort::Key {
                    relation: "Node".into(),
                },
            )]),
            rows: map([(
                label.clone(),
                Atom {
                    relation: "Node".into(),
                    key: Term::Var("k".into()),
                    fields: map([]),
                },
            )]),
            tests: BTreeSet::new(),
        },
        keep: BTreeSet::from([label]),
        set_attrs: map([]),
        add: map([]),
        preserved_alias_groups: vec![],
    }
}
fn admitted(c: &Catalogue, t: Template) -> CheckedTemplate {
    let Run::Finished(t) = check_template(c, t, &mut meter()).unwrap() else {
        panic!("small fixture exhausted")
    };
    t
}
fn all() -> Query {
    Query {
        mode: Mode::Monic,
        require: Require::All,
        seed: map([]),
    }
}
fn enumerate(
    c: &Catalogue,
    rows: &Rows,
    t: &CheckedTemplate,
    q: &Query,
    m: &mut Meter,
) -> MatchResult {
    find(
        &Instance::from_rows(c, rows).unwrap(),
        t.left(),
        q,
        Engine::Scan,
        m,
    )
    .unwrap()
}

#[test]
fn interrupted_enumeration_preserves_its_limit_and_partial_matches_at_instantiation() {
    let c = catalogue();
    let r = rows(&[node("a", "1"), node("b", "2")]);
    let t = admitted(&c, node_template());
    let q = all();
    let mut m = Meter::new(MeterLimits {
        matches: 1,
        ..limits()
    });
    let found = enumerate(&c, &r, &t, &q, &mut m);
    let Run::Unfinished(stop) = &found.result else {
        panic!("expected a real partial enumeration")
    };
    assert_eq!(stop.limit, Limit::Matches);
    assert_eq!(stop.found.len(), 1);
    let result = instantiate(&scope(&c), &r, &t, &q, &Selection::ForEach, &found, &mut m);
    assert_eq!(result, Ok(Run::Unfinished(stop.clone())));
}

#[test]
fn empty_foreach_checks_the_ground_path_equation_before_returning_no_steps() {
    let c = catalogue();
    let r = rows(&[node("a", "1"), node("b", "2"), link("edge", "a", "b")]);
    let t = admitted(&c, node_template());
    let q = Query {
        seed: map([("k".into(), Value::Const(Const::key("Node", "absent")))]),
        ..all()
    };
    let found = enumerate(&c, &r, &t, &q, &mut meter());
    assert_eq!(found.result, Run::Finished(Matches::NoMatch));
    let expected_error = apply_rule2(c.schema(), &r, &rule(&[], &[], &[])).unwrap_err();
    assert!(matches!(
        expected_error,
        DpoRefusal::Invalid {
            stage: DpoStage::Base,
            ..
        }
    ));
    assert_eq!(
        instantiate_detailed(
            &scope(&c),
            &r,
            &t,
            &q,
            &Selection::ForEach,
            &found,
            &mut meter()
        ),
        Err(expected_error)
    );
}

#[test]
fn completed_foreach_expansion_applies_in_its_reported_order() {
    let c = catalogue();
    let r = rows(&[node("a", "1"), node("b", "2")]);
    let mut tpl = node_template();
    tpl.add.insert(
        "counter".into(),
        NewRow {
            relation: "Node".into(),
            key: KeyExpr::Term(Term::Const(Const::key("Node", "counter"))),
            fields: map([("n".into(), Term::Const(Const::int(0)))]),
        },
    );
    let t = admitted(&c, tpl);
    let q = all();
    let found = enumerate(&c, &r, &t, &q, &mut meter());
    let result = instantiate_detailed(
        &scope(&c),
        &r,
        &t,
        &q,
        &Selection::ForEach,
        &found,
        &mut meter(),
    );
    match result {
        Err(DpoRefusal::KeyOccupied(id)) => assert_eq!(id, node("counter", "0").id),
        Ok(Run::Finished(steps)) => {
            assert_eq!(steps.len(), 2);
            let mut cursor = r;
            for (i, step) in steps.iter().enumerate() {
                cursor = apply_rule2(c.schema(), &cursor, step).unwrap_or_else(|error| {
                    panic!("finished expansion cannot apply step {}: {error:?}", i + 1)
                });
            }
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
}

#[test]
fn interface_arrow_target_must_be_a_member_of_the_interface() {
    let c = catalogue();
    let target = node("a", "1");
    let edge = link("e", "a", "a");
    let both = [target, edge.clone()];
    let result = apply_rule2(c.schema(), &rows(&both), &rule(&both, &[edge], &both));
    assert!(
        matches!(
            result,
            Err(DpoRefusal::InvalidInterface { .. }
                | DpoRefusal::Dangling {
                    stage: DpoStage::Interface,
                    ..
                })
        ),
        "non-closed K was classified as {result:?}"
    );
}

#[test]
fn deleting_a_read_dependency_does_not_report_reuse_of_a_freed_key() {
    let c = catalogue();
    let n = node("a", "1");
    let r = rows(std::slice::from_ref(&n));
    let one = std::slice::from_ref(&n);
    let delete = rule(one, &[], &[]);
    let read = rule(one, one, one);
    let Indep::Conflict { reason, rows } =
        independent_rows(c.schema(), &r, &delete, &read, OrderMode::Sequential)
    else {
        panic!("reader needs the deleted row")
    };
    assert_eq!(rows, BTreeSet::from([n.id]));
    assert_ne!(reason, "freed_key_reuse", "the reader has no addition");
}

#[test]
fn template_body_field_visits_use_the_same_work_allowance_as_standalone_admission() {
    let c = catalogue();
    let t = Template {
        left: Pattern {
            vars: map([]),
            tests: BTreeSet::new(),
            rows: map([(
                "source".into(),
                Atom {
                    relation: "Link".into(),
                    key: Term::Const(Const::key("Link", "edge")),
                    fields: map([
                        ("a".into(), Term::Const(Const::key("Node", "n"))),
                        ("b".into(), Term::Const(Const::key("Node", "n"))),
                    ]),
                },
            )]),
        },
        keep: BTreeSet::new(),
        set_attrs: map([]),
        add: map([]),
        preserved_alias_groups: vec![],
    };
    let limited = || {
        Meter::new(MeterLimits {
            work: 2,
            ..limits()
        })
    };
    assert!(matches!(
        check_pattern(&c, t.left.clone(), &mut limited()).unwrap(),
        Run::Unfinished(_)
    ));
    let mut m = limited();
    let result = check_template(&c, t, &mut m).unwrap();
    assert!(
        matches!(
            result,
            Run::Unfinished(Stop {
                limit: Limit::Work,
                ..
            })
        ),
        "template finished={} with {} work units",
        matches!(result, Run::Finished(_)),
        m.used().work
    );
}

#[test]
fn a_template_checked_before_catalogue_evolution_requires_readmission_at_the_new_scope() {
    let original = catalogue();
    let mut evolved_schema = original.schema().clone();
    evolved_schema
        .relations
        .insert("Comment".into(), relation(&[], &[]));
    let evolved = Catalogue::new(evolved_schema).unwrap();
    assert_ne!(original.digest(), evolved.digest());
    let r = rows(&[node("a", "1")]);
    let q = all();
    let mut spec = node_template();
    spec.keep.clear();
    let t = admitted(&original, spec.clone());
    let original_matches = enumerate(&original, &r, &t, &q, &mut meter());
    let current_t = admitted(&evolved, spec);
    let current_matches = enumerate(&evolved, &r, &current_t, &q, &mut meter());
    let fresh = instantiate_detailed(
        &scope(&evolved),
        &r,
        &current_t,
        &q,
        &Selection::ForEach,
        &current_matches,
        &mut meter(),
    );
    assert!(matches!(fresh, Ok(Run::Finished(steps)) if steps.len() == 1));
    let stale = instantiate_detailed(
        &scope(&evolved),
        &r,
        &t,
        &q,
        &Selection::ForEach,
        &original_matches,
        &mut meter(),
    );
    assert!(
        stale.is_err(),
        "template from previous catalogue yielded {stale:?}"
    );
}

#[test]
fn an_old_selection_with_a_changed_match_set_is_refused_and_a_genuine_empty_set_expands() {
    let c = catalogue();
    let old = rows(&[node("a", "1")]);
    let current = rows(&[node("a", "1"), node("b", "2")]);
    let t = admitted(&c, node_template());
    let q = all();
    let old_result = enumerate(&c, &old, &t, &q, &mut meter());
    assert!(matches!(
        instantiate_detailed(
            &scope(&c),
            &current,
            &t,
            &q,
            &Selection::ForEach,
            &old_result,
            &mut meter()
        ),
        Err(DpoRefusal::SelectionMismatch(_))
    ));
    let empty = Rows::new();
    let negative = enumerate(&c, &empty, &t, &q, &mut meter());
    assert_eq!(
        instant_or_err(&c, &empty, &t, &q, &Selection::ForEach, &negative),
        Ok(Run::Finished(vec![]))
    );
    assert!(matches!(
        instant_or_err(
            &c,
            &empty,
            &t,
            &q,
            &Selection::Explicit(Digest::from_bytes([32; 32])),
            &negative
        ),
        Err(DpoRefusal::SelectionMismatch(_))
    ));
    let q = Query {
        require: Require::Unique,
        ..q
    };
    let negative = enumerate(&c, &empty, &t, &q, &mut meter());
    assert!(matches!(
        instant_or_err(&c, &empty, &t, &q, &Selection::Unique, &negative),
        Err(DpoRefusal::SelectionMismatch(_))
    ));
}

#[allow(clippy::result_large_err)]
fn instant_or_err(
    c: &Catalogue,
    rows: &Rows,
    t: &CheckedTemplate,
    q: &Query,
    sel: &Selection,
    result: &MatchResult,
) -> Result<Run<Vec<Rule2>>, DpoRefusal> {
    instantiate_detailed(&scope(c), rows, t, q, sel, result, &mut meter())
}

#[test]
#[allow(clippy::result_large_err)]
fn pure_row_independence_agrees_with_both_concrete_orders_on_the_fixture_grid() {
    let c = catalogue();
    let a = node("a", "1");
    let b = node("b", "2");
    let e = link("edge", "a", "a");
    let mut rules = vec![rule(&[], &[], &[])];
    for item in [&a, &b] {
        let one = std::slice::from_ref(item);
        rules.extend([
            rule(one, one, one),
            rule(one, &[], &[]),
            rule(&[], &[], one),
            rule(
                one,
                &[Row {
                    id: item.id.clone(),
                    fields: map([]),
                }],
                &[node(&item.id.key, "8")],
            ),
        ]);
    }
    let closed = [a.clone(), e.clone()];
    let target = std::slice::from_ref(&a);
    rules.extend([rule(&closed, target, target), rule(target, target, &closed)]);
    let bases = [
        rows(&[]),
        rows(target),
        rows(&[a.clone(), b.clone()]),
        rows(&[a.clone(), b.clone(), e]),
    ];
    let mut confirmed = 0;
    let mut conflicts = 0;
    for base in &bases {
        for first in &rules {
            for second in &rules {
                let compose = |a, b| {
                    apply_rule2(c.schema(), base, a)
                        .and_then(|next| apply_rule2(c.schema(), &next, b))
                };
                let ab = compose(first, second);
                let ba = compose(second, first);
                let commute = matches!((&ab, &ba), (Ok(ab), Ok(ba)) if ab == ba);
                assert_eq!(
                    independent_rows(c.schema(), base, first, second, OrderMode::Sequential)
                        == Indep::Confirmed,
                    commute
                );
                if independent_rows(c.schema(), base, first, second, OrderMode::Parallel)
                    == Indep::Confirmed
                {
                    assert!(commute);
                    confirmed += 1;
                } else {
                    conflicts += 1;
                }
            }
        }
    }
    assert!(confirmed > 0 && conflicts > 0);
}
