use std::collections::BTreeMap;

use brix_csets_oracle::{
    equality::{self, Cause, Egd, Event, Occurrence, Origin, Outcome},
    model::{Atom, Const, Pattern, RowKey, Sort, SymRow, Term, Value},
};

fn key(relation: &str, value: &str) -> Value {
    Value::Const(Const {
        sort: Sort::Key(relation.into()),
        text: value.into(),
    })
}
fn strv(value: &str) -> Value {
    Value::Const(Const {
        sort: Sort::Attr(brix_csets_oracle::model::Attr::Str),
        text: value.into(),
    })
}
fn occurrence(
    event: u64,
    label: &str,
    relation: &str,
    row_key: Value,
    field: &str,
    field_value: Value,
) -> Occurrence {
    let id = RowKey {
        relation: relation.into(),
        key: row_key,
    };
    Occurrence {
        support: vec![Origin::Head {
            event,
            label: label.into(),
            row: id.clone(),
        }],
        row: SymRow {
            id,
            fields: BTreeMap::from([(field.into(), field_value)]),
        },
    }
}

#[test]
fn same_key_rigid_conflict_has_ordered_values_and_least_labelled_support() {
    let rows = vec![
        occurrence(1, "head-a", "R", key("R", "k"), "value", strv("a")),
        occurrence(2, "head-b", "R", key("R", "k"), "value", strv("a")),
        occurrence(3, "head-c", "R", key("R", "k"), "value", strv("z")),
    ];
    let Outcome::Contradicted {
        events, conflict, ..
    } = equality::close(rows, &[], 10)
    else {
        panic!("expected rigid FD conflict")
    };
    let Event::Conflict { cause, a, b } = *conflict else {
        panic!("expected conflict event")
    };
    assert_eq!(a.text, "a");
    assert_eq!(b.text, "z");
    let Cause::KeyFd {
        relation,
        key: got_key,
        field,
        support,
    } = cause
    else {
        panic!("expected key FD cause")
    };
    assert_eq!(relation, "R");
    assert_eq!(got_key, key("R", "k"));
    assert_eq!(field, "value");
    assert_eq!(support.len(), 2);
    assert!(matches!(&support[0], Origin::Head { event: 1, label, .. } if label == "head-a"));
    assert!(matches!(&support[1], Origin::Head { event: 3, label, .. } if label == "head-c"));
    assert_eq!(events.len(), 1);
}

#[test]
fn null_to_constant_egd_merge_restarts_and_finds_secondary_key_fd_conflict() {
    let null = Value::Null(brix_csets_oracle::model::Null {
        sort: Sort::Key("R".into()),
        birth: [1; 32],
    });
    let mut vars = BTreeMap::new();
    vars.insert("left".into(), Sort::Key("R".into()));
    vars.insert("right".into(), Sort::Key("R".into()));
    let body = Pattern {
        vars,
        rows: BTreeMap::from([
            (
                "a".into(),
                Atom {
                    relation: "R".into(),
                    key: Term::Var("left".into()),
                    fields: BTreeMap::from([("value".into(), Term::Var("av".into()))]),
                },
            ),
            (
                "b".into(),
                Atom {
                    relation: "R".into(),
                    key: Term::Var("right".into()),
                    fields: BTreeMap::from([("value".into(), Term::Var("bv".into()))]),
                },
            ),
        ]),
        tests: Vec::new(),
    };
    // Include the ranged attribute variables (the EGD does not use them in
    // its conclusion, but the pattern still binds every declared variable).
    let mut body = body;
    body.vars
        .insert("av".into(), Sort::Attr(brix_csets_oracle::model::Attr::Str));
    body.vars
        .insert("bv".into(), Sort::Attr(brix_csets_oracle::model::Attr::Str));
    let egd = Egd {
        id: [7; 32],
        body,
        a: Term::Var("left".into()),
        b: Term::Var("right".into()),
    };
    let rows = vec![
        occurrence(0, "null-key", "R", null.clone(), "value", strv("alpha")),
        occurrence(1, "constant-key", "R", key("R", "k"), "value", strv("beta")),
    ];
    let Outcome::Contradicted {
        events, conflict, ..
    } = equality::close(rows, &[egd], 10)
    else {
        panic!("expected secondary FD conflict")
    };
    let Event::Conflict {
        cause: Cause::KeyFd {
            key: conflict_key, ..
        },
        a,
        b,
    } = *conflict
    else {
        panic!("expected key FD conflict event")
    };
    assert_eq!(events.len(), 2, "one null merge, then one rigid conflict");
    assert!(
        matches!(&events[0], Event::Merge { cause: Cause::Egd { constraint, .. }, representative: Value::Const(c), .. } if *constraint == [7; 32] && c.text == "k")
    );
    assert_eq!(conflict_key, key("R", "k"));
    assert_eq!((a.text.as_str(), b.text.as_str()), ("alpha", "beta"));
}

#[test]
fn equality_budget_stop_does_not_claim_closure_after_a_merge() {
    let null = Value::Null(brix_csets_oracle::model::Null {
        sort: Sort::Key("R".into()),
        birth: [2; 32],
    });
    // A real same-key merge is already queued. With zero event allowance,
    // closure must preserve an unfinished checkpoint instead of claiming the
    // rows are a fixed point.
    let rows = vec![
        occurrence(0, "null", "R", key("R", "k"), "value", null),
        occurrence(1, "literal", "R", key("R", "k"), "value", strv("a")),
    ];
    let Outcome::Unfinished {
        events, frontier, ..
    } = equality::close(rows, &[], 0)
    else {
        panic!("zero budget cannot claim saturation")
    };
    assert!(events.is_empty());
    assert_eq!(frontier.phase, "equality_closure");
}

#[test]
fn canonical_support_uses_numeric_event_order_before_labels() {
    let rows = vec![
        occurrence(10, "later", "R", key("R", "k"), "value", strv("a")),
        occurrence(2, "earlier", "R", key("R", "k"), "value", strv("z")),
    ];
    let Outcome::Contradicted { conflict, .. } = equality::close(rows, &[], 2) else {
        panic!("expected conflict")
    };
    let Event::Conflict {
        cause: Cause::KeyFd { support, .. },
        ..
    } = *conflict
    else {
        panic!("expected key FD conflict event")
    };
    assert!(matches!(&support[0], Origin::Head { event: 2, label, .. } if label == "earlier"));
    assert!(matches!(&support[1], Origin::Head { event: 10, label, .. } if label == "later"));
}
