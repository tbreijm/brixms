//! Static Boolean operand checks, independent of lazy value evaluation.
//!
//! This is shape analysis, not execution: arithmetic faults and branch choices
//! are never computed. Unannotated helpers are checked with abstract parameters
//! and again with their caller's argument shapes. Shared shapes avoid expanding
//! records when a helper duplicates an argument. Work and recursion are bounded
//! separately from the evaluator, including visits through shared shapes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::plan::{
    FiniteDecisionContract, FiniteDecisionLowerError as Error, FiniteDecisionPlan, MAX_EXPR_DEPTH,
};
use crate::l3_v2::{
    ArithOpV2, FoldOpV2, L3ExprV2 as Expr, L3PatternV2, L3SchemaBody, L3ValueType, NumericBuiltinV2,
};
use brix_syntax::ast;

const MAX_ANALYSIS_WORK: usize = 100_000;

type Shape = Arc<Type>;
type Env = BTreeMap<String, Shape>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ShapeKey {
    Unknown,
    Known(L3ValueType),
    Record(Vec<(String, ShapeKey)>),
    Sum {
        nominal: String,
        variant: String,
        args: Vec<ShapeKey>,
    },
    Either(Vec<ShapeKey>),
    List(Box<ShapeKey>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct HelperCallKey {
    function: String,
    args: Vec<ShapeKey>,
}

enum Type {
    // An unannotated parameter in a declaration, or an expression that cannot
    // produce a value (for example, a missing field). Runtime faults still apply.
    Unknown,
    Known(L3ValueType),
    Record(BTreeMap<String, Shape>),
    Sum {
        nominal: String,
        variant: String,
        args: Vec<Shape>,
    },
    Either(Vec<Shape>),
    /// A list's element shape (ADR-0037, ADR-0040). Kept distinct from
    /// `Known(L3ValueType::List)` — which carries no element shape at all —
    /// so a fold/filter/map/comprehension binder is checked against the
    /// shape its own source expression actually produced wherever that is
    /// known, and only falls back to `Unknown` when it is not (for example,
    /// a bare reference to a declared `List<T>` input, whose runtime type
    /// category is the same flat marker regardless of `T`).
    List(Shape),
}

impl Type {
    fn take_children(&mut self, out: &mut Vec<Shape>) {
        match self {
            Self::Record(fields) => out.extend(std::mem::take(fields).into_values()),
            Self::Sum { args, .. } | Self::Either(args) => out.append(args),
            Self::List(elem) => out.push(std::mem::replace(elem, unknown())),
            Self::Unknown | Self::Known(_) => {}
        }
    }
}

impl Drop for Type {
    fn drop(&mut self) {
        // A sequence of shallow lets can build deeply linked abstract records
        // without deep expression recursion. Releasing those shapes must not
        // turn either success or a resource refusal into a stack overflow.
        let mut pending = Vec::new();
        self.take_children(&mut pending);
        while let Some(shape) = pending.pop() {
            if let Ok(mut ty) = Arc::try_unwrap(shape) {
                ty.take_children(&mut pending);
            }
        }
    }
}

fn known(ty: L3ValueType) -> Shape {
    Arc::new(Type::Known(ty))
}

fn unknown() -> Shape {
    Arc::new(Type::Unknown)
}

fn may_be_str(shape: &Type) -> bool {
    match shape {
        // Unknown is deliberately deferred until a helper is reached with a
        // concrete call-site shape. Treating it as possibly Str here makes a
        // dead untyped helper such as `fn unused(x) = x + "!"` fail admission.
        Type::Unknown => false,
        Type::Known(L3ValueType::Str) => true,
        Type::Either(options) => options.iter().any(|option| may_be_str(option)),
        Type::Record(_) | Type::Sum { .. } | Type::List(_) | Type::Known(_) => false,
    }
}

/// Whether any value this shape can take is a native Date.
fn may_be_date(shape: &Type) -> bool {
    match shape {
        Type::Known(L3ValueType::Date) => true,
        Type::Either(options) => options.iter().any(|option| may_be_date(option)),
        _ => false,
    }
}

fn definitely_may_be_str(shape: &Type) -> bool {
    match shape {
        Type::Known(L3ValueType::Str) => true,
        Type::Either(options) => options.iter().any(|option| definitely_may_be_str(option)),
        _ => false,
    }
}

fn type_name(t: &Type) -> String {
    match t {
        Type::Known(ty) => ty.to_string(),
        Type::Record(_) => "record".to_string(),
        Type::Sum { nominal, .. } => nominal.clone(),
        Type::List(elem) => format!("List<{}>", type_name(elem)),
        Type::Either(options) => {
            if let Some(first) = options.first() {
                let name = type_name(first);
                if options.iter().all(|o| type_name(o) == name) {
                    return name;
                }
            }
            "either".to_string()
        }
        Type::Unknown => "unknown".to_string(),
    }
}

fn shapes_compatible(actual: &Type, expected: &Type) -> bool {
    match (actual, expected) {
        (Type::Unknown, _) | (_, Type::Unknown) => true,
        (Type::Either(options), exp) => options.iter().all(|opt| shapes_compatible(opt, exp)),
        (Type::Known(a), Type::Known(b)) => match (a, b) {
            (L3ValueType::Sum(n1), L3ValueType::Sum(n2)) => crate::l3_v2::nominal_matches(n1, n2),
            (L3ValueType::Record(n1), L3ValueType::Record(n2)) => {
                crate::l3_v2::nominal_matches(n1, n2)
            }
            _ => a == b,
        },
        (Type::Sum { nominal: n1, .. }, Type::Sum { nominal: n2, .. }) => {
            crate::l3_v2::nominal_matches(n1, n2)
        }
        (Type::Record(..), Type::Record(..)) => true,
        (Type::Known(L3ValueType::Sum(n1)), Type::Sum { nominal: n2, .. }) => {
            crate::l3_v2::nominal_matches(n1, n2)
        }
        (Type::Sum { nominal: n1, .. }, Type::Known(L3ValueType::Sum(n2))) => {
            crate::l3_v2::nominal_matches(n1, n2)
        }
        (Type::Known(L3ValueType::Record(_)), Type::Record(..)) => true,
        (Type::Record(..), Type::Known(L3ValueType::Record(_))) => true,
        _ => false,
    }
}

struct Checker<'a> {
    plan: &'a FiniteDecisionPlan,
    configs: BTreeMap<&'a str, &'a ast::ConfigBody>,
    config_decls: BTreeMap<&'a str, &'a ast::ConfigDecl>,
    remaining: usize,
    /// Helper function/argument-shape pairs currently being expanded on this
    /// path. A repeated equal-shape recursive call resolves from its declared
    /// return contract (or Unknown); a call that changes argument shape is
    /// analyzed separately, subject to the ordinary depth/work bounds.
    active: BTreeSet<HelperCallKey>,
}

impl Checker<'_> {
    fn charge(&mut self, depth: usize) -> Result<(), Error> {
        if depth > MAX_EXPR_DEPTH || self.remaining == 0 {
            return Err(Error::BooleanTypeAnalysisLimit);
        }
        self.remaining -= 1;
        Ok(())
    }

    /// Build an exact, bounded recursion key from the argument shapes. Equal
    /// function/shape cycles stop at Unknown; a recursive call that changes
    /// Int to Str is analyzed as a distinct state and can expose an excluded
    /// string operation.
    fn shape_key(&mut self, shape: &Shape, depth: usize) -> Result<ShapeKey, Error> {
        self.charge(depth)?;
        Ok(match shape.as_ref() {
            Type::Unknown => ShapeKey::Unknown,
            Type::Known(ty) => ShapeKey::Known(ty.clone()),
            Type::Record(fields) => {
                let mut keyed = Vec::with_capacity(fields.len());
                for (name, child) in fields {
                    keyed.push((name.clone(), self.shape_key(child, depth + 1)?));
                }
                ShapeKey::Record(keyed)
            }
            Type::Sum {
                nominal,
                variant,
                args,
            } => {
                let mut keyed = Vec::with_capacity(args.len());
                for child in args {
                    keyed.push(self.shape_key(child, depth + 1)?);
                }
                ShapeKey::Sum {
                    nominal: nominal.clone(),
                    variant: variant.clone(),
                    args: keyed,
                }
            }
            Type::Either(options) => {
                let mut keyed = Vec::with_capacity(options.len());
                for child in options {
                    keyed.push(self.shape_key(child, depth + 1)?);
                }
                ShapeKey::Either(keyed)
            }
            Type::List(element) => ShapeKey::List(Box::new(self.shape_key(element, depth + 1)?)),
        })
    }

    fn declared_shape(&self, ty: &ast::Ty) -> Shape {
        match ty {
            ast::Ty::Named(name) => match name.as_str() {
                "Int" => known(L3ValueType::Int),
                "Bool" => known(L3ValueType::Bool),
                "Str" => known(L3ValueType::Str),
                "F64" => known(L3ValueType::F64),
                "Decimal" => known(L3ValueType::Decimal),
                "Date" if !self.plan.schemas.contains_key("Date") => known(L3ValueType::Date),
                _ => {
                    if let Some(schema) = self.plan.schemas.get(name) {
                        match &schema.body {
                            crate::l3_v2::L3SchemaBody::Record(_) => {
                                known(L3ValueType::Record(name.clone()))
                            }
                            crate::l3_v2::L3SchemaBody::Sum(_) => {
                                known(L3ValueType::Sum(name.clone()))
                            }
                        }
                    } else {
                        match self.configs.get(name.as_str()) {
                            Some(ast::ConfigBody::Record(_)) => {
                                known(L3ValueType::Record(name.clone()))
                            }
                            Some(ast::ConfigBody::Sum(_)) => known(L3ValueType::Sum(name.clone())),
                            None => unknown(),
                        }
                    }
                }
            },
            ast::Ty::App(name, args) if name == "List" && args.len() == 1 => {
                Arc::new(Type::List(self.declared_shape(&args[0])))
            }
            ast::Ty::App(name, args) => {
                let mut resolved_args = Vec::new();
                for a in args {
                    let s = self.declared_shape(a);
                    resolved_args.push(type_name(&s));
                }
                let full = format!("{}<{}>", name, resolved_args.join(", "));
                if let Some(schema) = self.plan.schemas.get(&full) {
                    match &schema.body {
                        crate::l3_v2::L3SchemaBody::Record(_) => known(L3ValueType::Record(full)),
                        crate::l3_v2::L3SchemaBody::Sum(_) => known(L3ValueType::Sum(full)),
                    }
                } else {
                    known(L3ValueType::Sum(full))
                }
            }
            _ => unknown(),
        }
    }

    /// The shape of a resolved schema leaf (an instantiated generic's payload).
    fn schema_shape(&self, ty: &crate::l3_v2::L3SchemaType) -> Shape {
        use crate::l3_v2::L3SchemaType as S;
        match ty {
            S::Int => known(L3ValueType::Int),
            S::Bool => known(L3ValueType::Bool),
            S::Str => known(L3ValueType::Str),
            S::F64 => known(L3ValueType::F64),
            S::Decimal => known(L3ValueType::Decimal),
            S::Date => known(L3ValueType::Date),
            S::List(element) => Arc::new(Type::List(self.schema_shape(element))),
            S::Named(name) => self.declared_shape(&ast::Ty::Named(name.clone())),
        }
    }

    fn declared_payload(&self, nominal: Option<&str>, variant: &str, index: usize) -> Shape {
        // An instantiated generic (`Box<Date>`) carries its resolved payload
        // sorts in the plan's schema table.
        if let Some(L3SchemaBody::Sum(variants)) = nominal
            .and_then(|nominal| self.plan.schemas.get(nominal))
            .map(|schema| &schema.body)
        {
            return variants
                .iter()
                .find(|(name, _)| name == variant)
                .and_then(|(_, args)| args.get(index))
                .map(|ty| self.schema_shape(ty))
                .unwrap_or_else(unknown);
        }
        self.config_decls
            .iter()
            .filter(|(name, _)| nominal.is_none_or(|nominal| nominal == **name))
            .find_map(|(_, decl)| match &decl.body {
                ast::ConfigBody::Sum(variants) => variants
                    .iter()
                    .find(|v| v.name == variant)
                    .and_then(|v| v.params.get(index))
                    .map(|ty| match ty {
                        // A bound type parameter (even one named `Date`)
                        // is not a declared sort.
                        ast::Ty::Named(name) if decl.params.contains(name) => unknown(),
                        _ => self.declared_shape(ty),
                    }),
                _ => None,
            })
            .unwrap_or_else(unknown)
    }

    fn require_bool(
        &mut self,
        shape: &Shape,
        operator: &'static str,
        depth: usize,
    ) -> Result<(), Error> {
        self.charge(depth)?;
        let found = match shape.as_ref() {
            Type::Unknown | Type::Known(L3ValueType::Bool) => return Ok(()),
            Type::Either(options) => {
                for option in options {
                    self.require_bool(option, operator, depth + 1)?;
                }
                return Ok(());
            }
            Type::Known(ty) => ty.to_string(),
            Type::Record(_) => "record".to_string(),
            Type::Sum { .. } => "sum".to_string(),
            Type::List(_) => "list".to_string(),
        };
        Err(Error::BooleanOperandType { operator, found })
    }

    fn require_scalar(
        &mut self,
        shape: &Shape,
        operation: &'static str,
        expected: &L3ValueType,
        depth: usize,
    ) -> Result<(), Error> {
        self.charge(depth)?;
        let found = match shape.as_ref() {
            Type::Unknown => return Ok(()),
            Type::Known(ty) if ty == expected => return Ok(()),
            Type::Either(options) => {
                for option in options {
                    self.require_scalar(option, operation, expected, depth + 1)?;
                }
                return Ok(());
            }
            Type::Known(ty) => ty.to_string(),
            Type::Record(_) => "record".into(),
            Type::Sum { .. } => "sum".into(),
            Type::List(_) => "list".into(),
        };
        Err(Error::NumericOperandType {
            operation,
            expected: expected.to_string(),
            found,
        })
    }

    /// The list-form counterpart of [`Self::require_bool`] (ADR-0040,
    /// following the precedent ADR-0034 set for `&&`/`||`/`!`): a `filter`/
    /// `where`/`count`/`all`/`any` condition must be `Bool`, and a `sum`/
    /// `min`/`max` body must be `Int`. Distinct from `require_bool` so the
    /// diagnostic names the list form rather than a logical operator.
    fn require_list_body(
        &mut self,
        shape: &Shape,
        form: &'static str,
        expected: L3ValueType,
        depth: usize,
    ) -> Result<(), Error> {
        self.charge(depth)?;
        let found = match shape.as_ref() {
            Type::Unknown => return Ok(()),
            Type::Known(ty) if *ty == expected => return Ok(()),
            Type::Either(options) => {
                for option in options {
                    self.require_list_body(option, form, expected.clone(), depth + 1)?;
                }
                return Ok(());
            }
            Type::Known(ty) => ty.to_string(),
            Type::Record(_) => "record".to_string(),
            Type::Sum { .. } => "sum".to_string(),
            Type::List(_) => "list".to_string(),
        };
        Err(Error::ListBodyType {
            form,
            expected: match expected {
                L3ValueType::Bool => "Bool",
                L3ValueType::Int => "Int",
                _ => "a scalar",
            },
            found,
        })
    }

    fn contract_shape(&self, contract: &FiniteDecisionContract) -> Shape {
        contract
            .schema_ty
            .as_ref()
            .map(|ty| self.schema_shape(ty))
            .unwrap_or_else(|| known(contract.ty.clone()))
    }

    /// Keep the element type of every statically known list alternative.
    fn list_element(&mut self, shape: &Shape, depth: usize) -> Result<Shape, Error> {
        Ok(match shape.as_ref() {
            Type::List(elem) => elem.clone(),
            Type::Either(options) => {
                self.charge(depth)?;
                let elements = options
                    .iter()
                    .map(|option| self.list_element(option, depth + 1))
                    .collect::<Result<_, _>>()?;
                Arc::new(Type::Either(elements))
            }
            _ => unknown(),
        })
    }

    fn field(&mut self, base: &Shape, field: &str, depth: usize) -> Result<Shape, Error> {
        self.charge(depth)?;
        Ok(match base.as_ref() {
            Type::Record(fields) => fields.get(field).cloned().unwrap_or_else(unknown),
            Type::Known(L3ValueType::Record(name)) if self.plan.schemas.contains_key(name) => {
                match &self.plan.schemas[name].body {
                    L3SchemaBody::Record(fields) => fields
                        .get(field)
                        .map(|ty| self.schema_shape(ty))
                        .unwrap_or_else(unknown),
                    _ => unknown(),
                }
            }
            Type::Known(L3ValueType::Record(name)) => match self.configs.get(name.as_str()) {
                Some(ast::ConfigBody::Record(fields)) => fields
                    .iter()
                    .find(|f| f.name == field)
                    .map(|f| self.declared_shape(&f.ty))
                    .unwrap_or_else(unknown),
                _ => unknown(),
            },
            Type::Either(options) => Arc::new(Type::Either(
                options
                    .iter()
                    .map(|option| self.field(option, field, depth + 1))
                    .collect::<Result<_, _>>()?,
            )),
            _ => unknown(),
        })
    }

    fn payload(
        &mut self,
        base: &Shape,
        variant: &str,
        index: usize,
        depth: usize,
    ) -> Result<Shape, Error> {
        self.charge(depth)?;
        Ok(match base.as_ref() {
            Type::Sum {
                variant: name,
                args,
                ..
            } if name == variant => args.get(index).cloned().unwrap_or_else(unknown),
            Type::Sum { nominal, .. } | Type::Known(L3ValueType::Sum(nominal)) => {
                self.declared_payload(Some(nominal), variant, index)
            }
            Type::Either(options) => Arc::new(Type::Either(
                options
                    .iter()
                    .map(|option| self.payload(option, variant, index, depth + 1))
                    .collect::<Result<_, _>>()?,
            )),
            _ => self.declared_payload(None, variant, index),
        })
    }

    fn expr(&mut self, expr: &Expr, env: &Env, depth: usize) -> Result<Shape, Error> {
        self.charge(depth)?;
        let next = depth + 1;
        Ok(match expr {
            Expr::Int(_) => known(L3ValueType::Int),
            Expr::Bool(_) => known(L3ValueType::Bool),
            Expr::Str(_) => known(L3ValueType::Str),
            Expr::Date(_) => known(L3ValueType::Date),
            Expr::LetRef(name) | Expr::RuleFact(name) => {
                env.get(name).cloned().unwrap_or_else(unknown)
            }
            Expr::NullaryVariant {
                nominal_sum,
                variant,
            } => Arc::new(Type::Sum {
                nominal: nominal_sum.clone(),
                variant: variant.clone(),
                args: vec![],
            }),
            Expr::Ctor {
                nominal_sum,
                variant,
                args,
            } => {
                let args = args
                    .iter()
                    .map(|arg| self.expr(arg, env, next))
                    .collect::<Result<_, _>>()?;
                Arc::new(Type::Sum {
                    nominal: nominal_sum.clone(),
                    variant: variant.clone(),
                    args,
                })
            }
            Expr::Record { fields, .. } => {
                let fields = fields
                    .iter()
                    .map(|(name, value)| Ok((name.clone(), self.expr(value, env, next)?)))
                    .collect::<Result<_, Error>>()?;
                Arc::new(Type::Record(fields))
            }
            Expr::Field(base, field) => {
                let base = self.expr(base, env, next)?;
                self.field(&base, field, next)?
            }
            Expr::Arith(op, a, b) => {
                let lhs = self.expr(a, env, next)?;
                let rhs = self.expr(b, env, next)?;
                if *op == ArithOpV2::Add
                    && ((definitely_may_be_str(lhs.as_ref()) && may_be_str(rhs.as_ref()))
                        || (definitely_may_be_str(rhs.as_ref()) && may_be_str(lhs.as_ref())))
                {
                    return Err(Error::UnsupportedStringOperator { operator: "+" });
                }
                if *op == ArithOpV2::Div
                    && matches!(lhs.as_ref(), Type::Known(L3ValueType::Int))
                    && matches!(rhs.as_ref(), Type::Known(L3ValueType::Int))
                {
                    return Err(Error::ExprError(
                        crate::l3_v2::L3V2LowerError::DivisionNotAllowed,
                    ));
                }
                // A native Date is not a numeric domain: no arithmetic.
                for one in [&lhs, &rhs] {
                    if may_be_date(one.as_ref()) {
                        return Err(Error::NumericOperandType {
                            operation: "arithmetic",
                            expected: "a numeric type".to_string(),
                            found: L3ValueType::Date.to_string(),
                        });
                    }
                }
                // New numeric domains never mix, including skipped operands.
                for (one, other) in [(&lhs, &rhs), (&rhs, &lhs)] {
                    if let Type::Known(ty @ (L3ValueType::F64 | L3ValueType::Decimal)) =
                        one.as_ref()
                    {
                        self.require_scalar(other, "numeric arithmetic", ty, next)?;
                    }
                }
                // Arithmetic preserves its numeric domain. Unknown arguments
                // remain unknown; the evaluator enforces same-domain operands.
                match lhs.as_ref() {
                    Type::Known(
                        ty @ (L3ValueType::Int | L3ValueType::F64 | L3ValueType::Decimal),
                    ) => known(ty.clone()),
                    _ => unknown(),
                }
            }
            Expr::IntDivMod(_, a, b) | Expr::Cmp(_, a, b) => {
                let lhs = self.expr(a, env, next)?;
                let rhs = self.expr(b, env, next)?;
                if matches!(expr, Expr::Cmp(crate::l3_v2::CmpOpV2::Lt, ..))
                    && ((definitely_may_be_str(lhs.as_ref()) && may_be_str(rhs.as_ref()))
                        || (definitely_may_be_str(rhs.as_ref()) && may_be_str(lhs.as_ref())))
                {
                    return Err(Error::UnsupportedStringOperator { operator: "<" });
                }
                // Native Date compares only with Date (owner D-CMP-1): a mixed
                // Date/other-sort comparison is refused here, never at run time.
                if matches!(expr, Expr::Cmp(..)) {
                    for (one, other) in [(&lhs, &rhs), (&rhs, &lhs)] {
                        if may_be_date(one.as_ref()) {
                            self.require_scalar(other, "comparison", &L3ValueType::Date, next)?;
                        }
                    }
                } else {
                    // Integer division and remainder are Int-only.
                    for one in [&lhs, &rhs] {
                        if may_be_date(one.as_ref()) {
                            return Err(Error::NumericOperandType {
                                operation: "integer division",
                                expected: L3ValueType::Int.to_string(),
                                found: L3ValueType::Date.to_string(),
                            });
                        }
                    }
                }
                known(if matches!(expr, Expr::Cmp(..)) {
                    L3ValueType::Bool
                } else {
                    L3ValueType::Int
                })
            }
            Expr::NumericBuiltin(op, args) => {
                let expected: &[L3ValueType] = match op {
                    NumericBuiltinV2::F64 | NumericBuiltinV2::Decimal => &[L3ValueType::Str],
                    NumericBuiltinV2::F64FromInt | NumericBuiltinV2::DecimalFromInt => {
                        &[L3ValueType::Int]
                    }
                    NumericBuiltinV2::F64Neg => &[L3ValueType::F64],
                    NumericBuiltinV2::DecimalNeg => &[L3ValueType::Decimal],
                    NumericBuiltinV2::DecimalDiv => &[
                        L3ValueType::Decimal,
                        L3ValueType::Decimal,
                        L3ValueType::Int,
                        L3ValueType::Str,
                    ],
                };
                for (arg, ty) in args.iter().zip(expected) {
                    let shape = self.expr(arg, env, next)?;
                    self.require_scalar(&shape, op.name(), ty, next)?;
                }
                known(match op {
                    NumericBuiltinV2::F64
                    | NumericBuiltinV2::F64FromInt
                    | NumericBuiltinV2::F64Neg => L3ValueType::F64,
                    NumericBuiltinV2::Decimal
                    | NumericBuiltinV2::DecimalFromInt
                    | NumericBuiltinV2::DecimalDiv
                    | NumericBuiltinV2::DecimalNeg => L3ValueType::Decimal,
                })
            }
            Expr::And(a, b) | Expr::Or(a, b) => {
                let operator = if matches!(expr, Expr::And(..)) {
                    "AND"
                } else {
                    "OR"
                };
                let a = self.expr(a, env, next)?;
                self.require_bool(&a, operator, next)?;
                let b = self.expr(b, env, next)?;
                self.require_bool(&b, operator, next)?;
                known(L3ValueType::Bool)
            }
            Expr::Not(a) => {
                let a = self.expr(a, env, next)?;
                self.require_bool(&a, "NOT", next)?;
                known(L3ValueType::Bool)
            }
            Expr::Match { scrutinee, arms } => {
                let scrutinee = self.expr(scrutinee, env, next)?;
                let mut result = Vec::new();
                for (pattern, body) in arms {
                    let mut locals = env.clone();
                    if let L3PatternV2::Ctor {
                        variant, binders, ..
                    } = pattern
                    {
                        for (index, binder) in binders.iter().enumerate() {
                            if let Some(name) = binder {
                                locals.insert(
                                    name.clone(),
                                    self.payload(&scrutinee, variant, index, next)?,
                                );
                            }
                        }
                    }
                    let body = self.expr(body, &locals, next)?;
                    result.push(body);
                }
                Arc::new(Type::Either(result))
            }
            Expr::Call { func, args } => {
                // Lowering has already checked arity and resolution; a cycle
                // in the call graph is admitted (ADR-0042) rather than
                // rejected here.
                let function = self.plan.find_function(func).expect("resolved helper");
                let mut locals = Env::new();
                for (param, arg) in function.params.iter().zip(args) {
                    let shape = self.expr(arg, env, next)?;
                    locals.insert(
                        param.name.clone(),
                        param
                            .contract
                            .as_ref()
                            .map(|c| self.contract_shape(c))
                            .unwrap_or(shape),
                    );
                }
                let mut arg_shapes = Vec::with_capacity(function.params.len());
                for param in &function.params {
                    let shape = locals.get(&param.name).cloned().unwrap_or_else(unknown);
                    arg_shapes.push(self.shape_key(&shape, next)?);
                }
                let call_key = HelperCallKey {
                    function: func.clone(),
                    args: arg_shapes,
                };
                // A call back into a helper already being expanded on this
                // path: recursion terminates at runtime (or fails closed to
                // `Unknown` at the evaluator's depth/work bound), not in this
                // static approximation, so it is not re-entered here.
                if !self.active.insert(call_key.clone()) {
                    return Ok(function
                        .ret_contract
                        .as_ref()
                        .map(|c| self.contract_shape(c))
                        .unwrap_or_else(unknown));
                }
                let body = self.expr(&function.body, &locals, next);
                self.active.remove(&call_key);
                function
                    .ret_contract
                    .as_ref()
                    .map(|c| self.contract_shape(c))
                    .unwrap_or(body?)
            }
            Expr::ListLit(_)
            | Expr::Fold { .. }
            | Expr::Filter { .. }
            | Expr::Map { .. }
            | Expr::Comprehension { .. }
            | Expr::In(..)
            | Expr::Len(_)
            | Expr::Distinct(_)
            | Expr::Only(_)
            | Expr::Ascribe { .. } => self.list_expr(expr, env, next)?,
            Expr::Validate { arg, .. } => {
                let _ = self.expr(arg, env, next)?;
                Arc::new(Type::Either(vec![
                    Arc::new(Type::Sum {
                        nominal: "ValidationOutcome".to_string(),
                        variant: "Satisfied".to_string(),
                        args: vec![Arc::new(Type::Unknown)],
                    }),
                    Arc::new(Type::Sum {
                        nominal: "ValidationOutcome".to_string(),
                        variant: "Violated".to_string(),
                        args: vec![known(L3ValueType::Str)],
                    }),
                    Arc::new(Type::Sum {
                        nominal: "ValidationOutcome".to_string(),
                        variant: "Unknown".to_string(),
                        args: vec![known(L3ValueType::Str)],
                    }),
                ]))
            }
        })
    }

    /// The list and relation forms (ADR-0037, ADR-0040), kept out of
    /// [`Self::expr`] so their locals do not widen its frame: `expr` recurses
    /// once per nesting level, and a wider frame lowers the depth a default
    /// thread stack can reach before `MAX_EXPR_DEPTH` is enforced.
    #[inline(never)]
    fn list_expr(&mut self, expr: &Expr, env: &Env, next: usize) -> Result<Shape, Error> {
        Ok(match expr {
            Expr::ListLit(items) => {
                let mut shapes = Vec::with_capacity(items.len());
                for item in items {
                    shapes.push(self.expr(item, env, next)?);
                }
                let elem = match shapes.len() {
                    0 => unknown(),
                    1 => shapes.into_iter().next().expect("checked len == 1"),
                    _ => Arc::new(Type::Either(shapes)),
                };
                Arc::new(Type::List(elem))
            }
            Expr::Fold {
                op,
                list,
                binder,
                body,
            } => {
                let list_shape = self.expr(list, env, next)?;
                let elem_shape = self.list_element(&list_shape, next)?;
                let mut locals = env.clone();
                locals.insert(binder.clone(), elem_shape);
                let body_shape = self.expr(body, &locals, next)?;
                match op {
                    FoldOpV2::Sum | FoldOpV2::Min | FoldOpV2::Max => {
                        self.require_list_body(&body_shape, op.name(), L3ValueType::Int, next)?;
                        known(L3ValueType::Int)
                    }
                    FoldOpV2::Count => {
                        self.require_list_body(&body_shape, op.name(), L3ValueType::Bool, next)?;
                        known(L3ValueType::Int)
                    }
                    FoldOpV2::All | FoldOpV2::Any => {
                        self.require_list_body(&body_shape, op.name(), L3ValueType::Bool, next)?;
                        known(L3ValueType::Bool)
                    }
                }
            }
            Expr::Filter { list, binder, cond } => {
                let list_shape = self.expr(list, env, next)?;
                let elem_shape = self.list_element(&list_shape, next)?;
                let mut locals = env.clone();
                locals.insert(binder.clone(), elem_shape.clone());
                let cond_shape = self.expr(cond, &locals, next)?;
                self.require_list_body(&cond_shape, "filter", L3ValueType::Bool, next)?;
                Arc::new(Type::List(elem_shape))
            }
            Expr::Map { list, binder, body } => {
                let list_shape = self.expr(list, env, next)?;
                let elem_shape = self.list_element(&list_shape, next)?;
                let mut locals = env.clone();
                locals.insert(binder.clone(), elem_shape);
                let body_shape = self.expr(body, &locals, next)?;
                Arc::new(Type::List(body_shape))
            }
            Expr::Comprehension {
                generators,
                where_clause,
                yield_expr,
            } => {
                let mut locals = env.clone();
                for (binder, source) in generators {
                    let source_shape = self.expr(source, &locals, next)?;
                    let elem_shape = self.list_element(&source_shape, next)?;
                    locals.insert(binder.clone(), elem_shape);
                }
                if let Some(w) = where_clause {
                    let where_shape = self.expr(w, &locals, next)?;
                    self.require_list_body(&where_shape, "where", L3ValueType::Bool, next)?;
                }
                let yield_shape = self.expr(yield_expr, &locals, next)?;
                Arc::new(Type::List(yield_shape))
            }
            Expr::In(needle, haystack) => {
                self.expr(needle, env, next)?;
                self.expr(haystack, env, next)?;
                known(L3ValueType::Bool)
            }
            Expr::Len(list) => {
                self.expr(list, env, next)?;
                known(L3ValueType::Int)
            }
            Expr::Distinct(list) => {
                let list_shape = self.expr(list, env, next)?;
                let elem_shape = self.list_element(&list_shape, next)?;
                Arc::new(Type::List(elem_shape))
            }
            // `only(xs)` is the element itself: same shape, no coercion.
            Expr::Only(list) => {
                let list_shape = self.expr(list, env, next)?;
                self.list_element(&list_shape, next)?
            }
            Expr::Ascribe { expr, element } => {
                let shape = self.expr(expr, env, next)?;
                let element_name = element.display_name();
                let expected_elem = self.declared_shape(&ast::Ty::Named(element_name.clone()));
                match shape.as_ref() {
                    Type::List(elem) => {
                        if !shapes_compatible(elem, &expected_elem) {
                            return Err(Error::ExprError(
                                crate::l3_v2::L3V2LowerError::AscriptionMismatch {
                                    expected: format!("List<{element_name}>"),
                                    found: format!("List<{}>", type_name(elem)),
                                },
                            ));
                        }
                    }
                    Type::Known(L3ValueType::List) => {}
                    Type::Unknown => {}
                    other => {
                        return Err(Error::ExprError(
                            crate::l3_v2::L3V2LowerError::AscriptionMismatch {
                                expected: format!("List<{element_name}>"),
                                found: type_name(other),
                            },
                        ));
                    }
                }
                Arc::new(Type::List(expected_elem))
            }
            _ => unreachable!("list_expr is only called for list and relation forms"),
        })
    }
}

