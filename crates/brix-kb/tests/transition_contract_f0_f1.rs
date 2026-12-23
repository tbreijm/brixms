//! Golden round-trip tests for Beta 1 contract F0/F1 wire types
//! (`brix_kb::world::transition_contract`).

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::{Date, Digest, Domain};
use brix_kb::world::transition_contract::*;
use serde::{Deserialize, Serialize};

fn d(byte: u8) -> D {
    Digest::from_bytes([byte; 32])
}

fn pin(seq: u64) -> Pin {
    Pin {
        manifest_digest: d(1),
        revision_seq: seq,
        revision_digest: d(2),
    }
}

fn limits() -> WireLimits {
    WireLimits::V1
}

fn s(text: &str) -> String {
    text.to_owned()
}

fn var(n: &str) -> Term {
    Term::Var(s(n))
}

fn key_sort(rel: &str) -> Sort {
    Sort::Key { relation: s(rel) }
}

fn attr_sort(ty: Attr) -> Sort {
    Sort::Attr { ty }
}

fn atom() -> Atom {
    Atom {
        relation: s("Person"),
        key: var("p"),
        fields: BTreeMap::from([
            (
                s("born"),
                Term::Const(Const::date(Date::parse_iso("2024-02-29").unwrap())),
            ),
            (s("name"), var("n")),
        ]),
    }
}

fn pattern() -> Pattern {
    Pattern {
        vars: BTreeMap::from([(s("n"), attr_sort(Attr::Str)), (s("p"), key_sort("Person"))]),
        rows: BTreeMap::from([(s("a"), atom())]),
        tests: BTreeSet::from([
            Test::Ne {
                a: var("n"),
                b: Term::Const(Const::str("x")),
            },
            Test::In {
                a: var("n"),
                choices: BTreeSet::from([Const::str("b"), Const::int(1), Const::int(-7)]),
            },
        ]),
    }
}

fn row_key(rel: &str, key: &str) -> RowKey {
    RowKey {
        relation: s(rel),
        key: Value::Const(Const::key(rel, key)),
    }
}

fn a_match() -> Match {
    Match {
        rows: BTreeMap::from([(s("a"), row_key("Person", "p1"))]),
        bindings: BTreeMap::from([
            (s("n"), Value::Const(Const::str("Ann"))),
            (
                s("z"),
                Value::Null(Null {
                    sort: attr_sort(Attr::Int),
                    birth: d(9),
                }),
            ),
        ]),
    }
}

fn query() -> Query {
    Query {
        mode: Mode::Monic,
        require: Require::Unique,
        seed: BTreeMap::new(),
    }
}

fn template() -> Template {
    Template {
        left: pattern(),
        keep: BTreeSet::from([s("p"), s("a")]),
        set_attrs: BTreeMap::from([(s("a"), BTreeMap::from([(s("name"), var("n"))]))]),
        add: BTreeMap::from([(
            s("new"),
            NewRow {
                relation: s("Audit"),
                key: KeyExpr::Fresh { slot: s("k") },
                fields: BTreeMap::from([(s("who"), var("p"))]),
            },
        )]),
        preserved_alias_groups: vec![BTreeSet::from([s("b"), s("a")])],
    }
}

fn rule2() -> Rule2 {
    let row = |rel: &str, key: &str, f: &[(&str, &str)]| Row {
        id: Id {
            relation: s(rel),
            key: s(key),
        },
        fields: f.iter().map(|(k, v)| (s(k), s(v))).collect(),
    };
    Rule2 {
        left: vec![row("Person", "p1", &[("name", "Ann")])],
        interface: vec![row("Person", "p1", &[])],
        right: vec![row("Person", "p1", &[("name", "Anna")])],
    }
}

