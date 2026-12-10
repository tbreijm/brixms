//! Relational lowering and explicit operator DAG (ADR-0046).
//!
//! Lowers relational syntax (`rel input`, `rel derived`, `select ... from ... where ... group by ...`)
//! into an explicit operator DAG containing:
//! - [`OperatorNode::Scan`]: input and stored relations
//! - [`OperatorNode::Filter`]: selection predicates
//! - [`OperatorNode::Project`]: projections and scalar computations
//! - [`OperatorNode::EquiJoin`]: indexed equality joins
//! - [`OperatorNode::Distinct`]: set semantics / existence
//! - [`OperatorNode::GroupedCount`]: group count aggregations
//!
//! Rejects recursive relation SCCs and unstratified negation with clear typed errors.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use brix_syntax::ast::{self, BinOp, Expr};

use crate::module_graph::LinkedProgram;

/// An index identifying an operator node in [`RelationDag`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OperatorId(pub usize);

impl fmt::Display for OperatorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "op#{}", self.0)
    }
}

/// A field addressed within one lexical query binding. Keeping the binding is
/// essential for self joins and joins with overlapping field names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FieldRef {
    pub binding: String,
    pub field: String,
}

/// A grouped projection reads either a materialized group key or its count.
/// Scalar aggregate arithmetic is deliberately not admitted by this version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupProjection {
    Key(usize),
    Count,
    CountIf(Expr),
    SumInt(Expr),
    SumDecimal(Expr),
    Min(Expr),
    Max(Expr),
    Collect {
        expr: Expr,
        order_by: Option<Expr>,
        limit: usize,
    },
    /// Bounded collection with an explicit truncation marker in its result.
    CollectTake {
        expr: Expr,
        order_by: Option<Expr>,
        limit: usize,
    },
}

/// An operator node in the relational DAG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperatorNode {
    /// Read an input or stored relation.
    Scan {
        relation: String,
        schema: ast::Ty,
        key_fields: Vec<String>,
    },
    /// Runtime-owned settled winner rows for one per-entity decision.
    /// The relation name is the qualified decide name; rows are published by
    /// the world network only after the corresponding entity settles.
    DecisionRows { decide: String, schema: ast::Ty },
    /// Introduce a query-local record binding. Each use has its own binding,
    /// including two uses of the same underlying relation in a self join.
    Bind { input: OperatorId, alias: String },
    /// Selection predicate (sigma).
    Filter {
        input: OperatorId,
        predicate: ast::Expr,
    },
    /// Tuple restructuring and scalar computations (pi).
    Project {
        input: OperatorId,
        projections: Vec<(String, ast::Expr)>,
    },
    /// Indexed equality join (bowtie).
    EquiJoin {
        left: OperatorId,
        right: OperatorId,
        left_keys: Vec<FieldRef>,
        right_keys: Vec<FieldRef>,
    },
    /// Indexed anti-join: preserve a left row exactly while its correlated
    /// right-side equality key has zero supports.
    AntiJoin {
        left: OperatorId,
        right: OperatorId,
        left_keys: Vec<FieldRef>,
        right_keys: Vec<FieldRef>,
    },
    /// Parent-anchored count with zero rows for unmatched parents. Deliberately
    /// limited to a single equality correlation and one parent grouping key.
    ParentCount {
        left: OperatorId,
        right: OperatorId,
        left_key: FieldRef,
        right_key: FieldRef,
        output_key: String,
        output_count: String,
    },
    /// Disjoint keyed union; duplicate keys are a deterministic transaction error.
    DisjointUnion {
        left: OperatorId,
        right: OperatorId,
        key_fields: Vec<String>,
    },
    /// Set union over two or more schema-compatible sources; deduplicates
    /// strictly over canonical typed row values.
    UnionDistinct { sources: Vec<OperatorId> },
    /// Distinct / set semantics.
    Distinct { input: OperatorId },
    /// Positive-length reachability, optionally with a deterministic shortest path.
    Reachability {
        input: OperatorId,
        from: String,
        to: String,
        witness: bool,
    },
    /// Grouped count aggregation.
    GroupedCount {
        input: OperatorId,
        group_keys: Vec<ast::Expr>,
        projections: Vec<(String, GroupProjection)>,
    },
}

/// The lowered relational operator DAG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationDag {
    pub nodes: Vec<OperatorNode>,
    /// Maps each relation name to the OperatorId that produces its tuples.
    pub relation_outputs: BTreeMap<String, OperatorId>,
    /// Maps each relation name to its output field schemas.
    pub relation_schemas: BTreeMap<String, BTreeMap<String, ast::Ty>>,
    /// Direct relation dependencies resolved by the relational compiler.
    pub relation_dependencies: BTreeMap<String, Vec<String>>,
    /// Declared expectations on derived relations, keyed by qualified name.
    pub relation_checks: BTreeMap<String, ast::RelCheck>,
    pub relation_valid_time: BTreeMap<String, ast::ValidTime>,
}

/// Typed data supplied to a named query. This is intentionally a scalar-only
/// alpha.9 profile; it is converted directly to literal AST nodes after type
/// validation and is never parsed or interpolated from source text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryScalarV1 {
    Str(String),
    Int(i64),
    Bool(bool),
}

#[derive(Clone, Debug)]
pub struct LoweredNamedQueryV1 {
    pub program: LinkedProgram,
    pub dag: RelationDag,
    pub output_relation: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedQuerySchemaV1 {
    pub name: String,
    pub params: Vec<ast::QueryParam>,
    pub result_fields: BTreeMap<String, ast::Ty>,
}

/// Admit every root-module named query against its bound linked program and
/// resolve parameter/result schemas without changing the persisted program
/// identity. Placeholder values are typed literals and do not change schema.
pub fn admit_named_queries_v1(
    program: &LinkedProgram,
) -> Result<BTreeMap<String, NamedQuerySchemaV1>, RelationalLowerError> {
    let mut admitted = BTreeMap::new();
    for item in &program.root_items {
        let item = match item {
            ast::Item::Export(inner) => inner.as_ref(),
            other => other,
        };
        let ast::Item::Query(query) = item else {
            continue;
        };
        let args = query
            .params
            .iter()
            .map(|param| {
                let value = match &param.ty {
                    ast::Ty::Named(name) if name == "Str" => QueryScalarV1::Str(String::new()),
                    ast::Ty::Named(name) if name == "Int" => QueryScalarV1::Int(0),
                    ast::Ty::Named(name) if name == "Bool" => QueryScalarV1::Bool(false),
                    _ => {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "named query parameter '{}' has unsupported type {:?}",
                            param.name, param.ty
                        )))
                    }
                };
                Ok((param.name.clone(), value))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let lowered = lower_named_query_v1(program, query, &args)?;
        let result_fields = lowered
            .dag
            .relation_schemas
            .get(&lowered.output_relation)
            .cloned()
            .ok_or_else(|| {
                RelationalLowerError::UnsupportedExpression(format!(
                    "named query '{}' has no resolved result schema",
                    query.name
                ))
            })?;
        if admitted
            .insert(
                query.name.clone(),
                NamedQuerySchemaV1 {
                    name: query.name.clone(),
                    params: query.params.clone(),
                    result_fields,
                },
            )
            .is_some()
        {
            return Err(RelationalLowerError::DuplicateRelation(format!(
                "query {}",
                query.name
            )));
        }
    }
    Ok(admitted)
}

/// Bind exact typed scalar arguments and lower one named query through the
/// existing relational DAG path. The temporary query relation belongs only to
/// the returned ephemeral program and is not added to source identities.
pub fn lower_named_query_v1(
    program: &LinkedProgram,
    declaration: &ast::QueryDecl,
    arguments: &BTreeMap<String, QueryScalarV1>,
) -> Result<LoweredNamedQueryV1, RelationalLowerError> {
    if arguments.len() != declaration.params.len() {
        return Err(RelationalLowerError::UnsupportedExpression(
            "named query argument names do not match declaration".into(),
        ));
    }
    for param in &declaration.params {
        let value = arguments.get(&param.name).ok_or_else(|| {
            RelationalLowerError::UnsupportedExpression(format!(
                "missing named query argument '{}'",
                param.name
            ))
        })?;
        let valid = matches!((&param.ty, value), (ast::Ty::Named(n), QueryScalarV1::Str(_)) if n == "Str")
            || matches!((&param.ty, value), (ast::Ty::Named(n), QueryScalarV1::Int(_)) if n == "Int")
            || matches!((&param.ty, value), (ast::Ty::Named(n), QueryScalarV1::Bool(_)) if n == "Bool");
        if !valid {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "named query argument '{}' has wrong or unsupported type",
                param.name
            )));
        }
    }
    let param_names: BTreeSet<String> = declaration.params.iter().map(|p| p.name.clone()).collect();
    if declaration
        .query
        .from
        .iter()
        .any(|binding| param_names.contains(&binding.var))
        || declaration
            .query
            .exists
            .as_ref()
            .is_some_and(|anti| param_names.contains(&anti.binding.var))
        || declaration
            .query
            .optional
            .as_ref()
            .is_some_and(|optional| param_names.contains(&optional.binding.var))
    {
        return Err(RelationalLowerError::UnsupportedExpression(
            "named query parameter shadows a relation binding".into(),
        ));
    }
    if declaration
        .params
        .iter()
        .any(|param| ast::is_reserved_context_dimension_name(&param.name))
    {
        return Err(RelationalLowerError::UnsupportedExpression(
            "named query parameter uses a reserved host name".into(),
        ));
    }
    let mut query = declaration.query.clone();
    substitute_query_parameters(&mut query, arguments);
    let mut ephemeral = prune_query_relations(program, &query)?;
    let local = format!("__a9_query_{}", declaration.name);
    let qname = crate::module_graph::QualifiedName::new(&ephemeral.root_module, &local);
    if ephemeral.rel_inputs.contains_key(&qname)
        || ephemeral.rel_derived.contains_key(&qname)
        || ephemeral.decides.contains_key(&qname)
    {
        return Err(RelationalLowerError::DuplicateRelation(qname.to_string()));
    }
    ephemeral.rel_derived.insert(
        qname.clone(),
        ast::RelDerivedDecl {
            name: local,
            query,
            check: None,
            internal: false,
            valid_time: None,
        },
    );
    let dag = lower_relations(&ephemeral)?;
    Ok(LoweredNamedQueryV1 {
        program: ephemeral,
        dag,
        output_relation: qname.to_string(),
    })
}

/// Keep only the relational producer closure reachable from this query. In
/// particular, unrelated decisions and relational branches must not be
/// lowered or evaluated as part of a scoped read.
fn prune_query_relations(
    program: &LinkedProgram,
    query: &ast::RelQuery,
) -> Result<LinkedProgram, RelationalLowerError> {
    fn visit(
        program: &LinkedProgram,
        relation: &str,
        owner: &str,
        inputs: &mut BTreeSet<crate::module_graph::QualifiedName>,
        derived: &mut BTreeSet<crate::module_graph::QualifiedName>,
        visiting: &mut BTreeSet<crate::module_graph::QualifiedName>,
    ) -> Result<(), RelationalLowerError> {
        let qname = crate::module_graph::QualifiedName::relation_reference(owner, relation);
        if inputs.contains(&qname) || derived.contains(&qname) {
            return Ok(());
        }
        if program.decides.contains_key(&qname) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "named queries cannot depend on decision relation '{qname}' in the initial scope profile"
            )));
        }
        if program.rel_inputs.contains_key(&qname) {
            inputs.insert(qname);
            return Ok(());
        }
        let Some(source) = program.rel_derived.get(&qname) else {
            return Err(RelationalLowerError::UnknownRelation(qname.to_string()));
        };
        if !visiting.insert(qname.clone()) {
            // Retain the cycle for the normal DAG validator to diagnose.
            derived.insert(qname);
            return Ok(());
        }
        derived.insert(qname.clone());
        for binding in &source.query.from {
            visit(
                program,
                &binding.relation,
                &qname.module,
                inputs,
                derived,
                visiting,
            )?;
        }
        if let Some(anti) = &source.query.exists {
            visit(
                program,
                &anti.binding.relation,
                &qname.module,
                inputs,
                derived,
                visiting,
            )?;
        }
        if let Some(optional) = &source.query.optional {
            visit(
                program,
                &optional.binding.relation,
                &qname.module,
                inputs,
                derived,
                visiting,
            )?;
        }
        visiting.remove(&qname);
        Ok(())
    }

    let mut inputs = BTreeSet::new();
    let mut derived = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    for binding in &query.from {
        visit(
            program,
            &binding.relation,
            &program.root_module,
            &mut inputs,
            &mut derived,
            &mut visiting,
        )?;
    }
    if let Some(anti) = &query.exists {
        visit(
            program,
            &anti.binding.relation,
            &program.root_module,
            &mut inputs,
            &mut derived,
            &mut visiting,
        )?;
    }
    if let Some(optional) = &query.optional {
        visit(
            program,
            &optional.binding.relation,
            &program.root_module,
            &mut inputs,
            &mut derived,
            &mut visiting,
        )?;
    }

    let mut pruned = program.clone();
    pruned.rel_inputs.retain(|name, _| inputs.contains(name));
    pruned.rel_derived.retain(|name, _| derived.contains(name));
    pruned.decides.clear();
    Ok(pruned)
}

