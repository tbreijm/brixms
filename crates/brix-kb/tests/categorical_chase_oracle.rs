//! Differential coverage for the read-only, positive TGD intersection:
//! well-typed bodies and complete heads over arrow-free relations, with no
//! denials, EGDs, path equations, or divergent same-key heads.
//!
//! The fixtures originate in oracle DTOs. When reading production results we
//! project away the goal/pin and `Keep` frame (covered by the pin tests), and
//! compare the target as a row set. Firing order, witnesses, produced rows,
//! rule digests, null IDs, and birth metadata are compared without remapping.
//! Only the firing allowance is comparable; the oracle does not meter scans.

use brix_canon::Digest;
use brix_csets_oracle::{
    chase::{self as oracle, Birth, Fire, ReplayError, Rule},
    json::{canon, parse, Limits, OErr, J},
    matcher::Inst,
    model as om,
};
use brix_kb::world::{
    categorical::{
        chase::{
            admit_read_only_spec, read_only_chase, verify_read_only_log, CheckedReadOnlySpec,
            ReadOnlyEvent, ReadOnlyFinish, ReadOnlyGoal, ReadOnlyLog, ReadOnlyResult, ReadOnlySpec,
            ReadOnlyTgd,
        },
        Catalogue, PinnedStore,
    },
    transition_contract::{
        self as tc, Limit, Meter, MeterLimits, Pin, Ref, Run, WireDoc, WorldIds,
    },
    transition_preview::{AttrType, Relation, RowId, Rows, Schema},
};

fn var(name: &str) -> om::Term {
    om::Term::Var(name.into())
}

fn key(relation: &str) -> om::Sort {
    om::Sort::Key(relation.into())
}

fn string() -> om::Sort {
    om::Sort::Attr(om::Attr::Str)
}

fn constant(sort: om::Sort, text: &str) -> om::Const {
    om::Const {
        sort,
        text: text.into(),
    }
}

fn map<T, const N: usize>(entries: [(&str, T); N]) -> om::Map<T> {
    entries.into_iter().map(|(k, v)| (k.into(), v)).collect()
}

fn atom<const N: usize>(relation: &str, key: om::Term, fields: [(&str, om::Term); N]) -> om::Atom {
    om::Atom {
        relation: relation.into(),
        key,
        fields: map(fields),
    }
}

fn pattern<const N: usize, const M: usize>(
    vars: [(&str, om::Sort); N],
    rows: [(&str, om::Atom); M],
) -> om::Pattern {
    om::Pattern {
        vars: map(vars),
        rows: map(rows),
        tests: vec![],
    }
}

fn row<const N: usize>(relation: &str, id: &str, fields: [(&str, &str); N]) -> om::SymRow {
    om::SymRow {
        id: om::RowKey {
            relation: relation.into(),
            key: om::Value::Const(constant(key(relation), id)),
        },
        fields: fields
            .into_iter()
            .map(|(name, text)| (name.into(), om::Value::Const(constant(string(), text))))
            .collect(),
    }
}

fn catalogue(relations: &[(&str, &[&str])]) -> Catalogue {
    Catalogue::new(Schema {
        relations: relations
            .iter()
            .map(|(relation, fields)| {
                (
                    (*relation).into(),
                    Relation {
                        key_field: "id".into(),
                        attributes: fields
                            .iter()
                            .map(|field| ((*field).into(), AttrType::Str))
                            .collect(),
                        arrows: Default::default(),
                    },
                )
            })
            .collect(),
        equations: vec![],
        gates: Default::default(),
    })
    .unwrap()
}

fn production_tgd(rule: &Rule) -> ReadOnlyTgd {
    let json = J::obj(vec![
        ("body", om::enc_pattern(&rule.body)),
        ("head", om::enc_pattern(&rule.head)),
        (
            "exists",
            J::Obj(
                rule.existentials
                    .iter()
                    .map(|(slot, sort)| (slot.clone(), om::enc_sort(sort)))
                    .collect(),
            ),
        ),
    ]);
    serde_json::from_slice(&canon(&json)).unwrap()
}

fn ground_rows(initial: &Inst) -> Rows {
    fn text(value: &om::Value) -> String {
        let om::Value::Const(c) = value else {
            panic!("pinned fixtures must be ground")
        };
        c.text.clone()
    }
    initial
        .rows
        .iter()
        .map(|row| {
            (
                RowId {
                    relation: row.id.relation.clone(),
                    key: text(&row.id.key),
                },
                row.fields
                    .iter()
                    .map(|(field, value)| (field.clone(), text(value)))
                    .collect(),
            )
        })
        .collect()
}

