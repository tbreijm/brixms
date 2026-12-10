//! Shared expression type propagation for world projections, aggregates and decisions.
use crate::module_graph::{LinkedProgram, QualifiedName};
use brix_syntax::ast::{self, Expr, Ty};
use std::collections::BTreeMap;

pub(crate) fn infer(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
) -> Option<Ty> {
    infer_inner(expr, fields, module, program, &mut Vec::new())
}

/// Reject the two string operations excluded from the release expression
/// profile while all relation schemas and lexical bindings are still known.
/// Helper bodies are checked at each call with their actual argument shapes,
/// including helpers whose parameters have no declared type.
pub(crate) fn validate_string_ops(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
) -> Result<(), String> {
    validate_string_ops_inner(
        expr,
        fields,
        module,
        program,
        &mut StringAnalysis {
            active: Vec::new(),
            checked: Vec::new(),
            remaining: 100_000,
        },
        0,
    )
}

/// Validate payload types and arity for nominal sum constructors that appear
/// in a relational projection. Projection inference intentionally returns a
/// constructor's nominal type without checking its arguments, so optional
/// branch schemas must call this stricter admission pass.
pub(crate) fn validate_constructor_calls(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
) -> Result<(), String> {
    let mut active = Vec::new();
    let mut remaining = 100_000usize;
    validate_optional_expr(
        expr,
        fields,
        module,
        program,
        &mut active,
        &mut remaining,
        0,
    )
    .map(|_| ())
}

