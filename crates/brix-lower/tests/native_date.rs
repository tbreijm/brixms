//! Beta 1 lane D: native validated Date through real finite decisions
//! (owner ruling D-CMP-1; contract C-13). Date is an opt-in sort: a Date input
//! (`brix.input@6`), a `date("YYYY-MM-DD")` literal and chronological order,
//! while every program that never mentions the native Date keeps its bytes.

use brix_canon::{Canonical, Date};
use brix_lower::input::{InputSnapshot, InputValue};
use brix_lower::l3_v2::L3ValueV2;
use brix_lower::{
    canonicalize_input_shards, check_finite_decision_audit_input_bundle_from_source_with_inputs_v1,
    decode_audit_input_bundle_v1, decode_input_shard, finite_decision_program_id,
    lower_finite_decision_plan, produce_finite_decision_audit_input_bundle_v1, AuditDecodeLimits,
    FiniteDecisionLowerError, FiniteDecisionPlan, FiniteDecisionRuntime, InputLimits, PlanLimitsV1,
    FINITE_DECISION_PROFILE,
};
use brix_syntax::{parse, ParseLimits};
use std::cmp::Ordering;

fn lower(source: &str) -> Result<FiniteDecisionPlan, FiniteDecisionLowerError> {
    let module = parse(source).expect("fixture parses");
    lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE)
}

fn snapshot(json: &str) -> InputSnapshot {
    let limits = InputLimits::default();
    let shard = decode_input_shard(json.as_bytes(), &limits).expect("shard decodes");
    canonicalize_input_shards(vec![shard], &limits).expect("snapshot canonicalizes")
}