fn decode<T: serde::Serialize, U>(value: &T, oracle_decode: fn(&J, &str) -> Result<U, OErr>) -> U {
    let bytes = tc::canonical_json(value).unwrap();
    oracle_decode(&parse(&bytes, &Limits::BETA1).unwrap(), "$").unwrap()
}

fn firings(log: &ReadOnlyLog) -> Vec<Fire> {
    log.events
        .iter()
        .filter_map(|event| match event {
            ReadOnlyEvent::Keep { .. }
            | ReadOnlyEvent::Merge { .. }
            | ReadOnlyEvent::Conflict { .. } => None,
            ReadOnlyEvent::Fire {
                rule,
                witness,
                produced,
                births,
            } => Some(Fire {
                rule: *rule.as_bytes(),
                trigger: decode(witness, om::dec_match),
                rows: produced.iter().map(|r| decode(r, om::dec_symrow)).collect(),
                births: births
                    .iter()
                    .map(|birth| Birth {
                        null: om::Null {
                            sort: decode(&birth.null.sort, om::dec_sort),
                            birth: *birth.null.birth.as_bytes(),
                        },
                        rule: *birth.rule.as_bytes(),
                        slot: birth.slot.clone(),
                        frontier: birth
                            .frontier
                            .iter()
                            .map(|(name, value)| (name.clone(), decode(value, om::dec_value)))
                            .collect(),
                    })
                    .collect(),
            }),
        })
        .collect()
}

fn sorted(mut rows: Vec<om::SymRow>) -> Vec<om::SymRow> {
    rows.sort_by(|a, b| om::cmp_rowkey(&a.id, &b.id));
    rows
}

fn meter(firings: usize) -> Meter {
    Meter::new(MeterLimits {
        work: 100_000,
        bytes: 1_000_000,
        firings: firings as u64,
        unions: 100,
        rows: 1_000,
        nulls: 100,
        depth: 64,
        matches: 1_000,
        attempts: 1_000,
    })
}

struct Production {
    store: PinnedStore,
    goal: ReadOnlyGoal,
    spec: CheckedReadOnlySpec,
}

impl Production {
    fn new(catalogue: Catalogue, initial: &Inst, rules: &[Rule]) -> Self {
        let ids = WorldIds {
            schema: catalogue.digest(),
            program: Digest::from_bytes([1; 32]),
            profile: tc::doc_digest(&tc::ReplayProfile::BETA1).unwrap(),
            policy: Digest::from_bytes([2; 32]),
        };
        let pin = Pin {
            manifest_digest: Digest::from_bytes([3; 32]),
            revision_seq: 0,
            revision_digest: Digest::from_bytes([4; 32]),
        };
        let Run::Finished(spec) = admit_read_only_spec(
            &catalogue,
            ReadOnlySpec {
                target: rules.iter().map(production_tgd).collect(),
                denials: vec![],
                equalities: vec![],
            },
            &mut meter(100),
        )
        .unwrap() else {
            panic!("fixture admission exhausted")
        };
        let store =
            PinnedStore::trusted_memory(catalogue, vec![(pin, ground_rows(initial))], ids).unwrap();
        let goal = ReadOnlyGoal {
            pin,
            ids,
            spec: Ref {
                format: ReadOnlySpec::FORMAT.into(),
                digest: spec.digest(),
            },
        };
        Self { store, goal, spec }
    }

    fn chase(&self, allowance: usize) -> Run<ReadOnlyResult> {
        read_only_chase(&self.store, &self.goal, &self.spec, &mut meter(allowance)).unwrap()
    }

    fn verify(
        &self,
        log: &ReadOnlyLog,
        allowance: usize,
    ) -> Result<Run<ReadOnlyResult>, tc::InputError> {
        verify_read_only_log(
            &self.store,
            &self.goal,
            &self.spec,
            log,
            &mut meter(allowance),
        )
    }
}

