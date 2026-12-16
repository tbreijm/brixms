//! Independent differential and mutation coverage for staged key-FD/EGD
//! closure. The oracle uses repeated global rewriting and enumerated matches;
//! it does not call production chase or equality helpers.
use brix_canon::Digest;
use brix_csets_oracle::{
    chase::Rule as OracleRule,
    equality::{
        self, Cause as OracleCause, Egd as OracleEgd, Event as OracleEvent, Occurrence, Origin,
        Outcome as OracleOutcome,
    },
    json::{Limits, OErr, J},
    matcher::{self as oracle_matcher, Inst},
    model as om,
};
use brix_kb::world::{
    categorical::{chase::*, Catalogue, PinnedStore},
    transition_contract::{self as tc, WireDoc},
    transition_preview::{AttrType, Relation, RowId, Rows, Schema},
};
use std::collections::BTreeMap;

fn str_sort() -> om::Sort {
    om::Sort::Attr(om::Attr::Str)
}
fn key_sort(r: &str) -> om::Sort {
    om::Sort::Key(r.into())
}
fn v(s: &str) -> om::Term {
    om::Term::Var(s.into())
}
fn c(sort: om::Sort, text: &str) -> om::Term {
    om::Term::Const(om::Const {
        sort,
        text: text.into(),
    })
}
fn ptn<const NV: usize, const NR: usize>(
    vars: [(&str, om::Sort); NV],
    rows: [(&str, om::Atom); NR],
) -> om::Pattern {
    om::Pattern {
        vars: vars.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        rows: rows.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        tests: vec![],
    }
}
fn atom<const NF: usize>(
    relation: &str,
    key: om::Term,
    fields: [(&str, om::Term); NF],
) -> om::Atom {
    om::Atom {
        relation: relation.into(),
        key,
        fields: fields.into_iter().map(|(k, v)| (k.into(), v)).collect(),
    }
}
fn schema() -> Catalogue {
    Catalogue::new(Schema {
        relations: BTreeMap::from([
            (
                "S".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::new(),
                },
            ),
            (
                "R".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::from([("x".into(), AttrType::Str)]),
                    arrows: BTreeMap::new(),
                },
            ),
        ]),
        equations: vec![],
        gates: BTreeMap::new(),
    })
    .unwrap()
}
fn initial_source() -> Inst {
    Inst {
        rows: vec![om::SymRow {
            id: om::RowKey {
                relation: "S".into(),
                key: om::Value::Const(om::Const {
                    sort: key_sort("S"),
                    text: "s".into(),
                }),
            },
            fields: BTreeMap::new(),
        }],
    }
}
fn rigid_rules() -> Vec<OracleRule> {
    let body = ptn([], [("s", atom("S", c(key_sort("S"), "s"), []))]);
    let head_row = atom("R", c(key_sort("R"), "k"), [("x", c(str_sort(), "a"))]);
    let first = ptn([], [("a-left", head_row.clone()), ("a-right", head_row)]);
    let second = ptn(
        [],
        [(
            "b-head",
            atom("R", c(key_sort("R"), "k"), [("x", c(str_sort(), "z"))]),
        )],
    );
    vec![
        OracleRule::new(body.clone(), first, BTreeMap::new()),
        OracleRule::new(body, second, BTreeMap::new()),
    ]
}
fn oracle_to_prod<U: serde::de::DeserializeOwned>(v: &J) -> U {
    let bytes = brix_csets_oracle::json::canon(v);
    serde_json::from_slice(&bytes).expect("production DTO shape")
}
fn production_tgd(rule: &OracleRule) -> ReadOnlyTgd {
    let body = om::enc_pattern(&rule.body);
    let head = om::enc_pattern(&rule.head);
    let exists = J::Obj(
        rule.existentials
            .iter()
            .map(|(k, v)| (k.clone(), om::enc_sort(v)))
            .collect(),
    );
    oracle_to_prod(&J::obj(vec![
        ("body", body),
        ("head", head),
        ("exists", exists),
    ]))
}
fn production_egd(egd: &OracleEgd) -> ReadOnlyEgd {
    oracle_to_prod(&J::obj(vec![
        ("body", om::enc_pattern(&egd.body)),
        ("a", om::enc_term(&egd.a)),
        ("b", om::enc_term(&egd.b)),
    ]))
}
fn pinned_rows(input: &Inst) -> Rows {
    input
        .rows
        .iter()
        .map(|r| {
            let om::Value::Const(k) = &r.id.key else {
                panic!("initial pins are ground")
            };
            let fields = r
                .fields
                .iter()
                .map(|(f, v)| {
                    let om::Value::Const(c) = v else {
                        panic!("initial fields are ground")
                    };
                    (f.clone(), c.text.clone())
                })
                .collect();
            (
                RowId {
                    relation: r.id.relation.clone(),
                    key: k.text.clone(),
                },
                fields,
            )
        })
        .collect()
}
fn meter(unions: u64) -> tc::Meter {
    tc::Meter::new(tc::MeterLimits {
        work: 1_000_000,
        bytes: 1_000_000,
        rows: 10_000,
        matches: 10_000,
        attempts: 10_000,
        depth: 100,
        firings: 1_000,
        unions,
        nulls: 1_000,
    })
}
struct Prod {
    store: PinnedStore,
    goal: ReadOnlyGoal,
    spec: CheckedReadOnlySpec,
    pin: tc::Pin,
}
impl Prod {
    fn new(input: &Inst, rules: &[OracleRule], egds: &[OracleEgd]) -> Self {
        let cat = schema();
        let d = Digest::from_bytes([1; 32]);
        let pin = tc::Pin {
            manifest_digest: d,
            revision_seq: 0,
            revision_digest: Digest::from_bytes([2; 32]),
        };
        let ids = tc::WorldIds {
            schema: cat.digest(),
            program: d,
            profile: tc::doc_digest(&tc::ReplayProfile::BETA1).unwrap(),
            policy: Digest::from_bytes([3; 32]),
        };
        let store =
            PinnedStore::trusted_memory(cat.clone(), vec![(pin, pinned_rows(input))], ids).unwrap();
        let spec = match admit_read_only_spec(
            &cat,
            ReadOnlySpec {
                target: rules.iter().map(production_tgd).collect(),
                denials: vec![],
                equalities: egds.iter().map(production_egd).collect(),
            },
            &mut meter(100),
        )
        .unwrap()
        {
            tc::Run::Finished(s) => s,
            tc::Run::Unfinished(s) => panic!("admission stopped: {s:?}"),
        };
        let goal = ReadOnlyGoal {
            pin,
            ids,
            spec: tc::Ref {
                format: ReadOnlySpec::FORMAT.into(),
                digest: spec.digest(),
            },
        };
        Self {
            store,
            goal,
            spec,
            pin,
        }
    }
    fn chase(&self, unions: u64) -> Result<tc::Run<ReadOnlyResult>, tc::InputError> {
        read_only_chase(&self.store, &self.goal, &self.spec, &mut meter(unions))
    }
    fn verify(&self, log: &ReadOnlyLog) -> Result<tc::Run<ReadOnlyResult>, tc::InputError> {
        verify_read_only_log(&self.store, &self.goal, &self.spec, log, &mut meter(100))
    }
}
fn decode<T: serde::Serialize, U>(value: &T, f: fn(&J, &str) -> Result<U, OErr>) -> U {
    let bytes = tc::canonical_json(value).unwrap();
    f(
        &brix_csets_oracle::json::parse(&bytes, &Limits::BETA1).unwrap(),
        "$",
    )
    .unwrap()
}
fn oracle_occurrences(input: &Inst, rules: &[OracleRule], log: &ReadOnlyLog) -> Vec<Occurrence> {
    let body_query = om::Query {
        mode: om::Mode::Arbitrary,
        require: om::Require::All,
        seed: BTreeMap::new(),
    };
    let mut ordered = rules
        .iter()
        .map(|r| {
            let matches = oracle_matcher::all_matches(input, &r.body, &body_query).unwrap();
            (r, matches[0].clone())
        })
        .collect::<Vec<_>>();
    ordered.sort_by(|(a, am), (b, bm)| {
        (!a.existentials.is_empty(), a.id)
            .cmp(&(!b.existentials.is_empty(), b.id))
            .then_with(|| om::cmp_match(am, bm))
    });
    let fire_events = log
        .events
        .iter()
        .filter(|e| matches!(e, ReadOnlyEvent::Fire { .. }))
        .count();
    assert_eq!(fire_events, ordered.len());
    let mut out = Vec::new();
    for ((rule, witness), event) in ordered.into_iter().zip(
        log.events
            .iter()
            .filter(|e| matches!(e, ReadOnlyEvent::Fire { .. })),
    ) {
        let ReadOnlyEvent::Fire {
            rule: actual,
            witness: actual_witness,
            produced,
            births,
        } = event
        else {
            unreachable!()
        };
        assert_eq!(
            *actual.as_bytes(),
            rule.id,
            "actual rule id differs for oracle rule {:?}",
            rule.body
        );
        assert_eq!(decode(actual_witness, om::dec_match), witness);
        let expected = brix_csets_oracle::chase::fire(rule, witness.clone());
        let produced: Vec<om::SymRow> =
            produced.iter().map(|r| decode(r, om::dec_symrow)).collect();
        assert_eq!(produced, expected.rows);
        let births: Vec<_> = births
            .iter()
            .map(|birth| brix_csets_oracle::chase::Birth {
                null: om::Null {
                    sort: decode(&birth.null.sort, om::dec_sort),
                    birth: *birth.null.birth.as_bytes(),
                },
                rule: *birth.rule.as_bytes(),
                slot: birth.slot.clone(),
                frontier: birth
                    .frontier
                    .iter()
                    .map(|(n, v)| (n.clone(), decode(v, om::dec_value)))
                    .collect(),
            })
            .collect();
        assert_eq!(
            births, expected.births,
            "null preimage/birth metadata differs from independent Doc oracle"
        );
        let prod_event_index = log
            .events
            .iter()
            .position(|e| std::ptr::eq(e, event))
            .unwrap() as u64;
        let mut env = witness.bindings.clone();
        for birth in &expected.births {
            env.insert(birth.slot.clone(), om::Value::Null(birth.null.clone()));
        }
        for (label, atom) in &rule.head.rows {
            let row = expected
                .rows
                .iter()
                .find(|r| {
                    r.id.relation == atom.relation
                        && r.id.key
                            == match &atom.key {
                                om::Term::Const(c) => om::Value::Const(c.clone()),
                                om::Term::Var(name) => env[name].clone(),
                            }
                })
                .unwrap()
                .clone();
            out.push(Occurrence {
                support: vec![Origin::Head {
                    event: prod_event_index,
                    label: label.clone(),
                    row: row.id.clone(),
                }],
                row,
            });
        }
    }
    out
}
fn assert_keyfd_cause(production: &ReadOnlyEqualityCause, oracle: &OracleCause) {
    let (
        ReadOnlyEqualityCause::KeyFd {
            relation: pr,
            key: pk,
            field: pf,
            support: ps,
        },
        OracleCause::KeyFd {
            relation: or,
            key: ok,
            field: of,
            support: os,
        },
    ) = (production, oracle)
    else {
        panic!("key-FD cause expected")
    };
    assert_eq!(pr, or);
    assert_eq!(decode(pk, om::dec_value), *ok);
    assert_eq!(pf, of);
    let expected: Vec<_> = os
        .iter()
        .map(|o| match o {
            Origin::Head { event, label, .. } => ReadOnlyOrigin {
                event: *event,
                label: label.clone(),
            },
            Origin::Frame { .. } => panic!("no frame support in this fixture"),
        })
        .collect();
    assert_eq!(ps, &expected);
}