// Build the certificate through admission, a pinned scan, and the matcher.
// The separate codec-only pattern vector exercises mixed scalar encodings.
fn cert() -> MatchCert {
    use brix_kb::world::categorical::compose::rows_digest;
    use brix_kb::world::transition_preview::{AttrType, Relation, Rows, Schema};

    let cat = Catalogue::new(Schema {
        relations: BTreeMap::from([(
            s("Person"),
            Relation {
                key_field: s("id"),
                attributes: BTreeMap::from([
                    (s("born"), AttrType::Date),
                    (s("name"), AttrType::Str),
                ]),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    })
    .unwrap();
    let ids = WorldIds {
        schema: cat.digest(),
        policy: d(5),
        program: d(6),
        profile: doc_digest(&ReplayProfile::BETA1).unwrap(),
    };
    let rows = Rows::from([(
        Id {
            relation: s("Person"),
            key: s("p1"),
        },
        BTreeMap::from([(s("born"), s("2024-02-29")), (s("name"), s("Ann"))]),
    )]);
    let view = At {
        pin: pin(4),
        logical: rows_digest(&rows),
    };
    let mut meter = Meter::new(MeterLimits {
        work: 1000,
        bytes: 65536,
        rows: 4,
        matches: 4,
        attempts: 4,
        depth: 8,
        ..MeterLimits::default()
    });
    let store = PinnedStore::in_memory(cat, vec![(view.pin, rows)]);
    let Run::Finished(instance) = scan_at(&store, view.pin, &ids, &mut meter).unwrap() else {
        panic!()
    };
    let p = Pattern {
        tests: BTreeSet::new(),
        ..pattern()
    };
    let Run::Finished(checked) = check_pattern(store.catalogue(), p, &mut meter).unwrap() else {
        panic!()
    };
    let query = Query {
        require: Require::All,
        ..query()
    };
    let found = find(
        instance.instance(),
        &checked,
        &query,
        Engine::Indexed,
        &mut meter,
    )
    .unwrap();
    let Run::Finished(Matches::Exhaustive(matches)) = found.result else {
        panic!()
    };
    assert_eq!(matches.len(), 1);
    assert!(found.deps.complete);
    MatchCert {
        view,
        pattern: doc_ref(checked.pattern()).unwrap(),
        query,
        selection: Selection::Explicit(doc_digest(&matches[0]).unwrap()),
        selected: matches.clone(),
        outcome: Matches::Exhaustive(matches),
        deps: found.deps,
    }
}

fn json<T: Serialize>(t: &T) -> String {
    String::from_utf8(canonical_json(t).unwrap()).unwrap()
}

/// encode -> decode (canonical) -> re-encode byte equality.
fn round_trip<T>(t: &T) -> String
where
    T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
{
    let bytes = canonical_json(t).unwrap();
    let back: T = decode_canonical(&bytes, &limits()).unwrap();
    assert_eq!(&back, t);
    assert_eq!(canonical_json(&back).unwrap(), bytes);
    String::from_utf8(bytes).unwrap()
}

fn doc_round_trip<T: WireDoc + PartialEq + std::fmt::Debug>(t: &T) -> D {
    let bytes = encode_doc(t).unwrap();
    let back: T = decode_doc_canonical(&bytes, &limits()).unwrap();
    assert_eq!(&back, t);
    assert_eq!(encode_doc(&back).unwrap(), bytes);
    let digest = doc_digest(t).unwrap();
    assert_eq!(doc_digest_of_bytes(T::FORMAT, &bytes), digest);
    assert_eq!(doc_ref(t).unwrap().digest, digest);
    digest
}

// ---------------------------------------------------------------------------
// Wire shapes
// ---------------------------------------------------------------------------

#[test]
fn pin_example_matches_contract() {
    let p = Pin {
        manifest_digest: d(0xab),
        revision_seq: 4,
        revision_digest: d(0xcd),
    };
    assert_eq!(
        round_trip(&At {
            pin: p,
            logical: d(0)
        }),
        format!(
            r#"{{"logical":"{z}","pin":{{"manifest_digest":"{a}","revision_digest":"{c}","revision_seq":4}}}}"#,
            z = "00".repeat(32),
            a = "ab".repeat(32),
            c = "cd".repeat(32)
        )
    );
}

#[test]
fn enum_shapes() {
    assert_eq!(round_trip(&Attr::Date), r#""date""#);
    assert_eq!(round_trip(&Limit::Profile), r#""profile""#);
    assert_eq!(round_trip(&Phase::HeadExtension), r#""head_extension""#);
    assert_eq!(round_trip(&ScalarError::NonCanonical), r#""non_canonical""#);
    assert_eq!(
        round_trip(&Sort::Key { relation: s("R") }),
        r#"{"kind":"key","relation":"R"}"#
    );
    assert_eq!(
        round_trip(&Sort::Attr { ty: Attr::Int }),
        r#"{"kind":"attr","ty":"int"}"#
    );
    assert_eq!(
        round_trip(&Value::Const(Const::int(-3))),
        r#"{"kind":"const","value":{"sort":{"kind":"attr","ty":"int"},"text":"-3"}}"#
    );
    assert_eq!(round_trip(&Selection::Unique), r#"{"kind":"unique"}"#);
    assert_eq!(
        round_trip(&Selection::Explicit(d(0x11))),
        format!(r#"{{"kind":"explicit","value":"{}"}}"#, "11".repeat(32))
    );
    assert_eq!(round_trip(&Selection::ForEach), r#"{"kind":"for_each"}"#);
    assert_eq!(round_trip(&Indep::Confirmed), r#"{"kind":"confirmed"}"#);
    assert_eq!(round_trip(&Matches::NoMatch), r#"{"kind":"no_match"}"#);
    assert_eq!(
        round_trip(&KeyExpr::Fresh { slot: s("k") }),
        r#"{"kind":"fresh","slot":"k"}"#
    );
    assert_eq!(
        round_trip(&KeyExpr::Term(var("v"))),
        r#"{"kind":"term","value":{"kind":"var","value":"v"}}"#
    );
    // Contract examples.
    assert_eq!(
        round_trip(&query()),
        r#"{"mode":"monic","require":"unique","seed":{}}"#
    );
    let empty: Run<Matches> = Run::Finished(Matches::NoMatch);
    assert_eq!(
        round_trip(&empty),
        r#"{"kind":"finished","value":{"kind":"no_match"}}"#
    );
}

#[test]
fn point_and_scope_round_trip() {
    let p = Point::Candidate {
        parent: pin(1),
        logical: d(7),
        step: None,
    };
    let text = round_trip(&p);
    assert!(text.contains(r#""step":null"#), "{text}");
    round_trip(&Point::Published(pin(9)));
    round_trip(&Point::Simulated {
        base: pin(9),
        unit: 2,
        step: None,
        logical: d(7),
    });
    assert!(serde_json::from_str::<Point>(&format!(
        r#"{{"kind":"simulated","base":{},"unit":2,"logical":"{}"}}"#,
        json(&pin(9)),
        d(7).to_hex()
    ))
    .is_err());
    let scope = WorkScope::Subtree {
        at: p,
        constraint: d(8),
        prefix: BTreeMap::from([(s("k"), Value::Const(Const::str("v")))]),
        label: s("rows"),
        first_key: Some(Value::Const(Const::key("R", "a"))),
    };
    round_trip(&scope);
    round_trip(&WorkScope::Whole {
        input: Ref {
            format: s("f"),
            digest: d(1),
        },
    });
    round_trip(&WorkScope::Range {
        list: Ref {
            format: s("f"),
            digest: d(1),
        },
        first: 0,
        end: u64::MAX,
    });
}

#[test]
fn conflict_in_stop_is_typed_and_strict() {
    let source = SourceRow {
        pin: pin(4),
        id: Id {
            relation: s("Person"),
            key: s("p1"),
        },
    };
    let trigger = TriggerId {
        constraint: d(8),
        binding: BTreeMap::new(),
        source: Some(pin(4)),
    };
    let conflict = Conflict {
        cause: Cause::Trigger(trigger.clone()),
        trigger: Some(trigger),
        a: Const::str("a"),
        b: Const::str("b"),
        origins: vec![
            Cause::Frame {
                pin: source.pin,
                row: source.id.clone(),
            },
            Cause::Prior { event: 10 },
        ],
        events: BTreeSet::from([2, 10]),
        support: vec![source],
        scope: ConflictScope::UnderInputs {
            goal: Ref {
                format: s("brix.goal@1"),
                digest: d(4),
            },
            target: pin(4),
            bindings: vec![Bind {
                null: Null {
                    sort: attr_sort(Attr::Str),
                    birth: d(9),
                },
                value: Const::str("a"),
            }],
            adoptions: vec![],
        },
    };
    let stop = Stop {
        limit: Limit::Work,
        checkpoint: None,
        outstanding: vec![],
        contradicted: vec![conflict],
        found: vec![],
        unsearched: vec![],
    };
    let encoded = round_trip(&stop);
    assert!(encoded.contains(r#""events":[10,2]"#));
    let mut bad: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    bad["contradicted"][0] = serde_json::json!({});
    assert!(decode_admit::<Stop>(&serde_json::to_vec(&bad).unwrap(), &limits()).is_err());
    let mut bad: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    bad["contradicted"][0]
        .as_object_mut()
        .unwrap()
        .remove("trigger");
    assert!(decode_admit::<Stop>(&serde_json::to_vec(&bad).unwrap(), &limits()).is_err());
    let mut bad: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    let members = bad["contradicted"][0]["support"].as_array_mut().unwrap();
    members.push(members[0].clone());
    assert!(decode_admit::<Stop>(&serde_json::to_vec(&bad).unwrap(), &limits()).is_err());
    round_trip(&Cause::KeyFd {
        relation: s("R"),
        field: s("k"),
    });
    round_trip(&Cause::Equation {
        schema: d(1),
        equation: d(2),
    });
    round_trip(&Cause::SourceObligation {
        obligation: Ref {
            format: s("f"),
            digest: d(1),
        },
    });
    round_trip(&ConflictScope::OriginalGoal);
}

#[test]
fn stop_run_report_round_trip() {
    let stop = Stop {
        limit: Limit::Work,
        checkpoint: None,
        outstanding: vec![],
        contradicted: vec![],
        found: vec![a_match()],
        unsearched: vec![Cursor {
            phase: Phase::Scan,
            scope: WorkScope::Whole {
                input: Ref {
                    format: s("f"),
                    digest: d(1),
                },
            },
        }],
    };
    let run: Run<Matches> = Run::Unfinished(stop.clone());
    round_trip(&run);
    let report = RunReport {
        inputs: BTreeMap::from([(
            s("pattern"),
            Ref {
                format: s(FORMAT_PATTERN),
                digest: d(4),
            },
        )]),
        pins: vec![pin(1), pin(2)],
        plan: None,
        engine: s("scan"),
        limits: MeterLimits {
            work: 10,
            bytes: 20,
            firings: 1,
            unions: 2,
            rows: 3,
            nulls: 4,
            depth: 5,
            matches: 6,
            attempts: 7,
        },
        used: MeterLimits::default(),
        stop: Some(stop),
        committed: vec![],
    };
    round_trip(&report);
    round_trip(&DepError::Missing {
        artifact: Ref {
            format: s("f"),
            digest: d(1),
        },
    });
    round_trip(&DepError::Store { reason: s("x") });
    round_trip(&InputError::new("a.b", "bad"));
    round_trip(&AtStep {
        step: 3,
        before: d(1),
        after: d(2),
    });
}

#[test]
fn f1_types_round_trip() {
    round_trip(&pattern());
    round_trip(&template());
    round_trip(&rule2());
    round_trip(&cert());
    round_trip(&SymRow {
        id: row_key("Person", "p1"),
        fields: BTreeMap::from([(s("name"), Value::Const(Const::str("Ann")))]),
    });
    let r: Run<Matches> = Run::Finished(Matches::Exhaustive(vec![a_match()]));
    round_trip(&r);
    round_trip(&Matches::Witness(a_match()));
    round_trip(&MatchResult {
        result: Run::Finished(Matches::NoMatch),
        deps: cert().deps,
    });
    for t in [
        Test::Eq {
            a: var("a"),
            b: var("b"),
        },
        Test::Lt {
            a: var("a"),
            b: var("b"),
        },
        Test::Le {
            a: var("a"),
            b: var("b"),
        },
    ] {
        round_trip(&t);
    }
}

// ---------------------------------------------------------------------------
// Digest stability vectors (committed expected values)
// ---------------------------------------------------------------------------

#[test]
fn digest_vectors() {
    let vectors: Vec<(&str, D, &str)> = vec![
        (
            "profile",
            doc_round_trip(&ReplayProfile::BETA1),
            "5df506c2658597dac1dc9bd56174c979538c5f07363f44ce38183aab37e95db2",
        ),
        (
            "pattern",
            doc_round_trip(&pattern()),
            "8735313509db1982d333008d723da7e3e16659a5fc385a14478d9f6885e9ff90",
        ),
        (
            "template",
            doc_round_trip(&template()),
            "b6e37c378f93e18bbee4635ea861b09e10750006469a39848c3a311ec60b17d9",
        ),
        (
            "match_cert",
            doc_round_trip(&cert()),
            "acf1eac1034ccece955f1a8b90ba68b562c8b5036dda292a21d7e77e4ff5432a",
        ),
        (
            "rule2",
            doc_round_trip(&rule2()),
            "5eae4bff1a2af3384ed7427a6ecec5b45fc3f51d0d03d757054092e7c62d7349",
        ),
        (
            "fresh_key_preimage",
            doc_round_trip(&FreshKeyPreimage {
                base: pin(4),
                binding: a_match(),
                relation: s("Audit"),
                slot: s("k"),
                template: d(0x42),
            }),
            "77aa83d0efe348e34603900871c7167f236e91b579fe6136f8f13d8070b441a2",
        ),
    ];
    for (name, digest, expected) in vectors {
        assert_eq!(digest.to_hex(), expected, "{name}");
    }
}

#[test]
fn rule2_document_bytes_are_frozen() {
    assert_eq!(
        String::from_utf8(encode_doc(&rule2()).unwrap()).unwrap(),
        concat!(
            r#"{"body":{"interface":[{"fields":{},"id":{"key":"p1","relation":"Person"}}],"#,
            r#""left":[{"fields":{"name":"Ann"},"id":{"key":"p1","relation":"Person"}}],"#,
            r#""right":[{"fields":{"name":"Anna"},"id":{"key":"p1","relation":"Person"}}]},"#,
            r#""format":"brix.world.rule@2"}"#
        )
    );
}

#[test]
fn fresh_key_is_lowercase_hex_doc_digest() {
    let pre = FreshKeyPreimage {
        base: pin(4),
        binding: a_match(),
        relation: s("Audit"),
        slot: s("k"),
        template: d(0x42),
    };
    let key = template_fresh_key(&pre).unwrap();
    assert_eq!(key, doc_digest(&pre).unwrap().to_hex());
    assert_eq!(key.len(), 64);
    assert!(key
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
    assert_eq!(
        key,
        "77aa83d0efe348e34603900871c7167f236e91b579fe6136f8f13d8070b441a2"
    );
    let mut other = pre.clone();
    other.slot = s("j");
    assert_ne!(template_fresh_key(&other).unwrap(), key);
}

#[test]
fn doc_digest_uses_tag_then_bytes_in_value_domain() {
    let body = rule2();
    let bytes = encode_doc(&body).unwrap();
    let mut w = brix_canon::CanonWriter::new();
    w.write_tag(FORMAT_RULE2);
    w.write_bytes(&bytes);
    assert_eq!(doc_digest(&body).unwrap(), w.digest(Domain::Value));
    // The same bytes under another format tag are a different identity.
    assert_ne!(
        doc_digest_of_bytes(FORMAT_PATTERN, &bytes),
        doc_digest_of_bytes(FORMAT_RULE2, &bytes)
    );
    // The format is also inside the document bytes.
    assert!(String::from_utf8(bytes).unwrap().starts_with(r#"{"body":"#));
}

#[test]
fn format_tags_are_disjoint() {
    let mut seen = BTreeSet::new();
    for t in FORMAT_TAGS {
        assert!(seen.insert(t), "duplicate format tag {t}");
        assert!(t.starts_with("brix.world."));
        assert!(t.contains('@'));
    }
    for dom in [
        Domain::Node,
        Domain::Edge,
        Domain::Claim,
        Domain::Snapshot,
        Domain::Value,
        Domain::State,
    ] {
        assert!(
            !seen.contains(dom.tag()),
            "format tag collides with domain {}",
            dom.tag()
        );
    }
    // A format mismatch is rejected on decode.
    let bytes = encode_doc(&rule2()).unwrap();
    assert!(decode_doc_admit::<Pattern>(&bytes, &limits()).is_err());
    let wrong = String::from_utf8(bytes)
        .unwrap()
        .replace(FORMAT_RULE2, "brix.world.rule@3");
    let err = decode_doc_admit::<Rule2>(wrong.as_bytes(), &limits()).unwrap_err();
    assert_eq!(err.path, "$.format");
}

// ---------------------------------------------------------------------------
// Strict rejection
// ---------------------------------------------------------------------------

fn admit<T: for<'de> Deserialize<'de> + Serialize>(text: &str) -> Result<T, InputError> {
    decode_admit(text.as_bytes(), &limits())
}

#[test]
fn rejects_duplicate_object_keys() {
    let e = admit::<Query>(r#"{"mode":"monic","mode":"arbitrary","require":"all","seed":{}}"#)
        .unwrap_err();
    assert!(e.reason.contains("duplicate object key"), "{e}");
    // Nested duplicate.
    let e = admit::<Query>(
        r#"{"mode":"monic","require":"all","seed":{"a":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"x"}},"a":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"y"}}}}"#,
    )
    .unwrap_err();
    assert!(e.reason.contains("duplicate object key"), "{e}");
    // Duplicate whose second value is identical is still a duplicate.
    assert!(admit::<Attr>(r#""str""#).is_ok());
    assert!(admit::<MeterLimits>(
        r#"{"work":1,"work":1,"bytes":0,"firings":0,"unions":0,"rows":0,"nulls":0,"depth":0,"matches":0,"attempts":0}"#
    )
    .is_err());
}

#[test]
fn rejects_unknown_fields_and_tags() {
    assert!(admit::<Query>(r#"{"mode":"monic","require":"all","seed":{},"extra":1}"#).is_err());
    assert!(admit::<Query>(r#"{"mode":"fancy","require":"all","seed":{}}"#).is_err());
    assert!(admit::<Attr>(r#""float""#).is_err());
    assert!(admit::<Selection>(r#"{"kind":"whatever"}"#).is_err());
    assert!(admit::<Selection>(r#"{"kind":"unique","extra":1}"#).is_err());
    assert!(admit::<Matches>(r#"{"kind":"no_match","extra":1}"#).is_err());
    assert!(admit::<Matches>(r#"{"kind":"maybe"}"#).is_err());
    assert!(admit::<Value>(
        r#"{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"x"},"extra":1}"#
    )
    .is_err());
    assert!(admit::<Value>(r#"{"kind":"thing","value":1}"#).is_err());
    assert!(admit::<Sort>(r#"{"kind":"key","relation":"R","ty":"str"}"#).is_err());
    assert!(admit::<Indep>(r#"{"kind":"conflict","reason":"r","rows":[],"x":0}"#).is_err());
    assert!(
        admit::<Run<Matches>>(r#"{"kind":"finished","value":{"kind":"no_match"},"x":1}"#).is_err()
    );
    assert!(admit::<Run<Matches>>(r#"{"kind":"paused","value":1}"#).is_err());
    assert!(admit::<Ref>(&format!(
        r#"{{"format":"f","digest":"{}","x":1}}"#,
        "00".repeat(32)
    ))
    .is_err());
}

#[test]
fn rejects_malformed_digests_floats_and_missing_options() {
    let good = "ab".repeat(32);
    assert!(admit::<Ref>(&format!(r#"{{"format":"f","digest":"{good}"}}"#)).is_ok());
    for bad in [
        "AB".repeat(32),
        "ab".repeat(31),
        "ab".repeat(33),
        format!("{}g", "a".repeat(63)),
        String::new(),
    ] {
        assert!(
            admit::<Ref>(&format!(r#"{{"format":"f","digest":"{bad}"}}"#)).is_err(),
            "{bad}"
        );
    }
    // Pin digests are strictly lowercase too.
    let upper = "AB".repeat(32);
    assert!(admit::<At>(&format!(
        r#"{{"pin":{{"manifest_digest":"{upper}","revision_seq":1,"revision_digest":"{good}"}},"logical":"{good}"}}"#
    ))
    .is_err());
    // Floats and exponent forms are never integers.
    assert!(admit::<MeterLimits>(
        r#"{"work":1.0,"bytes":0,"firings":0,"unions":0,"rows":0,"nulls":0,"depth":0,"matches":0,"attempts":0}"#
    )
    .is_err());
    assert!(admit::<MeterLimits>(
        r#"{"work":1e2,"bytes":0,"firings":0,"unions":0,"rows":0,"nulls":0,"depth":0,"matches":0,"attempts":0}"#
    )
    .is_err());
    assert!(admit::<MeterLimits>(
        r#"{"work":01,"bytes":0,"firings":0,"unions":0,"rows":0,"nulls":0,"depth":0,"matches":0,"attempts":0}"#
    )
    .is_err());
    assert!(admit::<MeterLimits>(
        r#"{"work":-0,"bytes":0,"firings":0,"unions":0,"rows":0,"nulls":0,"depth":0,"matches":0,"attempts":0}"#
    )
    .is_err());
    // Option is a value or explicit null: a missing key is an error.
    assert!(admit::<Point>(&format!(
        r#"{{"kind":"candidate","parent":{{"manifest_digest":"{good}","revision_seq":1,"revision_digest":"{good}"}},"logical":"{good}"}}"#
    ))
    .is_err());
    assert!(admit::<Point>(&format!(
        r#"{{"kind":"candidate","parent":{{"manifest_digest":"{good}","revision_seq":1,"revision_digest":"{good}"}},"logical":"{good}","step":null}}"#
    ))
    .is_ok());
    // Trailing content and non-UTF-8.
    assert!(admit::<Attr>(r#""str" x"#).is_err());
    assert!(decode_admit::<Attr>(b"\"\xff\"", &limits()).is_err());
}

#[test]
fn rejects_wrong_sorts() {
    let c = |sort: &str, text: &str| {
        admit::<Const>(&format!(
            r#"{{"sort":{{"kind":"attr","ty":"{sort}"}},"text":"{text}"}}"#
        ))
    };
    assert!(c("int", "42").is_ok());
    assert!(c("int", "-42").is_ok());
    assert!(c("int", "0").is_ok());
    assert!(c("int", "007").is_err());
    assert!(c("int", "-0").is_err());
    assert!(c("int", "+1").is_err());
    assert!(c("int", "1.5").is_err());
    assert!(c("int", "").is_err());
    assert!(c("int", "9223372036854775808").is_err());
    assert!(c("int", "9223372036854775807").is_ok());
    assert!(c("bool", "true").is_ok());
    assert!(c("bool", "True").is_err());
    assert!(c("bool", "1").is_err());
    assert!(c("date", "2024-02-29").is_ok());
    assert!(c("date", "1900-02-29").is_err());
    assert!(c("date", "2024-2-29").is_err());
    assert!(c("date", "x").is_err());
    assert!(c("str", "anything at all").is_ok());
    assert_eq!(
        Const::new(attr_sort(Attr::Date), "1900-02-29"),
        Err(ScalarError::InvalidDate)
    );
    assert_eq!(
        Const::new(attr_sort(Attr::Int), "007"),
        Err(ScalarError::NonCanonical)
    );
    assert_eq!(
        Const::new(attr_sort(Attr::Bool), "yes"),
        Err(ScalarError::InvalidSort)
    );
    assert_eq!(
        Const::new(attr_sort(Attr::Int), "99999999999999999999"),
        Err(ScalarError::TooLong)
    );
    // Date constants are the shared brix_canon::Date canonical text.
    let date = Date::parse_iso("2000-02-29").unwrap();
    assert_eq!(Const::date(date).text, date.as_iso());
}

#[test]
fn parse_limits_apply_before_decoding() {
    let tight = WireLimits {
        max_bytes: 64,
        max_nodes: 1000,
        max_fan_out: 1000,
        max_depth: 4,
    };
    assert!(parse_strict(&[b' '; 65], &tight).is_err());
    assert!(parse_strict(b"[[[[[1]]]]]", &tight).is_err());
    assert!(parse_strict(b"[[[[1]]]]", &tight).is_ok());
    assert!(parse_strict(b"[[[1]]]", &tight).is_ok());
    let fan = WireLimits {
        max_fan_out: 3,
        ..limits()
    };
    assert!(parse_strict(b"[1,2,3]", &fan).is_ok());
    assert!(parse_strict(b"[1,2,3,4]", &fan).is_err());
    assert!(parse_strict(br#"{"a":1,"b":2,"c":3,"d":4}"#, &fan).is_err());
    let nodes = WireLimits {
        max_nodes: 3,
        ..limits()
    };
    assert!(parse_strict(b"[1,2]", &nodes).is_ok());
    assert!(parse_strict(b"[1,2,3]", &nodes).is_err());
    // A deeply nested bomb is refused by depth, not by stack overflow.
    let bomb = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    assert!(parse_strict(bomb.as_bytes(), &limits()).is_err());
}

// ---------------------------------------------------------------------------
// R-7 Set ordering
// ---------------------------------------------------------------------------

#[test]
fn set_id_orders_by_relation_then_key_not_json_bytes() {
    // Rust derive/(relation,key) order: ("a","z") < ("b","a").
    // Canonical JSON byte order of the elements is the reverse, because the
    // object keys sort as `key` before `relation`:
    //   {"key":"a","relation":"b"} < {"key":"z","relation":"a"}.
    let lo = Id {
        relation: s("a"),
        key: s("z"),
    };
    let hi = Id {
        relation: s("b"),
        key: s("a"),
    };
    assert!(lo < hi);
    assert!(canonical_json(&hi).unwrap() < canonical_json(&lo).unwrap());
    let indep = Indep::Conflict {
        reason: s("overlap"),
        rows: BTreeSet::from([hi.clone(), lo.clone()]),
    };
    let text = round_trip(&indep);
    assert_eq!(
        text,
        r#"{"kind":"conflict","reason":"overlap","rows":[{"key":"z","relation":"a"},{"key":"a","relation":"b"}]}"#
    );
    // Input in the other order is normalized at admission ...
    let swapped = r#"{"kind":"conflict","reason":"overlap","rows":[{"key":"a","relation":"b"},{"key":"z","relation":"a"}]}"#;
    let admitted: Indep = admit(swapped).unwrap();
    assert_eq!(admitted, indep);
    // ... but stored canonical output must already be canonical.
    assert!(decode_canonical::<Indep>(swapped.as_bytes(), &limits()).is_err());
    // Duplicate members are rejected.
    let dup = r#"{"kind":"conflict","reason":"r","rows":[{"key":"a","relation":"b"},{"key":"a","relation":"b"}]}"#;
    assert!(admit::<Indep>(dup).is_err());
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowKeySet {
    #[serde(with = "wire_set_ord")]
    rows: BTreeSet<RowKey>,
}

#[test]
fn set_row_key_orders_by_relation_then_value() {
    let plain = |rel: &str, key: &str| RowKey {
        relation: s(rel),
        key: Value::Const(Const::str(key)),
    };
    let lo = plain("a", "z");
    let hi = plain("b", "a");
    assert!(lo < hi);
    assert!(canonical_json(&hi).unwrap() < canonical_json(&lo).unwrap());
    let set = RowKeySet {
        rows: BTreeSet::from([hi, lo, plain("a", "b")]),
    };
    let text = round_trip(&set);
    let a_b = text.find(r#""text":"b""#).unwrap();
    let a_z = text.find(r#""text":"z""#).unwrap();
    let b_a = text.find(r#""text":"a""#).unwrap();
    assert!(a_b < a_z && a_z < b_a, "{text}");
}

#[test]
fn other_sets_sort_by_canonical_json_bytes() {
    // Rust derive order: Attr declaration order Str < Int, so Const("b" str)
    // sorts before Const(1 int) in the BTreeSet. The wire order is the byte
    // order of canonical JSON, where "int" < "str".
    let b = Const::str("b");
    let one = Const::int(1);
    assert!(b < one, "Rust order puts Str before Int");
    assert!(canonical_json(&one).unwrap() < canonical_json(&b).unwrap());
    let test = Test::In {
        a: var("x"),
        choices: BTreeSet::from([b.clone(), one.clone(), Const::int(-7)]),
    };
    let text = round_trip(&test);
    let p_int_minus = text.find(r#""text":"-7""#).unwrap();
    let p_int_one = text.find(r#""text":"1""#).unwrap();
    let p_str = text.find(r#""text":"b""#).unwrap();
    assert!(p_int_minus < p_int_one && p_int_one < p_str, "{text}");

    // Set<String> sorts by the bytes of the quoted JSON string.
    let t = template();
    let text = json(&t);
    assert!(text.contains(r#""keep":["a","p"]"#), "{text}");
    // Vec<Set<String>> keeps array order, each member set is sorted.
    assert!(
        text.contains(r#""preserved_alias_groups":[["a","b"]]"#),
        "{text}"
    );
}

#[test]
fn set_admission_normalizes_but_canonical_decode_rejects_disorder() {
    let canonical = json(&template());
    let shuffled = canonical.replace(r#""keep":["a","p"]"#, r#""keep":["p","a"]"#);
    assert_ne!(shuffled, canonical);
    let admitted: Template = admit(&shuffled).unwrap();
    assert_eq!(admitted, template());
    assert_eq!(json(&admitted), canonical);
    assert!(decode_canonical::<Template>(shuffled.as_bytes(), &limits()).is_err());
    let dup = canonical.replace(r#""keep":["a","p"]"#, r#""keep":["a","a"]"#);
    assert!(admit::<Template>(&dup).is_err());
}

#[test]
fn pattern_tests_set_is_order_independent() {
    let mut p1 = pattern();
    let extra = Test::Eq {
        a: var("n"),
        b: var("n"),
    };
    p1.tests.insert(extra.clone());
    let mut tests: Vec<Test> = p1.tests.iter().cloned().collect();
    tests.reverse();
    let reordered = Pattern {
        tests: tests.into_iter().collect(),
        ..p1.clone()
    };
    assert_eq!(json(&p1), json(&reordered));
    assert_eq!(doc_digest(&p1).unwrap(), doc_digest(&reordered).unwrap());
}

// ---------------------------------------------------------------------------
// Value order, meter
// ---------------------------------------------------------------------------

#[test]
fn value_order_is_sort_const_before_null_then_value() {
    let c1 = Value::Const(Const::int(2));
    let c2 = Value::Const(Const::int(10));
    assert!(c1 < c2, "Int compares numerically, not by text");
    let null = Value::Null(Null {
        sort: attr_sort(Attr::Int),
        birth: d(0),
    });
    assert!(c2 < null, "constant before null");
    assert!(
        Const::key("R", "a") < Const::int(0),
        "Key sort before Attr sort"
    );
    assert!(
        Const::date(Date::parse_iso("1999-12-31").unwrap())
            < Const::date(Date::parse_iso("2000-01-01").unwrap())
    );
    assert!(Const::bool(false) < Const::bool(true));
    assert!(Const::str("Z") < Const::str("a"));
    let n1 = Null {
        sort: attr_sort(Attr::Str),
        birth: d(1),
    };
    let n2 = Null {
        sort: attr_sort(Attr::Str),
        birth: d(2),
    };
    assert!(n1 < n2);
}

#[test]
fn meter_charges_before_work_and_uses_checked_arithmetic() {
    let mut m = Meter::new(MeterLimits {
        work: 10,
        bytes: 5,
        depth: 2,
        ..MeterLimits::default()
    });
    assert_eq!(m.charge(Limit::Work, 4), Ok(()));
    assert_eq!(m.charge(Limit::Work, 7), Err(Limit::Work));
    assert_eq!(m.used().work, 4, "a refused charge consumes nothing");
    assert_eq!(m.charge(Limit::Work, u64::MAX), Err(Limit::Work));
    assert_eq!(m.charge(Limit::Work, 6), Ok(()));
    assert_eq!(m.charge(Limit::Work, 1), Err(Limit::Work));
    assert_eq!(m.charge(Limit::Bytes, 6), Err(Limit::Bytes));
    assert_eq!(m.charge(Limit::Rows, 1), Err(Limit::Rows));
    assert_eq!(m.charge(Limit::Profile, 0), Err(Limit::Profile));
    assert_eq!(m.enter(), Ok(()));
    assert_eq!(m.enter(), Ok(()));
    assert_eq!(m.enter(), Err(Limit::Depth));
    m.leave();
    m.leave();
    assert_eq!(m.used().depth, 2);
}

#[test]
fn replay_profile_beta1_values() {
    let p = ReplayProfile::BETA1;
    assert_eq!(
        [
            u64::from(p.relations),
            u64::from(p.fields),
            u64::from(p.path),
            u64::from(p.rows),
            p.scan_bytes,
            p.record_bytes,
            p.document_bytes,
            u64::from(p.json_depth),
            u64::from(p.json_nodes),
            u64::from(p.json_fan_out),
            u64::from(p.pattern_rows),
            u64::from(p.pattern_vars),
            u64::from(p.tests),
            u64::from(p.path_classes),
        ],
        [
            64, 32, 16, 10_000, 8_388_608, 1_048_576, 8_388_608, 64, 262_144, 65_536, 32, 128, 64,
            4_096
        ]
    );
    assert_eq!(FORMAT_REPLAY_PROFILE, "brix.world.replay-profile@1");
    round_trip(&p);
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct U64Set {
    #[serde(with = "wire_set_json")]
    origins: BTreeSet<u64>,
}

#[test]
fn set_u64_sorts_by_canonical_json_bytes_not_numerically() {
    // F0 R-7/AR-10: every other wire `Set<T>`, `Set<u64>` included, sorts by
    // canonical JSON member bytes, so "10" < "7".
    let set = U64Set {
        origins: BTreeSet::from([7, 10]),
    };
    let text = round_trip(&set);
    assert_eq!(text, r#"{"origins":[10,7]}"#);
    // Stored canonical output in numeric order is refused as non-canonical.
    let numeric = r#"{"origins":[7,10]}"#;
    assert!(decode_canonical::<U64Set>(numeric.as_bytes(), &limits()).is_err());
    // Duplicates are refused; the canonical order decodes.
    assert!(admit::<U64Set>(r#"{"origins":[7,7]}"#).is_err());
    assert_eq!(
        decode_canonical::<U64Set>(text.as_bytes(), &limits()).unwrap(),
        set
    );
}

// ---------------------------------------------------------------------------
// F3 obligations
// ---------------------------------------------------------------------------

fn id(relation: &str, key: &str) -> Id {
    Id {
        relation: s(relation),
        key: s(key),
    }
}

fn a_null() -> Null {
    Null {
        sort: attr_sort(Attr::Str),
        birth: d(9),
    }
}

fn a_trigger(source: Option<Pin>) -> TriggerId {
    TriggerId {
        constraint: d(3),
        binding: BTreeMap::from([(s("x"), Value::Null(a_null()))]),
        source,
    }
}

fn a_source_row() -> SourceRow {
    SourceRow {
        pin: pin(2),
        id: id("R", "k"),
    }
}

fn a_ref() -> Ref {
    Ref {
        format: s("brix.world.template@1"),
        digest: d(4),
    }
}

fn a_conflict() -> Conflict {
    Conflict {
        cause: Cause::Trigger(a_trigger(None)),
        trigger: Some(a_trigger(Some(pin(3)))),
        a: Const::str("a"),
        b: Const::str("b"),
        origins: vec![Cause::Frame {
            pin: pin(1),
            row: id("R", "k"),
        }],
        events: BTreeSet::from([2, 10]),
        support: vec![a_source_row()],
        scope: ConflictScope::UnderInputs {
            goal: a_ref(),
            target: pin(4),
            bindings: vec![Bind {
                null: a_null(),
                value: Const::str("a"),
            }],
            adoptions: vec![a_ref()],
        },
    }
}

/// One obligation per contract variant, with a second `Gate` whose subject is
/// null.
fn every_obligation() -> Vec<Obligation> {
    let gate = |subject| Obligation::Gate {
        name: s("g"),
        subject,
        role: Role::Integrity,
    };
    vec![
        Obligation::Tgd(a_trigger(None)),
        Obligation::Unify {
            cause: Cause::Prior { event: 1 },
            a: Value::Null(a_null()),
            b: Value::Const(Const::str("v")),
        },
        Obligation::Egd(a_conflict()),
        Obligation::Denial(a_trigger(Some(pin(1)))),
        Obligation::Frame(a_source_row()),
        Obligation::Dangling {
            row: row_key("A", "a"),
            field: s("b"),
            target: row_key("B", "b"),
        },
        Obligation::Retire(id("R", "k")),
        Obligation::Successor {
            old: a_source_row(),
            required: Head {
                exists: BTreeMap::from([(s("z"), key_sort("Person"))]),
                rows: BTreeMap::from([(s("a"), atom())]),
            },
        },
        Obligation::Binding {
            null: a_null(),
            uses: vec![row_key("B", "b"), row_key("A", "a")],
        },
        Obligation::ForeignEdit(id("R", "k")),
        gate(Some(id("R", "k"))),
        gate(None),
        Obligation::Premise {
            name: s("p"),
            scope: s("unit"),
        },
        Obligation::Unit {
            reason: s("cycle"),
            rows: BTreeSet::from([id("B", "a"), id("A", "z")]),
        },
        Obligation::FutureParent {
            template: a_ref(),
            prerequisite_steps: vec![d(8), d(7)],
            slot: s("s1"),
        },
    ]
}

fn admits(v: &serde_json::Value) -> bool {
    decode_admit::<Obligation>(&serde_json::to_vec(v).unwrap(), &limits()).is_ok()
}

#[test]
fn every_obligation_round_trips() {
    for o in every_obligation() {
        round_trip(&o);
    }
    round_trip(&Head {
        exists: BTreeMap::new(),
        rows: BTreeMap::new(),
    });
    assert_eq!(
        String::from_utf8(canonical_json(&Obligation::Retire(id("R", "k"))).unwrap()).unwrap(),
        r#"{"kind":"retire","value":{"key":"k","relation":"R"}}"#
    );
}

#[test]
fn obligation_fields_are_exact() {
    for o in every_obligation() {
        let v = serde_json::to_value(&o).unwrap();
        assert!(admits(&v), "{v}");
        for (name, bad) in field_mutations(&v, false) {
            assert!(!admits(&bad), "{name} admitted: {bad}");
        }
    }
    assert!(!admits(&serde_json::json!({})));
    assert!(!admits(
        &serde_json::json!({"kind":"later","value":{"relation":"R","key":"k"}})
    ));
    let mut gate = serde_json::to_value(Obligation::Gate {
        name: s("g"),
        subject: None,
        role: Role::Authorization,
    })
    .unwrap();
    assert!(gate.as_object().unwrap().contains_key("subject"));
    assert!(admits(&gate));
    gate["role"] = serde_json::json!({"authorization":null});
    assert!(!admits(&gate));
}

/// Obligations embedded in other documents are also read with plain serde, so
/// the derives have to be strict without the admission re-encoding check.
#[test]
fn obligation_serde_is_strict_on_its_own() {
    let plain = |text: &str| serde_json::from_str::<Obligation>(text).is_ok();
    assert!(plain(
        r#"{"kind":"gate","name":"g","role":"integrity","subject":null}"#
    ));
    assert!(!plain(r#"{"kind":"gate","name":"g","role":"integrity"}"#));
    assert!(!plain(
        r#"{"kind":"gate","name":"g","role":"integrity","subject":null,"zzz":1}"#
    ));
    assert!(!plain(
        r#"{"kind":"unit","reason":"r","rows":[{"key":"k","relation":"R"},{"key":"k","relation":"R"}]}"#
    ));
    assert!(serde_json::from_str::<Head>(r#"{"exists":{},"rows":{},"zzz":1}"#).is_err());
}

#[test]
fn unit_rows_are_a_set_in_relation_key_order() {
    let canonical = r#"{"kind":"unit","reason":"r","rows":[{"key":"z","relation":"A"},{"key":"a","relation":"B"}]}"#;
    let reversed = r#"{"kind":"unit","reason":"r","rows":[{"key":"a","relation":"B"},{"key":"z","relation":"A"}]}"#;
    let duplicate = r#"{"kind":"unit","reason":"r","rows":[{"key":"z","relation":"A"},{"key":"z","relation":"A"}]}"#;
    let admitted: Obligation = decode_admit(reversed.as_bytes(), &limits()).unwrap();
    assert_eq!(canonical_json(&admitted).unwrap(), canonical.as_bytes());
    assert!(decode_canonical::<Obligation>(canonical.as_bytes(), &limits()).is_ok());
    assert!(decode_canonical::<Obligation>(reversed.as_bytes(), &limits()).is_err());
    assert!(decode_admit::<Obligation>(duplicate.as_bytes(), &limits()).is_err());
}

#[test]
fn stop_carries_every_obligation() {
    let stop = Stop {
        limit: Limit::Work,
        checkpoint: None,
        outstanding: every_obligation(),
        contradicted: vec![a_conflict()],
        found: vec![],
        unsearched: vec![],
    };
    round_trip(&stop);
}

/// Every copy of `v` with one declared field removed or one unknown field
/// added, at any depth. Objects under `binding`, `exists`, `fields` and a
/// `rows` object are maps: their keys are data, so only their values mutate.
fn field_mutations(v: &serde_json::Value, is_map: bool) -> Vec<(String, serde_json::Value)> {
    use serde_json::Value as J;
    let mut out = Vec::new();
    match v {
        J::Object(o) => {
            if !is_map {
                for k in o.keys() {
                    let mut m = o.clone();
                    m.remove(k);
                    out.push((format!("-{k}"), J::Object(m)));
                }
                let mut m = o.clone();
                m.insert("zzz".into(), J::Null);
                out.push(("+zzz".into(), J::Object(m)));
            }
            for (k, child) in o {
                let map = !is_map && matches!(k.as_str(), "binding" | "exists" | "rows" | "fields");
                for (name, changed) in field_mutations(child, map) {
                    let mut m = o.clone();
                    m.insert(k.clone(), changed);
                    out.push((format!("{k}.{name}"), J::Object(m)));
                }
            }
        }
        J::Array(items) => {
            for (i, child) in items.iter().enumerate() {
                for (name, changed) in field_mutations(child, false) {
                    let mut a = items.clone();
                    a[i] = changed;
                    out.push((format!("{i}.{name}"), J::Array(a)));
                }
            }
        }
        _ => {}
    }
    out
}

/// A refusal's optional members are written as `null`, never left out.
#[test]
fn refusal_optional_members_must_be_present() {
    use brix_kb::world::transition_preview::proof_publication::v2::Refusal;
    let full = serde_json::json!({
        "detail": "d", "evidence": null, "gate": null, "kind": "invalid",
        "rows": [], "site": null
    });
    let bytes = |v: &serde_json::Value| serde_json::to_vec(v).unwrap();
    assert!(serde_json::from_slice::<Refusal>(&bytes(&full)).is_ok());
    assert!(decode_admit::<Refusal>(&bytes(&full), &limits()).is_ok());
    for member in ["site", "gate", "evidence"] {
        let mut without = full.clone();
        without.as_object_mut().unwrap().remove(member).unwrap();
        assert!(
            serde_json::from_slice::<Refusal>(&bytes(&without)).is_err(),
            "plain serde admits a refusal without {member}"
        );
        assert!(
            decode_admit::<Refusal>(&bytes(&without), &limits()).is_err(),
            "admission accepts a refusal without {member}"
        );
    }
}
