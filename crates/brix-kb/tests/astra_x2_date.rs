//! Native Date conformance at ordinary source, decision, and world codec entry points.
use brix_canon::Date;
use brix_kb::world::decision_codec::{decode_entity_id, encode_entity_id, Value};
use brix_lower::l3_v2::{L3SchemaType, L3ValueV2};
use brix_lower::{
    lower_finite_decision_plan, FiniteDecisionLowerError, FiniteDecisionPlan,
    FiniteDecisionRuntime, FINITE_DECISION_PROFILE,
};
use brix_syntax::{ast, parse};

fn lower(source: &str) -> Result<FiniteDecisionPlan, FiniteDecisionLowerError> {
    lower_finite_decision_plan(
        &parse(source).expect("valid source fixture"),
        FINITE_DECISION_PROFILE,
    )
}

fn rule(declarations: &str, body: &str) -> String {
    format!("{declarations}\nrule r() = {body}\npropose p(r) priority 1 when true = r\ncommit c from (p)\n")
}

/// Record the runtime symptom too, so grammar errors or a harmless alternative lowering
/// cannot be mistaken for acceptance of a bad operation.
fn expect_rejected_at_lowering(cases: Vec<(String, String)>) {
    let mut admitted = Vec::new();
    for (name, source) in cases {
        if let Ok(plan) = lower(&source) {
            let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
            admitted.push(format!("{name} -> {:?}", run.first_fault()));
        }
    }
    assert!(
        admitted.is_empty(),
        "admitted ill-typed source: {}",
        admitted.join("; ")
    );
}

#[test]
fn integer_division_and_remainder_refuse_date_during_lowering() {
    let mut cases = Vec::new();
    for op in ["div_floor", "div_ceil", "div_half_even", "mod_euclid"] {
        let body = format!("{op}(date(\"2000-02-29\"), 2)");
        cases.push((op.to_owned(), rule("", &body)));
    }
    expect_rejected_at_lowering(cases);
}

#[test]
fn branch_results_retain_the_date_sort_for_comparison_and_arithmetic() {
    let declarations =
        "let d = match true { true => date(\"2000-02-29\")  false => date(\"2001-01-01\") }";
    let cases = ["d == 1", "d <= 1", "d + 1", "d != \"2000-02-29\""]
        .into_iter()
        .map(|body| (body.to_owned(), rule(declarations, body)))
        .collect();
    expect_rejected_at_lowering(cases);
}

#[test]
fn date_component_of_a_world_composite_key_round_trips() {
    let date = Value::Date(Date::parse_iso("0999-12-31").unwrap());
    let key = [date, Value::Str("a".into())];
    let encoded = encode_entity_id(&key);
    let types = [ast::Ty::Named("Date".into()), ast::Ty::Named("Str".into())];
    assert_eq!(
        decode_entity_id(&encoded, &types).expect("decode encoder-generated typed key"),
        key
    );
}

#[test]
fn world_expression_contract_distinguishes_native_date() {
    let ty = ast::Ty::Named("Date".into());
    let actual = brix_lower::world_expr::contract(&ty).unwrap();
    let date = L3ValueV2::Date(Date::parse_iso("2000-02-29").unwrap());
    assert!(
        brix_lower::l3_v2::validate_l3_value(&date, &actual, &Default::default(), "field").is_ok(),
        "bare Date with no nominal declarations resolved to {actual:?}"
    );
    assert_eq!(actual, L3SchemaType::Date);
}

#[test]
fn a_structured_world_row_can_contain_native_date() {
    use brix_kb::world::{
        reference, TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldNetwork,
    };
    use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};

    let source = r#"