fn substitute_query_parameters(query: &mut ast::RelQuery, args: &BTreeMap<String, QueryScalarV1>) {
    let mut scope = BTreeSet::new();
    substitute_expr(&mut query.select, args, &mut scope);
    if let Some(expr) = &mut query.where_clause {
        substitute_expr(expr, args, &mut scope);
    }
    if let Some(anti) = &mut query.exists {
        substitute_expr(&mut anti.predicate, args, &mut scope);
    }
    if let Some(optional) = &mut query.optional {
        substitute_expr(&mut optional.predicate, args, &mut scope);
    }
    if let Some(otherwise) = &mut query.otherwise {
        substitute_expr(otherwise, args, &mut scope);
    }
    for expr in &mut query.group_by {
        substitute_expr(expr, args, &mut scope);
    }
    if let Some(having) = &mut query.having {
        // Selected output names take precedence over query parameters here.
        if let Expr::AnonRecord(fields) = &query.select {
            scope.extend(fields.iter().map(|(name, _)| name.clone()));
        } else {
            scope.insert("value".into());
        }
        substitute_expr(having, args, &mut scope);
    }
}

fn substitute_expr(
    expr: &mut Expr,
    args: &BTreeMap<String, QueryScalarV1>,
    scope: &mut BTreeSet<String>,
) {
    match expr {
        Expr::Var(name) if !scope.contains(name) => {
            if let Some(value) = args.get(name) {
                *expr = match value {
                    QueryScalarV1::Str(v) => Expr::Str(v.clone()),
                    QueryScalarV1::Int(v) => Expr::Num(v.to_string()),
                    QueryScalarV1::Bool(v) => Expr::Bool(*v),
                };
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord(fields) => {
            for (_, value) in fields {
                substitute_expr(value, args, scope);
            }
        }
        Expr::Field(base, _)
        | Expr::Prove(base)
        | Expr::Why(base)
        | Expr::Audit(base)
        | Expr::Not(base) => substitute_expr(base, args, scope),
        Expr::CollectTake { collection, limit } => {
            substitute_expr(collection, args, scope);
            substitute_expr(limit, args, scope);
        }
        Expr::Call { args: values, .. } | Expr::ListLit(values) => {
            for value in values {
                substitute_expr(value, args, scope);
            }
        }
        Expr::Bin { lhs, rhs, .. } => {
            substitute_expr(lhs, args, scope);
            substitute_expr(rhs, args, scope);
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            substitute_expr(scrutinee, args, scope);
            for arm in arms {
                let mut shadowed = BTreeSet::new();
                collect_pattern_names(&arm.pattern, &mut shadowed);
                let added: Vec<String> = shadowed
                    .into_iter()
                    .filter(|n| scope.insert(n.clone()))
                    .collect();
                substitute_expr(&mut arm.body, args, scope);
                for name in added {
                    scope.remove(&name);
                }
            }
        }
        Expr::Lambda { param, body } => {
            let fresh = scope.insert(param.clone());
            substitute_expr(body, args, scope);
            if fresh {
                scope.remove(param);
            }
        }
        Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            let mut added = Vec::new();
            for (name, value) in generators {
                substitute_expr(value, args, scope);
                if scope.insert(name.clone()) {
                    added.push(name.clone());
                }
            }
            if let Some(value) = where_clause {
                substitute_expr(value, args, scope);
            }
            substitute_expr(yield_expr, args, scope);
            for name in added {
                scope.remove(&name);
            }
        }
        Expr::Validate { arg, .. } => substitute_expr(arg, args, scope),
        Expr::Ascribe { expr, .. } => substitute_expr(expr, args, scope),
        Expr::Var(_) | Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) => {}
    }
}

fn collect_pattern_names(pattern: &ast::Pattern, names: &mut BTreeSet<String>) {
    match pattern {
        ast::Pattern::Var(name) => {
            names.insert(name.clone());
        }
        ast::Pattern::Ctor { args, .. } => {
            for arg in args {
                collect_pattern_names(arg, names);
            }
        }
        ast::Pattern::Wildcard => {}
    }
}

impl RelationDag {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            relation_outputs: BTreeMap::new(),
            relation_schemas: BTreeMap::new(),
            relation_dependencies: BTreeMap::new(),
            relation_checks: BTreeMap::new(),
            relation_valid_time: BTreeMap::new(),
        }
    }

    pub fn add_node(&mut self, node: OperatorNode) -> OperatorId {
        let id = OperatorId(self.nodes.len());
        self.nodes.push(node);
        id
    }
}

impl Default for RelationDag {
    fn default() -> Self {
        Self::new()
    }
}

/// Errors during relational frontend lowering and validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelationalLowerError {
    /// Recursive relation cycle / strongly connected component (ADR-0046 §3.5).
    RecursiveRelationCycle { cycle: Vec<String> },
    /// Unstratified negation across relations (ADR-0046 §3.5).
    UnstratifiedNegation {
        relation: String,
        negated_target: String,
    },
    /// Relational negation attempted outside admitted profile operators.
    UnsupportedNegation { relation: String, target: String },
    /// Referenced relation does not exist.
    UnknownRelation(String),
    /// Duplicate relation declared.
    DuplicateRelation(String),
    /// Cartesian product attempted without equijoin equality predicate.
    MissingEquiJoinPredicate { left: String, right: String },
    /// Unsupported expression in query.
    UnsupportedExpression(String),
    /// A `decide` block whose `list` resolves to a relational source has no
    /// explicit `per <field>` entity-identity binding (ADR-0046, decided
    /// 2026-10-04). The world profile requires it; the heuristic that used to
    /// infer an entity field from naming conventions is retired. The legacy
    /// finite-decision profile (ADR-0043) is unaffected: a `decide` whose
    /// `list` is not a relation output never reaches this check.
    DecideMissingEntityField { decide: String },
}

impl fmt::Display for RelationalLowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecursiveRelationCycle { cycle } => {
                write!(
                    f,
                    "unsupported relational profile: recursive relation cycle detected: {} (recursive relation SCCs are rejected in ADR-0046 v1)",
                    cycle.join(" -> ")
                )
            }
            Self::UnstratifiedNegation {
                relation,
                negated_target,
            } => {
                write!(
                    f,
                    "unsupported relational profile: unstratified negation in relation '{relation}' against '{negated_target}' is rejected in ADR-0046 v1"
                )
            }
            Self::UnsupportedNegation { relation, target } => {
                write!(
                    f,
                    "unsupported relational profile: relational negation of '{target}' in '{relation}' is not admitted in profile brix.world@1"
                )
            }
            Self::UnknownRelation(rel) => write!(f, "unknown relation '{rel}' in relational query"),
            Self::DuplicateRelation(rel) => write!(f, "duplicate relation '{rel}' declared"),
            Self::MissingEquiJoinPredicate { left, right } => {
                write!(
                    f,
                    "join between '{left}' and '{right}' lacks an indexed equality predicate ('==')"
                )
            }
            Self::UnsupportedExpression(msg) => write!(f, "unsupported expression in query: {msg}"),
            Self::DecideMissingEntityField { decide } => {
                write!(
                    f,
                    "decide block '{decide}' decides over a relational source but declares no \
                     'per <field>' entity-identity binding; the world profile (ADR-0046) requires \
                     it explicitly — add 'per <field>' naming the bound row's entity-identifying field"
                )
            }
        }
    }
}

impl std::error::Error for RelationalLowerError {}

/// Lower a linked program's relations into an explicit [`RelationDag`].
pub fn lower_relations(program: &LinkedProgram) -> Result<RelationDag, RelationalLowerError> {
    lower_relations_impl(program, |_| {})
}

/// Lower with the name of the declaration being checked when a diagnostic occurs.
pub fn lower_relations_located(
    program: &LinkedProgram,
) -> Result<RelationDag, (Option<String>, RelationalLowerError)> {
    let mut subject = None;
    lower_relations_impl(program, |name| subject = Some(name.to_owned()))
        .map_err(|error| (subject, error))
}