fn validate_optional_expr(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
    active: &mut Vec<String>,
    remaining: &mut usize,
    depth: usize,
) -> Result<Ty, String> {
    if *remaining == 0 || depth > 128 {
        return Err("optional projection type analysis limit exceeded".into());
    }
    *remaining -= 1;
    let unresolved = || "optional projection expression has an unresolved type".to_owned();
    let checked = |expr: &Expr,
                   fields: &BTreeMap<String, Ty>,
                   active: &mut Vec<String>,
                   remaining: &mut usize,
                   depth: usize| {
        validate_optional_expr(expr, fields, module, program, active, remaining, depth + 1)
    };
    match expr {
        Expr::Str(_) => Ok(Ty::Named("Str".into())),
        Expr::Num(value) => Ok(Ty::Named(
            if value.contains('.') { "F64" } else { "Int" }.into(),
        )),
        Expr::Bool(_) => Ok(Ty::Named("Bool".into())),
        Expr::Var(name) => {
            if let Some(ty) = fields.get(name) {
                let ty = qualify_ty(ty, module, program);
                return if contains_any(&ty) {
                    Err(unresolved())
                } else {
                    Ok(ty)
                };
            }
            let Ty::Named(nominal) = constructor(name, module, program).ok_or_else(unresolved)?
            else {
                return Err(unresolved());
            };
            let (owner, config) =
                lookup_config(&nominal, module, program).ok_or_else(unresolved)?;
            let variant_name = name.rsplit("::").next().unwrap_or(name);
            let ast::ConfigBody::Sum(variants) = &config.body else {
                return Err(format!("'{name}' is not a sum constructor"));
            };
            let variant = variants
                .iter()
                .find(|variant| variant.name == variant_name)
                .ok_or_else(unresolved)?;
            if !variant.params.is_empty() {
                return Err(format!(
                    "sum constructor '{name}' requires payload arguments"
                ));
            }
            Ok(Ty::Named(if nominal.contains("::") {
                nominal
            } else {
                format!("{owner}::{nominal}")
            }))
        }
        Expr::Field(base, field) => {
            if let Expr::Var(alias) = base.as_ref() {
                if let Some(ty) = fields.get(&format!("{alias}.{field}")) {
                    let ty = qualify_ty(ty, module, program);
                    return if contains_any(&ty) {
                        Err(unresolved())
                    } else {
                        Ok(ty)
                    };
                }
            }
            let base_ty = checked(base, fields, active, remaining, depth)?;
            let (owner, record_fields) = match &base_ty {
                Ty::Record(record_fields) => (effective_module(module, program), record_fields),
                Ty::Named(name) => {
                    let (owner, config) =
                        lookup_config(name, module, program).ok_or_else(unresolved)?;
                    let ast::ConfigBody::Record(record_fields) = &config.body else {
                        return Err(format!("field access on non-record type {base_ty:?}"));
                    };
                    (owner, record_fields)
                }
                _ => return Err(format!("field access on non-record type {base_ty:?}")),
            };
            let ty = record_fields
                .iter()
                .find(|decl| decl.name == *field)
                .map(|decl| qualify_ty(&decl.ty, owner, program))
                .ok_or_else(|| format!("record field '{field}' does not exist"))?;
            if contains_any(&ty) {
                Err(unresolved())
            } else {
                Ok(ty)
            }
        }
        Expr::AnonRecord(items) => {
            let mut names = std::collections::BTreeSet::new();
            let mut result = Vec::with_capacity(items.len());
            for (name, value) in items {
                if !names.insert(name) {
                    return Err(format!("optional projection repeats record field '{name}'"));
                }
                result.push(ast::FieldDecl {
                    name: name.clone(),
                    ty: checked(value, fields, active, remaining, depth)?,
                });
            }
            if result.is_empty() {
                return Err("optional projection cannot be an empty record".into());
            }
            Ok(Ty::Record(result))
        }
        Expr::Record {
            config,
            fields: values,
        } => {
            let (owner, declaration) = lookup_config(config, module, program)
                .ok_or_else(|| format!("unknown record config '{config}'"))?;
            let ast::ConfigBody::Record(expected_fields) = &declaration.body else {
                return Err(format!("'{config}' is not a record config"));
            };
            let mut seen = std::collections::BTreeSet::new();
            for (name, value) in values {
                if !seen.insert(name) {
                    return Err(format!("record literal '{config}' repeats field '{name}'"));
                }
                let expected = expected_fields
                    .iter()
                    .find(|field| field.name == *name)
                    .ok_or_else(|| {
                        format!("record literal '{config}' has unknown field '{name}'")
                    })?;
                let actual = checked(value, fields, active, remaining, depth)?;
                let expected_ty = qualify_ty(&expected.ty, owner, program);
                if actual != expected_ty {
                    return Err(format!(
                        "record literal '{config}' field '{name}' has type {actual:?}, expected {expected_ty:?}"
                    ));
                }
            }
            if seen.len() != expected_fields.len() {
                return Err(format!("record literal '{config}' omits a declared field"));
            }
            Ok(Ty::Named(if declaration.name.contains("::") {
                declaration.name.clone()
            } else {
                format!("{owner}::{}", declaration.name)
            }))
        }
        Expr::Call { func, args } => {
            if func == "len" {
                if args.len() != 1 {
                    return Err(
                        "len() requires exactly one argument in optional projections".into(),
                    );
                }
                let arg_ty = checked(&args[0], fields, active, remaining, depth)?;
                if !matches!(&arg_ty, Ty::Named(name) if name == "Str")
                    && !matches!(&arg_ty, Ty::App(name, _) if name == "List")
                {
                    return Err(format!("len() does not accept {arg_ty:?}"));
                }
                return Ok(Ty::Named("Int".into()));
            }
            if let Some(Ty::Named(nominal)) = constructor(func, module, program) {
                let (config_module, config) = lookup_config(&nominal, module, program)
                    .ok_or_else(|| format!("unresolved sum constructor '{func}'"))?;
                let variant_name = func.rsplit("::").next().unwrap_or(func);
                let ast::ConfigBody::Sum(variants) = &config.body else {
                    return Err(format!("'{func}' is not a sum constructor"));
                };
                let variant = variants
                    .iter()
                    .find(|variant| variant.name == variant_name)
                    .ok_or_else(|| format!("unknown sum constructor '{func}'"))?;
                if variant.params.len() != args.len() {
                    return Err(format!(
                        "sum constructor '{func}' expects {} arguments, got {}",
                        variant.params.len(),
                        args.len()
                    ));
                }
                for (index, (arg, expected)) in args.iter().zip(&variant.params).enumerate() {
                    let actual = checked(arg, fields, active, remaining, depth)?;
                    let expected = qualify_ty(expected, config_module, program);
                    if actual != expected {
                        return Err(format!(
                            "sum constructor '{func}' argument {} has type {actual:?}, expected {expected:?}",
                            index + 1
                        ));
                    }
                }
                Ok(Ty::Named(nominal))
            } else {
                let default_module = effective_module(module, program);
                let (owner, local) = func.rsplit_once("::").unwrap_or((default_module, func));
                let qname = QualifiedName::new(owner, local);
                let helper = program.functions.get(&qname).ok_or_else(|| {
                    format!("call to '{func}' is not admitted in optional projections")
                })?;
                if helper.params.len() != args.len() {
                    return Err(format!(
                        "function '{func}' expects {} arguments, got {}",
                        helper.params.len(),
                        args.len()
                    ));
                }
                let helper_name = qname.to_string();
                if active.contains(&helper_name) || active.len() >= 64 {
                    return Err(format!(
                        "recursive helper '{func}' is not admitted in optional projections"
                    ));
                }
                let mut scope = BTreeMap::new();
                for (param, arg) in helper.params.iter().zip(args) {
                    let actual = checked(arg, fields, active, remaining, depth)?;
                    let expected = param
                        .ty
                        .as_ref()
                        .map(|ty| qualify_ty(ty, owner, program))
                        .unwrap_or_else(|| actual.clone());
                    if actual != expected {
                        return Err(format!(
                            "function '{func}' argument '{}' has type {actual:?}, expected {expected:?}",
                            param.name
                        ));
                    }
                    scope.insert(param.name.clone(), actual);
                }
                active.push(helper_name);
                let body_ty = validate_optional_expr(
                    &helper.body,
                    &scope,
                    owner,
                    program,
                    active,
                    remaining,
                    depth + 1,
                )?;
                active.pop();
                let expected = helper
                    .ret
                    .as_ref()
                    .map(|ty| qualify_ty(ty, owner, program))
                    .unwrap_or_else(|| body_ty.clone());
                if body_ty != expected {
                    return Err(format!(
                        "function '{func}' body has type {body_ty:?}, declared {expected:?}"
                    ));
                }
                Ok(expected)
            }
        }
        Expr::Bin { op, lhs, rhs } => {
            use ast::BinOp;
            let left = checked(lhs, fields, active, remaining, depth)?;
            let right = checked(rhs, fields, active, remaining, depth)?;
            let numeric = |ty: &Ty| matches!(ty, Ty::Named(name) if matches!(name.as_str(), "Int" | "Decimal" | "F64"));
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => {
                    if left != right || !numeric(&left) {
                        return Err(format!("arithmetic operands must have the same numeric type, got {left:?} and {right:?}"));
                    }
                    Ok(left)
                }
                BinOp::AndAnd | BinOp::OrOr => {
                    if left != Ty::Named("Bool".into()) || right != left {
                        return Err("boolean operators require Bool operands".into());
                    }
                    Ok(Ty::Named("Bool".into()))
                }
                BinOp::Eq | BinOp::Ne => {
                    if left != right || contains_any(&left) {
                        return Err(format!("equality operands must have the same resolved type, got {left:?} and {right:?}"));
                    }
                    Ok(Ty::Named("Bool".into()))
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    if left != right || !numeric(&left) {
                        return Err(format!("ordered comparison requires the same numeric type, got {left:?} and {right:?}"));
                    }
                    Ok(Ty::Named("Bool".into()))
                }
                BinOp::In => match right {
                    Ty::App(name, args) if name == "List" && args.as_slice() == [left] => {
                        Ok(Ty::Named("Bool".into()))
                    }
                    other => Err(format!(
                        "membership requires a list of the left operand type, got {other:?}"
                    )),
                },
                BinOp::Then | BinOp::And => Err(
                    "witness composition operators are not admitted in optional projections".into(),
                ),
            }
        }
        Expr::Not(inner) => {
            let inner = checked(inner, fields, active, remaining, depth)?;
            if inner == Ty::Named("Bool".into()) {
                Ok(inner)
            } else {
                Err("logical negation requires Bool".into())
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            let scrutinee_ty = checked(scrutinee, fields, active, remaining, depth)?;
            let mut result_ty = None;
            for arm in arms {
                let mut scope = fields.clone();
                bind_optional_pattern(&arm.pattern, &scrutinee_ty, &mut scope, module, program)?;
                let arm_ty = checked(&arm.body, &scope, active, remaining, depth)?;
                if result_ty.as_ref().is_some_and(|ty| *ty != arm_ty) {
                    return Err("match arms in optional projections must have the same type".into());
                }
                result_ty = Some(arm_ty);
            }
            result_ty.ok_or_else(|| "optional projection match has no arms".into())
        }
        Expr::Ascribe { expr, ty } => {
            let actual = checked(expr, fields, active, remaining, depth)?;
            let expected = qualify_ty(ty, module, program);
            if actual == expected {
                Ok(expected)
            } else {
                Err(format!(
                    "ascribed expression has type {actual:?}, expected {expected:?}"
                ))
            }
        }
        Expr::ListLit(items) => {
            let first = items.first().ok_or_else(unresolved)?;
            let item_ty = checked(first, fields, active, remaining, depth)?;
            for item in &items[1..] {
                if checked(item, fields, active, remaining, depth)? != item_ty {
                    return Err("list literal in optional projection has mixed item types".into());
                }
            }
            Ok(Ty::App("List".into(), vec![item_ty]))
        }
        _ => Err("expression form is not admitted in an optional projection".into()),
    }
}