fn date_input(iso: &str) -> String {
    format!(r#"{{"schema":"brix.input@6","values":{{"start":{{"type":"date","value":"{iso}"}}}}}}"#)
}

fn compare_source(op: &str, rhs: &str) -> String {
    format!(
        "input start: Date\n\
         rule r() = start {op} {rhs}\n\
         propose p(r) priority 1 when r == true = true\n\
         commit c from (p)\n"
    )
}

fn expected(op: &str, left: Ordering) -> bool {
    match op {
        "<" => left.is_lt(),
        "<=" => left.is_le(),
        ">" => left.is_gt(),
        ">=" => left.is_ge(),
        "==" => left.is_eq(),
        "!=" => left.is_ne(),
        _ => unreachable!(),
    }
}

/// The legacy named-`date` program of Astra's X1 control; its frozen id.
const LEGACY_DATE_FN_ID: &str = "b620564f5df98b20ddbda208c0901793026c848df1a34b759b42162dd5cbc4ef";
const LEGACY_DATE_FN: &str = r#"
fn date(s: Str): Int = 7
rule r() = date("2024-02-29")
propose p(r) priority 1 when r == 7 = true
commit c from (p)
"#;

/// A comparison-bearing program with no Date in it: its identity must not move.
const OLD_INT_CMP: &str = "rule r() = 1 <= 2\n\
    propose p(r) priority 1 when r == true = true\ncommit c from (p)\n";

#[test]
fn native_date_order_replays_without_moving_old_ids() {
    let probes = ["1999-12-31", "2000-02-29", "2000-03-01"];
    let rhs = "date(\"2000-02-29\")";
    let pivot = Date::parse_iso("2000-02-29").unwrap();
    let mut ids = std::collections::BTreeSet::new();
    for op in ["<", "<=", ">", ">=", "==", "!="] {
        let source = compare_source(op, rhs);
        // Admission: the plan lowers, and declares a native Date input.
        let plan = lower(&source).unwrap_or_else(|e| panic!("{op}: {e:?}"));
        let program = finite_decision_program_id(&plan);
        assert!(
            ids.insert(program),
            "{op}: distinct operators, distinct ids"
        );
        for iso in probes {
            let date = Date::parse_iso(iso).unwrap();
            let snap = snapshot(&date_input(iso));
            let runtime = FiniteDecisionRuntime::build_with_inputs(&plan, &snap).unwrap();
            let run = runtime.run();
            // Execution: the chronological verdict, never a fault.
            assert!(
                run.first_fault().is_none(),
                "{op} {iso}: {:?}",
                run.first_fault()
            );
            assert_eq!(
                run.is_selected(),
                expected(op, date.cmp(&pivot)),
                "{op} {iso}"
            );
            // Independent replay: the bundle verifies against the source
            // and the same input snapshot, and only against that snapshot.
            let bundle = produce_finite_decision_audit_input_bundle_v1(&runtime, &run)
                .unwrap_or_else(|e| panic!("{op} {iso}: bundle {e}"));
            let decoded =
                decode_audit_input_bundle_v1(&bundle.canon_bytes(), &AuditDecodeLimits::strict())
                    .expect("bundle decodes");
            let report = check_finite_decision_audit_input_bundle_from_source_with_inputs_v1(
                source.as_bytes(),
                program,
                ParseLimits::strict(),
                &PlanLimitsV1::generous(),
                &decoded,
                &AuditDecodeLimits::strict(),
                &snap,
            )
            .unwrap_or_else(|e| panic!("{op} {iso}: replay {e}"));
            assert_eq!(report.status(), "audit-bundle-verified", "{op} {iso}");
            assert_eq!(report.context, run.context);
            // A different date is a different context: replay must refuse it.
            let other = snapshot(&date_input(if iso == "1999-12-31" {
                "2000-03-01"
            } else {
                "1999-12-31"
            }));
            assert!(
                check_finite_decision_audit_input_bundle_from_source_with_inputs_v1(
                    source.as_bytes(),
                    program,
                    ParseLimits::strict(),
                    &PlanLimitsV1::generous(),
                    &decoded,
                    &AuditDecodeLimits::strict(),
                    &other,
                )
                .is_err(),
                "{op} {iso}: replay under another date must fail"
            );
        }
    }

    // Old identities do not move: the frozen legacy `date` program, and a
    // Date-free comparison program (plan, run context and bundle verify).
    let legacy = lower(LEGACY_DATE_FN).unwrap();
    assert_eq!(
        finite_decision_program_id(&legacy).to_hex(),
        LEGACY_DATE_FN_ID
    );
    let old = lower(OLD_INT_CMP).unwrap();
    assert_eq!(
        finite_decision_program_id(&old).to_hex(),
        OLD_INT_CMP_ID,
        "a Date-free comparison program keeps its program id"
    );
    let runtime = FiniteDecisionRuntime::build(&old).unwrap();
    let run = runtime.run();
    assert!(run.is_selected());
    let bundle = produce_finite_decision_audit_input_bundle_v1(&runtime, &run).unwrap();
    let decoded =
        decode_audit_input_bundle_v1(&bundle.canon_bytes(), &AuditDecodeLimits::strict()).unwrap();
    assert_eq!(
        brix_lower::check_finite_decision_audit_input_bundle_from_source_v1(
            OLD_INT_CMP.as_bytes(),
            finite_decision_program_id(&old),
            ParseLimits::strict(),
            &PlanLimitsV1::generous(),
            &decoded,
            &AuditDecodeLimits::strict(),
        )
        .unwrap()
        .status(),
        "audit-bundle-verified"
    );
}

/// Pinned from the base commit (before any Date capability existed).
const OLD_INT_CMP_ID: &str = "204afe3912a322dad5f8a8f4dc4589cc551f9d9358e28509787a6d71ba5ff484";

#[test]
fn native_date_input_codec_is_versioned_and_canonical() {
    let snap = snapshot(&date_input("2000-02-29"));
    let value = snap.get("start").unwrap();
    let InputValue::Date(date) = value else {
        panic!("{value:?}")
    };
    assert_eq!(date.as_iso(), "2000-02-29");
    assert_eq!(value.to_l3_value(), L3ValueV2::Date(*date));
    // Not a string: it never aliases the Str with the same text.
    let as_str = snapshot(
        r#"{"schema":"brix.input@6","values":{"start":{"type":"string","value":"2000-02-29"}}}"#,
    );
    assert_ne!(snap.id(), as_str.id());
    // Older schemas refuse a date anywhere, including nested.
    for version in 1..=5 {
        for value in [
            r#"{"type":"date","value":"2000-02-29"}"#.to_owned(),
            r#"{"type":"list","items":[{"type":"date","value":"2000-02-29"}]}"#.to_owned(),
        ] {
            let json =
                format!(r#"{{"values":{{"start":{value}}},"schema":"brix.input@{version}"}}"#);
            assert!(
                decode_input_shard(json.as_bytes(), &InputLimits::default()).is_err(),
                "{json}"
            );
        }
    }
    // Invalid calendar text and non-string payloads are refused.
    for bad in [
        "1900-02-29",
        "2023-04-31",
        "2024-2-29",
        "0000-01-01",
        "2024-02-29 ",
    ] {
        assert!(
            decode_input_shard(date_input(bad).as_bytes(), &InputLimits::default()).is_err(),
            "{bad}"
        );
    }
    let numeric =
        r#"{"schema":"brix.input@6","values":{"start":{"type":"date","value":20000229}}}"#;
    assert!(decode_input_shard(numeric.as_bytes(), &InputLimits::default()).is_err());
}

#[test]
fn native_date_leap_centuries_and_mixed_sorts() {
    // 1900 is not a leap year, 2000 is: an exact date is invalid by whichever
    // checker sees it, at lowering as at admission.
    assert!(lower(&compare_source("<", "date(\"1900-02-29\")")).is_err());
    assert!(lower(&compare_source("<", "date(\"2000-02-29\")")).is_ok());
    assert!(lower(&compare_source("<", "date(\"2023-04-31\")")).is_err());
    assert!(lower(&compare_source("<", "date(\"2024-2-29\")")).is_err());
    // 1900-03-01 sorts before 2000-02-29 chronologically (and bytewise).
    let plan = lower(&compare_source("<", "date(\"2000-02-29\")")).unwrap();
    for (iso, selected) in [
        ("1900-03-01", true),
        ("2000-02-28", true),
        ("2000-03-01", false),
    ] {
        let run = FiniteDecisionRuntime::build_with_inputs(&plan, &snapshot(&date_input(iso)))
            .unwrap()
            .run();
        assert_eq!(run.is_selected(), selected, "{iso}");
    }
    // Mixed sorts are refused at typing/lowering, for all six relations and in
    // both operand orders, never as a runtime fault.
    for op in ["<", "<=", ">", ">=", "==", "!="] {
        for rhs in ["\"2000-02-29\"", "20000229", "true"] {
            let source = compare_source(op, rhs);
            assert!(lower(&source).is_err(), "Date {op} {rhs} must not lower");
            let flipped = format!(
                "input start: Date\nrule r() = {rhs} {op} start\n\
                 propose p(r) priority 1 when r == true = true\ncommit c from (p)\n"
            );
            assert!(lower(&flipped).is_err(), "{rhs} {op} Date must not lower");
        }
    }
    // A Str input and a Date input of the same text do not mix either.
    let mixed = "input start: Date\ninput other: Str\nrule r() = start <= other\n\
                 propose p(r) priority 1 when r == true = true\ncommit c from (p)\n";
    assert!(lower(mixed).is_err());
    // A Date is not a number: no arithmetic, no ordering with Int.
    let arith = "input start: Date\nrule r() = start + 1\n\
                 propose p(r) priority 1 when true = true\ncommit c from (p)\n";
    assert!(lower(arith).is_err());
    // A snapshot supplying a Str where a Date is declared is refused.
    let plan = lower(&compare_source("<", "date(\"2000-02-29\")")).unwrap();
    let wrong = snapshot(
        r#"{"schema":"brix.input@6","values":{"start":{"type":"string","value":"1999-12-31"}}}"#,
    );
    assert!(FiniteDecisionRuntime::build_with_inputs(&plan, &wrong).is_err());
}

#[test]
fn legacy_named_date_and_str_keep_their_bindings() {
    // A user config named `Date` keeps its meaning: a nominal record/sum, not
    // the native sort, and a Str input stays a Str.
    let source = r#"
config Date = Early | Late
input d: Date
input s: Str
rule r() = d == Early && s == "x"
propose p(r) priority 1 when r == true = true
commit c from (p)
"#;
    let plan = lower(source).expect("a user `Date` config keeps its meaning");
    let early = snapshot(
        r#"{"schema":"brix.input@5","values":{
            "d":{"type":"sum","nominal":"Date","variant":"Early","args":[]},
            "s":{"type":"string","value":"x"}}}"#,
    );
    let run = FiniteDecisionRuntime::build_with_inputs(&plan, &early)
        .unwrap()
        .run();
    assert!(run.is_selected(), "{:?}", run.first_fault());
    // The native date schema is not accepted for the user type.
    let native = snapshot(
        r#"{"schema":"brix.input@6","values":{
            "d":{"type":"date","value":"2000-02-29"},
            "s":{"type":"string","value":"x"}}}"#,
    );
    assert!(FiniteDecisionRuntime::build_with_inputs(&plan, &native).is_err());
    // Its identity is the pre-native-Date identity: a user-config program
    // never reads any native Date code.
    let program = finite_decision_program_id(&plan);
    let again = finite_decision_program_id(&lower(source).unwrap());
    assert_eq!(program, again);

    // A Str is still a Str: ISO text compares only by equality against Str.
    let strs = "input s: Str\nrule r() = s == \"2000-02-29\"\n\
                propose p(r) priority 1 when r == true = true\ncommit c from (p)\n";
    let plan = lower(strs).unwrap();
    let snap = snapshot(
        r#"{"schema":"brix.input@5","values":{"s":{"type":"string","value":"2000-02-29"}}}"#,
    );
    assert!(FiniteDecisionRuntime::build_with_inputs(&plan, &snap)
        .unwrap()
        .run()
        .is_selected());
    let as_date = snapshot(&date_input("2000-02-29").replace("\"start\"", "\"s\""));
    assert!(FiniteDecisionRuntime::build_with_inputs(&plan, &as_date).is_err());
}

