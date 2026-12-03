//! Adversarial projection admission: lexical payloads and nominal ownership.
use brix_kb::world::{TupleRecord, Value, WorldBatch, WorldBatchOp, WorldKey, WorldNetwork};
use brix_lower::module_graph::{LinkedProgram, ModuleGraph, ModuleLoaderLimits};
use brix_lower::relation_dag::{decision_field_schemas, lower_relations};
use brix_syntax::ast::Ty;
use std::collections::BTreeMap;

fn linked(source: &str) -> LinkedProgram {
    let sources = BTreeMap::from([("root".to_string(), source.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap()
}

fn program(pattern: &str) -> String {
    format!(
        r#"
config Payload = {{ id: Int }}
config Choice = Has(Payload) | Empty
rel input lhs: {{ id: Str, val: Choice }} key id
rel input rhs: {{ id: Str }} key id
rel derived out = select {{ id: l.id, value: match l.val {{ {pattern} }} }}
 from l in lhs optional r in rhs on l.id == r.id
 otherwise {{ id: l.id, value: match l.val {{ {pattern} }} }}
"#
    )
}

fn input(relation: &str, include_payload: bool) -> WorldBatchOp {
    let mut record = TupleRecord::new();
    record.set_str("id", "subject");
    if include_payload {
        record.set(
            "val",
            Value::Variant {
                nominal: "root::Choice".into(),
                variant: "Has".into(),
                args: vec![Value::Record {
                    nominal: "root::Payload".into(),
                    fields: BTreeMap::from([("id".into(), Value::Int(7))]),
                }],
            }
            .to_bytes(),
        );
    }
    WorldBatchOp::Upsert {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str("subject"),
        tuple: record.to_tuple(),
    }
}

fn assert_payload_projection(pattern: &str) {
    let linked = linked(&program(pattern));
    let dag = lower_relations(&linked).expect("typed pattern payload projection admitted");
    let schemas = decision_field_schemas(&dag, &linked);
    assert_eq!(
        schemas[dag.relation_outputs["root::out"].0]["value"],
        Ty::Named("Int".into()),
        "schema must describe the pattern payload, even when it shadows a row alias"
    );
    let mut net = WorldNetwork::from_program(&linked).unwrap();
    for (revision, ops) in [
        vec![input("lhs", true)],
        vec![input("rhs", false)],
        vec![WorldBatchOp::Remove {
            relation: "root::rhs".into(),
            key: WorldKey::from_str("subject"),
        }],
    ]
    .into_iter()
    .enumerate()
    {
        net.apply_batch(&WorldBatch::new(
            revision as u64,
            format!("r{revision}"),
            ops,
        ))
        .unwrap();
        let rows = net.get_derived_tuples("root::out").unwrap().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_str("value"), Some("7"));
        let state = net.current_state().unwrap();
        let reference = brix_kb::world::reference::from_program(&linked).unwrap();
        let expected =
            brix_kb::world::reference::evaluate(&reference, &state.base_relations).unwrap();
        assert_eq!(state.derived_relations, expected.derived_relations);
    }
}

#[test]
fn optional_projection_can_access_a_pattern_payload_record() {
    assert_payload_projection("Has(p) => p.id Empty => 0");
}

#[test]
fn optional_projection_payload_shadows_outer_alias_and_its_field_types() {
    assert_payload_projection("Has(l) => l.id Empty => 0");
}

#[test]
fn optional_projection_rejects_a_pattern_from_another_nominal_sum() {
    let source = program("Other::Has(p) => 1 _ => 0").replace(
        "config Choice",
        "config Other = Has(Payload)\nconfig Choice",
    );
    WorldNetwork::from_program(&linked(&source.replace("Other::Has(p)", "Choice::Has(p)")))
        .expect("the qualified constructor is valid for its owning sum");
    let error = WorldNetwork::from_program(&linked(&source)).unwrap_err();
    assert!(error.to_string().contains("constructor pattern"), "{error}");
}

#[test]
fn optional_projection_rejects_missing_or_wrongly_typed_payload_fields() {
    for pattern in [
        "Has(p) => p.absent Empty => 0",
        "Has(p) => p.id Empty => true",
    ] {
        assert!(WorldNetwork::from_program(&linked(&program(pattern))).is_err());
    }
}