fn lower_relations_impl(
    program: &LinkedProgram,
    mut enter_relation: impl FnMut(&str),
) -> Result<RelationDag, RelationalLowerError> {
    let mut all_relations: BTreeMap<String, RelationSource> = BTreeMap::new();

    // Collect all rel inputs
    for (qname, decl) in &program.rel_inputs {
        let name = qname.to_string();
        if all_relations.contains_key(&name) {
            return Err(RelationalLowerError::DuplicateRelation(name));
        }
        all_relations.insert(name, RelationSource::Input(decl.clone()));
    }

    // Collect all rel derived
    for (qname, decl) in &program.rel_derived {
        let name = qname.to_string();
        if all_relations.contains_key(&name) {
            return Err(RelationalLowerError::DuplicateRelation(name));
        }
        all_relations.insert(name, RelationSource::Derived(Box::new(decl.clone())));
    }

    // A decide is also a relation producer: its output is the one settled
    // winner row per entity. Putting it in this graph makes stage ordering
    // explicit and lets the same cycle check cover relation/decision cycles.
    let decide_names: BTreeSet<String> = program.decides.keys().map(ToString::to_string).collect();
    for (qname, decl) in &program.decides {
        let source_is_world = match &decl.list {
            Expr::Var(source) => {
                let local = format!("{}::{source}", qname.module);
                all_relations.contains_key(source)
                    || all_relations.contains_key(&local)
                    || decide_names.contains(source)
                    || decide_names.contains(&local)
            }
            _ => false,
        };
        if source_is_world {
            let name = qname.to_string();
            if all_relations.contains_key(&name) {
                return Err(RelationalLowerError::DuplicateRelation(name));
            }
            all_relations.insert(name, RelationSource::Decision(decl.clone()));
        }
    }

    // 1. Build relation dependency graph
    let mut dependencies: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, source) in &all_relations {
        enter_relation(name);
        match source {
            RelationSource::Input(_) => {
                dependencies.insert(name.clone(), Vec::new());
            }
            RelationSource::Derived(derived) => {
                let mut deps = Vec::new();
                for binding in &derived.query.from {
                    let dep = resolve_binding_relation(
                        &binding.relation,
                        owner_module(name),
                        &all_relations,
                    )?;
                    deps.push(dep);
                }
                if let Some(anti) = &derived.query.exists {
                    deps.push(resolve_binding_relation(
                        &anti.binding.relation,
                        owner_module(name),
                        &all_relations,
                    )?);
                }
                if let Some(optional) = &derived.query.optional {
                    deps.push(resolve_binding_relation(
                        &optional.binding.relation,
                        owner_module(name),
                        &all_relations,
                    )?);
                }
                dependencies.insert(name.clone(), deps);
            }
            RelationSource::Decision(decide) => {
                let dep = match &decide.list {
                    Expr::Var(source_name) => {
                        resolve_binding_relation(source_name, owner_module(name), &all_relations)?
                    }
                    _ => {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "decide '{name}' must read a named relation to publish winner rows"
                        )))
                    }
                };
                dependencies.insert(name.clone(), vec![dep]);
            }
        }
    }

    // 3. Check for unstratified negation (ADR-0046 §3.5)
    for (name, source) in &all_relations {
        enter_relation(name);
        if let RelationSource::Derived(derived) = source {
            if let Some(w) = &derived.query.where_clause {
                check_negation(name, w, &dependencies)?;
            }
            if let Some(anti) = derived
                .query
                .exists
                .as_ref()
                .filter(|exists| exists.negated)
            {
                let target = resolve_binding_relation(
                    &anti.binding.relation,
                    owner_module(name),
                    &all_relations,
                )?;
                if path_exists(&dependencies, &target, name) {
                    return Err(RelationalLowerError::UnstratifiedNegation {
                        relation: name.clone(),
                        negated_target: target,
                    });
                }
            }
            if let Some(optional) = &derived.query.optional {
                let target = resolve_binding_relation(
                    &optional.binding.relation,
                    owner_module(name),
                    &all_relations,
                )?;
                if path_exists(&dependencies, &target, name) {
                    return Err(RelationalLowerError::UnstratifiedNegation {
                        relation: name.clone(),
                        negated_target: target,
                    });
                }
            }
        }
    }

    // 4. Topological sort
    let order = topological_sort(&dependencies)?;

    // 5. Lower into Operator DAG
    let mut dag = RelationDag::new();
    dag.relation_dependencies = dependencies;
    dag.relation_checks = program
        .rel_derived
        .iter()
        .filter_map(|(name, relation)| {
            relation
                .check
                .as_ref()
                .map(|check| (name.to_string(), check.clone()))
        })
        .collect();

    for rel_name in order {
        enter_relation(&rel_name);
        let source = &all_relations[&rel_name];
        match source {
            RelationSource::Input(input_decl) => {
                let fields = match &input_decl.ty {
                    ast::Ty::Record(fields) => Some(fields),
                    ast::Ty::Named(name) => {
                        let (module, local) = name
                            .rsplit_once("::")
                            .unwrap_or((owner_module(&rel_name), name));
                        program
                            .available_configs
                            .get(&crate::module_graph::QualifiedName::new(module, local))
                            .and_then(|config| match &config.body {
                                ast::ConfigBody::Record(fields) => Some(fields),
                                _ => None,
                            })
                    }
                    _ => None,
                };
                if let Some(field) = fields
                    .into_iter()
                    .flatten()
                    .find(|field| matches!(&field.ty, ast::Ty::App(name, _) if name == "List"))
                {
                    return Err(RelationalLowerError::UnsupportedExpression(format!(
                        "list-valued input tuple field '{}.{}' is unsupported; normalize input lists into child relations",
                        rel_name, field.name
                    )));
                }
                let op = dag.add_node(OperatorNode::Scan {
                    relation: rel_name.clone(),
                    schema: input_decl.ty.clone(),
                    key_fields: input_decl.key_fields.clone(),
                });
                dag.relation_outputs.insert(rel_name, op);
            }
            RelationSource::Derived(derived) => {
                let op = lower_derived_query(
                    &derived.query,
                    &rel_name,
                    &all_relations,
                    program,
                    &mut dag,
                )?;
                dag.relation_outputs.insert(rel_name, op);
            }
            RelationSource::Decision(decide) => {
                let source_rel = match &decide.list {
                    Expr::Var(v) => {
                        resolve_binding_relation(v, owner_module(&rel_name), &all_relations)?
                    }
                    _ => unreachable!("decision relation source validated above"),
                };
                let source_op = dag.relation_outputs[&source_rel];
                let source_fields = decision_field_schemas(&dag, program)[source_op.0].clone();
                let mut decide_types = source_fields.clone();
                let binder_fields = source_fields
                    .iter()
                    .filter(|(name, _)| !name.contains('.'))
                    .map(|(name, ty)| ast::FieldDecl {
                        name: name.clone(),
                        ty: ty.clone(),
                    })
                    .collect();
                decide_types.insert(decide.binder.clone(), ast::Ty::Record(binder_fields));
                for proposal in &decide.proposals {
                    crate::world_type::validate_string_ops(
                        &proposal.guard,
                        &decide_types,
                        owner_module(&rel_name),
                        program,
                    )
                    .map_err(RelationalLowerError::UnsupportedExpression)?;
                    crate::world_type::validate_string_ops(
                        &proposal.value,
                        &decide_types,
                        owner_module(&rel_name),
                        program,
                    )
                    .map_err(RelationalLowerError::UnsupportedExpression)?;
                }
                let per_fields: Vec<String> = if !decide.per_fields.is_empty() {
                    decide.per_fields.clone()
                } else if let Some(per) = &decide.per {
                    vec![per.clone()]
                } else {
                    return Err(RelationalLowerError::DecideMissingEntityField {
                        decide: rel_name.clone(),
                    });
                };
                let mut seen_per = BTreeSet::new();
                let mut schema_fields = Vec::with_capacity(per_fields.len() + 3);
                for per_field in &per_fields {
                    if !seen_per.insert(per_field.as_str()) {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "decide '{}' has duplicate per field '{}'",
                            rel_name, per_field
                        )));
                    }
                    let key_ty = source_fields
                        .get(&format!("{}.{}", decide.binder, per_field))
                        .or_else(|| source_fields.get(per_field))
                        .cloned()
                        .ok_or_else(|| {
                            RelationalLowerError::UnsupportedExpression(format!(
                                "decide '{}' per field '{}' does not exist in source relation",
                                rel_name, per_field
                            ))
                        })?;
                    if ["candidate", "priority", "value"].contains(&per_field.as_str()) {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "decide '{}' per field '{}' collides with a reserved winner-row field",
                            rel_name, per_field
                        )));
                    }
                    schema_fields.push(ast::FieldDecl {
                        name: per_field.clone(),
                        ty: key_ty,
                    });
                }
                let value_ty =
                    infer_decision_value_type(decide, &source_fields, program, &rel_name)?;
                schema_fields.push(ast::FieldDecl {
                    name: "candidate".into(),
                    ty: ast::Ty::Named("Str".into()),
                });
                schema_fields.push(ast::FieldDecl {
                    name: "priority".into(),
                    ty: ast::Ty::Named("Int".into()),
                });
                schema_fields.push(ast::FieldDecl {
                    name: "value".into(),
                    ty: value_ty,
                });
                let schema = ast::Ty::Record(schema_fields);
                let op = dag.add_node(OperatorNode::DecisionRows {
                    decide: rel_name.clone(),
                    schema,
                });
                dag.relation_outputs.insert(rel_name, op);
            }
        }
    }

    // Entity identity (ADR-0046, decided 2026-10-04): any `decide` block whose
    // `list` names a relation in this DAG is a world-profile decide and must
    // declare `per <field>` or `per (<f1>, <f2>, ...)` explicitly. A `decide`
    // whose `list` is not a known relation belongs to the legacy
    // finite-decision profile (ADR-0043) and is out of scope here — this is
    // the same resolution rule `network.rs` and `reference.rs` use to decide
    // which `decide` blocks they instantiate.
    let schemas = decision_field_schemas(&dag, program);
    for (rel_name, op) in &dag.relation_outputs {
        dag.relation_schemas
            .insert(rel_name.clone(), schemas[op.0].clone());
    }
    let int = ast::Ty::Named("Int".into());
    let validity = program
        .rel_inputs
        .iter()
        .filter_map(|(name, input)| input.valid_time.as_ref().map(|validity| (name, validity)))
        .chain(program.rel_derived.iter().filter_map(|(name, derived)| {
            derived.valid_time.as_ref().map(|validity| (name, validity))
        }));
    for (name, validity) in validity {
        let relation = name.to_string();
        enter_relation(&relation);
        let schema = &dag.relation_schemas[&relation];
        if schema.get(&validity.from) != Some(&int) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "valid-from field '{}.{}' must have type Int (UTC epoch seconds)",
                relation, validity.from,
            )));
        }
        if let Some(until) = &validity.until {
            let optional_int = schema.get(until).is_some_and(|ty| {
                let ast::Ty::Named(name) = ty else {
                    return false;
                };
                let Some((module, name)) = name.rsplit_once("::") else {
                    return false;
                };
                program
                    .available_configs
                    .get(&crate::module_graph::QualifiedName::new(module, name))
                    .is_some_and(|config| {
                        let ast::ConfigBody::Sum(variants) = &config.body else {
                            return false;
                        };
                        variants.len() == 2
                            && variants
                                .iter()
                                .any(|v| v.name == "None" && v.params.is_empty())
                            && variants
                                .iter()
                                .any(|v| v.name == "Some" && v.params.as_slice() == [int.clone()])
                    })
            });
            if schema.get(until) != Some(&int) && !optional_int {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "valid-to field '{relation}.{until}' must have type Int or a None | Some(Int) sum",
                )));
            }
        }
        dag.relation_valid_time.insert(relation, validity.clone());
    }
    for (name, input) in &program.rel_inputs {
        if input.constraints.is_empty() {
            continue;
        }
        let relation = name.to_string();
        enter_relation(&relation);
        let fields = &dag.relation_schemas[&relation];
        for constraint in &input.constraints {
            crate::world_type::validate_string_ops(
                &constraint.predicate,
                fields,
                &name.module,
                program,
            )
            .map_err(RelationalLowerError::UnsupportedExpression)?;
            if crate::world_type::infer(&constraint.predicate, fields, &name.module, program)
                != Some(ast::Ty::Named("Bool".into()))
            {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "input constraint '{relation}::{}' must return Bool",
                    constraint.name,
                )));
            }
        }
    }
    for (qname, decl) in &program.decides {
        enter_relation(&qname.to_string());
        if let Some(source) =
            resolve_decide_source_relation(&decl.list, &qname.module, &dag.relation_outputs)
        {
            let per_fields: Vec<String> = if !decl.per_fields.is_empty() {
                decl.per_fields.clone()
            } else if let Some(per) = &decl.per {
                vec![per.clone()]
            } else {
                return Err(RelationalLowerError::DecideMissingEntityField {
                    decide: qname.to_string(),
                });
            };
            let fields = &schemas[dag.relation_outputs[&source].0];
            for per in &per_fields {
                match fields.get(per) {
                    Some(ast::Ty::Named(t))
                        if matches!(t.as_str(), "Str" | "Int" | "Bool" | "F64" | "Decimal") => {}
                    other => {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "decide '{qname}' per field '{per}' must exist and have a scalar type; got {other:?}"
                        )))
                    }
                }
            }
        }
    }

    Ok(dag)
}

/// Resolve the relation that a `decide` block's `list` expression names, if
/// any. Returns `None` when `list` is not a bare `Var` naming a relation
/// output in `relation_outputs` — such a `decide` is out of scope for the
/// world profile (it belongs to the legacy finite-decision profile, ADR-0043,
/// whose `list` is an ordinary expression, not a relation reference).
///
/// Shared by [`lower_relations`]'s entity-identity check and by the two
/// independent evaluators (`brix_kb::world::network`, `brix_kb::world::reference`)
/// that each instantiate `decide` blocks over the same lowered DAG — a single
/// resolution rule, reused as the *problem statement*, not as shared
/// evaluation logic (see `reference.rs`'s module docs on what independence
/// does and does not require).
pub fn resolve_decide_source_relation(
    list: &Expr,
    root_module: &str,
    relation_outputs: &BTreeMap<String, OperatorId>,
) -> Option<String> {
    let Expr::Var(v) = list else {
        return None;
    };
    if relation_outputs.contains_key(v) {
        return Some(v.clone());
    }
    let qualified = format!("{root_module}::{v}");
    if relation_outputs.contains_key(&qualified) {
        return Some(qualified);
    }
    None
}

/// Propagate output field types through the acyclic DAG for entity-field validation and expression precompilation.
pub fn decision_field_schemas(
    dag: &RelationDag,
    program: &LinkedProgram,
) -> Vec<BTreeMap<String, ast::Ty>> {
    let mut schemas: Vec<BTreeMap<String, ast::Ty>> = Vec::new();
    for node in &dag.nodes {
        let fields = match node {
            OperatorNode::Scan {
                relation, schema, ..
            } => {
                let owner = owner_module(relation);
                let (cfg_module, fields) = match schema {
                    ast::Ty::Record(f) => (owner, Some(f)),
                    ast::Ty::Named(name) => {
                        match crate::world_type::lookup_config(name, owner, program) {
                            Some((cfg_module, c)) => match &c.body {
                                ast::ConfigBody::Record(f) => (cfg_module, Some(f)),
                                _ => (owner, None),
                            },
                            None => (owner, None),
                        }
                    }
                    _ => (owner, None),
                };
                fields
                    .into_iter()
                    .flatten()
                    .map(|f| {
                        (
                            f.name.clone(),
                            crate::world_type::qualify_ty(&f.ty, cfg_module, program),
                        )
                    })
                    .collect()
            }
            OperatorNode::DecisionRows { schema, .. } => match schema {
                ast::Ty::Record(fields) => fields
                    .iter()
                    .map(|f| (f.name.clone(), f.ty.clone()))
                    .collect(),
                _ => BTreeMap::new(),
            },
            OperatorNode::Bind { input, alias } => {
                let mut map = BTreeMap::new();
                for (k, v) in &schemas[input.0] {
                    map.insert(format!("{alias}.{k}"), v.clone());
                    map.insert(k.clone(), v.clone());
                }
                map
            }
            OperatorNode::Filter { input, .. } | OperatorNode::Distinct { input } => {
                schemas[input.0].clone()
            }
            OperatorNode::EquiJoin { left, right, .. } => {
                let mut f = schemas[left.0].clone();
                f.extend(schemas[right.0].clone());
                f
            }
            OperatorNode::AntiJoin { left, .. } | OperatorNode::DisjointUnion { left, .. } => {
                schemas[left.0].clone()
            }
            OperatorNode::UnionDistinct { sources } => schemas[sources[0].0].clone(),
            OperatorNode::ParentCount {
                left,
                left_key,
                output_key,
                output_count,
                ..
            } => {
                let mut fields = BTreeMap::new();
                if let Some(ty) = schemas[left.0]
                    .get(&format!("{}.{}", left_key.binding, left_key.field))
                    .or_else(|| schemas[left.0].get(&left_key.field))
                {
                    fields.insert(output_key.clone(), ty.clone());
                }
                fields.insert(output_count.clone(), ast::Ty::Named("Int".into()));
                fields
            }
            OperatorNode::Project { input, projections } => projections
                .iter()
                .map(|(k, e)| {
                    let ty = crate::world_type::infer(e, &schemas[input.0], "", program)
                        .unwrap_or_else(|| ast::Ty::Named("Any".into()));
                    (k.clone(), ty)
                })
                .collect(),
            OperatorNode::Reachability {
                input,
                from,
                witness,
                ..
            } => {
                let endpoint = schemas[input.0]
                    .get(from)
                    .cloned()
                    .unwrap_or(ast::Ty::Named("Any".into()));
                let mut fields = BTreeMap::from([
                    ("source".into(), endpoint.clone()),
                    ("target".into(), endpoint.clone()),
                ]);
                if *witness {
                    fields.insert("path".into(), ast::Ty::App("List".into(), vec![endpoint]));
                }
                fields
            }
            OperatorNode::GroupedCount {
                input,
                group_keys,
                projections,
            } => projections
                .iter()
                .filter_map(|(k, p)| match p {
                    GroupProjection::Count
                    | GroupProjection::CountIf(_)
                    | GroupProjection::SumInt(_) => Some((k.clone(), ast::Ty::Named("Int".into()))),
                    GroupProjection::SumDecimal(_) => {
                        Some((k.clone(), ast::Ty::Named("Decimal".into())))
                    }
                    GroupProjection::Min(expr) | GroupProjection::Max(expr) => {
                        crate::world_type::infer(expr, &schemas[input.0], "", program)
                            .map(|t| (k.clone(), t))
                    }
                    GroupProjection::Key(i) => {
                        crate::world_type::infer(&group_keys[*i], &schemas[input.0], "", program)
                            .map(|t| (k.clone(), t))
                    }
                    GroupProjection::Collect { expr, .. } => {
                        let elem_ty =
                            crate::world_type::infer(expr, &schemas[input.0], "", program)
                                .unwrap_or_else(|| ast::Ty::Named("Str".into()));
                        Some((k.clone(), ast::Ty::App("List".into(), vec![elem_ty])))
                    }
                    GroupProjection::CollectTake { expr, .. } => {
                        let elem_ty =
                            crate::world_type::infer(expr, &schemas[input.0], "", program)
                                .unwrap_or_else(|| ast::Ty::Named("Str".into()));
                        Some((
                            k.clone(),
                            ast::Ty::Record(vec![
                                ast::FieldDecl {
                                    name: "items".into(),
                                    ty: ast::Ty::App("List".into(), vec![elem_ty]),
                                },
                                ast::FieldDecl {
                                    name: "truncated".into(),
                                    ty: ast::Ty::Named("Bool".into()),
                                },
                            ]),
                        ))
                    }
                })
                .collect(),
        };
        schemas.push(fields);
    }
    schemas
}

