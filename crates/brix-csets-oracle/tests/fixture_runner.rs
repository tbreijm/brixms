//! The `brix-csets-oracle` executable: one `brix.oracle.fixture@1` on stdin,
//! one `brix.oracle.answer@1` on stdout.
use brix_csets_oracle::json::{canon, parse, Limits, J};
use brix_csets_oracle::model::{doc_bytes, doc_digest, hex};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// CI builds the tests on one machine and runs them on another, so the path is
/// looked up at run time first.
fn oracle_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_brix-csets-oracle")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix-csets-oracle"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix-csets-oracle")))
}

fn j(text: &str) -> J {
    parse(text.as_bytes(), &Limits::BETA1).unwrap()
}

/// (reference, object) for a document body.
fn object(format: &str, body: &J) -> (J, J) {
    let digest = hex(&doc_digest(format, body));
    let bytes: String = doc_bytes(format, body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let reference = J::obj(vec![("format", J::s(format)), ("digest", J::Str(digest))]);
    (
        reference.clone(),
        J::obj(vec![("reference", reference), ("bytes_hex", J::Str(bytes))]),
    )
}

fn fixture(operation: &str, inputs: Vec<(&str, J)>, objects: Vec<J>) -> Vec<u8> {
    canon(&J::obj(vec![
        ("format", J::s("brix.oracle.fixture@1")),
        (
            "body",
            J::obj(vec![
                ("operation", J::s(operation)),
                (
                    "inputs",
                    J::Obj(inputs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
                ),
                ("roots", J::Arr(vec![])),
                ("objects", J::Arr(objects)),
                ("limits", J::obj(vec![("firings", J::Int(100))])),
            ]),
        ),
    ]))
}

fn run(stdin: &[u8]) -> (J, i32, Vec<u8>) {
    let mut child = Command::new(oracle_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let answer = j(text.trim_end());
    (answer, out.status.code().unwrap(), text.into_bytes())
}

fn body(answer: &J) -> &J {
    assert_eq!(answer.get("format"), Some(&J::s("brix.oracle.answer@1")));
    answer.get("body").unwrap()
}

/// The answer's result bytes must hash to its Ref (bytes and Ref travel together).
fn result_body(answer: &J) -> J {
    let b = body(answer);
    let Some(J::Str(hexed)) = b.get("bytes_hex") else {
        panic!("completed answers carry bytes: {b:?}")
    };
    let bytes: Vec<u8> = (0..hexed.len() / 2)
        .map(|i| u8::from_str_radix(&hexed[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let doc = parse(&bytes, &Limits::BETA1).unwrap();
    let inner = doc.get("body").unwrap().clone();
    let J::Str(format) = doc.get("format").unwrap() else {
        panic!()
    };
    let r = b.get("result").unwrap();
    assert_eq!(
        r.get("digest"),
        Some(&J::Str(hex(&doc_digest(format, &inner))))
    );
    inner
}

const KEY_A: &str = r#"{"sort":{"kind":"key","relation":"A"},"text":"a1"}"#;

fn a_instance() -> (J, J) {
    object(
        "brix.oracle.instance@1",
        &j(&format!(
            r#"{{"pin":null,"rows":[{{"id":{{"relation":"A","key":{{"kind":"const","value":{KEY_A}}}}},"fields":{{}}}}]}}"#
        )),
    )
}

#[test]
fn match_answers_with_a_result_whose_bytes_hash_to_its_ref() {
    let (pr, po) = object(
        "brix.world.pattern@1",
        &j(r#"{"vars":{"k":{"kind":"key","relation":"A"}},
              "rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]}"#),
    );
    let (qr, qo) = object(
        "brix.oracle.query@1",
        &j(r#"{"mode":"arbitrary","require":"all","seed":{}}"#),
    );
    let (ir, io) = a_instance();
    let input = fixture(
        "match",
        vec![("pattern", pr), ("query", qr), ("instance", ir)],
        vec![po, qo, io],
    );
    let (answer, code, bytes) = run(&input);
    assert_eq!(code, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("completed")));
    let m = result_body(&answer);
    assert_eq!(m.get("kind"), Some(&J::s("exhaustive")));
    // Deterministic: the same fixture answers byte for byte.
    assert_eq!(run(&input).2, bytes);
}

#[test]
fn chase_and_dpo_and_morphism_operations_complete() {
    // chase: A(k) -> B(made): one firing, saturated.
    let (rr, ro) = object(
        "brix.oracle.rules@1",
        &j(
            r#"{"rules":[{"body":{"vars":{"k":{"kind":"key","relation":"A"}},
              "rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
            "head":{"vars":{},"rows":{"y":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{}}},"tests":[]},
            "exists":{}}]}"#,
        ),
    );
    let (ir, io) = a_instance();
    let (answer, code, _) = run(&fixture(
        "chase",
        vec![("rules", rr), ("instance", ir)],
        vec![ro, io],
    ));
    assert_eq!(code, 0);
    let r = result_body(&answer);
    assert_eq!(r.get("finish"), Some(&J::s("saturated")));
    assert_eq!(r.get("firings"), Some(&J::Int(1)));
    // dpo: add one motif row.
    let (sr, so) = object(
        "brix.oracle.schema@1",
        &j(
            r#"{"relations":{"motif":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]}"#,
        ),
    );
    let (gr, go) = object("brix.oracle.rows@1", &j(r#"{"rows":[]}"#));
    let (ur, uo) = object(
        "brix.world.rule@2",
        &j(
            r#"{"left":[],"interface":[],"right":[{"id":{"relation":"motif","key":"m1"},"fields":{}}]}"#,
        ),
    );
    let (answer, code, _) = run(&fixture(
        "dpo",
        vec![("schema", sr), ("rows", gr), ("rule", ur)],
        vec![so, go, uo],
    ));
    assert_eq!(code, 0, "{answer:?}");
    let rows = result_body(&answer);
    let Some(J::Arr(list)) = rows.get("rows") else {
        panic!("{rows:?}")
    };
    assert_eq!(list.len(), 1);
    // morphism: the identity morphism of one object is preserved.
    let s = r#"{"objects":["X"],"arrows":[],"attributes":[],"equations":[]}"#;
    let (s1, o1) = object("brix.oracle.map-schema@1", &j(s));
    let (mr, mo) = object(
        "brix.oracle.map-morphism@1",
        &j(r#"{"objects":{"X":"X"},"arrows":[],"attributes":[]}"#),
    );
    let (answer, code, _) = run(&fixture(
        "morphism",
        vec![
            ("source_schema", s1.clone()),
            ("target_schema", s1),
            ("morphism", mr),
        ],
        vec![o1, mo],
    ));
    assert_eq!(code, 0, "{answer:?}");
    assert_eq!(result_body(&answer).get("status"), Some(&J::s("Preserved")));
}

#[test]
fn malformed_missing_tampered_and_unimplemented_are_explicit() {
    let (qr, qo) = object(
        "brix.oracle.query@1",
        &j(r#"{"mode":"arbitrary","require":"all","seed":{}}"#),
    );
    // Missing referenced objects are refused (exit 2), with no result.
    let (answer, code, _) = run(&fixture(
        "match",
        vec![("query", qr.clone())],
        vec![qo.clone()],
    ));
    assert_eq!(code, 2);
    assert_eq!(body(&answer).get("status"), Some(&J::s("invalid")));
    assert_eq!(body(&answer).get("result"), Some(&J::Null));
    // An object whose bytes do not match its reference.
    let mut bad = qo.clone();
    if let J::Obj(m) = &mut bad {
        for (k, v) in m.iter_mut() {
            if k == "bytes_hex" {
                *v = J::Str("7b7d".into());
            }
        }
    }
    let (_, code, _) = run(&fixture("match", vec![("query", qr)], vec![bad]));
    assert_eq!(code, 2);
    // Not even JSON.
    assert_eq!(run(b"not json").1, 2);
    // Every contract operation has a handler: with its inputs absent each is
    // refused as malformed (exit 2), never an unconditional "unsupported" 0.
    for op in [
        "swap",
        "plot",
        "verify_log",
        "verify_plan",
        "goal",
        "gate",
        "impact",
        "record",
    ] {
        let (answer, code, _) = run(&fixture(op, vec![], vec![]));
        assert_eq!(code, 2, "{op}");
        assert_eq!(body(&answer).get("status"), Some(&J::s("invalid")), "{op}");
        assert_eq!(body(&answer).get("result"), Some(&J::Null), "{op}");
    }
    // An unknown operation is malformed, not unsupported.
    assert_eq!(run(&fixture("nonsense", vec![], vec![])).1, 2);
}

#[test]
fn review2_oracle_dispatches_required_operations() {
    // Even absent arguments must exercise the operation's input validation.
    let mut missing = vec![];
    for op in [
        "swap",
        "plot",
        "verify_log",
        "verify_plan",
        "goal",
        "gate",
        "impact",
        "record",
    ] {
        let (answer, code, _) = run(&fixture(op, vec![], vec![]));
        if code == 0 && body(&answer).get("status") == Some(&J::s("unsupported")) {
            missing.push(op);
        }
    }
    assert!(missing.is_empty(), "operation not dispatched: {missing:?}");
}

#[test]
fn review2_oracle_unresolved_ref() {
    let (pr, po) = object(
        "brix.world.pattern@1",
        &j(
            r#"{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]}"#,
        ),
    );
    let (qr, qo) = object(
        "brix.oracle.query@1",
        &j(r#"{"mode":"arbitrary","require":"all","seed":{}}"#),
    );
    let (ir, io) = a_instance();
    let (sr, _) = object("brix.oracle.schema@1", &j("{}"));
    let input = fixture(
        "match",
        vec![
            ("pattern", pr),
            ("query", qr),
            ("instance", ir),
            ("schema", sr),
        ],
        vec![po, qo, io],
    );
    let (answer, code, _) = run(&input);
    assert_eq!(
        code,
        2,
        "missing referenced schema object, status {:?}",
        body(&answer).get("status")
    );
}

#[test]
fn review2_oracle_zero_work() {
    let (pr, po) = object(
        "brix.world.pattern@1",
        &j(
            r#"{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]}"#,
        ),
    );
    let (qr, qo) = object(
        "brix.oracle.query@1",
        &j(r#"{"mode":"arbitrary","require":"all","seed":{}}"#),
    );
    let (ir, io) = a_instance();
    let mut doc = parse(
        &fixture(
            "match",
            vec![("pattern", pr), ("query", qr), ("instance", ir)],
            vec![po, qo, io],
        ),
        &Limits::BETA1,
    )
    .unwrap();
    let J::Obj(fields) = &mut doc else {
        unreachable!()
    };
    let J::Obj(inner) = &mut fields.iter_mut().find(|(k, _)| k == "body").unwrap().1 else {
        unreachable!()
    };
    inner.iter_mut().find(|(k, _)| k == "limits").unwrap().1 = j(
        r#"{"work":0,"bytes":100000,"firings":100,"unions":100,"rows":100,"nulls":100,"depth":64,"matches":100,"attempts":100}"#,
    );
    let (answer, code, _) = run(&canon(&doc));
    assert_eq!(code, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("unfinished")));
}

#[test]
fn review2_oracle_same_key() {
    let (rr, ro) = object(
        "brix.oracle.rules@1",
        &j(r#"{"rules":[{
        "body":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
        "head":{"vars":{},"rows":{
          "y":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"a"}}}},
          "z":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"b"}}}}
        },"tests":[]}, "exists":{}}]}"#),
    );
    let (ir, io) = a_instance();
    let mut child = Command::new(oracle_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&fixture(
            "chase",
            vec![("rules", rr), ("instance", ir)],
            vec![ro, io],
        ))
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        matches!(out.status.code(), Some(0 | 2)),
        "exit {}, stderr {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let answer = j(String::from_utf8(out.stdout).unwrap().trim_end());
    assert!(body(&answer).get("status").is_some());
}