fn crosscheck(
    prod: &Production,
    initial: &Inst,
    rules: &[Rule],
    expected_firings: usize,
) -> ReadOnlyResult {
    let Run::Finished(result) = prod.chase(expected_firings) else {
        panic!("production chase exhausted")
    };
    let oracle::Run::Saturated(expected) = oracle::chase(initial, rules, expected_firings) else {
        panic!("oracle chase exhausted")
    };
    assert_eq!(expected.events.len(), expected_firings);
    assert_eq!(result.finish, ReadOnlyFinish::Satisfied);
    let events = firings(&result.log);
    assert_eq!(events, expected.events);
    let target = sorted(
        result
            .target
            .iter()
            .map(|r| decode(r, om::dec_symrow))
            .collect(),
    );
    assert_eq!(target, sorted(expected.target.rows));
    let replayed = oracle::verify_log(initial, rules, &events).unwrap();
    assert_eq!(sorted(replayed.target.rows), target);
    assert_eq!(
        prod.verify(&result.log, expected_firings).unwrap(),
        Run::Finished(result.clone())
    );
    result
}

fn joined_fixture() -> (Catalogue, Inst, Vec<Rule>) {
    let catalogue = catalogue(&[
        ("Source", &["group"]),
        ("Ready", &["group"]),
        ("Link", &["group", "token"]),
        ("Marker", &["token"]),
        ("Audit", &["token"]),
        ("Receipt", &["token"]),
    ]);
    let initial = Inst {
        rows: vec![
            row("Source", "d", [("group", "not-ready")]),
            row("Source", "c", [("group", "alpha")]),
            row("Source", "b", [("group", "beta")]),
            row("Source", "a", [("group", "beta")]),
            row("Ready", "y", [("group", "alpha")]),
            row("Ready", "z", [("group", "beta")]),
        ],
    };
    let join = Rule::new(
        pattern(
            [("s", key("Source")), ("r", key("Ready")), ("g", string())],
            [
                ("a_source", atom("Source", var("s"), [("group", var("g"))])),
                ("z_ready", atom("Ready", var("r"), [("group", var("g"))])),
            ],
        ),
        pattern(
            [
                ("l", key("Link")),
                ("m", key("Marker")),
                ("g", string()),
                ("t", string()),
            ],
            [
                ("a_marker", atom("Marker", var("m"), [("token", var("t"))])),
                (
                    "z_link",
                    atom("Link", var("l"), [("group", var("g")), ("token", var("t"))]),
                ),
            ],
        ),
        map([("l", key("Link")), ("m", key("Marker")), ("t", string())]),
    );
    let audit = |group| {
        Rule::new(
            pattern(
                [("l", key("Link")), ("t", string())],
                [(
                    "link",
                    atom(
                        "Link",
                        var("l"),
                        [
                            ("group", om::Term::Const(constant(string(), group))),
                            ("token", var("t")),
                        ],
                    ),
                )],
            ),
            pattern(
                [("t", string())],
                [(
                    "audit",
                    atom(
                        "Audit",
                        om::Term::Const(constant(key("Audit"), group)),
                        [("token", var("t"))],
                    ),
                )],
            ),
            om::Map::new(),
        )
    };
    let receipt = Rule::new(
        pattern(
            [("t", string())],
            [
                (
                    "alpha",
                    atom(
                        "Audit",
                        om::Term::Const(constant(key("Audit"), "alpha")),
                        [("token", var("t"))],
                    ),
                ),
                (
                    "beta",
                    atom("Audit", om::Term::Const(constant(key("Audit"), "beta")), []),
                ),
            ],
        ),
        pattern(
            [("n", key("Receipt")), ("t", string())],
            [("receipt", atom("Receipt", var("n"), [("token", var("t"))]))],
        ),
        map([("n", key("Receipt"))]),
    );
    (
        catalogue,
        initial,
        vec![join, audit("beta"), audit("alpha"), receipt],
    )
}

#[test]
fn joined_witnesses_and_multislot_nulls_match_production_through_saturation() {
    let (catalogue, initial, rules) = joined_fixture();
    let prod = Production::new(catalogue, &initial, &rules);
    let result = crosscheck(&prod, &initial, &rules, 5);
    let events = firings(&result.log);
    assert_eq!(
        events.iter().map(|fire| fire.rule).collect::<Vec<_>>(),
        [
            rules[0].id,
            rules[1].id,
            rules[0].id,
            rules[2].id,
            rules[3].id
        ]
    );
    assert_eq!(
        events[0].trigger.rows["a_source"].key,
        om::Value::Const(constant(key("Source"), "a"))
    );
    assert_eq!(events[0].births.len(), 3);
    assert!(matches!(
        events[4].births[0].frontier["t"],
        om::Value::Null(_)
    ));
    assert_eq!(result.target.len(), initial.rows.len() + 7);
}