pub(super) fn check(plan: &FiniteDecisionPlan, module: &ast::Module) -> Result<(), Error> {
    let roots = plan
        .functions
        .iter()
        .map(|f| &f.body)
        .chain(plan.lets.iter().map(|(_, e)| e))
        .chain(plan.rules.iter().map(|r| &r.body))
        .chain(plan.proposals.iter().flat_map(|p| [&p.guard, &p.value]))
        .chain(plan.shows.iter())
        .chain(plan.decides.iter().flat_map(|d| {
            std::iter::once(&d.list).chain(d.proposals.iter().flat_map(|p| [&p.guard, &p.value]))
        }));
    let roots = roots.collect::<Vec<_>>();
    let string_possible = plan.inputs.iter().any(|input| {
        input.ty == L3ValueType::Str
            || input
                .list
                .as_ref()
                .is_some_and(|list| schema_type_has_str(&list.element))
    }) || plan
        .schemas
        .values()
        .any(|schema| schema_body_has_str(&schema.body))
        || plan.functions.iter().any(|function| {
            function
                .params
                .iter()
                .filter_map(|param| param.contract.as_ref())
                .chain(function.ret_contract.iter())
                .any(|contract| {
                    contract.ty == L3ValueType::Str
                        || contract.schema_ty.as_ref().is_some_and(schema_type_has_str)
                })
        })
        || roots.iter().any(|expr| ast_expr_has_str(expr));
    // A native Date comparison must be sort-checked statically, so a program
    // that can produce a Date also activates the analysis.
    let date_possible = plan.inputs.iter().any(|input| {
        input.ty == L3ValueType::Date
            || input
                .list
                .as_ref()
                .is_some_and(|list| schema_type_has_date(&list.element))
    }) || plan
        .schemas
        .values()
        .any(|schema| schema_body_has_date(&schema.body))
        || plan.functions.iter().any(|function| {
            function
                .params
                .iter()
                .filter_map(|param| param.contract.as_ref())
                .chain(function.ret_contract.iter())
                .any(|contract| {
                    contract.ty == L3ValueType::Date
                        || contract
                            .schema_ty
                            .as_ref()
                            .is_some_and(schema_type_has_date)
                })
        });
    // Keep the existing bounded analysis dormant for programs that cannot
    // produce strings; this preserves large numeric helper chains that rely
    // on runtime work limits while still checking every possible Str path.
    if !needs_shape_check(roots, string_possible, date_possible) {
        return Ok(());
    }
    let configs = module
        .items
        .iter()
        .filter_map(|item| match item {
            ast::Item::Config(c) => Some((c.name.as_str(), &c.body)),
            _ => None,
        })
        .collect();
    let config_decls = module
        .items
        .iter()
        .filter_map(|item| match item {
            ast::Item::Config(c) => Some((c.name.as_str(), c)),
            _ => None,
        })
        .collect();
    let mut checker = Checker {
        plan,
        configs,
        config_decls,
        remaining: MAX_ANALYSIS_WORK,
        active: BTreeSet::new(),
    };
    for function in &plan.functions {
        // Unknown operands are not considered Str by the rejection predicate,
        // so this declaration pass still catches literal Str+Str expressions
        // inside unused helpers without rejecting ambiguous `x + "!"` bodies.
        // A concrete Checker::Call revisits untyped bodies with caller shapes.
        let locals = function
            .params
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    p.contract
                        .as_ref()
                        .map(|c| checker.contract_shape(c))
                        .unwrap_or_else(unknown),
                )
            })
            .collect();
        checker.expr(&function.body, &locals, 0)?;
    }
    let mut env: Env = plan
        .inputs
        .iter()
        .map(|i| {
            let shape = if let Some(list) = &i.list {
                Arc::new(Type::List(checker.schema_shape(&list.element)))
            } else {
                known(i.ty.clone())
            };
            (i.name.clone(), shape)
        })
        .collect();
    for (name, expr) in &plan.lets {
        let shape = checker.expr(expr, &env, 0)?;
        env.insert(name.clone(), shape);
    }
    for rule in &plan.rules {
        let shape = checker.expr(&rule.body, &env, 0)?;
        env.insert(rule.name.clone(), shape);
    }
    for proposal in &plan.proposals {
        checker.expr(&proposal.guard, &env, 0)?;
        checker.expr(&proposal.value, &env, 0)?;
    }
    for decide in &plan.decides {
        let list_shape = checker.expr(&decide.list, &env, 0)?;
        let mut locals = env.clone();
        locals.insert(decide.binder.clone(), checker.list_element(&list_shape, 0)?);
        for proposal in &decide.proposals {
            checker.expr(&proposal.guard, &locals, 0)?;
            checker.expr(&proposal.value, &locals, 0)?;
        }
    }
    for expr in &plan.shows {
        checker.expr(expr, &env, 0)?;
    }
    Ok(())
}