#[test]
fn staged_same_key_rigid_conflict_matches_oracle_and_rejects_replay_mutations() {
    let initial = initial_source();
    let rules = rigid_rules();
    let prod = Prod::new(&initial, &rules, &[]);
    let tc::Run::Finished(result) = prod.chase(100).unwrap() else {
        panic!("adequate budget")
    };
    let occurrences = oracle_occurrences(&initial, &rules, &result.log);
    let OracleOutcome::Contradicted {
        events: oracle_events,
        conflict,
        ..
    } = equality::close(occurrences, &[], 10)
    else {
        panic!("oracle expected rigid conflict")
    };
    let OracleEvent::Conflict {
        cause: oc,
        a: oa,
        b: ob,
    } = *conflict
    else {
        panic!("expected oracle conflict event")
    };
    let equality_events: Vec<_> = result
        .log
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                ReadOnlyEvent::Merge { .. } | ReadOnlyEvent::Conflict { .. }
            )
        })
        .collect();
    assert_eq!(equality_events.len(), 1);
    let ReadOnlyEvent::Conflict { scope, cause, a, b } = equality_events[0] else {
        panic!("conflict expected")
    };
    assert_eq!(scope.goal, result.log.goal);
    assert_eq!(scope.target, prod.pin);
    assert_keyfd_cause(cause, &oc);
    assert_eq!((&a.text, &b.text), (&oa.text, &ob.text));
    assert!(matches!(result.finish, ReadOnlyFinish::Contradicted { .. }));
    assert!(matches!(
        prod.verify(&result.log).unwrap(),
        tc::Run::Finished(_)
    ));
    assert_eq!(oracle_events.len(), 1);

    // Both same-valued left head labels support the collision; changing to the
    // other valid support is semantically plausible but not canonical.
    let mut alternate = result.log.clone();
    let Some(ReadOnlyEvent::Conflict {
        cause: ReadOnlyEqualityCause::KeyFd { support, .. },
        ..
    }) = alternate.events.last_mut()
    else {
        panic!()
    };
    assert_eq!(support.len(), 2);
    let chosen = support
        .iter_mut()
        .find(|origin| origin.label == "a-left")
        .expect("oracle chose canonical a-left support");
    chosen.label = "a-right".into();
    assert!(
        prod.verify(&alternate).is_err(),
        "alternate valid support must fail replay"
    );
    let mut omitted = result.log.clone();
    omitted.events.pop();
    assert!(
        prod.verify(&omitted).is_err(),
        "omitted equality cannot claim completion"
    );
    let bounded = equality::close(oracle_occurrences(&initial, &rules, &result.log), &[], 0);
    assert!(
        matches!(bounded, OracleOutcome::Unfinished { .. }),
        "bounded oracle must not claim closure"
    );
}

