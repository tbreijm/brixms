use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use brix_lower::input::MAX_INPUT_CONTAINER_WIDTH;
use brix_lower::l3_v2::L3ValueV2;
use brix_lower::world_expr::CompiledProgramEnv;
use brix_syntax::ast::{Expr, Item};

fn environment(increment: usize) -> CompiledProgramEnv {
    let module = brix_syntax::parse(&format!("fn shift(x: Int): Int = x + {increment}")).unwrap();
    let Item::Fn(helper) = &module.items[0] else {
        panic!("helper")
    };
    CompiledProgramEnv::new(
        &BTreeMap::from([("shift".into(), helper.clone())]),
        Arc::new(BTreeMap::new()),
    )
    .unwrap()
}

#[test]
fn prepared_rows_keep_independent_budgets_and_program_environments() {
    let env = environment(1);
    let other = environment(10);
    let expression = Expr::Call {
        func: "shift".into(),
        args: vec![Expr::Var("x".into())],
    };
    let names = BTreeSet::from(["x".into()]);
    let first = env.compile_expr(&expression, &names).unwrap();
    let second = env.compile_expr(&Expr::Num("3".into()), &names).unwrap();
    let foreign = other.compile_expr(&expression, &names).unwrap();
    let bindings = BTreeMap::from([("x".into(), L3ValueV2::Int(3))]);
    let prepared = first.prepare_bindings(&bindings);
    let expected = first.eval_with_budget(&bindings, None).unwrap();
    assert_eq!(expected.0, L3ValueV2::Int(4));
    assert_eq!(
        first.eval_prepared_with_budget(&prepared, None).unwrap(),
        expected
    );
    let bound = expected.1 - 1;
    assert_eq!(
        first.eval_prepared_with_budget(&prepared, Some(bound)),
        first.eval_with_budget(&bindings, Some(bound))
    );
    assert!(first
        .eval_prepared_with_budget(&prepared, Some(bound))
        .is_err());
    assert_eq!(
        second
            .eval_prepared_with_budget(&prepared, Some(1))
            .unwrap()
            .0,
        L3ValueV2::Int(3)
    );
    assert_eq!(
        first.eval_prepared_with_budget(&prepared, None).unwrap(),
        expected
    );
    // A differently compiled helper with the same name must use its own body.
    assert_eq!(
        foreign
            .eval_prepared_with_budget(&prepared, None)
            .unwrap()
            .0,
        L3ValueV2::Int(13)
    );
}

#[test]
fn owned_prepared_rows_coexist_without_leaks_and_keep_foreign_program_fallback() {
    let env = environment(1);
    let other = environment(10);
    let expression = Expr::Call {
        func: "shift".into(),
        args: vec![Expr::Var("x".into())],
    };
    let names = BTreeSet::from(["x".into()]);
    let first = env.compile_expr(&expression, &names).unwrap();
    let foreign = other.compile_expr(&expression, &names).unwrap();
    let row_one = first.prepare_owned_bindings(BTreeMap::from([("x".into(), L3ValueV2::Int(3))]));
    let row_two = first.prepare_owned_bindings(BTreeMap::from([("x".into(), L3ValueV2::Int(8))]));
    let missing = first.prepare_owned_bindings(BTreeMap::new());

    assert_eq!(
        first.eval_prepared_with_budget(&row_one, None).unwrap().0,
        L3ValueV2::Int(4)
    );
    assert_eq!(
        first.eval_prepared_with_budget(&row_two, None).unwrap().0,
        L3ValueV2::Int(9)
    );
    assert!(first.eval_prepared_with_budget(&missing, None).is_err());
    assert_eq!(
        first.eval_prepared_with_budget(&row_one, None).unwrap().0,
        L3ValueV2::Int(4),
        "another row's binding must not leak into the first prepared environment"
    );
    assert_eq!(
        foreign.eval_prepared_with_budget(&row_one, None).unwrap().0,
        L3ValueV2::Int(13),
        "foreign program falls back using the retained owned binding snapshot"
    );
    let too_small = first
        .eval_prepared_with_budget(&row_one, Some(1))
        .unwrap_err();
    assert!(!too_small.is_empty());
    assert_eq!(
        first.eval_prepared_with_budget(&row_one, None).unwrap().0,
        L3ValueV2::Int(4),
        "budget exhaustion does not poison later evaluations"
    );
}

#[test]
fn prepared_rows_distinguish_bound_collections_from_new_list_literals() {
    let env = environment(1);
    let names = BTreeSet::from(["xs".into()]);
    let bound = env.compile_expr(&Expr::Var("xs".into()), &names).unwrap();
    let literal = env
        .compile_expr(
            &Expr::ListLit(vec![Expr::Num("1".into()); MAX_INPUT_CONTAINER_WIDTH + 1]),
            &names,
        )
        .unwrap();
    let bindings = BTreeMap::from([(
        "xs".into(),
        L3ValueV2::List(Arc::from(vec![
            L3ValueV2::Int(1);
            MAX_INPUT_CONTAINER_WIDTH + 1
        ])),
    )]);
    let prepared = bound.prepare_bindings(&bindings);
    assert_eq!(
        bound.eval_prepared_with_budget(&prepared, None).unwrap(),
        bound.eval_with_budget(&bindings, None).unwrap()
    );
    let error = literal
        .eval_prepared_with_budget(&prepared, None)
        .unwrap_err();
    assert_eq!(
        error,
        literal.eval_with_budget(&bindings, None).unwrap_err()
    );
    assert!(error.contains("container width"), "{error}");
}