#[test]
fn declared_date_function_keeps_call_and_program_identity() {
    // A declared callable `date` takes priority over the native literal, with
    // the frozen identity and call result of the pre-Date lab control.
    let plan = lower(LEGACY_DATE_FN).unwrap();
    assert_eq!(
        finite_decision_program_id(&plan).to_hex(),
        LEGACY_DATE_FN_ID
    );
    let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
    assert!(run.is_selected());
    assert_eq!(run.facts[0].value, L3ValueV2::Int(7));
    // The same call with the declared function shadowing resolves even for a
    // text the native literal would reject: it is a call, not a literal.
    let shadow = r#"
fn date(s: Str): Int = 9
rule r() = date("1900-02-29")
propose p(r) priority 1 when r == 9 = true
commit c from (p)
"#;
    let plan = lower(shadow).expect("a declared `date` is a call, whatever its argument");
    let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
    assert!(run.is_selected());
    assert_eq!(run.facts[0].value, L3ValueV2::Int(9));
    // Without the declaration the same text is the native literal, whose
    // identity differs and which is rejected when invalid.
    let native = "rule r() = date(\"2024-02-29\")\n\
                  propose p(r) priority 1 when true = true\ncommit c from (p)\n";
    let native_plan = lower(native).unwrap();
    let run = FiniteDecisionRuntime::build(&native_plan).unwrap().run();
    assert_eq!(
        run.facts[0].value,
        L3ValueV2::Date(Date::parse_iso("2024-02-29").unwrap())
    );
    assert_ne!(
        finite_decision_program_id(&native_plan).to_hex(),
        LEGACY_DATE_FN_ID
    );
    assert!(lower("rule r() = date(\"1900-02-29\")\npropose p(r) priority 1 when true = true\ncommit c from (p)\n").is_err());
}