#[test]
fn null_to_constant_egd_merge_restarts_into_secondary_fd_conflict() {
    let initial = initial_source();
    let body = ptn([], [("s", atom("S", c(key_sort("S"), "s"), []))]);
    let literal = OracleRule::new(
        body.clone(),
        ptn(
            [],
            [(
                "literal",
                atom("R", c(key_sort("R"), "k"), [("x", c(str_sort(), "beta"))]),
            )],
        ),
        BTreeMap::new(),
    );
    let existential = OracleRule::new(
        body,
        ptn(
            [("z", key_sort("R"))],
            [("exist", atom("R", v("z"), [("x", c(str_sort(), "alpha"))]))],
        ),
        BTreeMap::from([("z".into(), key_sort("R"))]),
    );
    let mut vars = BTreeMap::from([
        ("a".into(), key_sort("R")),
        ("b".into(), key_sort("R")),
        ("x".into(), str_sort()),
        ("y".into(), str_sort()),
    ]);
    let egd_body = om::Pattern {
        vars: std::mem::take(&mut vars),
        rows: BTreeMap::from([
            ("left".into(), atom("R", v("a"), [("x", v("x"))])),
            ("right".into(), atom("R", v("b"), [("x", v("y"))])),
        ]),
        tests: vec![],
    };
    let egd = OracleEgd::new(egd_body, v("a"), v("b"));
    let rules = vec![literal, existential];
    let prod = Prod::new(&initial, &rules, std::slice::from_ref(&egd));
    let tc::Run::Finished(result) = prod.chase(100).unwrap() else {
        panic!("adequate budget")
    };
    let occurrences = oracle_occurrences(&initial, &rules, &result.log);
    let equality_offset = result
        .log
        .events
        .iter()
        .position(|e| {
            matches!(
                e,
                ReadOnlyEvent::Merge { .. } | ReadOnlyEvent::Conflict { .. }
            )
        })
        .unwrap() as u64;
    let OracleOutcome::Contradicted {
        events: expected,
        conflict,
        ..
    } = equality::close_at(occurrences, std::slice::from_ref(&egd), 10, equality_offset)
    else {
        panic!("oracle expected secondary conflict")
    };
    let OracleEvent::Conflict {
        cause: fc,
        a: fa,
        b: fb,
    } = *conflict
    else {
        panic!("expected oracle conflict event")
    };
    let actual: Vec<_> = result
        .log
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                ReadOnlyEvent::Merge { .. } | ReadOnlyEvent::Conflict { .. }
            )
        })
        .collect();
    assert_eq!(actual.len(), 2);
    let (
        ReadOnlyEvent::Merge {
            cause:
                ReadOnlyEqualityCause::Egd {
                    constraint,
                    witness,
                    support,
                },
            a,
            b,
            representative,
        },
        ReadOnlyEvent::Conflict {
            cause: fd_cause,
            a: ca,
            b: cb,
            ..
        },
    ) = (actual[0], actual[1])
    else {
        panic!("EGD merge must precede the secondary FD conflict")
    };
    let egd_id = *constraint.as_bytes();
    assert!(expected.iter().any(|e|matches!(e,OracleEvent::Merge{cause:OracleCause::Egd{constraint:id,witness:w,..},..} if *id==egd_id && decode(witness,om::dec_match)==*w)));
    let OracleEvent::Merge {
        cause: OracleCause::Egd { support: os, .. },
        a: oa,
        b: ob,
        representative: orr,
    } = &expected[0]
    else {
        panic!("oracle expected EGD merge first")
    };
    assert_eq!(decode(a, om::dec_value), *oa);
    assert_eq!(decode(b, om::dec_value), *ob);
    assert_eq!(decode(representative, om::dec_value), *orr);
    let expected_support: Vec<_> = os
        .iter()
        .map(|o| match o {
            Origin::Head { event, label, .. } => ReadOnlyOrigin {
                event: *event,
                label: label.clone(),
            },
            Origin::Frame { .. } => panic!(),
        })
        .collect();
    assert_eq!(support, &expected_support);
    assert_keyfd_cause(fd_cause, &fc);
    assert_eq!((&ca.text, &cb.text), (&fa.text, &fb.text));
    assert!(matches!(result.finish, ReadOnlyFinish::Contradicted { .. }));
    assert!(matches!(
        prod.verify(&result.log).unwrap(),
        tc::Run::Finished(_)
    ));

    // Omit the null-to-constant equality. Production replay must independently
    // discover it before the later key-FD clash and reject this claimed log.
    let mut omitted = result.log.clone();
    let merge_index = omitted
        .events
        .iter()
        .position(|e| {
            matches!(
                e,
                ReadOnlyEvent::Merge {
                    cause: ReadOnlyEqualityCause::Egd { .. },
                    ..
                }
            )
        })
        .unwrap();
    omitted.events.remove(merge_index);
    assert!(prod.verify(&omitted).is_err());
    let mut reversed = result.log.clone();
    let conflict_index = reversed
        .events
        .iter()
        .position(|e| matches!(e, ReadOnlyEvent::Conflict { .. }))
        .unwrap();
    reversed.events.swap(merge_index, conflict_index);
    assert!(
        prod.verify(&reversed).is_err(),
        "secondary conflict cannot precede its null merge"
    );
    let bounded = equality::close_at(
        oracle_occurrences(&initial, &rules, &result.log),
        std::slice::from_ref(&egd),
        1,
        equality_offset,
    );
    assert!(
        matches!(bounded, OracleOutcome::Unfinished { .. }),
        "one merge budget leaves the secondary collision unexamined"
    );
    let tc::Run::Unfinished(stop) = prod.chase(0).unwrap() else {
        panic!("zero union allowance cannot claim closure")
    };
    assert_eq!(stop.limit, tc::Limit::Unions);
    assert!(!stop.unsearched.is_empty());
}

