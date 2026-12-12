//! World expressions use the established scalar lowerer and evaluator.
//! Compilation is separate from evaluation so helper bodies are never rebuilt per row.
use crate::l3_v2::{self, EvalEnv, L3ExprV2, L3FunctionDef, L3Schema, L3SchemaType, L3ValueV2};
use brix_syntax::ast;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone)]
pub struct CompiledWorldExpr {
    expr: L3ExprV2,
    functions: Arc<BTreeMap<String, L3FunctionDef>>,
    schemas: Arc<BTreeMap<String, L3Schema>>,
    env_template: Arc<EvalEnv>,
}

impl std::fmt::Debug for CompiledWorldExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledWorldExpr")
            .field("expr", &self.expr)
            .field("functions", &self.functions)
            .field("schemas", &self.schemas)
            .finish()
    }
}

/// Row bindings prepared once for expressions sharing a compiled program.
/// Values and per-expression evaluation budgets retain their existing meaning.
pub struct PreparedWorldBindings {
    env: EvalEnv,
    bound_lists: BTreeSet<usize>,
    bindings: Arc<BTreeMap<String, L3ValueV2>>,
    functions: Arc<BTreeMap<String, L3FunctionDef>>,
    schemas: Arc<BTreeMap<String, L3Schema>>,
}

// These internal call names are synthesized by grouped aggregate lowering.
// They cannot be named by a source expression.
pub(crate) const SUM_INT_IF: &str = "@brix.world.sum_int_if";
pub(crate) const SUM_DECIMAL_IF: &str = "@brix.world.sum_decimal_if";

#[derive(Clone, Copy)]
pub(crate) enum TextBuiltin {
    StartsWith,
    Split,
    Replace,
    EnumToString,
    JsonGetStr,
}