// All instantiated named schemas are scanned by the caller. Follow only
// inline list types here: revisiting a shared named child can expand a small
// schema DAG exponentially even though its declared size is bounded.
fn schema_type_has_str(ty: &crate::l3_v2::L3SchemaType) -> bool {
    match ty {
        crate::l3_v2::L3SchemaType::Str => true,
        crate::l3_v2::L3SchemaType::List(element) => schema_type_has_str(element),
        _ => false,
    }
}

fn schema_type_has_date(ty: &crate::l3_v2::L3SchemaType) -> bool {
    match ty {
        crate::l3_v2::L3SchemaType::Date => true,
        crate::l3_v2::L3SchemaType::List(element) => schema_type_has_date(element),
        _ => false,
    }
}

fn schema_body_has_date(body: &crate::l3_v2::L3SchemaBody) -> bool {
    match body {
        crate::l3_v2::L3SchemaBody::Record(fields) => fields.values().any(schema_type_has_date),
        crate::l3_v2::L3SchemaBody::Sum(variants) => variants
            .iter()
            .flat_map(|(_, args)| args)
            .any(schema_type_has_date),
    }
}

fn schema_body_has_str(body: &crate::l3_v2::L3SchemaBody) -> bool {
    match body {
        crate::l3_v2::L3SchemaBody::Record(fields) => fields.values().any(schema_type_has_str),
        crate::l3_v2::L3SchemaBody::Sum(variants) => variants
            .iter()
            .flat_map(|(_, args)| args)
            .any(schema_type_has_str),
    }
}