fn bind_optional_pattern(
    pattern: &ast::Pattern,
    expected: &Ty,
    scope: &mut BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
) -> Result<(), String> {
    match pattern {
        ast::Pattern::Wildcard => Ok(()),
        ast::Pattern::Var(name) => {
            bind_lexical_type(scope, name, qualify_ty(expected, module, program));
            Ok(())
        }
        ast::Pattern::Ctor { name, args } => {
            if expected == &Ty::Named("Bool".into()) {
                if matches!(name.as_str(), "true" | "false") && args.is_empty() {
                    return Ok(());
                }
                return Err(format!("invalid boolean pattern '{name}'"));
            }
            let Ty::Named(nominal) = expected else {
                return Err(format!(
                    "constructor pattern '{name}' requires a nominal sum"
                ));
            };
            let (owner, config) = lookup_config(nominal, module, program).ok_or_else(|| {
                format!("constructor pattern '{name}' has unknown type {nominal}")
            })?;
            let ast::ConfigBody::Sum(variants) = &config.body else {
                return Err(format!("constructor pattern '{name}' requires a sum type"));
            };
            let pattern_ty = constructor(name, module, program)
                .ok_or_else(|| format!("unresolved constructor pattern '{name}'"))?;
            if pattern_ty != qualify_ty(expected, module, program) {
                return Err(format!(
                    "constructor pattern '{name}' belongs to {pattern_ty:?}, expected {expected:?}"
                ));
            }
            let variant_name = name.rsplit("::").next().unwrap_or(name);
            let variant = variants
                .iter()
                .find(|variant| variant.name == variant_name)
                .ok_or_else(|| format!("unknown constructor pattern '{name}' for {nominal}"))?;
            if variant.params.len() != args.len() {
                return Err(format!(
                    "constructor pattern '{name}' expects {} payload patterns, got {}",
                    variant.params.len(),
                    args.len()
                ));
            }
            for (arg, ty) in args.iter().zip(&variant.params) {
                bind_optional_pattern(arg, &qualify_ty(ty, owner, program), scope, owner, program)?;
            }
            Ok(())
        }
    }
}