#[test]
fn review2_egd_priority_uses_canonical_match_bytes() {
    // Match rows sort by key, but canonical JSON begins with bindings.
    // Key a binds z, key b binds b. The latter must go first under C-6.
    let make = |k: &str, x: &str| om::SymRow {
        id: om::RowKey {
            relation: "R".into(),
            key: om::Value::Const(om::Const {
                sort: key_sort("R"),
                text: k.into(),
            }),
        },
        fields: BTreeMap::from([(
            "x".into(),
            om::Value::Const(om::Const {
                sort: str_sort(),
                text: x.into(),
            }),
        )]),
    };
    let input = Inst {
        rows: vec![make("a", "z"), make("b", "b")],
    };
    let body = ptn(
        [("k", key_sort("R")), ("a", str_sort())],
        [("r", atom("R", v("k"), [("x", v("a"))]))],
    );
    let e = OracleEgd::new(body.clone(), v("a"), c(str_sort(), "fixed"));
    let p = Prod::new(&input, &[], &[e]);
    let tc::Run::Finished(r) = p.chase(10).unwrap() else {
        panic!()
    };
    let ReadOnlyEvent::Conflict {
        cause: ReadOnlyEqualityCause::Egd { witness, .. },
        ..
    } = r.log.events.last().unwrap()
    else {
        panic!()
    };
    let query = om::Query {
        mode: om::Mode::Arbitrary,
        require: om::Require::All,
        seed: BTreeMap::new(),
    };
    let all = oracle_matcher::all_matches(&input, &body, &query).unwrap();
    let want = all
        .iter()
        .map(|m| brix_csets_oracle::json::canon(&om::enc_match(m)))
        .min()
        .unwrap();
    let got = tc::canonical_json(witness).unwrap();
    let accepted = matches!(p.verify(&r.log), Ok(tc::Run::Finished(_)));
    eprintln!(
        "first={} expected={} replay={accepted}",
        String::from_utf8_lossy(&got),
        String::from_utf8_lossy(&want)
    );
    assert!(
        got == want,
        "the first conflict must minimize canonical Match bytes"
    );
}