#[test]
fn review5_typed_date_list_parameter_preserves_element_type() {
    let mut accepted = vec![];
    for op in ["<", "<=", ">", ">=", "==", "!="] {
        let source = format!(
            r#"
fn bad(xs: List<Date>): Bool = only(xs) {op} 1
rule r() = true || bad([date("2024-06-15")])
propose p(r) priority 1 when r = true
commit c from (p)
"#
        );
        if let Ok(plan) = lower(&source) {
            assert!(FiniteDecisionRuntime::build(&plan)
                .unwrap()
                .run()
                .is_selected());
            accepted.push(op);
        }
    }
    assert!(
        accepted.is_empty(),
        "Date compared to Int via List<Date>: {accepted:?}"
    );
}

#[test]
fn review5_match_of_date_lists_preserves_element_type() {
    let source = r#"
rule r() = only(match true { true => [date("2024-06-15")] false => [date("2024-06-15")] }) == 1
propose p(r) priority 1 when true = r
commit c from (p)
"#;
    if let Ok(plan) = lower(source) {
        let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
        panic!(
            "Date compared to Int was admitted, run {:?}",
            run.first_fault()
        );
    }
}

#[test]
fn review5_integer_operations_reject_input_date_even_without_literal() {
    let mut accepted = vec![];
    for op in ["div_floor", "div_ceil", "div_half_even", "mod_euclid"] {
        let source = format!("input start: Date\nrule r() = {op}(start,2)\npropose p(r) priority 1 when true = r\ncommit c from (p)\n");
        if let Ok(plan) = lower(&source) {
            let input = snapshot(&date_input("2024-06-15"));
            let run = FiniteDecisionRuntime::build_with_inputs(&plan, &input)
                .unwrap()
                .run();
            assert!(run.first_fault().is_some());
            accepted.push(op);
        }
    }
    assert!(accepted.is_empty(), "Date input admitted by {accepted:?}");
}
