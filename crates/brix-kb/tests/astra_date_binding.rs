use brix_lower::l3_v2::L3ValueV2;
use brix_lower::{
    finite_decision_program_id, lower_finite_decision_plan, FiniteDecisionRuntime,
    FINITE_DECISION_PROFILE,
};

// Control: pins the legacy `date` function binding and frozen program id (related to C-13).
#[test]
fn legacy_date_function_receives_iso_text() {
    let source = r#"
fn date(s: Str): Int = 7
rule r() = date("2024-02-29")
propose p(r) priority 1 when r == 7 = true
commit c from (p)
"#;
    let module = brix_syntax::parse(source).unwrap();
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
    let runtime = FiniteDecisionRuntime::build(&plan).unwrap();
    let run = runtime.run();
    assert!(run.is_selected());
    assert_eq!(run.facts[0].value, L3ValueV2::Int(7));
    assert_eq!(
        finite_decision_program_id(&plan).to_hex(),
        "b620564f5df98b20ddbda208c0901793026c848df1a34b759b42162dd5cbc4ef"
    );
}