impl TextBuiltin {
    const ALL: [Self; 5] = [
        Self::StartsWith,
        Self::Split,
        Self::Replace,
        Self::EnumToString,
        Self::JsonGetStr,
    ];
    pub(crate) const MAX_BYTES: usize = 1024 * 1024;
    pub(crate) const MAX_PARTS: usize = 1024;

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|builtin| builtin.surface_name() == name)
    }

    pub(crate) fn from_internal_name(name: &str) -> Option<Self> {
        Self::from_name(name.strip_prefix("@brix.world.")?)
    }

    fn surface_name(self) -> &'static str {
        match self {
            Self::StartsWith => "starts_with",
            Self::Split => "split",
            Self::Replace => "replace",
            Self::EnumToString => "enum_to_string",
            Self::JsonGetStr => "json_get_str",
        }
    }

    fn internal_name(self) -> String {
        format!("@brix.world.{}", self.surface_name())
    }

    fn arity(self) -> usize {
        match self {
            Self::Replace => 3,
            Self::EnumToString => 1,
            Self::StartsWith | Self::Split | Self::JsonGetStr => 2,
        }
    }

    pub(crate) fn check_argument_types(
        self,
        args: &[Option<ast::Ty>],
        program: &crate::module_graph::LinkedProgram,
    ) -> Result<(), String> {
        if args.len() != self.arity() {
            return Err(format!(
                "{} expects {} arguments",
                self.surface_name(),
                self.arity()
            ));
        }
        let str_type = ast::Ty::Named("Str".into());
        for (index, actual) in args.iter().enumerate() {
            let Some(actual) = actual else { continue };
            let valid = match (self, index) {
                (Self::JsonGetStr, 1) => {
                    *actual == ast::Ty::App("List".into(), vec![str_type.clone()])
                }
                (Self::EnumToString, _) => {
                    let ast::Ty::Named(name) = actual else {
                        return Err("enum_to_string requires a nominal sum".into());
                    };
                    program.available_configs.iter().any(|(qualified, config)| {
                        qualified.to_string() == *name
                            && matches!(config.body, ast::ConfigBody::Sum(_))
                    })
                }
                _ => *actual == str_type,
            };
            if !valid {
                return Err(format!(
                    "{} argument {} has invalid type {actual:?}",
                    self.surface_name(),
                    index + 1
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn result_type(self) -> ast::Ty {
        match self {
            Self::StartsWith => ast::Ty::Named("Bool".into()),
            Self::Split => ast::Ty::App("List".into(), vec![ast::Ty::Named("Str".into())]),
            Self::Replace | Self::EnumToString | Self::JsonGetStr => ast::Ty::Named("Str".into()),
        }
    }

    pub(crate) fn evaluate(self, args: &[L3ValueV2]) -> Result<L3ValueV2, l3_v2::EvalFault> {
        use l3_v2::EvalFault;
        use L3ValueV2::{Bool, Ctor, List, Str};
        let shape = || EvalFault::OperandShape("world text builtin argument type mismatch");
        if args
            .iter()
            .any(|arg| matches!(arg, Str(value) if value.len() > Self::MAX_BYTES))
        {
            return Err(Self::resource_limit(
                Self::MAX_BYTES,
                "world text input bytes",
            ));
        }
        Ok(match (self, args) {
            (Self::StartsWith, [Str(text), Str(prefix)]) => Bool(text.starts_with(prefix)),
            (Self::Split, [Str(text), Str(separator)]) if !separator.is_empty() => {
                let mut values = Vec::new();
                for part in text.split(separator) {
                    if values.len() == Self::MAX_PARTS {
                        return Err(Self::resource_limit(Self::MAX_PARTS, "split result items"));
                    }
                    values.push(Str(part.into()));
                }
                List(values.into())
            }
            (Self::Replace, [Str(text), Str(needle), Str(replacement)]) if !needle.is_empty() => {
                let occurrences = text.matches(needle).count();
                let result_len = text.len() - needle.len() * occurrences
                    + replacement.len().saturating_mul(occurrences);
                if result_len > Self::MAX_BYTES {
                    return Err(Self::resource_limit(
                        Self::MAX_BYTES,
                        "replace result bytes",
                    ));
                }
                Str(text.replace(needle, replacement))
            }
            (Self::EnumToString, [Ctor { variant, .. }]) => Str(variant.clone()),
            (Self::JsonGetStr, [Str(text), List(path)]) => {
                if path.len() > Self::MAX_PARTS {
                    return Err(Self::resource_limit(Self::MAX_PARTS, "JSON path segments"));
                }
                let path = path
                    .iter()
                    .map(|value| match value {
                        Str(segment) => Ok(segment.as_str()),
                        _ => Err(shape()),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Str(crate::input::json_string_at_path(text, &path)
                    .map_err(|detail| EvalFault::Numeric(format!("json_get_str: {detail}")))?)
            }
            _ => return Err(shape()),
        })
    }

    fn resource_limit(limit: usize, subject: &str) -> l3_v2::EvalFault {
        l3_v2::EvalFault::ResourceExhausted {
            limit,
            detail: subject.into(),
        }
    }
}

/// Rewrite `and` (`ast::BinOp::And`) to logical `&&` (`ast::BinOp::AndAnd`)
/// throughout an expression tree.
///
/// The shared scalar lowerer (`l3_v2::lower_expr_v2`) refuses `BinOp::And`
/// because in the legacy finite-decision profile `and`/`then` are the
/// witness-tensor/sequential composition operators (ADR-0002), not logical
/// conjunction, and that refusal must stay intact for legacy programs.
///
/// The world/relational profile (ADR-0046 §3.5) has no witness-composition
/// surface at all and uses the keyword `and` purely as logical conjunction in
/// `where`/`when` predicates (mirroring `relation_dag::split_and_predicates`,
/// which already folds `and` and `&&` together for join/filter predicates).
/// Guard and value expressions inside `decide ... propose ... when` blocks —
/// and helper function bodies reachable from the world profile — never go
/// through `relation_dag`'s predicate splitting, so they must be normalized
/// here, at the one place all world-profile scalar expressions are compiled.
fn normalize_world_and(expr: &ast::Expr) -> ast::Expr {
    use ast::Expr;
    match expr {
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Var(_) => expr.clone(),
        Expr::Record { config, fields } => Expr::Record {
            config: config.clone(),
            fields: fields
                .iter()
                .map(|(n, e)| (n.clone(), normalize_world_and(e)))
                .collect(),
        },
        Expr::Field(base, field) => Expr::Field(Box::new(normalize_world_and(base)), field.clone()),
        Expr::CollectTake { collection, limit } => Expr::CollectTake {
            collection: Box::new(normalize_world_and(collection)),
            limit: Box::new(normalize_world_and(limit)),
        },
        Expr::Call { func, args } => Expr::Call {
            func: TextBuiltin::from_name(func)
                .map(TextBuiltin::internal_name)
                .unwrap_or_else(|| func.clone()),
            args: args.iter().map(normalize_world_and).collect(),
        },
        Expr::Bin { op, lhs, rhs } => {
            let op = if matches!(op, ast::BinOp::And) {
                ast::BinOp::AndAnd
            } else {
                *op
            };
            Expr::Bin {
                op,
                lhs: Box::new(normalize_world_and(lhs)),
                rhs: Box::new(normalize_world_and(rhs)),
            }
        }
        Expr::Match {
            scrutinee,
            arms,
            proving_exhaustive,
        } => Expr::Match {
            scrutinee: Box::new(normalize_world_and(scrutinee)),
            arms: arms
                .iter()
                .map(|a| ast::MatchArm {
                    pattern: a.pattern.clone(),
                    body: normalize_world_and(&a.body),
                })
                .collect(),
            proving_exhaustive: *proving_exhaustive,
        },
        Expr::Prove(e) => Expr::Prove(Box::new(normalize_world_and(e))),
        Expr::Why(e) => Expr::Why(Box::new(normalize_world_and(e))),
        Expr::Audit(e) => Expr::Audit(Box::new(normalize_world_and(e))),
        Expr::Not(e) => Expr::Not(Box::new(normalize_world_and(e))),
        Expr::Lambda { param, body } => Expr::Lambda {
            param: param.clone(),
            body: Box::new(normalize_world_and(body)),
        },
        Expr::ListLit(items) => Expr::ListLit(items.iter().map(normalize_world_and).collect()),
        Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => Expr::Comprehension {
            generators: generators
                .iter()
                .map(|(n, e)| (n.clone(), normalize_world_and(e)))
                .collect(),
            where_clause: where_clause
                .as_ref()
                .map(|e| Box::new(normalize_world_and(e))),
            yield_expr: Box::new(normalize_world_and(yield_expr)),
        },
        Expr::AnonRecord(fields) => Expr::AnonRecord(
            fields
                .iter()
                .map(|(n, e)| (n.clone(), normalize_world_and(e)))
                .collect(),
        ),
        Expr::Validate { ty, arg } => Expr::Validate {
            ty: ty.clone(),
            arg: Box::new(normalize_world_and(arg)),
        },
        Expr::Ascribe { expr, ty } => Expr::Ascribe {
            expr: Box::new(normalize_world_and(expr)),
            ty: ty.clone(),
        },
    }
}

/// Resolve a world value or helper contract, including ordered list values.
/// A bare `Date` is the native calendar date; use [`contract_with`] where a
/// user type or type parameter may shadow it.
pub fn contract(ty: &ast::Ty) -> Result<L3SchemaType, String> {
    contract_with(ty, &|_| false)
}

/// [`contract`] where `declared(name)` reports that `name` is a user-declared
/// type or bound type parameter. Such a `Date` stays nominal, so its meaning
/// and every frozen identity are unchanged.
pub fn contract_with(
    ty: &ast::Ty,
    declared: &dyn Fn(&str) -> bool,
) -> Result<L3SchemaType, String> {
    match ty {
        ast::Ty::Named(name) => Ok(match name.as_str() {
            "Int" => L3SchemaType::Int,
            "Bool" => L3SchemaType::Bool,
            "Str" => L3SchemaType::Str,
            "F64" => L3SchemaType::F64,
            "Decimal" => L3SchemaType::Decimal,
            "Date" if !declared("Date") => L3SchemaType::Date,
            other => L3SchemaType::Named(other.to_owned()),
        }),
        ast::Ty::App(name, args) if name == "List" && args.len() == 1 => Ok(L3SchemaType::List(
            Box::new(contract_with(&args[0], declared)?),
        )),
        ast::Ty::App(name, args) => {
            let mut resolved = Vec::new();
            for a in args {
                resolved.push(contract_with(a, declared)?);
            }
            let key = format!(
                "{}<{}>",
                name,
                resolved
                    .iter()
                    .map(|t| t.display_name())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            Ok(L3SchemaType::Named(key))
        }
        ast::Ty::Graded(_, _) => Err("graded helper contracts require grade evidence".into()),
        other => Err(format!("unsupported world helper contract: {other:?}")),
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};

static HELPER_COMPILATION_COUNT: AtomicUsize = AtomicUsize::new(0);
static EXPR_COMPILATION_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn helper_compilations() -> usize {
    HELPER_COMPILATION_COUNT.load(Ordering::SeqCst)
}

pub fn expr_compilations() -> usize {
    EXPR_COMPILATION_COUNT.load(Ordering::SeqCst)
}

pub fn reset_compilation_counters() {
    HELPER_COMPILATION_COUNT.store(0, Ordering::SeqCst);
    EXPR_COMPILATION_COUNT.store(0, Ordering::SeqCst);
}

/// Convert linked nominal configs into L3 nominal schemas.
pub fn build_nominal_schemas(
    configs: &BTreeMap<crate::module_graph::QualifiedName, ast::ConfigDecl>,
) -> Result<Arc<BTreeMap<String, L3Schema>>, String> {
    use crate::l3_v2::L3SchemaBody;
    let mut schemas = BTreeMap::new();
    let date_declared = configs.keys().any(|q| q.name == "Date");
    for (qname, decl) in configs {
        let shadow = |name: &str| {
            name == "Date" && (date_declared || decl.params.iter().any(|p| p == "Date"))
        };
        let body = match &decl.body {
            ast::ConfigBody::Record(fields) => {
                let mut map = BTreeMap::new();
                for f in fields {
                    map.insert(f.name.clone(), contract_with(&f.ty, &shadow)?);
                }
                L3SchemaBody::Record(map)
            }
            ast::ConfigBody::Sum(variants) => {
                let mut vars = Vec::new();
                for v in variants {
                    let mut payloads = Vec::new();
                    for p in &v.params {
                        payloads.push(contract_with(p, &shadow)?);
                    }
                    vars.push((v.name.clone(), payloads));
                }
                L3SchemaBody::Sum(vars)
            }
        };
        let schema = L3Schema {
            name: qname.to_string(),
            body,
        };
        schemas.insert(qname.to_string(), schema.clone());
    }
    // Bare schema aliases are a convenience for direct callers, never a
    // first-wins nominal identity when packages reuse a local config name.
    for (qname, decl) in configs {
        if configs.keys().filter(|q| q.name == qname.name).count() == 1 {
            schemas.insert(decl.name.clone(), schemas[&qname.to_string()].clone());
        }
    }
    Ok(Arc::new(schemas))
}

/// Build constructor resolution tables from nominal schemas.
/// Returns (nullary_map, variants_of_map, ambiguous_ctors_map).
pub type ConstructorTables = (
    BTreeMap<String, String>,
    BTreeMap<String, String>,
    BTreeMap<String, Vec<String>>,
);

pub fn build_constructor_tables(schemas: &BTreeMap<String, L3Schema>) -> ConstructorTables {
    use crate::l3_v2::L3SchemaBody;
    let mut names: BTreeMap<String, BTreeSet<(String, String, bool)>> = BTreeMap::new();
    for schema in schemas.values() {
        if let L3SchemaBody::Sum(variants) = &schema.body {
            for (variant, payloads) in variants {
                let full = format!("{}::{variant}", schema.name);
                let mut aliases = vec![variant.clone(), full.clone()];
                if let Some((module, local)) = schema.name.rsplit_once("::") {
                    aliases.push(format!("{local}::{variant}"));
                    aliases.push(format!("{module}::{variant}"));
                }
                for alias in aliases {
                    names.entry(alias).or_default().insert((
                        schema.name.clone(),
                        full.clone(),
                        payloads.is_empty(),
                    ));
                }
            }
        }
    }
    let mut nullary = BTreeMap::new();
    let mut variants_of = BTreeMap::new();
    let mut ambiguous = BTreeMap::new();
    for (name, candidates) in names {
        if candidates.len() > 1 {
            ambiguous.insert(
                name,
                candidates.into_iter().map(|(_, full, _)| full).collect(),
            );
        } else if let Some((nominal, _, is_nullary)) = candidates.into_iter().next() {
            if is_nullary {
                nullary.insert(name, nominal);
            } else {
                variants_of.insert(name, nominal);
            }
        }
    }
    (nullary, variants_of, ambiguous)
}

/// Immutable compiled program environment containing compiled helper functions,
/// arities, and linked nominal schemas.
/// Built once per linked program and shared via `Arc`.
#[derive(Clone, Debug)]
pub struct CompiledProgramEnv {
    pub arities: Arc<BTreeMap<String, usize>>,
    pub functions: Arc<BTreeMap<String, L3FunctionDef>>,
    pub schemas: Arc<BTreeMap<String, L3Schema>>,
    pub nullary: Arc<BTreeMap<String, String>>,
    pub variants_of: Arc<BTreeMap<String, String>>,
    pub ambiguous_ctors: Arc<BTreeMap<String, Vec<String>>>,
}

impl CompiledProgramEnv {
    pub fn new(
        helpers: &BTreeMap<String, ast::Callable>,
        schemas: Arc<BTreeMap<String, L3Schema>>,
    ) -> Result<Self, String> {
        let arities: BTreeMap<String, usize> = helpers
            .iter()
            .map(|(name, f)| (name.clone(), f.params.len()))
            .chain([(SUM_INT_IF.to_owned(), 2), (SUM_DECIMAL_IF.to_owned(), 2)])
            .chain(
                TextBuiltin::ALL
                    .into_iter()
                    .map(|builtin| (builtin.internal_name(), builtin.arity())),
            )
            .collect();
        let arities_arc = Arc::new(arities);
        let (nullary, variants_of, ambiguous_ctors) = build_constructor_tables(&schemas);
        let nullary_arc = Arc::new(nullary);
        let variants_of_arc = Arc::new(variants_of);
        let ambiguous_ctors_arc = Arc::new(ambiguous_ctors);

        let empty_set = BTreeSet::new();
        let nullary_ref = nullary_arc.clone();
        let variants_ref = variants_of_arc.clone();
        let ambig_ref = ambiguous_ctors_arc.clone();
        let arities_ref = arities_arc.clone();
        let lower = move |expr: &ast::Expr, names: &BTreeSet<String>| {
            let normalized = normalize_world_and(expr);
            l3_v2::lower_expr_v2_with_ambiguous(
                &normalized,
                names,
                names,
                &empty_set,
                &nullary_ref,
                &variants_ref,
                &arities_ref,
                false,
                true,
                &ambig_ref,
            )
            .map_err(|e| format!("world expression lowering: {e}"))
        };
        let mut functions = BTreeMap::new();
        for (name, f) in helpers {
            HELPER_COMPILATION_COUNT.fetch_add(1, Ordering::SeqCst);
            let names = f.params.iter().map(|p| p.name.clone()).collect();
            let params = f
                .params
                .iter()
                .map(|p| Ok((p.name.clone(), p.ty.as_ref().map(contract).transpose()?)))
                .collect::<Result<Vec<_>, String>>()?;
            functions.insert(
                name.clone(),
                L3FunctionDef {
                    name: name.clone(),
                    params,
                    ret_contract: f.ret.as_ref().map(contract).transpose()?,
                    schemas: schemas.clone(),
                    body: lower(&f.body, &names)?,
                },
            );
        }
        Ok(Self {
            arities: arities_arc,
            functions: Arc::new(functions),
            schemas,
            nullary: nullary_arc,
            variants_of: variants_of_arc,
            ambiguous_ctors: ambiguous_ctors_arc,
        })
    }

    /// Construct the compiled environment directly from a linked program.
    pub fn from_linked_program(
        program: &crate::module_graph::LinkedProgram,
    ) -> Result<Arc<Self>, String> {
        let schemas = build_nominal_schemas(&program.available_configs)?;
        let mut helpers = BTreeMap::new();
        for (qname, callable) in &program.functions {
            helpers.insert(qname.to_string(), callable.clone());
        }
        let env = Self::new(&helpers, schemas)?;
        Ok(Arc::new(env))
    }

    /// Compile an individual expression in this environment.
    /// Does not recompile helpers!
    pub fn compile_expr(
        &self,
        expr: &ast::Expr,
        bindings: &BTreeSet<String>,
    ) -> Result<CompiledWorldExpr, String> {
        EXPR_COMPILATION_COUNT.fetch_add(1, Ordering::SeqCst);
        let empty_set = BTreeSet::new();
        let normalized = normalize_world_and(expr);
        let lowered = l3_v2::lower_expr_v2_with_ambiguous(
            &normalized,
            bindings,
            bindings,
            &empty_set,
            &self.nullary,
            &self.variants_of,
            &self.arities,
            false,
            true,
            &self.ambiguous_ctors,
        )
        .map_err(|e| format!("world expression lowering: {e}"))?;

        Ok(CompiledWorldExpr {
            expr: lowered,
            functions: self.functions.clone(),
            schemas: self.schemas.clone(),
            env_template: Arc::new(
                EvalEnv::new()
                    .with_functions(self.functions.clone())
                    .with_schemas(self.schemas.clone())
                    .with_checked_constructors(),
            ),
        })
    }
}

impl CompiledWorldExpr {
    pub fn new(
        expr: &ast::Expr,
        helpers: &BTreeMap<String, ast::Callable>,
        bindings: &BTreeSet<String>,
    ) -> Result<Self, String> {
        Self::with_schemas(expr, helpers, bindings, Arc::new(BTreeMap::new()))
    }

    /// Supply linked nominal schemas when helpers accept or return records.
    pub fn with_schemas(
        expr: &ast::Expr,
        helpers: &BTreeMap<String, ast::Callable>,
        bindings: &BTreeSet<String>,
        schemas: Arc<BTreeMap<String, L3Schema>>,
    ) -> Result<Self, String> {
        let env = CompiledProgramEnv::new(helpers, schemas)?;
        env.compile_expr(expr, bindings)
    }

    /// Compile an expression using a precompiled program environment.
    pub fn compile(
        env: &CompiledProgramEnv,
        expr: &ast::Expr,
        bindings: &BTreeSet<String>,
    ) -> Result<Self, String> {
        env.compile_expr(expr, bindings)
    }

    pub fn eval_with_budget(
        &self,
        bindings: &BTreeMap<String, L3ValueV2>,
        max_steps: Option<usize>,
    ) -> Result<(L3ValueV2, usize), String> {
        let prepared = self.prepare_bindings(bindings);
        self.eval_prepared_with_budget(&prepared, max_steps)
    }

    /// Build the immutable environment and bound-list inventory once per row.
    pub fn prepare_bindings(
        &self,
        bindings: &BTreeMap<String, L3ValueV2>,
    ) -> PreparedWorldBindings {
        self.prepare_owned_bindings(bindings.clone())
    }

    /// Prepare an owned row snapshot, sharing the same map with the evaluator environment.
    /// This avoids cloning every scalar value into a second lets map.
    pub fn prepare_owned_bindings(
        &self,
        bindings: BTreeMap<String, L3ValueV2>,
    ) -> PreparedWorldBindings {
        let bindings = Arc::new(bindings);
        let mut bound_lists = BTreeSet::new();
        for value in bindings.values() {
            collect_bound_lists(value, &mut bound_lists);
        }
        let env = self
            .env_template
            .as_ref()
            .clone()
            .with_shared_lets(bindings.clone());
        PreparedWorldBindings {
            env,
            bound_lists,
            bindings,
            functions: self.functions.clone(),
            schemas: self.schemas.clone(),
        }
    }

    /// Reuse a row environment without sharing step budgets between expressions.
    /// Independently compiled environments fall back to the ordinary path.
    pub fn eval_prepared_with_budget(
        &self,
        prepared: &PreparedWorldBindings,
        max_steps: Option<usize>,
    ) -> Result<(L3ValueV2, usize), String> {
        if !Arc::ptr_eq(&self.functions, &prepared.functions)
            || !Arc::ptr_eq(&self.schemas, &prepared.schemas)
        {
            return self.eval_with_budget(prepared.bindings.as_ref(), max_steps);
        }
        let (value, steps) = l3_v2::eval_with_budget(&self.expr, &prepared.env, max_steps)
            .map_err(|fault| format!("Unknown(EvaluationFault): {fault}"))?;
        let mut remaining = crate::input::MAX_INPUT_VALUE_NODES;
        let mut world_remaining = crate::input::MAX_WORLD_VALUE_NODES;
        validate_value_bounds(
            &value,
            0,
            &mut remaining,
            &mut world_remaining,
            &prepared.bound_lists,
        )?;
        validate_world_result(&value, &self.schemas)?;
        Ok((value, steps))
    }

    pub fn eval(&self, bindings: &BTreeMap<String, L3ValueV2>) -> Result<L3ValueV2, String> {
        self.eval_with_budget(bindings, None).map(|(val, _)| val)
    }
}

fn collect_bound_lists(value: &L3ValueV2, out: &mut BTreeSet<usize>) {
    match value {
        L3ValueV2::List(items) => {
            out.insert(items.as_ptr() as *const () as usize);
            for item in items.iter() {
                collect_bound_lists(item, out);
            }
        }
        L3ValueV2::Record { fields, .. } => {
            for (_, v) in fields {
                collect_bound_lists(v, out);
            }
        }
        L3ValueV2::Ctor { args, .. } => {
            for a in args {
                collect_bound_lists(a, out);
            }
        }
        _ => {}
    }
}

// Apply the brix.input@2 value budget to the complete result, before it can
// enter persistent state. Lists preserve expression order and duplicates.
// Pre-existing relational collection lists bound into `bindings` are governed
// by MAX_COLLECTION_ELEMENTS and MAX_WORLD_VALUE_NODES; lists constructed inside
// an expression remain bounded by MAX_INPUT_CONTAINER_WIDTH and MAX_INPUT_VALUE_NODES.
fn validate_value_bounds(
    value: &L3ValueV2,
    depth: usize,
    remaining: &mut usize,
    world_remaining: &mut usize,
    bound_lists: &BTreeSet<usize>,
) -> Result<(), String> {
    use crate::input::{MAX_COLLECTION_ELEMENTS, MAX_INPUT_CONTAINER_WIDTH, MAX_INPUT_VALUE_DEPTH};
    if depth >= MAX_INPUT_VALUE_DEPTH || *remaining == 0 || *world_remaining == 0 {
        return Err("world value (including list values) exceeds depth or node limit".into());
    }
    *remaining -= 1;
    *world_remaining -= 1;
    let is_bound_list = match value {
        L3ValueV2::List(items) => bound_lists.contains(&(items.as_ptr() as *const () as usize)),
        _ => false,
    };
    let children: Vec<&L3ValueV2> = match value {
        L3ValueV2::List(items) => items.iter().collect(),
        L3ValueV2::Record { fields, .. } => fields.iter().map(|(_, v)| v).collect(),
        L3ValueV2::Ctor { args, .. } => args.iter().collect(),
        _ => return Ok(()),
    };
    let max_width = if is_bound_list {
        MAX_COLLECTION_ELEMENTS
    } else {
        MAX_INPUT_CONTAINER_WIDTH
    };
    let available = if is_bound_list {
        *world_remaining
    } else {
        *remaining
    };
    if children.len() > max_width || children.len() > available {
        let kind = if matches!(value, L3ValueV2::List(_)) {
            "list"
        } else {
            "structured"
        };
        return Err(format!(
            "{kind} value exceeds container width ({MAX_INPUT_CONTAINER_WIDTH}) or node limit"
        ));
    }
    if is_bound_list {
        for child in children {
            let mut sub_remaining = crate::input::MAX_INPUT_VALUE_NODES;
            validate_value_bounds(
                child,
                depth + 1,
                &mut sub_remaining,
                world_remaining,
                bound_lists,
            )?;
        }
    } else {
        for child in children {
            validate_value_bounds(child, depth + 1, remaining, world_remaining, bound_lists)?;
        }
    }
    Ok(())
}

/// Validate every structured result, including structured fields projected in
/// anonymous relation tuples, before it enters settlement or persistent state.
fn validate_world_result(
    value: &L3ValueV2,
    schemas: &BTreeMap<String, L3Schema>,
) -> Result<(), String> {
    match value {
        L3ValueV2::List(items) => {
            for item in items.iter() {
                validate_world_result(item, schemas)?;
            }
            Ok(())
        }
        L3ValueV2::Ctor { nominal_sum, .. } => l3_v2::validate_l3_value(
            value,
            &L3SchemaType::Named(nominal_sum.clone()),
            schemas,
            "<result>",
        ),
        L3ValueV2::Record { nominal_config, .. } if !nominal_config.is_empty() => {
            l3_v2::validate_l3_value(
                value,
                &L3SchemaType::Named(nominal_config.clone()),
                schemas,
                "<result>",
            )
        }
        L3ValueV2::Record { fields, .. } => {
            for (_, field) in fields {
                validate_world_result(field, schemas)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