/// A pattern variable shadows a row alias, including its flattened field keys.
/// Keeping `alias.field` after rebinding `alias` would infer the outer row's
/// field type instead of the pattern payload's type.
fn bind_lexical_type(scope: &mut BTreeMap<String, Ty>, name: &str, ty: Ty) {
    let prefix = format!("{name}.");
    scope.retain(|field, _| !field.starts_with(&prefix));
    scope.insert(name.to_string(), ty);
}

fn contains_any(ty: &Ty) -> bool {
    match ty {
        Ty::Named(name) => name == "Any",
        Ty::Record(fields) => fields.iter().any(|field| contains_any(&field.ty)),
        Ty::App(_, args) => args.iter().any(contains_any),
        Ty::Graded(inner, _) | Ty::Given { inner, .. } => contains_any(inner),
        Ty::Refine { base, .. } => contains_any(base),
        Ty::Scalar(_) => false,
    }
}

type StringCall = (String, Vec<Option<Ty>>);

struct StringAnalysis {
    active: Vec<StringCall>,
    checked: Vec<StringCall>,
    remaining: usize,
}

fn validate_string_ops_inner(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
    analysis: &mut StringAnalysis,
    depth: usize,
) -> Result<(), String> {
    if analysis.remaining == 0 {
        return Err("string type analysis work limit exceeded".into());
    }
    analysis.remaining -= 1;
    if depth > 128 {
        return Err("expression nesting exceeds string type analysis limit".into());
    }
    let next = depth + 1;
    let check = |expr: &Expr,
                 fields: &BTreeMap<String, Ty>,
                 analysis: &mut StringAnalysis,
                 depth: usize| {
        validate_string_ops_inner(expr, fields, module, program, analysis, depth)
    };
    match expr {
        Expr::Bin { op, lhs, rhs } => {
            check(lhs, fields, analysis, next)?;
            check(rhs, fields, analysis, next)?;
            if matches!(op, ast::BinOp::Add | ast::BinOp::Lt)
                && expression_may_be_str(lhs, fields, module, program, &mut Vec::new(), next)
                && expression_may_be_str(rhs, fields, module, program, &mut Vec::new(), next)
            {
                return Err(format!(
                    "operator '{}' is unsupported for Str operands in this profile",
                    if *op == ast::BinOp::Add { "+" } else { "<" }
                ));
            }
        }
        Expr::Call { func, args } => {
            // The argument expressions themselves can contain excluded
            // operators, including arguments nested under lambdas.
            for arg in args {
                if let Expr::Lambda { param, body } = arg {
                    let mut scope = fields.clone();
                    if let Some(Ty::App(name, args)) = args.first().and_then(|source| {
                        infer_string_shape(source, fields, module, program, &mut Vec::new())
                    }) {
                        if name == "List" && args.len() == 1 {
                            scope.insert(param.clone(), args[0].clone());
                        }
                    }
                    check(body, &scope, analysis, next)?;
                } else {
                    check(arg, fields, analysis, next)?;
                }
            }
            if let Some(builtin) = crate::world_expr::TextBuiltin::from_name(func) {
                let types = args
                    .iter()
                    .map(|arg| infer_string_shape(arg, fields, module, program, &mut Vec::new()))
                    .collect::<Vec<_>>();
                builtin.check_argument_types(&types, program)?;
            }
            let default_module = effective_module(module, program);
            let (owner, local) = func.rsplit_once("::").unwrap_or((default_module, func));
            let q = QualifiedName::new(owner, local);
            if let Some(helper) = program.functions.get(&q) {
                let name = q.to_string();
                {
                    let mut scope = fields.clone();
                    for (index, param) in helper.params.iter().enumerate() {
                        let ty = param
                            .ty
                            .as_ref()
                            .map(|ty| qualify_ty(ty, owner, program))
                            .or_else(|| {
                                args.get(index).and_then(|arg| {
                                    infer_string_shape(
                                        arg,
                                        fields,
                                        module,
                                        program,
                                        &mut Vec::new(),
                                    )
                                })
                            });
                        if let Some(ty) = ty {
                            scope.insert(param.name.clone(), ty);
                        }
                    }
                    let call = (
                        name,
                        helper
                            .params
                            .iter()
                            .map(|param| scope.get(&param.name).cloned())
                            .collect(),
                    );
                    if !analysis.active.contains(&call) && !analysis.checked.contains(&call) {
                        analysis.active.push(call.clone());
                        validate_string_ops_inner(
                            &helper.body,
                            &scope,
                            owner,
                            program,
                            analysis,
                            next,
                        )?;
                        analysis.active.pop();
                        analysis.checked.push(call);
                    }
                }
            }
        }
        Expr::Field(base, _)
        | Expr::Not(base)
        | Expr::Prove(base)
        | Expr::Why(base)
        | Expr::Audit(base) => check(base, fields, analysis, next)?,
        Expr::CollectTake { collection, limit } => {
            check(collection, fields, analysis, next)?;
            check(limit, fields, analysis, next)?;
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            check(scrutinee, fields, analysis, next)?;
            let scrutinee_ty =
                infer_string_shape(scrutinee, fields, module, program, &mut Vec::new());
            for arm in arms {
                let mut scope = fields.clone();
                if let Some(ty) = &scrutinee_ty {
                    let _ = bind_pattern(&arm.pattern, ty, &mut scope, module, program);
                }
                check(&arm.body, &scope, analysis, next)?;
            }
        }
        Expr::Record { fields: values, .. } | Expr::AnonRecord(values) => {
            for (_, value) in values {
                check(value, fields, analysis, next)?;
            }
        }
        Expr::ListLit(items) => {
            for item in items {
                check(item, fields, analysis, next)?;
            }
        }
        Expr::Lambda { param, body } => {
            let mut scope = fields.clone();
            scope
                .entry(param.clone())
                .or_insert(Ty::Named("Any".into()));
            check(body, &scope, analysis, next)?;
        }
        Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            let mut scope = fields.clone();
            for (name, source) in generators {
                check(source, &scope, analysis, next)?;
                if let Some(Ty::App(list, args)) =
                    infer_string_shape(source, &scope, module, program, &mut Vec::new())
                {
                    if list == "List" && args.len() == 1 {
                        scope.insert(name.clone(), args[0].clone());
                    }
                }
            }
            if let Some(predicate) = where_clause {
                check(predicate, &scope, analysis, next)?;
            }
            check(yield_expr, &scope, analysis, next)?;
        }
        Expr::Validate { arg, .. } | Expr::Ascribe { expr: arg, .. } => {
            check(arg, fields, analysis, next)?;
        }
        _ => {}
    }
    Ok(())
}