fn ast_expr_has_str(expr: &Expr) -> bool {
    match expr {
        Expr::Str(_) => true,
        Expr::Field(base, _)
        | Expr::Not(base)
        | Expr::Len(base)
        | Expr::Distinct(base)
        | Expr::Only(base) => ast_expr_has_str(base),
        Expr::Arith(_, left, right)
        | Expr::IntDivMod(_, left, right)
        | Expr::Cmp(_, left, right)
        | Expr::And(left, right)
        | Expr::Or(left, right)
        | Expr::In(left, right) => ast_expr_has_str(left) || ast_expr_has_str(right),
        Expr::Ctor { args, .. } | Expr::Call { args, .. } | Expr::ListLit(args) => {
            args.iter().any(ast_expr_has_str)
        }
        Expr::Record { fields, .. } => fields.iter().any(|(_, expr)| ast_expr_has_str(expr)),
        Expr::Match { scrutinee, arms } => {
            ast_expr_has_str(scrutinee) || arms.iter().any(|(_, body)| ast_expr_has_str(body))
        }
        Expr::Fold { list, body, .. } => ast_expr_has_str(list) || ast_expr_has_str(body),
        Expr::Filter { list, cond, .. } => ast_expr_has_str(list) || ast_expr_has_str(cond),
        Expr::Map { list, body, .. } => ast_expr_has_str(list) || ast_expr_has_str(body),
        Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            generators
                .iter()
                .any(|(_, source)| ast_expr_has_str(source))
                || where_clause.as_deref().is_some_and(ast_expr_has_str)
                || ast_expr_has_str(yield_expr)
        }
        Expr::Ascribe { expr, .. } | Expr::Validate { arg: expr, .. } => ast_expr_has_str(expr),
        Expr::NumericBuiltin(_, args) => args.iter().any(ast_expr_has_str),
        _ => false,
    }
}

