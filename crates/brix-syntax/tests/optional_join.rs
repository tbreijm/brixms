use brix_syntax::ast::{Item, RelQuery};
use brix_syntax::parse;

#[test]
fn optional_join_clause_is_contextual_and_records_explicit_fallback() {
    let module = parse(
        r#"
rel input left: { id: Str } key id
rel input right: { id: Str, left_id: Str } key id
rel derived result = select { id: l.id } from l in left
    optional r in right on l.id == r.left_id
    otherwise { id: l.id }
"#,
    )
    .expect("optional join parses");
    let Item::RelDerived(derived) = &module.items[2] else {
        panic!("derived declaration")
    };
    let optional = derived.query.optional.as_ref().expect("optional source");
    assert_eq!(optional.binding.var, "r");
    assert_eq!(optional.binding.relation, "right");
    assert!(derived.query.otherwise.is_some());
}

#[test]
fn alpha9_query_debug_shape_is_unchanged_when_optional_join_is_absent() {
    let query = RelQuery {
        union_keys: None,
        union_distinct: false,
        select: brix_syntax::ast::Expr::AnonRecord(vec![(
            "id".into(),
            brix_syntax::ast::Expr::Field(
                Box::new(brix_syntax::ast::Expr::Var("l".into())),
                "id".into(),
            ),
        )]),
        from: vec![brix_syntax::ast::RelBinding {
            var: "l".into(),
            relation: "left".into(),
        }],
        where_clause: None,
        exists: None,
        optional: None,
        otherwise: None,
        group_by: vec![],
        cross_joins: vec![],
        having: None,
        union_projections: vec![],
        closure: None,
    };
    assert_eq!(
        format!("{query:?}"),
        "RelQuery { union_keys: None, union_distinct: false, select: AnonRecord([(\"id\", Field(Var(\"l\"), \"id\"))]), from: [RelBinding { var: \"l\", relation: \"left\" }], where_clause: None, not_exists: None, group_by: [] }"
    );
}