/// Derive the available scalar binding names for an operator's input schema.
pub fn derive_binding_names(schema: &BTreeMap<String, ast::Ty>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for key in schema.keys() {
        if let Some((binding, field)) = key.split_once('.') {
            names.insert(binding.to_string());
            names.insert(field.to_string());
        }
        names.insert(key.clone());
    }
    names
}

/// Derive the available scalar binding names for a decide block over an input schema and binder.
pub fn derive_decide_binding_names(
    schema: &BTreeMap<String, ast::Ty>,
    binder: &str,
) -> BTreeSet<String> {
    let mut names = derive_binding_names(schema);
    names.insert(binder.to_string());
    for k in schema.keys() {
        names.insert(k.clone());
        names.insert(format!("{binder}.{k}"));
        if let Some((_, col)) = k.split_once('.') {
            names.insert(col.to_string());
            names.insert(format!("{binder}.{col}"));
        }
    }
    names
}

enum RelationSource {
    Input(ast::RelInputDecl),
    Derived(Box<ast::RelDerivedDecl>),
    Decision(ast::DecideDecl),
}

fn infer_decision_value_type(
    decide: &ast::DecideDecl,
    source_fields: &BTreeMap<String, ast::Ty>,
    program: &LinkedProgram,
    decide_name: &str,
) -> Result<ast::Ty, RelationalLowerError> {
    let mut fields = source_fields.clone();
    for (name, ty) in source_fields {
        if let Some((alias, field)) = name.split_once('.') {
            if alias == decide.binder {
                fields.insert(field.to_string(), ty.clone());
            }
        } else {
            fields.insert(format!("{}.{name}", decide.binder), ty.clone());
        }
    }
    let module = decide_name.rsplit_once("::").map_or("", |(m, _)| m);
    let mut result: Option<ast::Ty> = None;
    for proposal in &decide.proposals {
        i64::try_from(proposal.priority).map_err(|_| {
            RelationalLowerError::UnsupportedExpression(format!(
                "decide '{decide_name}' proposal '{}' priority {} exceeds the winner-row Int range",
                proposal.name, proposal.priority
            ))
        })?;
        let ty = crate::world_type::infer(&proposal.value, &fields, module, program).ok_or_else(
            || {
                RelationalLowerError::UnsupportedExpression(format!(
                    "cannot infer proposal result type for decide '{decide_name}' candidate '{}'",
                    proposal.name
                ))
            },
        )?;
        if result.as_ref().is_some_and(|existing| existing != &ty) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "decide '{decide_name}' proposals have inconsistent result types: {result:?} and {ty:?}"
            )));
        }
        result = Some(ty);
    }
    result.ok_or_else(|| {
        RelationalLowerError::UnsupportedExpression(format!(
            "decide '{decide_name}' has no proposals, so its winner-row value type is unknown"
        ))
    })
}

fn owner_module(qualified_name: &str) -> &str {
    qualified_name
        .rsplit_once("::")
        .map_or("", |(module, _)| module)
}

fn check_negation(
    rel_name: &str,
    expr: &Expr,
    deps: &BTreeMap<String, Vec<String>>,
) -> Result<(), RelationalLowerError> {
    match expr {
        Expr::Not(inner) => {
            if let Some(target) = find_relation_reference(inner, deps) {
                let resolved_target = if deps.contains_key(&target) {
                    target.clone()
                } else if let Some(k) = deps.keys().find(|k| k.ends_with(&format!("::{target}"))) {
                    k.clone()
                } else {
                    target.clone()
                };

                if path_exists(deps, &resolved_target, rel_name) {
                    return Err(RelationalLowerError::UnstratifiedNegation {
                        relation: rel_name.to_string(),
                        negated_target: target,
                    });
                } else {
                    return Err(RelationalLowerError::UnsupportedNegation {
                        relation: rel_name.to_string(),
                        target,
                    });
                }
            }
        }
        Expr::Bin { lhs, rhs, .. } => {
            check_negation(rel_name, lhs, deps)?;
            check_negation(rel_name, rhs, deps)?;
        }
        _ => {}
    }
    Ok(())
}

fn path_exists(deps: &BTreeMap<String, Vec<String>>, from: &str, to: &str) -> bool {
    let mut visited = BTreeSet::new();
    let mut queue = vec![from.to_string()];
    while let Some(curr) = queue.pop() {
        if curr == to {
            return true;
        }
        if visited.insert(curr.clone()) {
            if let Some(neighbors) = deps.get(&curr) {
                for n in neighbors {
                    queue.push(n.clone());
                }
            }
        }
    }
    false
}

fn find_relation_reference(expr: &Expr, deps: &BTreeMap<String, Vec<String>>) -> Option<String> {
    match expr {
        Expr::Var(v) => {
            if deps.contains_key(v) || deps.keys().any(|k| k.ends_with(&format!("::{v}"))) {
                Some(v.clone())
            } else {
                None
            }
        }
        Expr::Field(base, _) => find_relation_reference(base, deps),
        Expr::Bin { lhs, rhs, .. } => {
            find_relation_reference(lhs, deps).or_else(|| find_relation_reference(rhs, deps))
        }
        Expr::Not(inner) => find_relation_reference(inner, deps),
        _ => None,
    }
}