fn expression_may_be_str(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
    active: &mut Vec<String>,
    depth: usize,
) -> bool {
    if depth > 128 {
        return false;
    }
    match infer_string_shape(expr, fields, module, program, &mut Vec::new()) {
        Some(Ty::Named(name)) if name == "Str" => return true,
        Some(_) => return false,
        None => {}
    }
    match expr {
        Expr::Match {
            scrutinee, arms, ..
        } => {
            let scrutinee_ty =
                infer_string_shape(scrutinee, fields, module, program, &mut Vec::new());
            arms.iter().any(|arm| {
                let mut scope = fields.clone();
                if let Some(ty) = &scrutinee_ty {
                    let _ = bind_pattern(&arm.pattern, ty, &mut scope, module, program);
                }
                expression_may_be_str(&arm.body, &scope, module, program, active, depth + 1)
            })
        }
        Expr::Call { func, args } => {
            let default_module = effective_module(module, program);
            let (owner, local) = func.rsplit_once("::").unwrap_or((default_module, func));
            let q = QualifiedName::new(owner, local);
            let Some(helper) = program.functions.get(&q) else {
                return false;
            };
            let name = q.to_string();
            if active.len() >= 128 || active.contains(&name) {
                return false;
            }
            let mut scope = fields.clone();
            for (index, param) in helper.params.iter().enumerate() {
                let ty = param
                    .ty
                    .as_ref()
                    .map(|ty| qualify_ty(ty, owner, program))
                    .or_else(|| {
                        args.get(index).and_then(|arg| {
                            infer_string_shape(arg, fields, module, program, &mut Vec::new())
                        })
                    });
                if let Some(ty) = ty {
                    scope.insert(param.name.clone(), ty);
                }
            }
            active.push(name);
            let result =
                expression_may_be_str(&helper.body, &scope, owner, program, active, depth + 1);
            active.pop();
            result
        }
        _ => false,
    }
}