/// Whether any reachable expression needs this module's shape analysis:
/// a Boolean operator (ADR-0034) or a list/relational form whose body has a
/// required type (ADR-0037, ADR-0040: `fold`/`filter`/`map`/comprehension —
/// `distinct`/`len`/`in`/a list literal impose no requirement of their own,
/// but are still walked so a form nested inside one is found).
fn needs_shape_check(mut pending: Vec<&Expr>, string_possible: bool, date_possible: bool) -> bool {
    while let Some(expr) = pending.pop() {
        match expr {
            Expr::And(..)
            | Expr::Or(..)
            | Expr::Not(..)
            | Expr::NumericBuiltin(..)
            | Expr::Arith(ArithOpV2::Div, ..) => return true,
            Expr::Date(_) => return true,
            Expr::Cmp(..) | Expr::Arith(..) | Expr::IntDivMod(..) if date_possible => return true,
            Expr::Arith(ArithOpV2::Add, ..) | Expr::Cmp(crate::l3_v2::CmpOpV2::Lt, ..)
                if string_possible =>
            {
                return true
            }
            Expr::Fold { .. } | Expr::Filter { .. } | Expr::Map { .. } | Expr::Ascribe { .. } => {
                return true
            }
            Expr::Arith(_, a, b) | Expr::IntDivMod(_, a, b) | Expr::Cmp(_, a, b) => {
                pending.extend([a.as_ref(), b.as_ref()]);
            }
            Expr::Field(base, _) => pending.push(base),
            Expr::Call { args, .. } | Expr::Ctor { args, .. } => pending.extend(args),
            Expr::Record { fields, .. } => pending.extend(fields.iter().map(|(_, e)| e)),
            Expr::Match { scrutinee, arms } => {
                pending.push(scrutinee);
                pending.extend(arms.iter().map(|(_, body)| body));
            }
            Expr::Comprehension {
                generators,
                where_clause,
                yield_expr,
            } => {
                // A comprehension's `where` needs the same Bool check a
                // `filter` condition does; a comprehension with no `where`
                // still needs walking for a form nested in a generator or the
                // `yield` expression.
                if where_clause.is_some() {
                    return true;
                }
                pending.extend(generators.iter().map(|(_, source)| source));
                pending.push(yield_expr);
            }
            Expr::ListLit(items) => pending.extend(items),
            Expr::In(a, b) => pending.extend([a.as_ref(), b.as_ref()]),
            Expr::Len(a) | Expr::Distinct(a) | Expr::Only(a) => pending.push(a),
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_shared_shapes_are_released_without_recursing() {
        let mut shape = known(L3ValueType::Bool);
        for _ in 0..20_000 {
            shape = Arc::new(Type::Record(BTreeMap::from([("value".into(), shape)])));
        }
        drop(shape);
    }
}