fn topological_sort(
    deps: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>, RelationalLowerError> {
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut reverse_graph: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for k in deps.keys() {
        in_degree.insert(k.clone(), 0);
    }

    for (k, children) in deps {
        for child in children {
            if deps.contains_key(child) {
                *in_degree.entry(k.clone()).or_default() += 1;
                reverse_graph
                    .entry(child.clone())
                    .or_default()
                    .push(k.clone());
            }
        }
    }

    let mut ready: Vec<String> = in_degree
        .iter()
        .filter(|(_, &deg)| deg == 0)
        .map(|(k, _)| k.clone())
        .collect();

    let mut result = Vec::new();
    while let Some(node) = ready.pop() {
        result.push(node.clone());
        if let Some(parents) = reverse_graph.get(&node) {
            for parent in parents {
                let deg = in_degree.get_mut(parent).expect("in_degree exists");
                *deg -= 1;
                if *deg == 0 {
                    ready.push(parent.clone());
                }
            }
        }
    }

    if result.len() != deps.len() {
        // Follow dependencies within the unresolved subgraph iteratively. This
        // finds a concrete cycle without recursion or rewalking diamond DAGs.
        let mut current = in_degree
            .iter()
            .find(|(_, degree)| **degree > 0)
            .expect("unresolved node")
            .0
            .clone();
        let mut path = Vec::new();
        let mut positions = BTreeMap::new();
        loop {
            if let Some(start) = positions.insert(current.clone(), path.len()) {
                let mut cycle = path[start..].to_vec();
                cycle.push(current);
                return Err(RelationalLowerError::RecursiveRelationCycle { cycle });
            }
            path.push(current.clone());
            current = deps[&current]
                .iter()
                .find(|child| in_degree.get(*child).copied().unwrap_or(0) > 0)
                .expect("unresolved node depends on unresolved node")
                .clone();
        }
    }
    Ok(result)
}

fn lower_derived_query(
    query: &ast::RelQuery,
    rel_name: &str,
    all_relations: &BTreeMap<String, RelationSource>,
    program: &LinkedProgram,
    dag: &mut RelationDag,
) -> Result<OperatorId, RelationalLowerError> {
    if query.from.is_empty() {
        return Err(RelationalLowerError::UnsupportedExpression(
            "relational query must have at least one 'from' source".to_string(),
        ));
    }

    if let Some(closure) = &query.closure {
        let edges = resolve_binding_relation(
            &query.from[0].relation,
            owner_module(rel_name),
            all_relations,
        )?;
        let input = dag.relation_outputs[&edges];
        let schemas = decision_field_schemas(dag, program);
        let schema = &schemas[input.0];
        let from = schema.get(&closure.from);
        let to = schema.get(&closure.to);
        if from != to
            || !matches!(from, Some(ast::Ty::Named(name)) if name == "Str" || name == "Int")
        {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "closure '{rel_name}' requires two edge fields of the same type (Str or Int)"
            )));
        }
        return Ok(dag.add_node(OperatorNode::Reachability {
            input,
            from: closure.from.clone(),
            to: closure.to.clone(),
            witness: closure.witness,
        }));
    }

    if query.union_distinct || query.union_keys.is_some() {
        if query.from.len() < 2 {
            return Err(RelationalLowerError::UnsupportedExpression(
                "union requires at least two source relations".into(),
            ));
        }
        let owner = owner_module(rel_name);
        let mut sources = Vec::with_capacity(query.from.len());
        for (index, binding) in query.from.iter().enumerate() {
            let src_name = resolve_binding_relation(&binding.relation, owner, all_relations)?;
            let mut src_op = *dag
                .relation_outputs
                .get(&src_name)
                .ok_or_else(|| RelationalLowerError::UnknownRelation(src_name.clone()))?;
            if let Some(projection) = query.union_projections.get(index).and_then(Option::as_ref) {
                let mut projection = projection.clone();
                qualify_query_expr(&mut projection, owner, program)?;
                let bindings = std::slice::from_ref(binding);
                let schemas = decision_field_schemas(dag, program);
                let types = query_binding_types(bindings, owner, all_relations, dag, program)?;
                crate::world_type::validate_string_ops(&projection, &types, owner, program)
                    .map_err(RelationalLowerError::UnsupportedExpression)?;
                validate_binding_fields(
                    &projection,
                    bindings,
                    owner,
                    all_relations,
                    dag,
                    &schemas,
                    program,
                )?;
                let Expr::AnonRecord(fields) = projection else {
                    return Err(RelationalLowerError::UnsupportedExpression(
                        "union 'as' requires a record projection".into(),
                    ));
                };
                if fields.is_empty()
                    || fields
                        .iter()
                        .map(|(name, _)| name)
                        .collect::<BTreeSet<_>>()
                        .len()
                        != fields.len()
                {
                    return Err(RelationalLowerError::UnsupportedExpression(
                        "union projection requires nonempty, unique output fields".into(),
                    ));
                }
                let bound = dag.add_node(OperatorNode::Bind {
                    input: src_op,
                    alias: binding.var.clone(),
                });
                src_op = dag.add_node(OperatorNode::Project {
                    input: bound,
                    projections: fields,
                });
            }
            sources.push((src_name, src_op));
        }
        let schemas = decision_field_schemas(dag, program);
        validate_union_source_schemas(rel_name, &sources, &schemas)?;

        if query.union_distinct {
            let mut unique_ops = Vec::with_capacity(sources.len());
            for (_, op) in sources {
                if !unique_ops.contains(&op) {
                    unique_ops.push(op);
                }
            }
            return Ok(dag.add_node(OperatorNode::UnionDistinct {
                sources: unique_ops,
            }));
        }

        let keys = query.union_keys.as_ref().expect("checked above");
        if keys.is_empty() || keys.iter().collect::<BTreeSet<_>>().len() != keys.len() {
            return Err(RelationalLowerError::UnsupportedExpression(
                "union requires nonempty, unique key fields".into(),
            ));
        }
        let first_op = sources[0].1;
        for key in keys {
            if !schemas[first_op.0].contains_key(key) {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "union '{rel_name}' key field '{key}' is missing"
                )));
            }
        }
        let mut current = sources[0].1;
        for (_, next_op) in &sources[1..] {
            current = dag.add_node(OperatorNode::DisjointUnion {
                left: current,
                right: *next_op,
                key_fields: keys.clone(),
            });
        }
        return Ok(current);
    }

    if query.optional.is_some() || query.otherwise.is_some() {
        if query.having.is_some() || !query.cross_joins.is_empty() {
            return Err(RelationalLowerError::UnsupportedExpression(
                "optional join cannot be combined with having or cross join".into(),
            ));
        }
        return lower_optional_query(query, rel_name, all_relations, program, dag);
    }

    let owner = owner_module(rel_name);
    let mut aliases = BTreeSet::new();
    for binding in &query.from {
        if !aliases.insert(binding.var.clone()) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "duplicate query binding '{}'",
                binding.var
            )));
        }
    }
    if let Some(anti) = &query.exists {
        if aliases.contains(&anti.binding.var) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "not exists binding '{}' duplicates an outer query binding",
                anti.binding.var
            )));
        }
    }
    let mut query = query.clone();
    qualify_query_expr(&mut query.select, owner, program)?;
    if let Some(predicate) = &mut query.where_clause {
        qualify_query_expr(predicate, owner, program)?;
    }
    if let Some(anti) = &mut query.exists {
        qualify_query_expr(&mut anti.predicate, owner, program)?;
    }
    if let Some(optional) = &mut query.optional {
        qualify_query_expr(&mut optional.predicate, owner, program)?;
    }
    if let Some(otherwise) = &mut query.otherwise {
        qualify_query_expr(otherwise, owner, program)?;
    }
    for key in &mut query.group_by {
        qualify_query_expr(key, owner, program)?;
    }
    if let Some(having) = &mut query.having {
        qualify_query_expr(having, owner, program)?;
    }
    let schemas = decision_field_schemas(dag, program);
    let query_types = query_binding_types(&query.from, owner, all_relations, dag, program)?;
    for expression in std::iter::once(&query.select)
        .chain(query.where_clause.iter())
        .chain(query.group_by.iter())
    {
        crate::world_type::validate_string_ops(expression, &query_types, owner, program)
            .map_err(RelationalLowerError::UnsupportedExpression)?;
        validate_binding_fields(
            expression,
            &query.from,
            owner,
            all_relations,
            dag,
            &schemas,
            program,
        )?;
    }
    if let Some(anti) = &query.exists {
        let mut bindings = query.from.clone();
        bindings.push(anti.binding.clone());
        let anti_types = query_binding_types(&bindings, owner, all_relations, dag, program)?;
        crate::world_type::validate_string_ops(&anti.predicate, &anti_types, owner, program)
            .map_err(RelationalLowerError::UnsupportedExpression)?;
        validate_binding_fields(
            &anti.predicate,
            &bindings,
            owner,
            all_relations,
            dag,
            &schemas,
            program,
        )?;
    }
    if expr_contains_count_or_zero(&query.select) {
        if query.from.len() != 2
            || query.group_by.len() != 1
            || query.exists.is_some()
            || !query.cross_joins.is_empty()
        {
            return Err(RelationalLowerError::UnsupportedExpression(
                "count_or_zero() requires one parent source, one child source, and one parent key"
                    .into(),
            ));
        }
        let left_binding = &query.from[0];
        let right_binding = &query.from[1];
        let left_rel = resolve_binding_relation(&left_binding.relation, owner, all_relations)?;
        let right_rel = resolve_binding_relation(&right_binding.relation, owner, all_relations)?;
        let left_input = *dag
            .relation_outputs
            .get(&left_rel)
            .ok_or_else(|| RelationalLowerError::UnknownRelation(left_rel.clone()))?;
        let right_input = *dag
            .relation_outputs
            .get(&right_rel)
            .ok_or_else(|| RelationalLowerError::UnknownRelation(right_rel.clone()))?;
        let left = dag.add_node(OperatorNode::Bind {
            input: left_input,
            alias: left_binding.var.clone(),
        });
        let right = dag.add_node(OperatorNode::Bind {
            input: right_input,
            alias: right_binding.var.clone(),
        });
        let bindings = BTreeMap::from([
            (left_binding.var.clone(), left_rel.clone()),
            (right_binding.var.clone(), right_rel.clone()),
        ]);
        let predicates = query
            .where_clause
            .as_ref()
            .map(split_and_predicates)
            .unwrap_or_default();
        let mut parent_child_key = None;
        let mut child_filters = Vec::new();
        for predicate in predicates {
            if let Some((left_key, right_key)) =
                match_equijoin_predicate(&predicate, &bindings, &right_binding.var)
            {
                if parent_child_key.is_some() {
                    return Err(RelationalLowerError::UnsupportedExpression(
                        "count_or_zero() supports one parent-child equality plus child-local filters"
                            .into(),
                    ));
                }
                validate_equijoin_key_pair(
                    rel_name, &left_key, &right_key, &bindings, dag, &schemas, program,
                )?;
                parent_child_key = Some((left_key, right_key));
            } else {
                // The supported extra predicates must depend only on the child
                // binding. This lowers as an indexed child filter before the
                // existing ParentCount operator.
                validate_binding_fields(
                    &predicate,
                    std::slice::from_ref(right_binding),
                    owner,
                    all_relations,
                    dag,
                    &schemas,
                    program,
                )?;
                child_filters.push(predicate);
            }
        }
        let (left_key, right_key) = parent_child_key.ok_or_else(|| {
            RelationalLowerError::UnsupportedExpression(
                "count_or_zero() requires an equality from the parent key to the child".into(),
            )
        })?;
        let parent_key = match &dag.nodes[left_input.0] {
            OperatorNode::Scan { key_fields, .. }
            | OperatorNode::DisjointUnion { key_fields, .. } => {
                key_fields.as_slice() == [left_key.field.as_str()]
            }
            OperatorNode::Distinct { .. } | OperatorNode::UnionDistinct { .. } => {
                schemas[left_input.0].len() == 1
                    && schemas[left_input.0].contains_key(&left_key.field)
            }
            _ => false,
        };
        if !parent_key {
            return Err(RelationalLowerError::UnsupportedExpression(
                "count_or_zero() parent correlation must use the complete single-field key of the parent relation"
                    .into(),
            ));
        }
        if query.group_by[0]
            != Expr::Field(
                Box::new(Expr::Var(left_key.binding.clone())),
                left_key.field.clone(),
            )
        {
            return Err(RelationalLowerError::UnsupportedExpression(
                "count_or_zero() must group by its parent correlation key".into(),
            ));
        }
        let projections = match &query.select {
            Expr::AnonRecord(fields) => fields,
            _ => {
                return Err(RelationalLowerError::UnsupportedExpression(
                    "count_or_zero() requires a record projection".into(),
                ))
            }
        };
        if projections.len() != 2 || projections[0].0 == projections[1].0 {
            return Err(RelationalLowerError::UnsupportedExpression(
                "count_or_zero() requires exactly two distinctly named projections: its parent key and count".into(),
            ));
        }
        let mut output_key = None;
        let mut output_count = None;
        for (name, expression) in projections {
            if expression == &query.group_by[0] {
                output_key = Some(name.clone());
            } else if matches!(expression, Expr::Call { func, args } if func == "count_or_zero" && args.is_empty())
            {
                output_count = Some(name.clone());
            } else {
                return Err(RelationalLowerError::UnsupportedExpression(
                    "count_or_zero() projection may contain only its parent key and zero-filled count".into(),
                ));
            }
        }
        let (Some(output_key), Some(output_count)) = (output_key, output_count) else {
            return Err(RelationalLowerError::UnsupportedExpression(
                "count_or_zero() requires parent-key and count_or_zero() projections".into(),
            ));
        };
        let right = if child_filters.is_empty() {
            right
        } else {
            dag.add_node(OperatorNode::Filter {
                input: right,
                predicate: combine_predicates(child_filters),
            })
        };
        let parent_count = dag.add_node(OperatorNode::ParentCount {
            left,
            right,
            left_key,
            right_key,
            output_key,
            output_count,
        });
        return lower_having(dag, program, owner, parent_count, query.having);
    }
    // 1. Resolve and bind input relations
    let mut current_op: OperatorId;
    let mut var_to_relation: BTreeMap<String, String> = BTreeMap::new();

    let first_binding = &query.from[0];
    let first_rel = resolve_binding_relation(&first_binding.relation, owner, all_relations)?;
    current_op = *dag
        .relation_outputs
        .get(&first_rel)
        .ok_or_else(|| RelationalLowerError::UnknownRelation(first_rel.clone()))?;
    current_op = dag.add_node(OperatorNode::Bind {
        input: current_op,
        alias: first_binding.var.clone(),
    });
    var_to_relation.insert(first_binding.var.clone(), first_rel);

    // 2. Joins
    let mut split_predicates = if let Some(w) = &query.where_clause {
        split_and_predicates(w)
    } else {
        Vec::new()
    };

    for binding in &query.from[1..] {
        let next_rel = resolve_binding_relation(&binding.relation, owner, all_relations)?;
        let next_op = *dag
            .relation_outputs
            .get(&next_rel)
            .ok_or_else(|| RelationalLowerError::UnknownRelation(next_rel.clone()))?;
        let next_op = dag.add_node(OperatorNode::Bind {
            input: next_op,
            alias: binding.var.clone(),
        });

        if query.cross_joins.contains(&binding.var) {
            current_op = dag.add_node(OperatorNode::EquiJoin {
                left: current_op,
                right: next_op,
                left_keys: Vec::new(),
                right_keys: Vec::new(),
            });
            var_to_relation.insert(binding.var.clone(), next_rel);
            continue;
        }

        // Find equijoin predicate matching current relation(s) and next relation
        let mut left_keys = Vec::new();
        let mut right_keys = Vec::new();
        let mut remaining_predicates = Vec::new();

        let mut join_bindings = var_to_relation.clone();
        join_bindings.insert(binding.var.clone(), next_rel.clone());

        for pred in split_predicates {
            if let Some((l_key, r_key)) =
                match_equijoin_predicate(&pred, &var_to_relation, &binding.var)
            {
                validate_equijoin_key_pair(
                    rel_name,
                    &l_key,
                    &r_key,
                    &join_bindings,
                    dag,
                    &schemas,
                    program,
                )?;
                left_keys.push(l_key);
                right_keys.push(r_key);
            } else {
                remaining_predicates.push(pred);
            }
        }

        if left_keys.is_empty() {
            return Err(RelationalLowerError::MissingEquiJoinPredicate {
                left: query.from[0].relation.clone(),
                right: next_rel,
            });
        }

        current_op = dag.add_node(OperatorNode::EquiJoin {
            left: current_op,
            right: next_op,
            left_keys,
            right_keys,
        });

        var_to_relation.insert(binding.var.clone(), next_rel);
        split_predicates = remaining_predicates;
    }

    if let Some(anti) = &query.exists {
        let next_rel = resolve_binding_relation(&anti.binding.relation, owner, all_relations)?;
        let next_op = *dag
            .relation_outputs
            .get(&next_rel)
            .ok_or_else(|| RelationalLowerError::UnknownRelation(next_rel.clone()))?;
        let right_op = dag.add_node(OperatorNode::Bind {
            input: next_op,
            alias: anti.binding.var.clone(),
        });
        let mut bindings = var_to_relation.clone();
        bindings.insert(anti.binding.var.clone(), next_rel.clone());
        let predicates = split_and_predicates(&anti.predicate);
        let mut left_keys = Vec::with_capacity(predicates.len());
        let mut right_keys = Vec::with_capacity(predicates.len());
        for predicate in predicates {
            let (left_key, right_key) =
                match_equijoin_predicate(&predicate, &bindings, &anti.binding.var).ok_or_else(
                    || {
                        RelationalLowerError::UnsupportedExpression(
                            "exists requires a conjunction of correlated equality predicates"
                                .into(),
                        )
                    },
                )?;
            validate_equijoin_key_pair(
                rel_name, &left_key, &right_key, &bindings, dag, &schemas, program,
            )?;
            left_keys.push(left_key);
            right_keys.push(right_key);
        }
        if left_keys.is_empty() {
            return Err(RelationalLowerError::UnsupportedExpression(
                "exists requires at least one correlated equality predicate".into(),
            ));
        }
        let absent = dag.add_node(OperatorNode::AntiJoin {
            left: current_op,
            right: right_op,
            left_keys: left_keys.clone(),
            right_keys,
        });
        current_op = if anti.negated {
            absent
        } else {
            // Filtering the left by the absence result preserves one left row
            // and its provenance regardless of the number of right witnesses.
            dag.add_node(OperatorNode::AntiJoin {
                left: current_op,
                right: absent,
                left_keys: left_keys.clone(),
                right_keys: left_keys,
            })
        };
    }

    // 3. Selection Filter for remaining predicates
    if !split_predicates.is_empty() {
        let combined_filter = combine_predicates(split_predicates);
        current_op = dag.add_node(OperatorNode::Filter {
            input: current_op,
            predicate: combined_filter,
        });
    }

    // 4. Compile aggregate projections explicitly. The downstream evaluator
    // never receives a raw count() call or a dangling pre-group row binding.
    let projections = match &query.select {
        Expr::AnonRecord(fields) if !fields.is_empty() => fields.clone(),
        Expr::AnonRecord(_) => {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "rel derived '{rel_name}' select clause must not be an empty record projection"
            )));
        }
        other => vec![("value".to_string(), other.clone())],
    };
    let mut projection_names = BTreeSet::new();
    for (name, _) in &projections {
        if !projection_names.insert(name) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "duplicate projection field '{name}'"
            )));
        }
    }
    let has_aggregate = expr_contains_aggregate(&query.select);
    if !query.group_by.is_empty() || has_aggregate {
        let mut grouped_projections = Vec::new();
        for (name, expression) in projections {
            let projection = match &expression {
                Expr::Call { func, args } if func == "count" && args.is_empty() => {
                    GroupProjection::Count
                }
                Expr::Call { func, args } if func == "count_if" && args.len() == 1 => {
                    let schemas = decision_field_schemas(dag, program);
                    let ty = expr_ty_for_aggregate(&args[0], &schemas[current_op.0], program);
                    if ty != Some(ast::Ty::Named("Bool".into())) {
                        return Err(RelationalLowerError::UnsupportedExpression(
                            "count_if() requires a Bool predicate".into(),
                        ));
                    }
                    GroupProjection::CountIf(args[0].clone())
                }
                Expr::Call { func, args } if func == "sum_if" && args.len() == 2 => {
                    let schemas = decision_field_schemas(dag, program);
                    let fields = &schemas[current_op.0];
                    let predicate = expr_ty_for_aggregate(&args[1], fields, program);
                    if predicate != Some(ast::Ty::Named("Bool".into())) {
                        return Err(RelationalLowerError::UnsupportedExpression(
                            "sum_if() requires a Bool predicate as its second argument".into(),
                        ));
                    }
                    let conditional = |name: &str| Expr::Call {
                        func: name.into(),
                        args: vec![args[1].clone(), args[0].clone()],
                    };
                    match expr_ty_for_aggregate(&args[0], fields, program) {
                        Some(ast::Ty::Named(name)) if name == "Int" => {
                            GroupProjection::SumInt(conditional(crate::world_expr::SUM_INT_IF))
                        }
                        Some(ast::Ty::Named(name)) if name == "Decimal" => {
                            GroupProjection::SumDecimal(conditional(
                                crate::world_expr::SUM_DECIMAL_IF,
                            ))
                        }
                        _ => {
                            return Err(RelationalLowerError::UnsupportedExpression(
                                "sum_if() requires an Int or Decimal value as its first argument"
                                    .into(),
                            ))
                        }
                    }
                }
                Expr::Call { func, args } if func == "sum" && args.len() == 1 => {
                    let ty = expr_ty_for_aggregate(
                        &args[0],
                        &decision_field_schemas(dag, program)[current_op.0],
                        program,
                    );
                    match ty.as_ref().and_then(|t| match t {
                        ast::Ty::Named(n) => Some(n.as_str()),
                        _ => None,
                    }) {
                        Some("Int") => GroupProjection::SumInt(args[0].clone()),
                        Some("Decimal") => GroupProjection::SumDecimal(args[0].clone()),
                        Some("F64") => {
                            return Err(RelationalLowerError::UnsupportedExpression(
                                "sum(F64) is refused; use exact Int or Decimal aggregation".into(),
                            ))
                        }
                        _ => {
                            return Err(RelationalLowerError::UnsupportedExpression(format!(
                                "sum() requires Int or Decimal input, got {ty:?}"
                            )))
                        }
                    }
                }
                Expr::Call { func, args } if func == "min" && args.len() == 1 => {
                    validate_extremum_type(&args[0], dag, current_op, program)?;
                    GroupProjection::Min(args[0].clone())
                }
                Expr::Call { func, args } if func == "max" && args.len() == 1 => {
                    validate_extremum_type(&args[0], dag, current_op, program)?;
                    GroupProjection::Max(args[0].clone())
                }
                Expr::Call { func, args } if func == "collect" => {
                    if args.is_empty() || args.len() > 3 {
                        return Err(RelationalLowerError::UnsupportedExpression(
                            "collect() takes 1 to 3 arguments: collect(expr, [order_by], [limit])"
                                .into(),
                        ));
                    }
                    let expr = args[0].clone();
                    let (order_by, limit) = if args.len() == 1 {
                        (None, 64)
                    } else if args.len() == 2 {
                        if let Expr::Num(s) = &args[1] {
                            let n = s.parse::<usize>().map_err(|_| {
                                RelationalLowerError::UnsupportedExpression(
                                    "collect() limit must be a positive integer literal".into(),
                                )
                            })?;
                            if n == 0 {
                                return Err(RelationalLowerError::UnsupportedExpression(
                                    "collect() limit must be positive".into(),
                                ));
                            }
                            (None, n)
                        } else {
                            (Some(args[1].clone()), 64)
                        }
                    } else {
                        let limit = match &args[2] {
                            Expr::Num(s) => {
                                let n = s.parse::<usize>().map_err(|_| {
                                    RelationalLowerError::UnsupportedExpression(
                                        "collect() limit must be a positive integer literal".into(),
                                    )
                                })?;
                                if n == 0 {
                                    return Err(RelationalLowerError::UnsupportedExpression(
                                        "collect() limit must be positive".into(),
                                    ));
                                }
                                if n > crate::input::MAX_COLLECTION_ELEMENTS {
                                    return Err(RelationalLowerError::UnsupportedExpression(format!(
                                        "collect() limit of {n} exceeds maximum supported cardinality limit of {}",
                                        crate::input::MAX_COLLECTION_ELEMENTS
                                    )));
                                }
                                n
                            }
                            _ => {
                                return Err(RelationalLowerError::UnsupportedExpression(
                                    "collect() limit must be a positive integer literal".into(),
                                ))
                            }
                        };
                        (Some(args[1].clone()), limit)
                    };

                    let elem_ty = expr_ty_for_aggregate(
                        &expr,
                        &decision_field_schemas(dag, program)[current_op.0],
                        program,
                    );
                    match elem_ty.as_ref() {
                        Some(ast::Ty::Named(n))
                            if matches!(n.as_str(), "Str" | "Int" | "Decimal" | "Bool") => {}
                        Some(ast::Ty::Named(_)) => {}
                        Some(ast::Ty::App(nominal, _)) if nominal != "List" => {}
                        _ => {
                            return Err(RelationalLowerError::UnsupportedExpression(format!(
                                "collect() element type must be Str, Int, Decimal, Bool or Nominal; got {elem_ty:?}"
                            )));
                        }
                    }
                    GroupProjection::Collect {
                        expr,
                        order_by,
                        limit,
                    }
                }
                Expr::CollectTake { collection, limit } => {
                    let (expr, order_by) = match collection.as_ref() {
                        Expr::Call { func, args }
                            if func == "collect" && (1..=2).contains(&args.len()) =>
                        {
                            (args[0].clone(), args.get(1).cloned())
                        }
                        _ => {
                            return Err(RelationalLowerError::UnsupportedExpression(
                                "take() must follow collect(expr[, order_by])".into(),
                            ));
                        }
                    };
                    let limit = match limit.as_ref() {
                        Expr::Num(s) => s.parse::<usize>().map_err(|_| {
                            RelationalLowerError::UnsupportedExpression(
                                "collect(...).take() limit must be a nonnegative integer literal"
                                    .into(),
                            )
                        })?,
                        _ => {
                            return Err(RelationalLowerError::UnsupportedExpression(
                                "collect(...).take() limit must be a nonnegative integer literal"
                                    .into(),
                            ));
                        }
                    };
                    if limit > crate::input::MAX_COLLECTION_ELEMENTS {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "collect(...).take() limit of {limit} exceeds maximum supported cardinality limit of {}",
                            crate::input::MAX_COLLECTION_ELEMENTS
                        )));
                    }

                    let elem_ty = expr_ty_for_aggregate(
                        &expr,
                        &decision_field_schemas(dag, program)[current_op.0],
                        program,
                    );
                    match elem_ty.as_ref() {
                        Some(ast::Ty::Named(n))
                            if matches!(n.as_str(), "Str" | "Int" | "Decimal" | "Bool") => {}
                        Some(ast::Ty::Named(_)) => {}
                        Some(ast::Ty::App(nominal, _)) if nominal != "List" => {}
                        _ => {
                            return Err(RelationalLowerError::UnsupportedExpression(format!(
                                "collect(...).take() element type must be Str, Int, Decimal, Bool or Nominal; got {elem_ty:?}"
                            )));
                        }
                    }
                    GroupProjection::CollectTake {
                        expr,
                        order_by,
                        limit,
                    }
                }
                _ => match query.group_by.iter().position(|key| key == &expression) {
                    Some(index) => GroupProjection::Key(index),
                    None => {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "grouped projection '{name}' must be a group key or supported aggregate"
                        )))
                    }
                },
            };
            grouped_projections.push((name, projection));
        }
        current_op = dag.add_node(OperatorNode::GroupedCount {
            input: current_op,
            group_keys: query.group_by.clone(),
            projections: grouped_projections,
        });
        current_op = lower_having(dag, program, owner, current_op, query.having)?;
    } else {
        if query.having.is_some() {
            return Err(RelationalLowerError::UnsupportedExpression(
                "having requires a grouped or aggregate projection".into(),
            ));
        }
        current_op = dag.add_node(OperatorNode::Project {
            input: current_op,
            projections,
        });
    }

    // 6. Distinct set semantics
    current_op = dag.add_node(OperatorNode::Distinct { input: current_op });

    Ok(current_op)
}