fn effective_module<'a>(module: &'a str, program: &'a LinkedProgram) -> &'a str {
    if module.is_empty() {
        program.root_module.as_str()
    } else {
        module
    }
}

pub(crate) fn lookup_config<'a>(
    name: &str,
    module: &str,
    program: &'a LinkedProgram,
) -> Option<(&'a str, &'a ast::ConfigDecl)> {
    let default_module = effective_module(module, program);
    let (owner, local) = name.rsplit_once("::").unwrap_or((default_module, name));
    let q = QualifiedName::new(owner, local);
    program
        .available_configs
        .get_key_value(&q)
        .or_else(|| program.configs.get_key_value(&q))
        .map(|(k, v)| (k.module.as_str(), v))
}

pub(crate) fn qualify_ty(ty: &Ty, module: &str, program: &LinkedProgram) -> Ty {
    let default_module = effective_module(module, program);
    match ty {
        Ty::Named(name) => {
            if matches!(
                name.as_str(),
                "Str" | "Int" | "Bool" | "F64" | "Decimal" | "Any"
            ) || name.contains("::")
            {
                Ty::Named(name.clone())
            } else {
                let q = QualifiedName::new(default_module, name);
                if program.available_configs.contains_key(&q) || program.configs.contains_key(&q) {
                    Ty::Named(q.to_string())
                } else {
                    Ty::Named(name.clone())
                }
            }
        }
        Ty::Record(fields) => Ty::Record(
            fields
                .iter()
                .map(|f| ast::FieldDecl {
                    name: f.name.clone(),
                    ty: qualify_ty(&f.ty, default_module, program),
                })
                .collect(),
        ),
        Ty::App(name, args) => Ty::App(
            name.clone(),
            args.iter()
                .map(|a| qualify_ty(a, default_module, program))
                .collect(),
        ),
        Ty::Graded(inner, grade) => {
            Ty::Graded(Box::new(qualify_ty(inner, default_module, program)), *grade)
        }
        other => other.clone(),
    }
}