#[test]
fn the_reason_behind_a_refusal_is_told_and_matches_the_answer() {
    use brix_csets_oracle::fixture::{answer_bytes, answer_explained};
    let (rr, ro) = object("brix.oracle.rules@1", &j(SAME_KEY_RULES));
    let (ir, io) = a_instance();
    let clash = fixture("chase", vec![("rules", rr), ("instance", ir)], vec![ro, io]);
    for (input, status, format, code) in [
        (clash, "contradicted", "brix.oracle.clash@1", 0),
        (b"{}".to_vec(), "invalid", "brix.oracle.invalid@1", 2),
    ] {
        let (bytes, exit, why) = answer_explained(&input);
        assert_eq!((bytes.clone(), exit), answer_bytes(&input));
        assert_eq!(exit, code);
        let why = why.expect("a reason");
        let told = why.strip_prefix(&format!("{status}: ")).unwrap();
        // The answer holds the digest of exactly this text.
        let answer = j(std::str::from_utf8(&bytes).unwrap());
        let digest = body(&answer).get("witness").and_then(|w| w.get("digest"));
        let J::Str(want) = digest.unwrap().clone() else {
            panic!("a digest")
        };
        assert_eq!(hex(&doc_digest(format, &j(told))), want);
    }
}

const SAME_KEY_RULES: &str = r#"{"rules":[{
    "body":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
    "head":{"vars":{},"rows":{
      "y":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"a"}}}},
      "z":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"b"}}}}
    },"tests":[]}, "exists":{}}]}"#;