fn lower_having(
    dag: &mut RelationDag,
    program: &LinkedProgram,
    owner: &str,
    input: OperatorId,
    predicate: Option<Expr>,
) -> Result<OperatorId, RelationalLowerError> {
    let Some(predicate) = predicate else {
        return Ok(input);
    };
    let schema = &decision_field_schemas(dag, program)[input.0];
    crate::world_type::validate_string_ops(&predicate, schema, owner, program)
        .map_err(RelationalLowerError::UnsupportedExpression)?;
    if crate::world_type::infer(&predicate, schema, owner, program)
        != Some(ast::Ty::Named("Bool".into()))
    {
        return Err(RelationalLowerError::UnsupportedExpression(
            "having must return Bool using the grouped output fields".into(),
        ));
    }
    Ok(dag.add_node(OperatorNode::Filter { input, predicate }))
}

fn lower_optional_query(
    query: &ast::RelQuery,
    rel_name: &str,
    all_relations: &BTreeMap<String, RelationSource>,
    program: &LinkedProgram,
    dag: &mut RelationDag,
) -> Result<OperatorId, RelationalLowerError> {
    let (Some(optional), Some(otherwise)) = (&query.optional, &query.otherwise) else {
        return Err(RelationalLowerError::UnsupportedExpression(
            "optional join requires both an optional source and an 'otherwise' projection".into(),
        ));
    };
    if query.from.len() != 1
        || query.where_clause.is_some()
        || query.exists.is_some()
        || !query.group_by.is_empty()
    {
        return Err(RelationalLowerError::UnsupportedExpression(
            "optional joins currently require one left source and do not allow where, not exists, or group by".into(),
        ));
    }
    let owner = owner_module(rel_name);
    let left_binding = &query.from[0];
    let right_binding = &optional.binding;
    if left_binding.var == right_binding.var {
        return Err(RelationalLowerError::UnsupportedExpression(
            "optional join bindings must have distinct aliases".into(),
        ));
    }
    let left_rel = resolve_binding_relation(&left_binding.relation, owner, all_relations)?;
    let right_rel = resolve_binding_relation(&right_binding.relation, owner, all_relations)?;
    let left_input = *dag
        .relation_outputs
        .get(&left_rel)
        .ok_or_else(|| RelationalLowerError::UnknownRelation(left_rel.clone()))?;
    let right_input = *dag
        .relation_outputs
        .get(&right_rel)
        .ok_or_else(|| RelationalLowerError::UnknownRelation(right_rel.clone()))?;
    let left = dag.add_node(OperatorNode::Bind {
        input: left_input,
        alias: left_binding.var.clone(),
    });
    let right = dag.add_node(OperatorNode::Bind {
        input: right_input,
        alias: right_binding.var.clone(),
    });

    let mut matched = query.select.clone();
    let mut missing = otherwise.clone();
    let mut predicate = optional.predicate.clone();
    qualify_query_expr(&mut matched, owner, program)?;
    qualify_query_expr(&mut missing, owner, program)?;
    qualify_query_expr(&mut predicate, owner, program)?;
    let bindings = vec![left_binding.clone(), right_binding.clone()];
    let binding_types = query_binding_types(&bindings, owner, all_relations, dag, program)?;
    for expr in [&matched, &missing, &predicate] {
        crate::world_type::validate_string_ops(expr, &binding_types, owner, program)
            .map_err(RelationalLowerError::UnsupportedExpression)?;
    }
    let schemas = decision_field_schemas(dag, program);
    // Projection fields are checked below by the strict expression checker,
    // which understands pattern-local records and lexical alias shadowing.
    // The ordinary row-binding walk treats every `p.field` as a source alias.
    validate_binding_fields(
        &predicate,
        &bindings,
        owner,
        all_relations,
        dag,
        &schemas,
        program,
    )?;

    let predicates = split_and_predicates(&predicate);
    if predicates.is_empty() {
        return Err(RelationalLowerError::UnsupportedExpression(
            "optional join requires at least one indexed equality predicate".into(),
        ));
    }
    let relation_bindings = BTreeMap::from([
        (left_binding.var.clone(), left_rel.clone()),
        (right_binding.var.clone(), right_rel.clone()),
    ]);
    let mut left_keys = Vec::new();
    let mut right_keys = Vec::new();
    for pred in predicates {
        let (left_key, right_key) =
            match_equijoin_predicate(&pred, &relation_bindings, &right_binding.var).ok_or_else(
                || {
                    RelationalLowerError::UnsupportedExpression(
                        "optional join supports only equality predicates between the two bindings"
                            .into(),
                    )
                },
            )?;
        validate_equijoin_key_pair(
            rel_name,
            &left_key,
            &right_key,
            &relation_bindings,
            dag,
            &schemas,
            program,
        )?;
        for key in [&left_key, &right_key] {
            let relation = relation_bindings.get(&key.binding).ok_or_else(|| {
                RelationalLowerError::UnsupportedExpression(format!(
                    "optional join key has unknown binding '{}'",
                    key.binding
                ))
            })?;
            let relation_operator = dag
                .relation_outputs
                .get(relation)
                .ok_or_else(|| RelationalLowerError::UnknownRelation(relation.clone()))?;
            let key_schema = schemas
                .get(relation_operator.0)
                .ok_or_else(|| RelationalLowerError::UnknownRelation(relation.clone()))?;
            let field_chain: Vec<_> = key.field.split('.').collect();
            let key_ty = resolve_field_chain_type(
                &key.binding,
                relation,
                key_schema,
                &field_chain,
                program,
            )?;
            if type_contains_any(&key_ty) {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "optional join key '{}.{}' has an unresolved type",
                    key.binding, key.field
                )));
            }
        }
        left_keys.push(left_key);
        right_keys.push(right_key);
    }

    let matched_projection = record_projection(&matched, "matched")?;
    let missing_projection = record_projection(&missing, "otherwise")?;
    for (_, expr) in matched_projection {
        crate::world_type::validate_constructor_calls(expr, &binding_types, owner, program)
            .map_err(RelationalLowerError::UnsupportedExpression)?;
    }
    let matched_types =
        project_field_types(matched_projection, &binding_types, "matched", program)?;
    let left_types = query_binding_types(
        std::slice::from_ref(left_binding),
        owner,
        all_relations,
        dag,
        program,
    )?;
    let missing_types = project_field_types(missing_projection, &left_types, "otherwise", program)?;
    for (_, expr) in missing_projection {
        crate::world_type::validate_constructor_calls(expr, &left_types, owner, program)
            .map_err(RelationalLowerError::UnsupportedExpression)?;
    }
    if matched_types != missing_types {
        return Err(RelationalLowerError::UnsupportedExpression(
            "matched and otherwise projections must have identical field names and types".into(),
        ));
    }

    let matched_join = dag.add_node(OperatorNode::EquiJoin {
        left,
        right,
        left_keys: left_keys.clone(),
        right_keys: right_keys.clone(),
    });
    let matched_project = dag.add_node(OperatorNode::Project {
        input: matched_join,
        projections: matched_projection.clone(),
    });
    let missing_join = dag.add_node(OperatorNode::AntiJoin {
        left,
        right,
        left_keys,
        right_keys,
    });
    let missing_project = dag.add_node(OperatorNode::Project {
        input: missing_join,
        projections: missing_projection.clone(),
    });
    Ok(dag.add_node(OperatorNode::UnionDistinct {
        sources: vec![matched_project, missing_project],
    }))
}