config Event = { day: Date }
rel input events: { id: Str, event: Event } key id
decide due for e in events per id {
  propose past priority 1 when e.event.day < date("2000-03-01") = true
}
"#;
    let loader = |name: &str| (name == "root").then(|| source.to_owned());
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .expect("link Date field");
    let mut net = WorldNetwork::from_program(&linked).expect("build Date decision");
    let mut tuple = TupleRecord::new();
    tuple.set_str("id", "one");
    tuple.set_str("event", r#"{"type":"record","nominal":"root::Event","fields":[{"name":"day","value":{"type":"date","value":"2000-02-29"}}]}"#);
    let batch = WorldBatch::new(
        0,
        "events",
        vec![WorldBatchOp::Upsert {
            relation: "root::events".into(),
            key: WorldKey::from_u64(1),
            tuple: tuple.to_tuple(),
        }],
    );
    let result = net
        .apply_batch(&batch)
        .expect("apply a well-typed Date row");
    assert_eq!(
        result.settlements["root::due"]["one"].value,
        Value::Bool(true)
    );
    let reference = reference::from_program(&linked).unwrap();
    let verified = reference::evaluate(&reference, &net.current_state().unwrap().base_relations)
        .expect("replay a well-typed Date row");
    assert_eq!(
        verified.settlements["root::due"]["one"].value,
        reference::Value::Bool(true)
    );
}

#[test]
fn instantiated_generic_date_payload_keeps_its_sort_while_lowering() {
    use brix_lower::{canonicalize_input_shards, decode_input_shard, InputLimits};
    let source = rule(
        "config Box<T> = Packed(T)\ninput b: Box<Date>",
        "match b { Packed(d) => d == 1 }",
    );
    if let Ok(plan) = lower(&source) {
        let limits = InputLimits::default();
        let json = br#"{"schema":"brix.input@6","values":{"b":{"type":"sum","nominal":"Box<Date>","variant":"Packed","args":[{"type":"date","value":"2000-02-29"}]}}}"#;
        let shard = decode_input_shard(json, &limits).unwrap();
        let snapshot = canonicalize_input_shards(vec![shard], &limits).unwrap();
        let run = FiniteDecisionRuntime::build_with_inputs(&plan, &snapshot)
            .unwrap()
            .run();
        panic!(
            "Date payload compared to Int was admitted; runtime {:?}",
            run.first_fault()
        );
    }
}

#[test]
fn a_nonempty_native_date_list_honours_its_ascription() {
    let source = rule("", "only(([date(\"2000-02-29\")]: List<Date>))");
    let plan = lower(&source).expect("ascribe List<Date> to a list containing a Date");
    let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
    assert!(
        run.first_fault().is_none(),
        "valid List<Date> faulted: {:?}",
        run.first_fault()
    );
    assert_eq!(
        run.facts[0].value,
        L3ValueV2::Date(Date::parse_iso("2000-02-29").unwrap())
    );
}

#[test]
fn multiple_date_constructors_still_require_disambiguation() {
    let source = rule(
        "config A = date(Str)\nconfig B = date(Str)",
        "date(\"2000-02-29\")",
    );
    match lower(&source) {
        Err(FiniteDecisionLowerError::ExprError(
            brix_lower::l3_v2::L3V2LowerError::AmbiguousConstructor { .. },
        )) => {}
        Err(err) => panic!("expected constructor ambiguity, got {err:?}"),
        Ok(plan) => panic!(
            "ambiguous user call resolved to {:?}",
            FiniteDecisionRuntime::build(&plan).unwrap().run().facts[0].value
        ),
    }
}

#[test]
fn a_bound_type_parameter_named_date_still_instantiates_to_int() {
    let source = r#"
config Box<Date> = Packed(Date)
fn increment(x) = match x { Packed(d) => d + 1 }
rule r() = increment(Packed(7))
propose p(r) priority 1 when r == 8 && true = r
commit c from (p)
"#;
    let plan = lower(source).expect("bound payload type parameter Date takes precedence");
    let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
    assert!(
        run.is_selected(),
        "unexpected result {:?}",
        run.first_fault()
    );
    assert_eq!(run.facts[0].value, L3ValueV2::Int(8));
}