#[test]
fn same_key_clash_is_witnessed_with_both_rows() {
    let (rr, ro) = object("brix.oracle.rules@1", &j(SAME_KEY_RULES));
    let (ir, io) = a_instance();
    let (answer, code, _) = run(&fixture(
        "chase",
        vec![("rules", rr), ("instance", ir)],
        vec![ro, io],
    ));
    assert_eq!(code, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("contradicted")));
    assert_eq!(body(&answer).get("result"), Some(&J::Null));
    assert!(matches!(body(&answer).get("witness"), Some(J::Obj(_))));
}

#[test]
fn verify_log_rejects_an_empty_claim_for_an_active_trigger() {
    let rules = r#"{"rules":[{
        "body":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
        "head":{"vars":{},"rows":{"y":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{}}},"tests":[]},
        "exists":{}}]}"#;
    let (rr, ro) = object("brix.oracle.rules@1", &j(rules));
    let (ir, io) = a_instance();
    let (lr, lo) = object("brix.oracle.chase-log@1", &j(r#"{"events":[]}"#));
    let (answer, code, _) = run(&fixture(
        "verify_log",
        vec![("rules", rr), ("instance", ir), ("log", lr)],
        vec![ro, io, lo],
    ));
    assert_eq!(code, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("refused")));
}