fn record_projection<'a>(
    expr: &'a Expr,
    branch: &str,
) -> Result<&'a Vec<(String, Expr)>, RelationalLowerError> {
    match expr {
        Expr::AnonRecord(fields) if !fields.is_empty() => Ok(fields),
        _ => Err(RelationalLowerError::UnsupportedExpression(format!(
            "optional join {branch} projection must be a nonempty record"
        ))),
    }
}

fn project_field_types(
    projections: &[(String, Expr)],
    input: &BTreeMap<String, ast::Ty>,
    branch: &str,
    program: &LinkedProgram,
) -> Result<BTreeMap<String, ast::Ty>, RelationalLowerError> {
    let mut fields = BTreeMap::new();
    for (name, expr) in projections {
        if fields.contains_key(name) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "optional join {branch} projection repeats field '{name}'"
            )));
        }
        let ty = crate::world_type::infer(expr, input, "", program).ok_or_else(|| {
            RelationalLowerError::UnsupportedExpression(format!(
                "optional join {branch} projection field '{name}' has an unresolved type"
            ))
        })?;
        if type_contains_any(&ty) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "optional join {branch} projection field '{name}' has an unresolved type"
            )));
        }
        fields.insert(name.clone(), ty);
    }
    Ok(fields)
}

fn resolve_binding_relation(
    rel: &str,
    owner: &str,
    all_relations: &BTreeMap<String, RelationSource>,
) -> Result<String, RelationalLowerError> {
    let qualified = if rel.contains("::") {
        rel.to_string()
    } else {
        format!("{owner}::{rel}")
    };
    if all_relations.contains_key(&qualified) {
        return Ok(qualified);
    }
    Err(RelationalLowerError::UnknownRelation(qualified))
}

/// Resolve scalar helper names in their defining module. Builtins keep their
/// reserved spelling; lexical row variables never become global symbols.
fn qualify_query_expr(
    expr: &mut Expr,
    owner: &str,
    program: &LinkedProgram,
) -> Result<(), RelationalLowerError> {
    match expr {
        Expr::Call { func, args } => {
            let qualified = if let Some((module, name)) = func.rsplit_once("::") {
                crate::module_graph::QualifiedName::new(module, name)
            } else {
                crate::module_graph::QualifiedName::new(owner, &*func)
            };
            if program.functions.contains_key(&qualified) {
                *func = qualified.to_string();
            }
            for arg in args {
                qualify_query_expr(arg, owner, program)?;
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord(fields) => {
            for (_, value) in fields {
                qualify_query_expr(value, owner, program)?;
            }
        }
        Expr::Field(base, _)
        | Expr::Not(base)
        | Expr::Prove(base)
        | Expr::Why(base)
        | Expr::Audit(base) => qualify_query_expr(base, owner, program)?,
        Expr::CollectTake { collection, limit } => {
            qualify_query_expr(collection, owner, program)?;
            qualify_query_expr(limit, owner, program)?;
        }
        Expr::Bin { lhs, rhs, .. } => {
            qualify_query_expr(lhs, owner, program)?;
            qualify_query_expr(rhs, owner, program)?;
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            qualify_query_expr(scrutinee, owner, program)?;
            for arm in arms {
                qualify_query_expr(&mut arm.body, owner, program)?;
            }
        }
        Expr::Lambda { body, .. } => qualify_query_expr(body, owner, program)?,
        Expr::ListLit(items) => {
            for item in items {
                qualify_query_expr(item, owner, program)?;
            }
        }
        Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            for (_, source) in generators {
                qualify_query_expr(source, owner, program)?;
            }
            if let Some(predicate) = where_clause {
                qualify_query_expr(predicate, owner, program)?;
            }
            qualify_query_expr(yield_expr, owner, program)?;
        }
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Var(_) => {}
        Expr::Validate { arg, .. } => qualify_query_expr(arg, owner, program)?,
        Expr::Ascribe { expr, .. } => qualify_query_expr(expr, owner, program)?,
    }
    Ok(())
}

fn type_contains_any(ty: &ast::Ty) -> bool {
    match ty {
        ast::Ty::Named(name) => name == "Any",
        ast::Ty::Record(fields) => fields.iter().any(|f| type_contains_any(&f.ty)),
        ast::Ty::App(_, args) => args.iter().any(type_contains_any),
        ast::Ty::Graded(inner, _) => type_contains_any(inner),
        _ => false,
    }
}

fn check_type_compatibility(
    path: &str,
    expected: &ast::Ty,
    actual: &ast::Ty,
) -> Result<(), String> {
    match (expected, actual) {
        (ast::Ty::Record(exp_fields), ast::Ty::Record(act_fields)) => {
            let exp_map: BTreeMap<&str, &ast::Ty> = exp_fields
                .iter()
                .map(|f| (f.name.as_str(), &f.ty))
                .collect();
            let act_map: BTreeMap<&str, &ast::Ty> = act_fields
                .iter()
                .map(|f| (f.name.as_str(), &f.ty))
                .collect();
            for name in exp_map.keys() {
                if !act_map.contains_key(name) {
                    return Err(format!("missing nested field '{path}.{name}'"));
                }
            }
            for name in act_map.keys() {
                if !exp_map.contains_key(name) {
                    return Err(format!("unexpected nested field '{path}.{name}'"));
                }
            }
            for (name, exp_ty) in &exp_map {
                let act_ty = act_map[name];
                check_type_compatibility(&format!("{path}.{name}"), exp_ty, act_ty)?;
            }
            Ok(())
        }
        (ast::Ty::App(exp_name, exp_args), ast::Ty::App(act_name, act_args))
            if exp_name == act_name && exp_args.len() == act_args.len() =>
        {
            for (exp_arg, act_arg) in exp_args.iter().zip(act_args.iter()) {
                check_type_compatibility(path, exp_arg, act_arg)?;
            }
            Ok(())
        }
        _ if expected == actual => Ok(()),
        _ => Err(format!(
            "field '{path}' has type {actual:?}, expected {expected:?}"
        )),
    }
}

fn validate_union_source_schemas(
    rel_name: &str,
    sources: &[(String, OperatorId)],
    schemas: &[BTreeMap<String, ast::Ty>],
) -> Result<(), RelationalLowerError> {
    let (base_name, base_op) = &sources[0];
    let base_schema = &schemas[base_op.0];
    if base_schema.is_empty() || base_schema.values().any(type_contains_any) {
        return Err(RelationalLowerError::UnsupportedExpression(format!(
            "union '{rel_name}' source '{base_name}' does not have a fully resolved record schema"
        )));
    }
    for (src_name, src_op) in &sources[1..] {
        let src_schema = &schemas[src_op.0];
        if src_schema.is_empty() || src_schema.values().any(type_contains_any) {
            return Err(RelationalLowerError::UnsupportedExpression(format!(
                "union '{rel_name}' source '{src_name}' does not have a fully resolved record schema"
            )));
        }
        for field in base_schema.keys() {
            if !src_schema.contains_key(field) {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "union '{rel_name}' source '{src_name}' has incompatible schema with '{base_name}': missing field '{field}'"
                )));
            }
        }
        for field in src_schema.keys() {
            if !base_schema.contains_key(field) {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "union '{rel_name}' source '{src_name}' has incompatible schema with '{base_name}': unexpected field '{field}'"
                )));
            }
        }
        for (field, exp_ty) in base_schema {
            let act_ty = &src_schema[field];
            if let Err(detail) = check_type_compatibility(field, exp_ty, act_ty) {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "union '{rel_name}' source '{src_name}' has incompatible schema with '{base_name}': {detail}"
                )));
            }
        }
    }
    Ok(())
}

fn extract_binding_field_chain(expr: &Expr) -> Option<(&str, Vec<&str>)> {
    if let Expr::Field(base, field) = expr {
        if let Expr::Var(alias) = base.as_ref() {
            return Some((alias.as_str(), vec![field.as_str()]));
        }
        if let Some((alias, mut chain)) = extract_binding_field_chain(base) {
            chain.push(field.as_str());
            return Some((alias, chain));
        }
    }
    None
}

