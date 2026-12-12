//! Oracle codec tests: independent goldens written by hand from the F0/F1
//! contract text, never produced by running a codec.

mod common;

use brix_canon::{CanonWriter, Domain};
use brix_csets_oracle::json::{canon, parse, Limits, J};
use brix_csets_oracle::model::*;
use common::*;

fn p(text: &str) -> Result<J, brix_csets_oracle::json::OErr> {
    parse(text.as_bytes(), &Limits::BETA1)
}

#[test]
fn canonical_json_sorts_keys_escapes_and_is_compact() {
    let j = p(r#" { "b" : [1, -2, 18446744073709551615], "a" : "x\"\\\n\u0001é😀/", "": null, "aa": true } "#)
        .unwrap();
    assert_eq!(
        String::from_utf8(canon(&j)).unwrap(),
        "{\"\":null,\"a\":\"x\\\"\\\\\\n\\u0001\u{e9}\u{1f600}/\",\"aa\":true,\"b\":[1,-2,18446744073709551615]}"
    );
    // Keys sort by UTF-8 bytes, not by code point order of escapes.
    let j = p(r#"{"é":1,"z":2,"é\u0000":3}"#).unwrap();
    assert_eq!(
        String::from_utf8(canon(&j)).unwrap(),
        "{\"z\":2,\"\u{e9}\":1,\"\u{e9}\\u0000\":3}"
    );
}

#[test]
fn strict_reader_rejects_what_the_contract_rejects() {
    for bad in [
        r#"{"a":1,"a":2}"#,
        r#"{"a":1.0}"#,
        r#"{"a":1e3}"#,
        r#"{"a":01}"#,
        r#"{"a":-0}"#,
        r#"{"a":18446744073709551616}"#,
        r#"{"a":-9223372036854775809}"#,
        r#"[1,]"#,
        r#"{"a":1,}"#,
        "\"a\u{1}b\"",
        r#""\ud800""#,
        r#""\udc00x""#,
        r#""\q""#,
        r#"[1] x"#,
        "",
    ] {
        assert!(p(bad).is_err(), "must reject {bad:?}");
    }
    assert!(
        parse(&[b'"', 0xff, b'"'], &Limits::BETA1).is_err(),
        "invalid UTF-8"
    );
    assert!(p("[-9223372036854775808, 18446744073709551615]").is_ok());
}

#[test]
fn parse_limits_are_inclusive_and_checked_before_descending() {
    let lim = Limits {
        bytes: 1 << 20,
        depth: 3,
        nodes: 6,
        fan_out: 2,
    };
    // depth: root container is depth 1.
    assert!(parse(b"[[[]]]", &lim).is_ok());
    assert!(parse(b"[[[[]]]]", &lim).is_err());
    // fan-out: member limit+1 fails.
    assert!(parse(b"[1,2]", &lim).is_ok());
    assert!(parse(b"[1,2,3]", &lim).is_err());
    assert!(parse(br#"{"a":1,"b":2}"#, &lim).is_ok());
    assert!(parse(br#"{"a":1,"b":2,"c":3}"#, &lim).is_err());
    // nodes: root and scalars count, keys do not: [1,2] is 3, {"a":[1,2],"b":[]}  is 1+1+2+1 = 5.
    assert!(parse(br#"{"a":[1,2],"b":[]}"#, &lim).is_ok());
    assert!(parse(br#"[[1,2],[3,4]]"#, &lim).is_err()); // 7 nodes
    assert!(parse(br#"[[1,2],[3]]"#, &lim).is_ok()); // 6 nodes, inclusive
}

#[test]
fn value_and_sort_order_goldens() {
    // Sort first (Key by relation bytes before Attr; Str<Int<Bool<Date),
    // then constant before null, then payload.
    let date = Sort::Attr(Attr::Date);
    let boolsort = Sort::Attr(Attr::Bool);
    let c = |sort: &Sort, t: &str| {
        Value::Const(Const {
            sort: sort.clone(),
            text: t.to_owned(),
        })
    };
    let ascending = vec![
        kv("A", "zz"),
        kv("B", "a"),
        kv("B", "aa"),
        kv("B", "b"),
        nullv(ksort("B"), 1),
        nullv(ksort("B"), 2),
        kv("a", "x"),
        sv(""),
        sv("10"),
        sv("2"),
        sv("a"),
        sv("a\u{0}"),
        sv("ab"),
        nullv(strsort(), 0),
        iv(-10),
        iv(-2),
        iv(2),
        iv(10),
        iv(i64::MAX),
        nullv(isort(), 9),
        c(&boolsort, "false"),
        c(&boolsort, "true"),
        c(&date, "0999-12-31"),
        c(&date, "2024-02-29"),
        c(&date, "2024-03-01"),
        nullv(date, 0),
    ];
    for w in ascending.windows(2) {
        assert_eq!(
            cmp_value(&w[0], &w[1]),
            std::cmp::Ordering::Less,
            "{:?} < {:?}",
            w[0],
            w[1]
        );
        assert_eq!(cmp_value(&w[1], &w[0]), std::cmp::Ordering::Greater);
    }
    // Nulls compare by the full 32-byte birth ID, unsigned lexicographic.
    let mut hi = [0u8; 32];
    hi[31] = 1;
    let mut lo = [0u8; 32];
    lo[0] = 1;
    let n = |b: [u8; 32]| {
        Value::Null(Null {
            sort: isort(),
            birth: b,
        })
    };
    assert_eq!(cmp_value(&n(hi), &n(lo)), std::cmp::Ordering::Less);
}

#[test]
fn wire_set_order_goldens() {
    // In.choices of one Int sort: canonical-JSON byte order puts "10" before
    // "2", the opposite of the semantic order 2 < 10.
    let t = Test::In(var("v"), vec![ic(2), ic(10), ic(-7)]);
    let enc = String::from_utf8(canon(&enc_test(&t))).unwrap();
    let c = |n: &str| format!("{{\"sort\":{{\"kind\":\"attr\",\"ty\":\"int\"}},\"text\":\"{n}\"}}");
    let want = format!(
        "{{\"a\":{{\"kind\":\"var\",\"value\":\"v\"}},\"choices\":[{},{},{}],\"kind\":\"in\"}}",
        c("-7"),
        c("10"),
        c("2")
    );
    assert_eq!(enc, want);
    // Duplicates in an input array are rejected, not merged.
    let dup = format!(
        "{{\"a\":{{\"kind\":\"var\",\"value\":\"v\"}},\"choices\":[{0},{0}],\"kind\":\"in\"}}",
        c("2")
    );
    assert!(dec_test_for_tests(&dup).is_err());
}

fn dec_test_for_tests(text: &str) -> Result<Pattern, brix_csets_oracle::json::OErr> {
    let body = format!("{{\"vars\":{{}},\"rows\":{{}},\"tests\":[{text}]}}");
    dec_pattern(&p(&body)?, "$")
}

#[test]
fn doc_digest_is_tag_then_bytes_in_value_domain() {
    let body = enc_pattern(&pat(&[], &[], vec![]));
    let bytes = doc_bytes(F_PATTERN, &body);
    assert_eq!(
        String::from_utf8(bytes.clone()).unwrap(),
        r#"{"body":{"rows":{},"tests":[],"vars":{}},"format":"brix.world.pattern@1"}"#
    );
    let mut w = CanonWriter::new();
    w.write_tag(F_PATTERN);
    w.write_bytes(&bytes);
    let want = *w.digest(Domain::Value).as_bytes();
    assert_eq!(doc_digest(F_PATTERN, &body), want);
    let mut other = CanonWriter::new();
    other.write_bytes(&bytes);
    assert_ne!(
        *other.digest(Domain::Value).as_bytes(),
        want,
        "the tag is part of the preimage"
    );
    assert_ne!(
        *w.digest(Domain::State).as_bytes(),
        want,
        "the domain is part of the preimage"
    );
}

fn sample_pattern() -> Pattern {
    pat(
        &[("n", strsort()), ("p", ksort("Person"))],
        &[("a", atom("Person", var("p"), &[("name", var("n"))]))],
        vec![
            Test::Ne(var("n"), Term::Const(sc("x"))),
            Test::In(var("n"), vec![sc("b"), sc("a\"")]),
        ],
    )
}

#[test]
fn tagged_documents_decode_canonically_and_reject_disorder() {
    let pt = sample_pattern();
    let bytes = doc_bytes(F_PATTERN, &enc_pattern(&pt));
    let back = decode_canonical_doc(&bytes, F_PATTERN, dec_pattern, enc_pattern).unwrap();
    assert_eq!(back.vars, pt.vars);
    // Reordered `tests` array: admission accepts, canonical decode rejects.
    let text = String::from_utf8(bytes.clone()).unwrap();
    let j = p(&text).unwrap();
    let J::Obj(top) = &j else { panic!() };
    let body = &top.iter().find(|(k, _)| k == "body").unwrap().1;
    let J::Obj(fields) = body else { panic!() };
    let mut tests = match &fields.iter().find(|(k, _)| k == "tests").unwrap().1 {
        J::Arr(a) => a.clone(),
        _ => panic!(),
    };
    tests.reverse();
    let swapped = J::obj(vec![
        ("format", J::s(F_PATTERN)),
        (
            "body",
            J::obj(vec![
                (
                    "vars",
                    fields.iter().find(|(k, _)| k == "vars").unwrap().1.clone(),
                ),
                (
                    "rows",
                    fields.iter().find(|(k, _)| k == "rows").unwrap().1.clone(),
                ),
                ("tests", J::Arr(tests)),
            ]),
        ),
    ]);
    // `canon` sorts keys but keeps array order.
    let swapped_bytes = canon(&swapped);
    assert_ne!(swapped_bytes, bytes);
    assert!(decode_admit_doc(&swapped_bytes, F_PATTERN, dec_pattern).is_ok());
    assert!(decode_canonical_doc(&swapped_bytes, F_PATTERN, dec_pattern, enc_pattern).is_err());
    // Wrong format tag, unknown field, missing field.
    assert!(decode_canonical_doc(&bytes, F_TEMPLATE, dec_pattern, enc_pattern).is_err());
    let extra = text.replace("\"vars\":", "\"zzz\":1,\"vars\":");
    assert!(decode_admit_doc(extra.as_bytes(), F_PATTERN, dec_pattern).is_err());
    let missing = text.replace("\"tests\":[", "\"testz\":[");
    assert!(decode_admit_doc(missing.as_bytes(), F_PATTERN, dec_pattern).is_err());
}

#[test]
fn scalar_and_digest_validation() {
    let sort = r#"{"kind":"attr","ty":"int"}"#;
    let mk = |sort: &str, text: &str| format!(r#"{{"sort":{sort},"text":"{text}"}}"#);
    for ok in ["0", "-1", "9223372036854775807", "-9223372036854775808"] {
        assert!(dec_const(&p(&mk(sort, ok)).unwrap(), "$").is_ok(), "{ok}");
    }
    for bad in ["+1", "01", "-0", "", "1.0", "9223372036854775808", " 1"] {
        assert!(
            dec_const(&p(&mk(sort, bad)).unwrap(), "$").is_err(),
            "{bad}"
        );
    }
    let date = r#"{"kind":"attr","ty":"date"}"#;
    for ok in ["2024-02-29", "0001-01-01", "9999-12-31", "2000-02-29"] {
        assert!(dec_const(&p(&mk(date, ok)).unwrap(), "$").is_ok(), "{ok}");
    }
    for bad in [
        "2023-02-29",
        "1900-02-29",
        "2024-13-01",
        "2024-00-10",
        "2024-1-01",
        "0000-01-01",
        "2024-01-32",
        "2024/01/01",
        "2024-01-011",
    ] {
        assert!(
            dec_const(&p(&mk(date, bad)).unwrap(), "$").is_err(),
            "{bad}"
        );
    }
    let b = r#"{"kind":"attr","ty":"bool"}"#;
    assert!(dec_const(&p(&mk(b, "true")).unwrap(), "$").is_ok());
    assert!(dec_const(&p(&mk(b, "True")).unwrap(), "$").is_err());
    // Digests: 64 lowercase hex characters only.
    let pin = |d: &str| {
        format!(
            r#"{{"manifest_digest":"{d}","revision_seq":4,"revision_digest":"{}"}}"#,
            "0".repeat(64)
        )
    };
    assert!(dec_pin(&p(&pin(&"ab".repeat(32))).unwrap(), "$").is_ok());
    for bad in [
        "AB".repeat(32),
        "ab".repeat(31),
        "ab".repeat(33),
        "g".repeat(64),
    ] {
        assert!(dec_pin(&p(&pin(&bad)).unwrap(), "$").is_err());
    }
}

#[test]
fn error_paths_are_rooted_and_field_specific() {
    let body = r#"{"vars":{"n":{"kind":"attr","ty":"int"}},"rows":{},"tests":[{"kind":"eq","a":{"kind":"var","value":"n"},"b":{"kind":"const","value":{"sort":{"kind":"attr","ty":"int"},"text":"01"}}}]}"#;
    let doc = format!(r#"{{"format":"brix.world.pattern@1","body":{body}}}"#);
    let e = decode_admit_doc(doc.as_bytes(), F_PATTERN, dec_pattern).unwrap_err();
    assert_eq!(e.path, "$.body.tests[0].b.value.text");
    let e = decode_admit_doc(br#"{"format":"x","body":{}}"#, F_PATTERN, dec_pattern).unwrap_err();
    assert_eq!(e.path, "$.format");
}

fn the_deps() -> J {
    p(&format!(
        r#"{{"subject":"{d}","loci":[{{"side":"parent","at":{{"kind":"published","value":{{"manifest_digest":"{d}","revision_seq":1,"revision_digest":"{d}"}}}}}}],"extractor":{{"format":"brix.x@1","digest":"{d}"}},"rows":[],"scans":[],"idents":[],"gaps":[],"complete":true}}"#,
        d = "11".repeat(32)
    ))
    .unwrap()
}

fn full_cert(deps: J) -> MatchCert {
    let m = |k: &str| Match {
        rows: [(s("a"), rk("R", k))].into_iter().collect(),
        bindings: [(s("k"), kv("R", k))].into_iter().collect(),
    };
    MatchCert {
        view: At {
            pin: Pin {
                manifest_digest: d32(1),
                revision_seq: 4,
                revision_digest: d32(2),
            },
            logical: d32(3),
        },
        pattern: Ref {
            format: s(F_PATTERN),
            digest: d32(5),
        },
        query: query(Mode::Monic, Require::Unique),
        selection: Selection::Unique,
        selected: vec![],
        outcome: Matches::Ambiguous {
            first: m("aa"),
            second: m("z"),
        },
        deps,
    }
}

#[test]
fn full_match_cert_vector_cannot_decode_empty_deps() {
    // Oracle side of AR-17: with the real F6 `Deps`, `{}` never decodes, on
    // any serialized path; a complete record does and round trips byte-exactly.
    let good = full_cert(the_deps());
    let bytes = doc_bytes(F_MATCH_CERT, &enc_match_cert(&good));
    let dec = |b: &[u8], mode| {
        decode_canonical_doc(
            b,
            F_MATCH_CERT,
            |j, path| dec_match_cert(j, path, mode),
            enc_match_cert,
        )
    };
    let back = dec(&bytes, DepsMode::Full).unwrap();
    assert_eq!(canon(&enc_match_cert(&back)), canon(&enc_match_cert(&good)));
    // Two distinct matches for the ambiguity, in F1 order.
    let Matches::Ambiguous { first, second } = &back.outcome else {
        panic!()
    };
    assert_ne!(first, second);
    assert_eq!(cmp_match(first, second), std::cmp::Ordering::Less);
    // Empty deps: rejected in full mode, with a rooted path.
    let empty = full_cert(J::Obj(vec![]));
    let bytes = doc_bytes(F_MATCH_CERT, &enc_match_cert(&empty));
    let e = dec(&bytes, DepsMode::Full).unwrap_err();
    assert_eq!(e.path, "$.body.deps.subject");
    // Each required Deps field is individually required.
    for field in [
        "subject",
        "loci",
        "extractor",
        "rows",
        "scans",
        "idents",
        "gaps",
        "complete",
    ] {
        let J::Obj(m) = the_deps() else { panic!() };
        let cut = J::Obj(m.into_iter().filter(|(k, _)| k != field).collect());
        let bytes = doc_bytes(F_MATCH_CERT, &enc_match_cert(&full_cert(cut)));
        assert!(dec(&bytes, DepsMode::Full).is_err(), "deps without {field}");
    }
}
