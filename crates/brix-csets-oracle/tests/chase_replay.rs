use brix_csets_oracle::{
    chase::{self, ReplayError, Rule, Run},
    matcher::Inst,
    model::{Atom, Attr, Const, Map, Pattern, RowKey, Sort, SymRow, Term, Value},
};

fn pat(relation: &str, key: Term, vars: Map<Sort>, fields: Map<Term>) -> Pattern {
    Pattern {
        vars,
        rows: Map::from([(
            "r".into(),
            Atom {
                relation: relation.into(),
                key,
                fields,
            },
        )]),
        tests: Vec::new(),
    }
}

fn constant(sort: Sort, text: &str) -> Const {
    Const {
        sort,
        text: text.into(),
    }
}

fn var(name: &str) -> Term {
    Term::Var(name.into())
}

fn source() -> Inst {
    Inst {
        rows: vec![SymRow {
            id: RowKey {
                relation: "S".into(),
                key: Value::Const(constant(Sort::Key("S".into()), "s")),
            },
            fields: Map::new(),
        }],
    }
}

fn rules() -> [Rule; 2] {
    let sort_s = Sort::Key("S".into());
    let sort_r = Sort::Key("R".into());
    let body = pat("S", var("s"), Map::from([("s".into(), sort_s)]), Map::new());
    let specific = Rule::new(
        body.clone(),
        pat(
            "R",
            Term::Const(constant(sort_r.clone(), "k")),
            Map::new(),
            Map::new(),
        ),
        Map::new(),
    );
    let exists = Map::from([("z".into(), sort_r)]);
    let existential = Rule::new(body, pat("R", var("z"), exists.clone(), Map::new()), exists);
    [existential, specific]
}

fn existential_chain() -> (Inst, [Rule; 1]) {
    let key = Sort::Key("R".into());
    let text = Sort::Attr(Attr::Str);
    let body = pat(
        "R",
        var("i"),
        Map::from([("i".into(), key.clone()), ("out".into(), text.clone())]),
        Map::from([("outgoing".into(), var("out"))]),
    );
    let head = pat(
        "R",
        var("j"),
        Map::from([
            ("j".into(), key.clone()),
            ("out".into(), text.clone()),
            ("fresh".into(), text.clone()),
        ]),
        Map::from([
            ("incoming".into(), var("out")),
            ("outgoing".into(), var("fresh")),
        ]),
    );
    let rule = Rule::new(
        body,
        head,
        Map::from([("j".into(), key.clone()), ("fresh".into(), text.clone())]),
    );
    let root = SymRow {
        id: RowKey {
            relation: "R".into(),
            key: Value::Const(constant(key, "root")),
        },
        fields: Map::from([
            (
                "incoming".into(),
                Value::Const(constant(text.clone(), "outside")),
            ),
            ("outgoing".into(), Value::Const(constant(text, "root"))),
        ]),
    };
    (Inst { rows: vec![root] }, [rule])
}

#[test]
fn canonical_specific_firing_is_replayed_and_wrong_priority_rejected() {
    let input = source();
    let [existential, full] = rules();
    let rules = [existential.clone(), full.clone()];
    let Run::Saturated(trace) = chase::chase(&input, &rules, 1) else {
        panic!("one firing suffices")
    };
    assert_eq!(trace.events.len(), 1);
    assert_eq!(trace.events[0].rule, full.id);
    let replayed = chase::verify_log(&input, &rules, &trace.events).unwrap();
    assert_eq!(replayed.events, trace.events);
    assert_eq!(replayed.target.rows, trace.target.rows);
    assert_eq!(
        chase::verify_log(&input, &rules, &[]).unwrap_err(),
        ReplayError::Truncated { at: 0 }
    );

    // Both firings can be individually active and lead to saturation, but
    // full-before-existential priority suppresses the first one in this trace.
    let trigger = trace.events[0].trigger.clone();
    let mut alternate_target = input.clone();
    assert!(!chase::is_saturated(
        &alternate_target,
        std::slice::from_ref(&existential)
    ));
    let alternate = chase::fire(&existential, trigger);
    alternate_target.rows.extend(alternate.rows.clone());
    assert!(!chase::is_saturated(
        &alternate_target,
        std::slice::from_ref(&full)
    ));
    alternate_target.rows.extend(trace.events[0].rows.clone());
    assert!(chase::is_saturated(&alternate_target, &rules));
    assert_eq!(
        chase::verify_log(&input, &rules, &[alternate, trace.events[0].clone()]).unwrap_err(),
        ReplayError::WrongNextEvent { at: 0 }
    );
}

#[test]
fn zero_firings_preserves_the_unfinished_checkpoint() {
    let input = source();
    let rules = rules();
    let Run::Unfinished {
        checkpoint,
        events,
        frontier,
    } = chase::chase(&input, &rules, 0)
    else {
        panic!("zero budget must stop before an active firing")
    };
    assert_eq!(checkpoint.rows, input.rows);
    assert!(events.is_empty());
    assert_eq!(frontier.next_rule, rules[1].id);
    assert_eq!(frontier.next_trigger.rows["r"], input.rows[0].id);
    assert!(matches!(chase::chase(&input, &[], 0), Run::Saturated(_)));
}

#[test]
fn existential_chain_stop_keeps_two_firings_and_frontier() {
    let (input, rules) = existential_chain();
    let Run::Unfinished {
        checkpoint,
        events,
        frontier,
    } = chase::chase(&input, &rules, 2)
    else {
        panic!("two firing allowance must stop an active chain")
    };
    assert_eq!(events.len(), 2);
    assert_eq!(checkpoint.rows.len(), input.rows.len() + 2);
    assert_eq!(frontier.next_rule, rules[0].id);
    assert_eq!(frontier.next_trigger.rows["r"], events[1].rows[0].id);
    assert_eq!(
        events[1].births[0].frontier["out"],
        events[0].rows[0].fields["outgoing"]
    );
    assert!(matches!(
        chase::verify_log_bounded(&input, &rules, &events, 2).unwrap(),
        Run::Unfinished { .. }
    ));
    assert_eq!(
        chase::verify_log(&input, &rules, &events).unwrap_err(),
        ReplayError::Truncated { at: 2 }
    );
}