fn collect_pattern_vars(pattern: &ast::Pattern, out: &mut BTreeSet<String>) {
    match pattern {
        ast::Pattern::Var(name) => {
            out.insert(name.clone());
        }
        ast::Pattern::Ctor { args, .. } => {
            for arg in args {
                collect_pattern_vars(arg, out);
            }
        }
        ast::Pattern::Wildcard => {}
    }
}

pub(crate) fn resolve_field_chain_type(
    alias: &str,
    relation: &str,
    rel_schema: &BTreeMap<String, ast::Ty>,
    chain: &[&str],
    program: &LinkedProgram,
) -> Result<ast::Ty, RelationalLowerError> {
    let first = chain[0];
    let mut current_ty = rel_schema.get(first).cloned().ok_or_else(|| {
        RelationalLowerError::UnsupportedExpression(format!(
            "unknown field '{alias}.{first}' on relation '{relation}'"
        ))
    })?;
    let mut current_module = owner_module(relation);
    for (idx, seg) in chain.iter().enumerate().skip(1) {
        let path = format!("{alias}.{}", chain[..=idx].join("."));
        match &current_ty {
            ast::Ty::Record(fields) => {
                let field_decl = fields.iter().find(|f| f.name == *seg).ok_or_else(|| {
                    RelationalLowerError::UnsupportedExpression(format!(
                        "unknown field '{path}' on relation '{relation}'"
                    ))
                })?;
                current_ty = crate::world_type::qualify_ty(&field_decl.ty, current_module, program);
            }
            ast::Ty::Named(name) => {
                match crate::world_type::lookup_config(name, current_module, program) {
                    Some((cfg_module, cfg)) => match &cfg.body {
                        ast::ConfigBody::Record(fields) => {
                            let field_decl =
                                fields.iter().find(|f| f.name == *seg).ok_or_else(|| {
                                    RelationalLowerError::UnsupportedExpression(format!(
                                        "unknown field '{path}' on record '{name}'"
                                    ))
                                })?;
                            current_module = cfg_module;
                            current_ty = crate::world_type::qualify_ty(
                                &field_decl.ty,
                                current_module,
                                program,
                            );
                        }
                        ast::ConfigBody::Sum(_) => {
                            return Err(RelationalLowerError::UnsupportedExpression(format!(
                                "cannot project field '{path}' through sum/variant type '{name}' without pattern matching"
                            )));
                        }
                    },
                    None => {
                        return Err(RelationalLowerError::UnsupportedExpression(format!(
                            "cannot project field '{path}' from non-record type '{name}'"
                        )));
                    }
                }
            }
            other => {
                return Err(RelationalLowerError::UnsupportedExpression(format!(
                    "cannot project field '{path}' from non-record type {other:?}"
                )));
            }
        }
    }
    Ok(current_ty)
}

fn query_binding_types(
    bindings: &[ast::RelBinding],
    owner: &str,
    relations: &BTreeMap<String, RelationSource>,
    dag: &RelationDag,
    program: &LinkedProgram,
) -> Result<BTreeMap<String, ast::Ty>, RelationalLowerError> {
    let mut fields = BTreeMap::new();
    let mut unqualified = BTreeMap::<String, Option<ast::Ty>>::new();
    for binding in bindings {
        let relation = resolve_binding_relation(&binding.relation, owner, relations)?;
        let op = dag
            .relation_outputs
            .get(&relation)
            .ok_or_else(|| RelationalLowerError::UnknownRelation(relation.clone()))?;
        let schemas = decision_field_schemas(dag, program);
        let schema = &schemas[op.0];
        let owner = owner_module(&relation);
        let mut record_fields = Vec::new();
        for (field, ty) in schema {
            let ty = crate::world_type::qualify_ty(ty, owner, program);
            fields.insert(format!("{}.{}", binding.var, field), ty.clone());
            record_fields.push(ast::FieldDecl {
                name: field.clone(),
                ty: ty.clone(),
            });
            unqualified
                .entry(field.clone())
                .and_modify(|existing| *existing = None)
                .or_insert(Some(ty));
        }
        fields.insert(binding.var.clone(), ast::Ty::Record(record_fields));
    }
    fields.extend(
        unqualified
            .into_iter()
            .filter_map(|(name, ty)| ty.map(|ty| (name, ty))),
    );
    Ok(fields)
}

fn validate_binding_fields(
    expr: &Expr,
    bindings: &[ast::RelBinding],
    owner: &str,
    relations: &BTreeMap<String, RelationSource>,
    dag: &RelationDag,
    schemas: &[BTreeMap<String, ast::Ty>],
    program: &LinkedProgram,
) -> Result<(), RelationalLowerError> {
    if let Some((alias, chain)) = extract_binding_field_chain(expr) {
        let binding = bindings
            .iter()
            .find(|binding| binding.var == alias)
            .ok_or_else(|| {
                RelationalLowerError::UnsupportedExpression(format!(
                    "unknown query binding '{alias}'"
                ))
            })?;
        let relation = resolve_binding_relation(&binding.relation, owner, relations)?;
        let op = *dag
            .relation_outputs
            .get(&relation)
            .ok_or_else(|| RelationalLowerError::UnknownRelation(relation.clone()))?;
        resolve_field_chain_type(alias, &relation, &schemas[op.0], &chain, program)?;
        return Ok(());
    }
    match expr {
        Expr::Call { args, .. } | Expr::ListLit(args) => {
            for arg in args {
                validate_binding_fields(arg, bindings, owner, relations, dag, schemas, program)?;
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord(fields) => {
            for (_, value) in fields {
                validate_binding_fields(value, bindings, owner, relations, dag, schemas, program)?;
            }
        }
        Expr::Field(base, _)
        | Expr::Not(base)
        | Expr::Prove(base)
        | Expr::Why(base)
        | Expr::Audit(base) => {
            validate_binding_fields(base, bindings, owner, relations, dag, schemas, program)?;
        }
        Expr::CollectTake { collection, limit } => {
            validate_binding_fields(
                collection, bindings, owner, relations, dag, schemas, program,
            )?;
            validate_binding_fields(limit, bindings, owner, relations, dag, schemas, program)?;
        }
        Expr::Bin { lhs, rhs, .. } => {
            validate_binding_fields(lhs, bindings, owner, relations, dag, schemas, program)?;
            validate_binding_fields(rhs, bindings, owner, relations, dag, schemas, program)?;
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            validate_binding_fields(scrutinee, bindings, owner, relations, dag, schemas, program)?;
            for arm in arms {
                let mut pat_vars = BTreeSet::new();
                collect_pattern_vars(&arm.pattern, &mut pat_vars);
                let arm_bindings: Vec<ast::RelBinding> = bindings
                    .iter()
                    .filter(|b| !pat_vars.contains(&b.var))
                    .cloned()
                    .collect();
                validate_binding_fields(
                    &arm.body,
                    &arm_bindings,
                    owner,
                    relations,
                    dag,
                    schemas,
                    program,
                )?;
            }
        }
        // Complex lexical binders are validated by scalar lowering, which knows
        // their local scope. The DAG does not reinterpret those binders.
        _ => {}
    }
    Ok(())
}

fn split_and_predicates(expr: &Expr) -> Vec<Expr> {
    let mut preds = Vec::new();
    match expr {
        Expr::Bin {
            op: BinOp::And | BinOp::AndAnd,
            lhs,
            rhs,
        } => {
            preds.extend(split_and_predicates(lhs));
            preds.extend(split_and_predicates(rhs));
        }
        other => preds.push(other.clone()),
    }
    preds
}

fn combine_predicates(mut preds: Vec<Expr>) -> Expr {
    let mut out = preds.pop().expect("nonempty predicates");
    while let Some(prev) = preds.pop() {
        out = Expr::Bin {
            op: BinOp::AndAnd,
            lhs: Box::new(prev),
            rhs: Box::new(out),
        };
    }
    out
}

fn validate_equijoin_key_pair(
    rel_name: &str,
    l_key: &FieldRef,
    r_key: &FieldRef,
    var_to_rel: &BTreeMap<String, String>,
    dag: &RelationDag,
    schemas: &[BTreeMap<String, ast::Ty>],
    program: &LinkedProgram,
) -> Result<(), RelationalLowerError> {
    let l_rel = var_to_rel.get(&l_key.binding).ok_or_else(|| {
        RelationalLowerError::UnsupportedExpression(format!(
            "unknown join binding '{}'",
            l_key.binding
        ))
    })?;
    let r_rel = var_to_rel.get(&r_key.binding).ok_or_else(|| {
        RelationalLowerError::UnsupportedExpression(format!(
            "unknown join binding '{}'",
            r_key.binding
        ))
    })?;
    let l_op = *dag
        .relation_outputs
        .get(l_rel)
        .ok_or_else(|| RelationalLowerError::UnknownRelation(l_rel.clone()))?;
    let r_op = *dag
        .relation_outputs
        .get(r_rel)
        .ok_or_else(|| RelationalLowerError::UnknownRelation(r_rel.clone()))?;
    let l_chain: Vec<&str> = l_key.field.split('.').collect();
    let r_chain: Vec<&str> = r_key.field.split('.').collect();
    let l_ty =
        resolve_field_chain_type(&l_key.binding, l_rel, &schemas[l_op.0], &l_chain, program)?;
    let r_ty =
        resolve_field_chain_type(&r_key.binding, r_rel, &schemas[r_op.0], &r_chain, program)?;
    check_type_compatibility(
        &format!(
            "{}.{} == {}.{}",
            l_key.binding, l_key.field, r_key.binding, r_key.field
        ),
        &l_ty,
        &r_ty,
    )
    .map_err(|reason| {
        RelationalLowerError::UnsupportedExpression(format!(
            "join in '{rel_name}' between '{l_rel}' and '{r_rel}': {reason}"
        ))
    })
}

fn match_equijoin_predicate(
    expr: &Expr,
    var_to_rel: &BTreeMap<String, String>,
    right_var: &str,
) -> Option<(FieldRef, FieldRef)> {
    if let Expr::Bin {
        op: BinOp::Eq,
        lhs,
        rhs,
    } = expr
    {
        if let (Some((l_var, l_chain)), Some((r_var, r_chain))) = (
            extract_binding_field_chain(lhs),
            extract_binding_field_chain(rhs),
        ) {
            if r_var == right_var && l_var != right_var && var_to_rel.contains_key(l_var) {
                return Some((
                    FieldRef {
                        binding: l_var.to_string(),
                        field: l_chain.join("."),
                    },
                    FieldRef {
                        binding: r_var.to_string(),
                        field: r_chain.join("."),
                    },
                ));
            } else if l_var == right_var && r_var != right_var && var_to_rel.contains_key(r_var) {
                return Some((
                    FieldRef {
                        binding: r_var.to_string(),
                        field: r_chain.join("."),
                    },
                    FieldRef {
                        binding: l_var.to_string(),
                        field: l_chain.join("."),
                    },
                ));
            }
        }
    }
    None
}

fn expr_contains_aggregate(expr: &Expr) -> bool {
    match expr {
        Expr::CollectTake { .. } => true,
        Expr::Call { func, .. }
            if [
                "count", "count_if", "sum", "sum_if", "min", "max", "collect",
            ]
            .contains(&func.as_str()) =>
        {
            true
        }
        Expr::AnonRecord(fields) => fields.iter().any(|(_, e)| expr_contains_aggregate(e)),
        Expr::Field(base, _) => expr_contains_aggregate(base),
        Expr::Bin { lhs, rhs, .. } => expr_contains_aggregate(lhs) || expr_contains_aggregate(rhs),
        _ => false,
    }
}

fn validate_extremum_type(
    expr: &Expr,
    dag: &RelationDag,
    input: OperatorId,
    program: &LinkedProgram,
) -> Result<(), RelationalLowerError> {
    let ty = decision_field_schemas(dag, program)
        .get(input.0)
        .and_then(|fields| expr_ty_for_aggregate(expr, fields, program));
    if matches!(ty, Some(ast::Ty::Named(ref n)) if ["Int", "Decimal", "Str"].contains(&n.as_str()))
    {
        Ok(())
    } else {
        Err(RelationalLowerError::UnsupportedExpression(format!(
            "min/max require Int, Decimal, or Str input, got {ty:?}"
        )))
    }
}

fn expr_ty_for_aggregate(
    expr: &Expr,
    fields: &BTreeMap<String, ast::Ty>,
    program: &LinkedProgram,
) -> Option<ast::Ty> {
    crate::world_type::infer(expr, fields, "", program)
}

fn expr_contains_count_or_zero(expr: &Expr) -> bool {
    match expr {
        Expr::Call { func, args } if func == "count_or_zero" && args.is_empty() => true,
        Expr::AnonRecord(fields) => fields
            .iter()
            .any(|(_, expr)| expr_contains_count_or_zero(expr)),
        _ => false,
    }
}