fn constructor(name: &str, module: &str, program: &LinkedProgram) -> Option<Ty> {
    let default_module = effective_module(module, program);
    let mut seen = std::collections::BTreeSet::new();
    let mut candidates = Vec::new();
    for (q, c) in program
        .available_configs
        .iter()
        .chain(program.configs.iter())
    {
        if !seen.insert(q) {
            continue;
        }
        let ast::ConfigBody::Sum(variants) = &c.body else {
            continue;
        };
        let full = q.to_string();
        if variants.iter().any(|v| {
            let qualified = format!("{full}::{}", v.name);
            name == v.name
                || name == qualified
                || (name.contains("::") && qualified.ends_with(&format!("::{name}")))
        }) {
            candidates.push(full);
        }
    }
    let local: Vec<_> = candidates
        .iter()
        .filter(|name| {
            name.rsplit_once("::")
                .is_some_and(|(owner, _)| owner == default_module)
        })
        .collect();
    match (local.as_slice(), candidates.as_slice()) {
        ([name], _) => Some(Ty::Named((*name).clone())),
        ([], [name]) => Some(Ty::Named(name.clone())),
        _ => None,
    }
}

fn bind_pattern(
    pattern: &ast::Pattern,
    ty: &Ty,
    fields: &mut BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
) -> Option<()> {
    match pattern {
        ast::Pattern::Var(name) => {
            bind_lexical_type(fields, name, qualify_ty(ty, module, program));
        }
        ast::Pattern::Wildcard => {}
        ast::Pattern::Ctor { name, args } if !args.is_empty() => {
            let Ty::Named(nominal) = ty else {
                return None;
            };
            let (cfg_module, cfg) = lookup_config(nominal, module, program)?;
            let ast::ConfigBody::Sum(variants) = &cfg.body else {
                return None;
            };
            let variant = name.rsplit("::").next()?;
            let types = &variants.iter().find(|v| v.name == variant)?.params;
            if types.len() != args.len() {
                return None;
            }
            for (arg, ty) in args.iter().zip(types) {
                let qualified_ty = qualify_ty(ty, cfg_module, program);
                bind_pattern(arg, &qualified_ty, fields, cfg_module, program)?;
            }
        }
        ast::Pattern::Ctor { .. } => {}
    }
    Some(())
}

fn infer_inner(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
    active: &mut Vec<String>,
) -> Option<Ty> {
    infer_inner_with_callsite(expr, fields, module, program, active, false)
}

// Callsite inference is restricted to admission checks. Persisted result
// schemas retain the established annotation-based inference contract.
fn infer_string_shape(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
    active: &mut Vec<String>,
) -> Option<Ty> {
    infer_inner_with_callsite(expr, fields, module, program, active, true)
}