#[test]
fn every_contract_operation_has_a_real_handler() {
    // `impact` with real inputs completes (exit 0) with a classification, and
    // none of the eight operations can answer `not_computable` (exit 3).
    let (br, bo) = object(
        "brix.oracle.rows@1",
        &j(r#"{"rows":[{"id":{"relation":"item","key":"a"},"fields":{"n":"1"}}]}"#),
    );
    let (ar, ao) = object("brix.oracle.rows@1", &j(r#"{"rows":[]}"#));
    let point = r#"{"kind":"published","value":{"manifest_digest":"0000000000000000000000000000000000000000000000000000000000000000","revision_seq":1,"revision_digest":"0000000000000000000000000000000000000000000000000000000000000000"}}"#;
    let (cr, co) = object(
        "brix.oracle.impact@1",
        &j(&format!(
            r#"{{"from":{point},"to":{point},"identities":[],"identities_attested":true,
            "before_complete":true,"after_complete":true,"claims":[{{"key":{{"kind":"data_claim","name":"c","entity":"a","params":"00"}},
            "before":{{"target_id":"aa"}},"after":null,
            "deps":{{"loci":[{{"side":"source","at":{point}}}],"rows":[{{"locus":{{"side":"source","at":{point}}},"row":{{"relation":"item","key":"a"}}}}],
            "scans":[],"idents":[],"gaps":[],"complete":true}},"after_value":null}}]}}"#
        )),
    );
    let (answer, code, _) = run(&fixture(
        "impact",
        vec![("before", br), ("after", ar), ("claims", cr)],
        vec![bo, ao, co],
    ));
    assert_eq!(code, 0, "{answer:?}");
    assert_eq!(body(&answer).get("status"), Some(&J::s("completed")));
    for op in [
        "swap",
        "plot",
        "verify_log",
        "verify_plan",
        "goal",
        "gate",
        "impact",
        "record",
    ] {
        let (answer, code, _) = run(&fixture(op, vec![], vec![]));
        assert_ne!(code, 3, "{op}");
        assert_ne!(body(&answer).get("status"), Some(&J::s("not_computable")));
    }
}

#[test]
fn review3_oracle_requires_nested_goal_object() {
    let (goal, _) = object("brix.world.migration-goal@1", &j("{}"));
    let (r, o) = object(
        "brix.world.bound-intent@1",
        &J::obj(vec![
            ("goal", goal),
            ("bindings", j("[]")),
            ("adoptions", j("[]")),
        ]),
    );
    let (answer, code, _) = run(&fixture("record", vec![("record", r)], vec![o]));
    assert_eq!(
        code,
        2,
        "absent goal reached {:?}",
        body(&answer).get("status")
    );
}

#[test]
fn proof_transition_record_without_policy_is_not_certified_by_hashing() {
    let (reference, object) = object("brix.world.proof-transition-record@2", &j("{}"));
    let (answer, _, _) = run(&fixture(
        "record",
        vec![("record", reference)],
        vec![object],
    ));
    assert_eq!(body(&answer).get("status"), Some(&J::s("refused")));
}

#[test]
fn review3_oracle_dpo_result_obeys_live_rows() {
    let (sr, so) = object(
        "brix.oracle.schema@1",
        &j(
            r#"{"relations":{"motif":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]}"#,
        ),
    );
    let (gr, go) = object("brix.oracle.rows@1", &j(r#"{"rows":[]}"#));
    let (ur, uo) = object(
        "brix.world.rule@2",
        &j(
            r#"{"left":[],"interface":[],"right":[{"id":{"relation":"motif","key":"m1"},"fields":{}}]}"#,
        ),
    );
    let input = fixture(
        "dpo",
        vec![("schema", sr), ("rows", gr), ("rule", ur)],
        vec![so, go, uo],
    );
    let (good, code, _) = run(&input);
    assert_eq!(code, 0);
    assert!(matches!(result_body(&good).get("rows"),Some(J::Arr(list)) if list.len()==1));
    let limited = String::from_utf8(input)
        .unwrap()
        .replace(r#""firings":100"#, r#""rows":0"#);
    let (answer, code, _) = run(limited.as_bytes());
    assert_eq!(code, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("unfinished")));
}

#[test]
fn review3_oracle_merges_nonrigid_sibling() {
    let (rr, ro) = object(
        "brix.oracle.rules@1",
        &j(r#"{"rules":[{
        "body":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
        "head":{"vars":{"n":{"kind":"attr","ty":"str"}},"rows":{
          "y":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"var","value":"n"}}},
          "z":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"const","value":{"sort":{"kind":"attr","ty":"str"},"text":"fixed"}}}}
        },"tests":[]}, "exists":{"n":{"kind":"attr","ty":"str"}}}]}"#),
    );
    let (ir, io) = a_instance();
    let (answer, c, _) = run(&fixture(
        "chase",
        vec![("rules", rr), ("instance", ir)],
        vec![ro, io],
    ));
    assert_eq!(c, 0, "{:?}", body(&answer).get("status"));
    assert_eq!(body(&answer).get("status"), Some(&J::s("completed")));
    let out = result_body(&answer);
    assert_eq!(out.get("finish"), Some(&J::s("saturated")));
    let Some(J::Arr(rows)) = out.get("rows") else {
        panic!("{out:?}")
    };
    assert_eq!(rows.len(), 2);
}