#[test]
fn both_replayers_reject_missing_and_individually_valid_out_of_order_firings() {
    let catalogue = catalogue(&[("Source", &[]), ("Target", &[])]);
    let initial = Inst {
        rows: vec![row("Source", "s", [])],
    };
    let body = pattern(
        [("s", key("Source"))],
        [("source", atom("Source", var("s"), []))],
    );
    let full = |id| {
        Rule::new(
            body.clone(),
            pattern(
                [],
                [(
                    "target",
                    atom("Target", om::Term::Const(constant(key("Target"), id)), []),
                )],
            ),
            om::Map::new(),
        )
    };
    let mut full_rules = [full("a"), full("b")];
    full_rules.sort_by_key(|r| r.id);
    let [first, second] = full_rules;
    // Give the existential rule a smaller digest than either full rule, so
    // digest-only scheduling would produce a different (null-bearing) result.
    let existential = (0..256)
        .map(|i| {
            let slot = format!("z{i}");
            Rule::new(
                body.clone(),
                pattern(
                    [(&slot, key("Target"))],
                    [("target", atom("Target", var(&slot), []))],
                ),
                map([(&slot, key("Target"))]),
            )
        })
        .find(|rule| rule.id < first.id)
        .expect("fixture needs a lower-digest existential rule");
    let rules = [existential, second.clone(), first.clone()];
    let prod = Production::new(catalogue, &initial, &rules);
    let result = crosscheck(&prod, &initial, &rules, 2);
    let events = firings(&result.log);
    assert_eq!([events[0].rule, events[1].rule], [first.id, second.id]);

    // Both events fire from the initial instance when considered alone, and
    // applying either one still leaves the other active. Swapping them keeps
    // all witnesses, payloads, and the final rows valid, but breaks priority.
    let mut alternate = initial.clone();
    oracle::verify_log(&alternate, &[second], &events[1..]).unwrap();
    alternate.rows.extend(events[1].rows.clone());
    oracle::verify_log(&alternate, &[first], &events[..1]).unwrap();
    alternate.rows.extend(events[0].rows.clone());
    assert!(oracle::is_saturated(&alternate, &rules));
    assert_eq!(
        sorted(alternate.rows),
        sorted(
            result
                .target
                .iter()
                .map(|r| decode(r, om::dec_symrow))
                .collect()
        )
    );

    let mut truncated = result.log.clone();
    truncated.events.pop().unwrap();
    let mut omitted = result.log.clone();
    let first_firing = initial.rows.len();
    omitted.events.remove(first_firing);
    let mut reordered = result.log;
    reordered.events.swap(first_firing, first_firing + 1);
    for (mutation, expected) in [
        (truncated, ReplayError::Truncated { at: 1 }),
        (omitted, ReplayError::WrongNextEvent { at: 0 }),
        (reordered, ReplayError::WrongNextEvent { at: 0 }),
    ] {
        assert_eq!(
            prod.verify(&mutation, 100).unwrap_err().path,
            "$.log.events"
        );
        assert_eq!(
            oracle::verify_log(&initial, &rules, &firings(&mutation)).unwrap_err(),
            expected
        );
    }
}

#[test]
fn exhausted_firing_allowances_are_unfinished_in_chase_and_replay() {
    let (catalogue, initial, rules) = joined_fixture();
    let prod = Production::new(catalogue, &initial, &rules);
    let completed = crosscheck(&prod, &initial, &rules, 5);
    let events = firings(&completed.log);
    for allowance in [0, 1] {
        let expected_checkpoint = sorted(
            initial
                .rows
                .iter()
                .chain(events[..allowance].iter().flat_map(|fire| &fire.rows))
                .cloned()
                .collect(),
        );
        for result in [
            prod.chase(allowance),
            prod.verify(&completed.log, allowance).unwrap(),
        ] {
            let Run::Unfinished(stop) = result else {
                panic!("production must not finish at {allowance} firings")
            };
            assert_eq!(stop.limit, Limit::Firings);
            assert!(!stop.unsearched.is_empty());
        }
        for result in [
            oracle::chase(&initial, &rules, allowance),
            oracle::verify_log_bounded(&initial, &rules, &events, allowance).unwrap(),
        ] {
            let oracle::Run::Unfinished {
                checkpoint,
                events: prefix,
                frontier,
            } = result
            else {
                panic!("oracle must not finish at {allowance} firings")
            };
            assert_eq!(prefix, events[..allowance]);
            assert_eq!(sorted(checkpoint.rows), expected_checkpoint);
            assert_eq!(frontier.next_rule, events[allowance].rule);
            assert_eq!(frontier.next_trigger, events[allowance].trigger);
        }
    }
}