fn infer_inner_with_callsite(
    expr: &Expr,
    fields: &BTreeMap<String, Ty>,
    module: &str,
    program: &LinkedProgram,
    active: &mut Vec<String>,
    infer_args: bool,
) -> Option<Ty> {
    let scalar = |name: &str| Some(Ty::Named(name.into()));
    match expr {
        Expr::Str(_) => scalar("Str"),
        Expr::Bool(_) | Expr::Not(_) => scalar("Bool"),
        Expr::Num(n) => scalar(if n.contains('.') { "F64" } else { "Int" }),
        Expr::Var(name) => fields
            .get(name)
            .cloned()
            .or_else(|| constructor(name, module, program)),
        Expr::Field(base, field) => {
            if let Expr::Var(alias) = base.as_ref() {
                if let Some(ty) = fields.get(&format!("{alias}.{field}")) {
                    return Some(qualify_ty(ty, module, program));
                }
            }
            let ty = infer_inner_with_callsite(base, fields, module, program, active, infer_args)?;
            let (cfg_module, record) = match &ty {
                Ty::Record(fields) => (effective_module(module, program), fields),
                Ty::Named(name) => {
                    let (cfg_module, cfg) = lookup_config(name, module, program)?;
                    match &cfg.body {
                        ast::ConfigBody::Record(fields) => (cfg_module, fields),
                        _ => return None,
                    }
                }
                _ => return None,
            };
            record
                .iter()
                .find(|f| f.name == *field)
                .map(|f| qualify_ty(&f.ty, cfg_module, program))
        }
        Expr::Record { config, .. } => {
            let default_module = effective_module(module, program);
            Some(Ty::Named(if config.contains("::") {
                config.clone()
            } else {
                format!("{default_module}::{config}")
            }))
        }
        Expr::AnonRecord(items) => Some(Ty::Record(
            items
                .iter()
                .map(|(name, value)| {
                    Some(ast::FieldDecl {
                        name: name.clone(),
                        ty: infer_inner_with_callsite(
                            value, fields, module, program, active, infer_args,
                        )?,
                    })
                })
                .collect::<Option<_>>()?,
        )),
        Expr::ListLit(items) => {
            let element = infer_inner_with_callsite(
                items.first()?,
                fields,
                module,
                program,
                active,
                infer_args,
            )?;
            for item in &items[1..] {
                if infer_inner_with_callsite(item, fields, module, program, active, infer_args)?
                    != element
                {
                    return None;
                }
            }
            Some(Ty::App("List".into(), vec![element]))
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            let scrutinee =
                infer_inner_with_callsite(scrutinee, fields, module, program, active, infer_args)?;
            let mut result = None;
            for arm in arms {
                let mut scope = fields.clone();
                bind_pattern(&arm.pattern, &scrutinee, &mut scope, module, program)?;
                let ty = infer_inner_with_callsite(
                    &arm.body, &scope, module, program, active, infer_args,
                )?;
                if result.as_ref().is_some_and(|existing| *existing != ty) {
                    return None;
                }
                result = Some(ty);
            }
            result
        }
        Expr::Bin { op, lhs, .. } => {
            if op.is_comparison() || op.is_logical() {
                scalar("Bool")
            } else {
                infer_inner_with_callsite(lhs, fields, module, program, active, infer_args)
            }
        }
        Expr::Call { func, args } => {
            if let Some(builtin) = crate::world_expr::TextBuiltin::from_name(func) {
                return Some(builtin.result_type());
            }
            match func.as_str() {
                "len" => return scalar("Int"),
                "all" | "any" => return scalar("Bool"),
                "distinct" | "filter" => {
                    return infer_inner_with_callsite(
                        args.first()?,
                        fields,
                        module,
                        program,
                        active,
                        infer_args,
                    )
                }
                "map" => {
                    let Ty::App(name, elements) = infer_inner_with_callsite(
                        args.first()?,
                        fields,
                        module,
                        program,
                        active,
                        infer_args,
                    )?
                    else {
                        return None;
                    };
                    if name != "List" || elements.len() != 1 {
                        return None;
                    }
                    let Expr::Lambda { param, body } = args.get(1)? else {
                        return None;
                    };
                    let mut scope = fields.clone();
                    scope.insert(param.clone(), elements[0].clone());
                    return Some(Ty::App(
                        "List".into(),
                        vec![infer_inner_with_callsite(
                            body, &scope, module, program, active, infer_args,
                        )?],
                    ));
                }
                _ => {}
            }
            let default_module = effective_module(module, program);
            let (owner, local) = func.rsplit_once("::").unwrap_or((default_module, func));
            let q = QualifiedName::new(owner, local);
            if let Some(helper) = program.functions.get(&q) {
                if let Some(ret) = &helper.ret {
                    return Some(qualify_ty(ret, owner, program));
                }
                // Recursive helpers need an annotation; never recurse through a cycle.
                let name = q.to_string();
                if active.contains(&name) || active.len() >= 64 {
                    return None;
                }
                let mut scope = BTreeMap::new();
                for (index, param) in helper.params.iter().enumerate() {
                    let ty = param
                        .ty
                        .as_ref()
                        .map(|ty| qualify_ty(ty, owner, program))
                        .or_else(|| {
                            if !infer_args {
                                return None;
                            }
                            args.get(index).and_then(|arg| {
                                infer_inner_with_callsite(
                                    arg, fields, module, program, active, infer_args,
                                )
                            })
                        })?;
                    scope.insert(param.name.clone(), ty);
                }
                active.push(name);
                let result = infer_inner_with_callsite(
                    &helper.body,
                    &scope,
                    owner,
                    program,
                    active,
                    infer_args,
                );
                active.pop();
                result
            } else {
                constructor(func, module, program)
            }
        }
        Expr::Ascribe { ty, .. } => Some(qualify_ty(ty, module, program)),
        Expr::Prove(inner) | Expr::Why(inner) | Expr::Audit(inner) => {
            infer_inner_with_callsite(inner, fields, module, program, active, infer_args)
        }
        _ => None,
    }
}