#[test]
fn r3_oracle_closure_reports_the_first_missing_reference_path() {
    // record -> intent (present) -> goal (present) -> spec (absent).
    let (spec, _) = object("brix.world.migration-spec@1", &j(r#"{"st":[]}"#));
    let (goal, go) = object(
        "brix.world.migration-goal@1",
        &J::obj(vec![("spec_ref", spec)]),
    );
    let (r, o) = object(
        "brix.world.bound-intent@1",
        &J::obj(vec![("goal", goal), ("bindings", j("[]"))]),
    );
    let (answer, code, _) = run(&fixture("record", vec![("record", r)], vec![o, go]));
    assert_eq!(code, 2, "{:?}", body(&answer).get("status"));
    let witness = body(&answer).get("witness").unwrap();
    assert!(matches!(witness, J::Obj(_)));
}

#[test]
fn r3_oracle_dpo_rows_boundary_is_inclusive() {
    let (sr, so) = object(
        "brix.oracle.schema@1",
        &j(
            r#"{"relations":{"motif":{"key_field":"id","attributes":{},"arrows":{}}},"equations":[]}"#,
        ),
    );
    let (gr, go) = object("brix.oracle.rows@1", &j(r#"{"rows":[]}"#));
    let (ur, uo) = object(
        "brix.world.rule@2",
        &j(
            r#"{"left":[],"interface":[],"right":[{"id":{"relation":"motif","key":"m1"},"fields":{}}]}"#,
        ),
    );
    let input = fixture(
        "dpo",
        vec![("schema", sr), ("rows", gr), ("rule", ur)],
        vec![so, go, uo],
    );
    let at_cap = String::from_utf8(input)
        .unwrap()
        .replace(r#""firings":100"#, r#""rows":1"#);
    let (answer, code, _) = run(at_cap.as_bytes());
    assert_eq!(code, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("completed")));
}

#[test]
fn r3_oracle_two_fresh_nulls_at_one_key_merge() {
    let (rr, ro) = object(
        "brix.oracle.rules@1",
        &j(r#"{"rules":[{
        "body":{"vars":{"k":{"kind":"key","relation":"A"}},"rows":{"x":{"relation":"A","key":{"kind":"var","value":"k"},"fields":{}}},"tests":[]},
        "head":{"vars":{"n":{"kind":"attr","ty":"str"},"m":{"kind":"attr","ty":"str"}},"rows":{
          "y":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"var","value":"n"}}},
          "z":{"relation":"B","key":{"kind":"const","value":{"sort":{"kind":"key","relation":"B"},"text":"made"}},"fields":{"v":{"kind":"var","value":"m"}}}
        },"tests":[]}, "exists":{"n":{"kind":"attr","ty":"str"},"m":{"kind":"attr","ty":"str"}}}]}"#),
    );
    let (ir, io) = a_instance();
    let (answer, c, _) = run(&fixture(
        "chase",
        vec![("rules", rr), ("instance", ir)],
        vec![ro, io],
    ));
    assert_eq!(c, 0);
    assert_eq!(body(&answer).get("status"), Some(&J::s("completed")));
    let Some(J::Arr(rows)) = result_body(&answer).get("rows").cloned() else {
        panic!()
    };
    assert_eq!(rows.len(), 2);
}
