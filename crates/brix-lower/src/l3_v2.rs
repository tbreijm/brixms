//! L3 v2 — the derivation-capable executable profile (ADR-0027).
//!
//! **Why a separate module and a separate profile.** ADR-0012 §10 forecloses
//! widening v1: "Adding source-level transition guards, parameters,
//! payload-bearing constructors, general regimes, effects, administrative
//! steps, or candidate-work limits requires a new ADR slice and a new
//! execution-profile marker. It cannot broaden this profile by accepting
//! formerly rejected forms under the same `brix.l3.rule-agenda-saturated@1`
//! identity." So v1's lowering in [`crate::l3`] is untouched, and every v1
//! identity keeps reproducing byte-for-byte.
//!
//! **What v2 adds, and the one that matters.** v1's rules are constants: a
//! rule body cannot reference another rule, so the agenda commits each rule
//! once and quiesces. ADR-0012 ⟨D-TAUZERO⟩ states the consequence outright —
//! "saturation over L3 v1 is the identity". v2 admits an **acyclic rule-fact
//! dependency** (ADR-0027 ⟨D-DERIVE⟩): a rule body may name an earlier rule,
//! meaning *read that rule's committed fact*, never *invoke that rule*. That
//! is what makes a derived fact reachable at all.
//!
//! Alongside it, v2 admits the expression forms v1 rejects by name — field
//! access, `match`, payload-bearing constructors, arithmetic and comparison —
//! so a rule body is an **expression** rather than a pre-normalized value.
//!
//! **Stage A scope.** This module is ADR-0027 §10 Stage A: the profile marker,
//! the expression IR, the plan shape, dependency extraction and its acyclicity
//! check. It deliberately contains **no evaluator** (Stage B) and **no
//! runtime** (Stage C): nothing here executes anything, so nothing here can
//! mint a certificate or move a grade.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use brix_canon::{CanonWriter, Digest, Domain};
use brix_syntax::ast;

/// A `config` as Stage A knows it: names and shapes, without resolved payload
/// types.
///
/// Deliberately *not* v1's `L3ConfigDecl`. Reusing it would force a type for
/// every field and variant parameter, and Stage A has not resolved any — the
/// evaluator does that in Stage B. Filling them with a placeholder would put
/// wrong data in the plan, which is worse than absent data: a reader cannot
/// tell a placeholder from a resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct L3ConfigDeclV2 {
    pub name: String,
    pub body: L3ConfigBodyV2,
}

/// A `config` body's shape at Stage A: which variants exist and how many
/// parameters each takes, or which fields a record declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L3ConfigBodyV2 {
    /// `(variant name, parameter count)`, in declaration order.
    Sum(Vec<(String, usize)>),
    /// Field names, in declaration order.
    Record(Vec<String>),
}

/// The v2 execution-profile marker (ADR-0027 ⟨D-V2PROFILE⟩).
///
/// Distinct from [`crate::l3::L3_PROFILE_MARKER_V1`] by construction, which is
/// the whole point: a v2 plan can never be mistaken for a v1 plan, and a
/// verifier holding one profile's expectations refuses the other's artifact
/// rather than reinterpreting it.
pub const L3_PROFILE_MARKER_V2: &str = "brix.l3.rule-agenda-derived@2";

/// The v2 plan format version, distinct from v1's.
pub const L3_PLAN_FORMAT_V2: u64 = 2;

/// A v2 rule body: an **expression**, not a pre-normalized value.
///
/// v1's `L3ValueV1` is a closed value because a v1 rule body is a constant.
/// A v2 body computes, so it needs the forms v1 rejects — and one form v1 has
/// no analogue for at all, [`L3ExprV2::RuleFact`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L3ExprV2 {
    Int(i64),
    Str(String),
    Bool(bool),
    /// A prior closed `let` binding, by name.
    LetRef(String),
    /// **The derivation form** (ADR-0027 ⟨D-DERIVE⟩): read the payload of an
    /// earlier rule's already-committed fact.
    ///
    /// Deliberately *not* a call. It names one fact; it does not invoke the
    /// rule, does not re-evaluate it, and cannot recurse. A guard that
    /// quantifies over many facts is the v3 shape and needs a grounding
    /// discipline this AST cannot express (ADR-0027 §7).
    RuleFact(String),
    /// A nullary variant of a declared sum.
    NullaryVariant {
        nominal_sum: String,
        variant: String,
    },
    /// A payload-bearing constructor application.
    Ctor {
        nominal_sum: String,
        variant: String,
        args: Vec<L3ExprV2>,
    },
    /// A record literal, in declaration order regardless of source order.
    Record {
        nominal_config: String,
        fields: Vec<(String, L3ExprV2)>,
    },
    /// Field projection on a record.
    Field(Box<L3ExprV2>, String),
    /// Checked same-domain numeric arithmetic. Infix division accepts F64
    /// and Decimal; integer division requires an explicit rounding builtin.
    Arith(ArithOpV2, Box<L3ExprV2>, Box<L3ExprV2>),
    /// Comparison, yielding a boolean.
    Cmp(CmpOpV2, Box<L3ExprV2>, Box<L3ExprV2>),
    /// Case analysis. Exhaustiveness is required (ADR-0027 §5); a default arm
    /// silently swallowing malformed input is rejected at lowering.
    Match {
        scrutinee: Box<L3ExprV2>,
        arms: Vec<(L3PatternV2, L3ExprV2)>,
    },
    /// A pure function invocation: `func(args...)` (ADR-0032).
    Call {
        func: String,
        args: Vec<L3ExprV2>,
    },
    /// Short-circuiting logical AND: `lhs && rhs`.
    And(Box<L3ExprV2>, Box<L3ExprV2>),
    /// Short-circuiting logical OR: `lhs || rhs`.
    Or(Box<L3ExprV2>, Box<L3ExprV2>),
    /// Logical NOT: `!expr`.
    Not(Box<L3ExprV2>),
    /// Exact signed integer division or modulo with a **named** rounding rule
    /// (ADR-0035): `div_floor`, `div_ceil`, `div_half_even`, `mod_euclid`.
    ///
    /// A distinct node rather than a [`Self::Call`] to a well-known name, so
    /// the operation is pinned structurally in the canonical encoding and
    /// cannot be reached, shadowed, or renamed through the helper table.
    IntDivMod(DivModOpV2, Box<L3ExprV2>, Box<L3ExprV2>),
    /// A deterministic fold over a bounded list (ADR-0037, ADR-0040):
    /// `sum`/`count`/`all`/`any`/`min`/`max`. `binder` is a hygienic lexical
    /// variable scoped to `body`; references to it lower to the ordinary
    /// [`Self::LetRef`] encoding.
    Fold {
        op: FoldOpV2,
        list: Box<L3ExprV2>,
        binder: String,
        body: Box<L3ExprV2>,
    },
    /// `filter(xs, x => cond)` (ADR-0040): keep elements in sequence order
    /// for which `cond` evaluates to `true`.
    Filter {
        list: Box<L3ExprV2>,
        binder: String,
        cond: Box<L3ExprV2>,
    },
    /// `map(xs, x => e)` (ADR-0040): the list of `e` evaluated for each
    /// element, in sequence order.
    Map {
        list: Box<L3ExprV2>,
        binder: String,
        body: Box<L3ExprV2>,
    },
    /// `for x in xs, y in ys where cond yield e` (ADR-0040): nested generator
    /// loops evaluated left to right, in generator order. A later generator
    /// and the `where` clause may reference an earlier binder.
    Comprehension {
        generators: Vec<(String, L3ExprV2)>,
        where_clause: Option<Box<L3ExprV2>>,
        yield_expr: Box<L3ExprV2>,
    },
    /// `[e1, e2, ...]` — a list literal (ADR-0040).
    ListLit(Vec<L3ExprV2>),
    /// `e in xs` — list membership by structural equality (ADR-0040).
    In(Box<L3ExprV2>, Box<L3ExprV2>),
    /// `len(xs)` (ADR-0040).
    Len(Box<L3ExprV2>),
    /// `distinct(xs)` (ADR-0040): first occurrence kept, order otherwise
    /// preserved.
    Distinct(Box<L3ExprV2>),
    /// `only(xs)`: the single element of a list. Exactly one element yields
    /// that element, unchanged and uncoerced; zero or several is a typed
    /// [`EvalFault::NotSingleton`] carrying the actual cardinality. Never a
    /// default value.
    Only(Box<L3ExprV2>),
    /// `e: List<T>` (ADR-0040): ascription of a list expression. Retained
    /// until complete type check and validated dynamically if needed.
    Ascribe {
        expr: Box<L3ExprV2>,
        element: L3SchemaType,
    },
    /// Explicit numeric construction, conversion, rounding, or negation.
    NumericBuiltin(NumericBuiltinV2, Vec<L3ExprV2>),
    /// `validate<T>(arg)`: protected authority type validation (ADR-0048 R6, R7, R12).
    Validate {
        target_type: String,
        arg: Box<L3ExprV2>,
    },
    /// A native Date literal (Beta 1; expression tag 29). Only produced when
    /// no declared callable named `date` is in scope.
    Date(brix_canon::Date),
}

/// Numeric operations pinned independently of user-defined helper names.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum NumericBuiltinV2 {
    F64,
    Decimal,
    F64FromInt,
    DecimalFromInt,
    DecimalDiv,
    F64Neg,
    DecimalNeg,
}

impl NumericBuiltinV2 {
    pub const ALL: [Self; 7] = [
        Self::F64,
        Self::Decimal,
        Self::F64FromInt,
        Self::DecimalFromInt,
        Self::DecimalDiv,
        Self::F64Neg,
        Self::DecimalNeg,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::F64 => "f64",
            Self::Decimal => "decimal",
            Self::F64FromInt => "f64_from_int",
            Self::DecimalFromInt => "decimal_from_int",
            Self::DecimalDiv => "decimal_div",
            Self::F64Neg => "f64_neg",
            Self::DecimalNeg => "decimal_neg",
        }
    }
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.name() == name)
    }
    pub const fn arity(self) -> usize {
        match self {
            Self::DecimalDiv => 4,
            _ => 1,
        }
    }
    pub const fn ordinal(self) -> u64 {
        match self {
            Self::F64 => 0,
            Self::Decimal => 1,
            Self::F64FromInt => 2,
            Self::DecimalFromInt => 3,
            Self::DecimalDiv => 4,
            Self::F64Neg => 5,
            Self::DecimalNeg => 6,
        }
    }
}

/// Deterministic fold operations over a bounded list. `Sum`/`Count`/`All`/
/// `Any` are ADR-0037's first slice; `Min`/`Max` are ADR-0040's extension.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum FoldOpV2 {
    Sum,
    Count,
    All,
    Any,
    Min,
    Max,
}

impl FoldOpV2 {
    /// Every operation, in canonical-ordinal order.
    pub const ALL: [FoldOpV2; 6] = [
        FoldOpV2::Sum,
        FoldOpV2::Count,
        FoldOpV2::All,
        FoldOpV2::Any,
        FoldOpV2::Min,
        FoldOpV2::Max,
    ];

    /// The source name that calls this fold. These names are reserved: a
    /// module may not declare a helper or constructor that shadows one.
    pub const fn name(self) -> &'static str {
        match self {
            FoldOpV2::Sum => "sum",
            FoldOpV2::Count => "count",
            FoldOpV2::All => "all",
            FoldOpV2::Any => "any",
            FoldOpV2::Min => "min",
            FoldOpV2::Max => "max",
        }
    }

    /// Resolve a source name to its fold operation, if it is one of the
    /// reserved names.
    pub fn from_name(name: &str) -> Option<FoldOpV2> {
        FoldOpV2::ALL.into_iter().find(|op| op.name() == name)
    }

    /// Canonical ordinal, appended and never renumbered: `sum`=0, `count`=1,
    /// `all`=2, `any`=3 (ADR-0037), `min`=4, `max`=5 (ADR-0040).
    pub(crate) const fn ordinal(self) -> u64 {
        match self {
            FoldOpV2::Sum => 0,
            FoldOpV2::Count => 1,
            FoldOpV2::All => 2,
            FoldOpV2::Any => 3,
            FoldOpV2::Min => 4,
            FoldOpV2::Max => 5,
        }
    }
}

/// Every reserved list/relational operation name (ADR-0037, ADR-0040): a
/// module may not declare a helper or constructor that shadows one, exactly
/// as ADR-0035 reserves `div_floor`/`div_ceil`/`div_half_even`/`mod_euclid`.
pub fn is_reserved_list_operation_name(name: &str) -> bool {
    FoldOpV2::from_name(name).is_some()
        || matches!(name, "filter" | "map" | "len" | "distinct" | "only")
}

/// Maximum length of a list produced by `filter`, `map`, a comprehension, a
/// list literal, or `distinct` (ADR-0040). A declared input's own `max` bound
/// (ADR-0037) is checked separately and may not exceed 256; this bound guards
/// every *derived* list a running program can build, including the result of
/// a large cartesian product, so evaluation fails closed with a typed fault
/// rather than growing memory without bound.
pub const MAX_DERIVED_LIST_LEN: usize = 4096;

/// Exact signed integer division and modulo operations (ADR-0035).
///
/// `/` itself stays refused. Every operation here names the rounding it
/// performs, because the rounding is the part a policy author has to get
/// right and the part a reader has to be able to check.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum DivModOpV2 {
    /// Round the exact quotient toward negative infinity.
    DivFloor,
    /// Round the exact quotient toward positive infinity.
    DivCeil,
    /// Round the exact quotient to the nearest integer, ties to even.
    DivHalfEven,
    /// Euclidean remainder: the `r` in `a = b*q + r` with `0 <= r < |b|`.
    ModEuclid,
}

impl DivModOpV2 {
    /// Every operation, in canonical-ordinal order.
    pub const ALL: [DivModOpV2; 4] = [
        DivModOpV2::DivFloor,
        DivModOpV2::DivCeil,
        DivModOpV2::DivHalfEven,
        DivModOpV2::ModEuclid,
    ];

    /// The source name that calls this operation. These names are reserved:
    /// a module may not declare a helper or constructor that shadows one.
    pub const fn name(self) -> &'static str {
        match self {
            DivModOpV2::DivFloor => "div_floor",
            DivModOpV2::DivCeil => "div_ceil",
            DivModOpV2::DivHalfEven => "div_half_even",
            DivModOpV2::ModEuclid => "mod_euclid",
        }
    }

    /// Resolve a source name to its operation, if it is one of the reserved
    /// names.
    pub fn from_name(name: &str) -> Option<DivModOpV2> {
        DivModOpV2::ALL.into_iter().find(|op| op.name() == name)
    }

    /// Canonical ordinal, appended and never renumbered.
    pub(crate) const fn ordinal(self) -> u64 {
        match self {
            DivModOpV2::DivFloor => 0,
            DivModOpV2::DivCeil => 1,
            DivModOpV2::DivHalfEven => 2,
            DivModOpV2::ModEuclid => 3,
        }
    }
}

/// Why integer `/` is not executable (ADR-0035, ADR-0042, ADR-0045).
/// The research lane may still type Int/Int as historical Float; the
/// executable profile requires explicit integer rounding or F64/Decimal values.
pub(crate) fn division_not_admitted_reason() -> &'static str {
    "integer '/' is not executable: use div_floor, div_ceil, div_half_even, or \
     mod_euclid for an exact integer result. The let lane retains Int / Int -> Float \
     typing without executable Float values; decision '/' requires F64 or Decimal \
     operands (ADR-0035, ADR-0042, ADR-0045)"
}

/// Apply an exact integer division or modulo.
///
/// Computed in `i128` throughout, so no intermediate can overflow before the
/// single range check at the end: the operands are `i64`, and `|a| + |b|` and
/// `2*|r|` all fit in `i128` comfortably. That is what lets the result be
/// judged on its own rather than on whether a temporary happened to fit.
pub(crate) fn eval_div_mod(op: DivModOpV2, a: i64, b: i64) -> Result<i64, EvalFault> {
    if b == 0 {
        return Err(EvalFault::DivisionByZero(op));
    }
    let (a, b) = (i128::from(a), i128::from(b));
    // Truncating quotient and remainder: `r` carries the sign of `a`.
    let q = a / b;
    let r = a % b;

    let out: i128 = match op {
        // `mod_euclid` is defined by `a = b*q + r` with `0 <= r < |b|`, and is
        // deliberately **not** paired with any one quotient here: for negative
        // `b` the Euclidean quotient is not the floor one. Normalising `r`
        // directly keeps the identity true for every sign combination.
        DivModOpV2::ModEuclid => {
            if r < 0 {
                r + b.abs()
            } else {
                r
            }
        }
        DivModOpV2::DivFloor => {
            if r != 0 && ((a < 0) != (b < 0)) {
                q - 1
            } else {
                q
            }
        }
        DivModOpV2::DivCeil => {
            if r != 0 && ((a < 0) == (b < 0)) {
                q + 1
            } else {
                q
            }
        }
        DivModOpV2::DivHalfEven => {
            if r == 0 {
                q
            } else {
                // Away-from-zero neighbour of the truncated quotient.
                let step = if (a < 0) != (b < 0) { -1 } else { 1 };
                let twice = 2 * r.abs();
                let mag = b.abs();
                if twice > mag {
                    q + step
                } else if twice < mag {
                    q
                } else if q % 2 == 0 {
                    // Exactly halfway: take whichever neighbour is even.
                    q
                } else {
                    q + step
                }
            }
        }
    };

    i64::try_from(out).map_err(|_| EvalFault::DivisionOverflow(op))
}

/// Type category of an [`L3ValueV2`] for contract uniformity checking.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum L3ValueType {
    Int,
    Str,
    Bool,
    Sum(String),
    Record(String),
    /// A bounded list (ADR-0037, ADR-0040). Deliberately flat: unlike `Sum`/
    /// `Record`, this category carries no element type. Two lists are always
    /// "the same type" for the shallow contract checks that use this type
    /// (proposal value uniformity, declared input types); the element type
    /// and length are enforced separately, by the declared input's element
    /// schema and `max` (ADR-0037) and by each operation's own runtime
    /// [`EvalFault::OperandShape`] check. This sidesteps a genuine ambiguity
    /// a payload-carrying variant would have to resolve for its own sake: an
    /// empty runtime list has no element it could infer a type from.
    List,
    F64,
    Decimal,
    /// Native validated calendar date (Beta 1, owner D-CMP-1).
    Date,
}

/// A recursively checked schema type used by structured inputs and helper
/// contracts. `Named` refers to a closed config definition in the plan schema
/// table; builtin leaves retain their scalar identity.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum L3SchemaType {
    Int,
    Bool,
    Str,
    Named(String),
    F64,
    Decimal,
    List(Box<L3SchemaType>),
    /// Native validated calendar date (Beta 1). L3 schema type code 7.
    Date,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum L3SchemaBody {
    Sum(Vec<(String, Vec<L3SchemaType>)>),
    Record(BTreeMap<String, L3SchemaType>),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct L3Schema {
    pub name: String,
    pub body: L3SchemaBody,
}

impl L3SchemaType {
    pub fn display_name(&self) -> String {
        match self {
            Self::Int => "Int".to_string(),
            Self::Bool => "Bool".to_string(),
            Self::Str => "Str".to_string(),
            Self::Named(name) => name.clone(),
            Self::F64 => "F64".to_string(),
            Self::Decimal => "Decimal".to_string(),
            Self::List(element) => format!("List<{}>", element.display_name()),
            Self::Date => "Date".to_string(),
        }
    }
}

impl std::fmt::Display for L3SchemaType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.display_name())
    }
}

pub fn nominal_base(name: &str) -> &str {
    name.split_once('<')
        .map(|(base, _)| base.trim())
        .unwrap_or(name)
}

pub fn nominal_matches(actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    let actual_base = nominal_base(actual);
    let expected_base = nominal_base(expected);
    if actual_base != expected_base {
        return false;
    }
    if actual.contains('<') && expected.contains('<') {
        return actual == expected;
    }
    true
}

/// Check whether a nominal type name is a protected authority type.
///
/// Protected authority types (`DocumentedStep`, `RuntimeOutcome`, and `ValidationOutcome` constructors)
/// cannot be constructed via external input, constructor syntax in rules or helpers,
/// or branch joins. They are minted solely through checked `validate` expressions.
pub fn is_protected_authority_type(nominal: &str) -> bool {
    let base = nominal_base(nominal);
    let unqualified = base.rsplit("::").next().unwrap_or(base).trim();
    if unqualified == "DocumentedStep"
        || unqualified == "RuntimeOutcome"
        || unqualified == "ValidationOutcome"
    {
        return true;
    }
    if let Some(open) = nominal.find('<') {
        if let Some(close) = nominal.rfind('>') {
            if open < close {
                let inner = &nominal[open + 1..close];
                for arg in inner.split(',') {
                    if is_protected_authority_type(arg.trim()) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub fn specialize_nominal_value(
    val: &mut L3ValueV2,
    expected: &L3SchemaType,
    schemas: &BTreeMap<String, L3Schema>,
) {
    match (val, expected) {
        (
            L3ValueV2::Ctor {
                nominal_sum,
                variant,
                args,
            },
            L3SchemaType::Named(name),
        ) => {
            if !nominal_sum.contains('<') && nominal_sum.as_str() == nominal_base(name) {
                *nominal_sum = name.clone();
            }
            if let Some(schema) = schemas.get(name) {
                if let L3SchemaBody::Sum(variants) = &schema.body {
                    if let Some((_, payloads)) = variants.iter().find(|(v, _)| v == variant) {
                        for (arg, p_ty) in args.iter_mut().zip(payloads) {
                            specialize_nominal_value(arg, p_ty, schemas);
                        }
                    }
                }
            }
        }
        (
            L3ValueV2::Record {
                nominal_config,
                fields,
            },
            L3SchemaType::Named(name),
        ) => {
            if !nominal_config.contains('<') && nominal_config.as_str() == nominal_base(name) {
                *nominal_config = name.clone();
            }
            if let Some(schema) = schemas.get(name) {
                if let L3SchemaBody::Record(expected_fields) = &schema.body {
                    for (field_name, f_val) in fields.iter_mut() {
                        if let Some(f_ty) = expected_fields.get(field_name) {
                            specialize_nominal_value(f_val, f_ty, schemas);
                        }
                    }
                }
            }
        }
        (L3ValueV2::List(items), L3SchemaType::List(element)) => {
            let slice = Arc::make_mut(items);
            for item in slice.iter_mut() {
                specialize_nominal_value(item, element, schemas);
            }
        }
        _ => {}
    }
}

/// Validate a runtime value against a closed schema, retaining a precise
/// nested path for contract and external-input diagnostics.
pub fn validate_l3_value(
    value: &L3ValueV2,
    expected: &L3SchemaType,
    schemas: &BTreeMap<String, L3Schema>,
    path: &str,
) -> Result<(), String> {
    match (value, expected) {
        (L3ValueV2::List(items), L3SchemaType::List(element)) => {
            if items.len() > crate::input::MAX_COLLECTION_ELEMENTS {
                return Err(format!(
                    "{path}: list has {} element(s), exceeding maximum of {}",
                    items.len(),
                    crate::input::MAX_COLLECTION_ELEMENTS,
                ));
            }
            for (index, item) in items.iter().enumerate() {
                validate_l3_value(item, element, schemas, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        (L3ValueV2::Int(_), L3SchemaType::Int)
        | (L3ValueV2::Bool(_), L3SchemaType::Bool)
        | (L3ValueV2::Str(_), L3SchemaType::Str)
        | (L3ValueV2::F64(_), L3SchemaType::F64)
        | (L3ValueV2::Decimal(_), L3SchemaType::Decimal)
        | (L3ValueV2::Date(_), L3SchemaType::Date) => Ok(()),
        // An ascription or contract written as the bare name `Date` stays
        // nominal at lowering (frozen identity); with no user type of that
        // name it denotes the native Date.
        (L3ValueV2::Date(_), L3SchemaType::Named(name))
            if name == "Date" && !schemas.contains_key("Date") =>
        {
            Ok(())
        }
        (L3ValueV2::Int(_), _)
        | (L3ValueV2::Bool(_), _)
        | (L3ValueV2::Str(_), _)
        | (L3ValueV2::F64(_), _)
        | (L3ValueV2::Decimal(_), _)
        | (L3ValueV2::Date(_), _) => Err(format!(
            "{path}: expected {}, found primitive",
            expected.display_name()
        )),
        (
            L3ValueV2::Ctor {
                nominal_sum,
                variant,
                args,
            },
            L3SchemaType::Named(name),
        ) => {
            let schema = schemas.get(name).or_else(|| {
                let simple = name.rsplit_once("::").map(|(_, s)| s).unwrap_or(name);
                schemas.get(simple)
            });
            let Some(schema) = schema else {
                return Err(format!("{path}: unknown schema '{name}'"));
            };
            let L3SchemaBody::Sum(variants) = &schema.body else {
                return Err(format!("{path}: expected record '{name}', found sum"));
            };
            if nominal_sum != name {
                return Err(format!(
                    "{path}: expected nominal '{name}', found '{nominal_sum}'"
                ));
            }
            let Some((_, payloads)) = variants.iter().find(|(candidate, _)| candidate == variant)
            else {
                return Err(format!("{path}: unknown variant '{variant}' of '{name}'"));
            };
            if payloads.len() != args.len() {
                return Err(format!(
                    "{path}: variant '{variant}' expects {} payload(s), found {}",
                    payloads.len(),
                    args.len()
                ));
            }
            for (index, (arg, arg_ty)) in args.iter().zip(payloads).enumerate() {
                validate_l3_value(arg, arg_ty, schemas, &format!("{path}.args[{index}]"))?;
            }
            Ok(())
        }
        (
            L3ValueV2::Record {
                nominal_config,
                fields,
            },
            L3SchemaType::Named(name),
        ) => {
            let schema = schemas.get(name).or_else(|| {
                let simple = name.rsplit_once("::").map(|(_, s)| s).unwrap_or(name);
                schemas.get(simple)
            });
            let Some(schema) = schema else {
                return Err(format!("{path}: unknown schema '{name}'"));
            };
            let L3SchemaBody::Record(expected_fields) = &schema.body else {
                return Err(format!("{path}: expected sum '{name}', found record"));
            };
            if nominal_config != name {
                return Err(format!(
                    "{path}: expected nominal '{name}', found '{nominal_config}'"
                ));
            }
            if fields.len() != expected_fields.len() {
                return Err(format!(
                    "{path}: record '{name}' expects {} field(s), found {}",
                    expected_fields.len(),
                    fields.len()
                ));
            }
            for (field, field_ty) in expected_fields {
                let Some(actual) = fields
                    .iter()
                    .find(|(candidate, _)| candidate == field)
                    .map(|(_, value)| value)
                else {
                    return Err(format!("{path}.{field}: missing field"));
                };
                validate_l3_value(actual, field_ty, schemas, &format!("{path}.{field}"))?;
            }
            for (field, _) in fields {
                if !expected_fields.contains_key(field) {
                    return Err(format!("{path}.{field}: unknown field"));
                }
            }
            Ok(())
        }
        (L3ValueV2::Ctor { nominal_sum, .. }, expected)
        | (
            L3ValueV2::Record {
                nominal_config: nominal_sum,
                ..
            },
            expected,
        ) => Err(format!(
            "{path}: expected {}, found '{nominal_sum}'",
            expected.display_name()
        )),
        (L3ValueV2::List(_), expected) => Err(format!(
            "{path}: expected {}, found list",
            expected.display_name()
        )),
    }
}

impl fmt::Display for L3ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int => write!(f, "Int"),
            Self::Str => write!(f, "Str"),
            Self::Bool => write!(f, "Bool"),
            Self::Sum(s) => write!(f, "Sum({s})"),
            Self::Record(r) => write!(f, "Record({r})"),
            Self::List => write!(f, "List"),
            Self::F64 => write!(f, "F64"),
            Self::Decimal => write!(f, "Decimal"),
            Self::Date => write!(f, "Date"),
        }
    }
}

/// Compute the nominal/primitive type category of an evaluated value.
pub fn type_of_value(v: &L3ValueV2) -> L3ValueType {
    match v {
        L3ValueV2::Int(_) => L3ValueType::Int,
        L3ValueV2::Str(_) => L3ValueType::Str,
        L3ValueV2::Bool(_) => L3ValueType::Bool,
        L3ValueV2::Ctor { nominal_sum, .. } => L3ValueType::Sum(nominal_sum.clone()),
        L3ValueV2::Record { nominal_config, .. } => L3ValueType::Record(nominal_config.clone()),
        L3ValueV2::List(_) => L3ValueType::List,
        L3ValueV2::F64(_) => L3ValueType::F64,
        L3ValueV2::Decimal(_) => L3ValueType::Decimal,
        L3ValueV2::Date(_) => L3ValueType::Date,
    }
}

/// Evaluation bounds (ADR-0032, raised and joined by an evaluation-thread
/// stack guarantee under ADR-0042 to admit direct and mutual helper
/// recursion).
///
/// `MAX_CALL_DEPTH` is the number of simultaneously outstanding (uncompleted)
/// [`L3ExprV2::Call`] invocations — the bound a recursive helper actually
/// hits, e.g. `length` over a list of more than this many elements. It is
/// the primary, user-meaningful recursion bound.
pub const MAX_CALL_DEPTH: usize = 1_000;
/// The bound on total `eval_internal` nesting, counting every expression
/// form (`match`, arithmetic, field projection, …), not only calls. Each
/// logical call level costs several of these (evaluating the scrutinee, the
/// chosen arm, the call's own arguments, then the callee's body), so this is
/// set well above `MAX_CALL_DEPTH` — it is a backstop against unbounded
/// native-stack use from *any* expression shape, not the bound a program is
/// expected to reach through calls alone.
pub const MAX_EVAL_RECURSION_DEPTH: usize = 20_000;
/// Total evaluation steps per evaluation (ADR-0032's `tick_step`): the bound
/// on work. Sized so a helper recursing near `MAX_CALL_DEPTH` can complete,
/// and so a full join of two maximum-size list inputs (256 x 256 pairs, a
/// few steps each) fits, while a three-way join of them does not.
pub const MAX_CALL_STEPS: usize = 2_000_000;

/// Total evaluation steps across one deliberation run, shared by every
/// evaluation in it (see [`EvalEnv::with_run_work`]). A per-evaluation bound
/// alone would let a `decide` block multiply it by its instance count; this
/// keeps the work a whole run may do bounded no matter how it is split.
pub const MAX_RUN_STEPS: usize = 50_000_000;

/// Steps an evaluation accumulates locally before adding them to the shared
/// run counter, so the shared atomic is touched rarely.
const RUN_WORK_FLUSH_STEPS: usize = 4096;
pub const MAX_VALUE_DEPTH: usize = 128;
pub const MAX_EVAL_VALUE_NODES: usize = 10_000;
pub const MAX_EVAL_VALUE_BYTES: usize = 1_000_000;

/// The stack size a bounded evaluation runs on (ADR-0042), independent of the
/// calling thread's own stack.
///
/// **Why a dedicated thread at all.** `MAX_CALL_DEPTH`/`MAX_EVAL_RECURSION_DEPTH`
/// above bound the *logical* nesting `eval_internal` is willing to reach, but
/// each logical level costs several *native* stack frames. "Never a stack
/// overflow" (ADR-0042 — a resource fault must fail closed to `Unknown`, never
/// crash the process) cannot depend on how much stack the caller's thread
/// happens to have: the CLI runs on the process main thread (no custom stack
/// size), a test harness thread's default varies by platform, and an embedder
/// is free to call in from anywhere. Rather than tune the depth bounds down to
/// whatever the smallest thread anyone might call from could survive — which
/// would make ordinary, obviously-terminating recursion (e.g. `length` over a
/// few hundred elements) fail for a reason with nothing to do with the
/// program — a bounded evaluation always runs on a freshly spawned thread with
/// this fixed, generous stack. The budget above, not the caller's thread, is
/// then what decides whether a program is admitted.
///
/// The stack is reserved, not committed: only the pages a deep recursion
/// actually touches are backed by memory. To avoid paying a thread spawn per
/// expression, a caller that evaluates many expressions (a whole
/// deliberation run) enters the evaluation thread once through
/// [`with_eval_stack`]; `eval` calls inside it run inline.
const EVAL_THREAD_STACK_BYTES: usize = 256 * 1024 * 1024;

thread_local! {
    /// Whether this thread is an evaluation thread with the
    /// [`EVAL_THREAD_STACK_BYTES`] stack.
    static ON_EVAL_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` on an evaluation thread with the [`EVAL_THREAD_STACK_BYTES`]
/// stack, so every [`eval`] inside it runs inline rather than spawning its
/// own thread. Runs `f` directly when already on one.
///
/// Returns `None` if the operating system refuses to create the thread, or
/// `f` panics; callers report either as a resource fault.
pub fn with_eval_stack<R: Send>(f: impl FnOnce() -> R + Send) -> Option<R> {
    if ON_EVAL_STACK.with(|on| on.get()) {
        return Some(f());
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(EVAL_THREAD_STACK_BYTES)
            .spawn_scoped(scope, move || {
                ON_EVAL_STACK.with(|on| on.set(true));
                f()
            })
            .ok()?
            .join()
            .ok()
    })
}

/// Normalized pure function definition in L3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct L3FunctionDef {
    pub name: String,
    pub params: Vec<(String, Option<L3SchemaType>)>,
    pub ret_contract: Option<L3SchemaType>,
    pub schemas: Arc<BTreeMap<String, L3Schema>>,
    pub body: L3ExprV2,
}

/// The arithmetic operators v2 admits. **No division** — see [`L3ExprV2`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ArithOpV2 {
    Add,
    Sub,
    Mul,
    Div,
}

impl ArithOpV2 {
    /// Frozen ordinal — ABI.
    pub const fn ordinal(self) -> u64 {
        match self {
            ArithOpV2::Add => 0,
            ArithOpV2::Sub => 1,
            ArithOpV2::Mul => 2,
            ArithOpV2::Div => 3,
        }
    }
}

/// The comparison operators v2 admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CmpOpV2 {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl CmpOpV2 {
    /// Frozen ordinal — ABI.
    pub const fn ordinal(self) -> u64 {
        match self {
            CmpOpV2::Lt => 0,
            CmpOpV2::Le => 1,
            CmpOpV2::Gt => 2,
            CmpOpV2::Ge => 3,
            CmpOpV2::Eq => 4,
            CmpOpV2::Ne => 5,
        }
    }
}

/// A v2 match pattern. Constructor patterns bind their arguments positionally;
/// nested constructor patterns are not admitted in Stage A.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L3PatternV2 {
    /// `Variant(x, y)` — sub-patterns are binders or wildcards only.
    Ctor {
        nominal_sum: Option<String>,
        variant: String,
        binders: Vec<Option<String>>,
    },
    /// `_` — the final catch-all arm. It binds nothing and is admitted only as
    /// the **last** arm of a `match`. The scrutinee is still evaluated and must
    /// be a well-formed sum value before any arm is tried, so a wildcard cannot
    /// hide malformed input, and it never matches a value whose nominal owner
    /// differs from the one the explicit constructor arms name.
    Wildcard,
}

impl L3PatternV2 {
    /// Check whether this pattern matches the given runtime value.
    pub fn matches_value(&self, v: &L3ValueV2) -> bool {
        match self {
            L3PatternV2::Ctor {
                nominal_sum: expected_nom,
                variant: pv,
                ..
            } => {
                let simple_pv = pv.rsplit_once("::").map_or(pv.as_str(), |(_, s)| s);
                match v {
                    L3ValueV2::Ctor {
                        nominal_sum,
                        variant,
                        ..
                    } => {
                        if let Some(expected_nom) = expected_nom {
                            if !nominal_matches(nominal_sum, expected_nom) {
                                return false;
                            }
                        } else if let Some((owner, _)) = pv.rsplit_once("::") {
                            if !nominal_matches(nominal_sum, owner) {
                                return false;
                            }
                        }
                        variant == simple_pv
                    }
                    L3ValueV2::Bool(b) => {
                        let bool_str = if *b { "true" } else { "false" };
                        if let Some(expected_nom) = expected_nom {
                            if expected_nom != "Bool" {
                                return false;
                            }
                        }
                        simple_pv == bool_str
                    }
                    _ => false,
                }
            }
            L3PatternV2::Wildcard => true,
        }
    }
}

/// One item of a lowered v2 plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L3PlanItemV2 {
    Config(L3ConfigDeclV2),
    Let {
        name: String,
        value: L3ExprV2,
    },
    Rule {
        name: String,
        body: L3ExprV2,
        /// The rules this rule reads facts from, in first-mention order.
        ///
        /// Extracted statically and stored in the plan so eligibility is a
        /// plan property rather than a runtime discovery — a rule is a
        /// candidate only once every dependency has committed.
        depends_on: Vec<String>,
    },
}

/// A lowered v2 plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct L3PlanV2 {
    pub profile: String,
    pub format: u64,
    pub items: Vec<L3PlanItemV2>,
}

/// Every distinguishable way a module can fall outside the v2 fragment.
///
/// One variant per reason, following v1's discipline: no silent omission, and
/// a test can assert the exact failure rather than "it did not lower".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum L3V2LowerError {
    ProfileMismatch {
        expected: String,
        found: String,
    },
    /// A top-level item outside `{config, let, rule}`.
    ItemNotAllowed(String),
    /// A rule parameter that does not name an earlier rule.
    ///
    /// A v2 parameter is a **declared dependency**, not a schema variable: it
    /// names exactly one earlier rule and binds that rule's committed fact. So
    /// there is no quantification domain to supply and none of ADR-0027 §7's
    /// grounding problem arises — that objection is about parameters ranging
    /// over *values*, which v2 still does not have.
    UndeclaredDependency {
        rule: String,
        param: String,
    },
    /// A rule body reads a fact the signature does not declare.
    ///
    /// The body may read only its declared parameters, which is what keeps the
    /// plan's dependency list from drifting from what the body actually does.
    UndeclaredFactRead {
        rule: String,
        fact: String,
    },
    /// A rule reads a fact from a rule declared later, or from itself.
    ///
    /// v2's dependency graph is acyclic and order-respecting by construction:
    /// a fact must exist before it can be read.
    ForwardOrSelfDependency {
        rule: String,
        depends_on: String,
    },
    /// A reference resolving to nothing — neither a prior `let`, a prior rule,
    /// nor a nullary constructor.
    ///
    /// **There is deliberately no `DependencyCycle` variant.** Acyclicity is a
    /// property of construction rather than of a later graph walk: only rules
    /// already lowered are in scope, so a cycle cannot be built and a forward
    /// or self reference surfaces here instead. A variant that can never be
    /// constructed is a latent liability, not a safety net (#254).
    ///
    UnresolvedReference(String),
    /// A `match` that does not cover every variant of its scrutinee's sum.
    ///
    /// Declared in Stage B, where `check_exhaustive` can actually fire it —
    /// Stage A deliberately left it out rather than claim a check that did not
    /// run.
    NonExhaustiveMatch {
        sum: String,
        missing: Vec<String>,
    },
    /// A wildcard or binder arm at the top level of a `match`. Rejected so a
    /// default arm cannot silently swallow malformed input.
    DefaultArmNotAllowed,
    /// A `_` arm that is not the final arm of its `match`. Arms after a
    /// wildcard could never be reached.
    WildcardArmNotLast,
    /// A final `_` arm after explicit arms that already cover every variant of
    /// the scrutinee's sum: the wildcard can never be taken.
    UnreachableWildcardArm {
        sum: String,
    },
    /// A `e: List<T>` ascription that does not describe the expression it is
    /// attached to, or whose annotation is not an admitted `List<T>` form.
    AscriptionMismatch {
        expected: String,
        found: String,
    },
    /// A nested constructor pattern. Not in Stage A.
    NestedPatternNotAllowed,
    /// `/` (ADR-0042): the operator has an exact meaning — `Int / Int → Float`
    /// in the type-realization (`let`) lane — but `Float` values are not
    /// admitted in a finite-decision program, so the operator is refused here
    /// by name rather than silently rounded or coerced.
    DivisionNotAllowed,
    /// A float literal. v2 inherits v1's exclusion.
    FloatLiteralNotAllowed(String),
    /// An integer literal outside `i64`.
    IntegerOverflow(String),
    /// A surface form with no v2 lowering (`prove`, `why`, `audit`, `then`,
    /// `and`).
    Unsupported(String),
    /// A function was invoked with the wrong number of arguments.
    FunctionArityMismatch {
        func: String,
        expected: usize,
        found: usize,
    },
    /// A pattern contains duplicate match variable binders.
    DuplicateMatchBinder(String),
    /// A `sum`/`count`/`all`/`any`/`min`/`max`/`filter`/`map` call site did
    /// not have the required shape `form(list, x => expr)` (ADR-0037,
    /// ADR-0040): wrong arity is reported as [`Self::FunctionArityMismatch`]
    /// instead, so this is specifically a missing or malformed binder.
    ListFormShape {
        form: &'static str,
        detail: &'static str,
    },
    /// An ambiguous bare constructor reference matching multiple declared sum variants.
    AmbiguousConstructor {
        name: String,
        alternatives: Vec<String>,
    },
    /// A lambda (`x => expr`) reached lowering outside the one position that
    /// admits it: the second argument of a recognized fold/filter/map call
    /// (ADR-0037, ADR-0040). Lambdas are not first-class values.
    LambdaNotAllowed,
    /// A protected authority type cannot be constructed directly.
    ProtectedAuthorityType(String),
}

impl fmt::Display for L3V2LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProtectedAuthorityType(name) => {
                write!(
                    f,
                    "protected authority type cannot be constructed directly: {name}"
                )
            }
            Self::AmbiguousConstructor { name, alternatives } => {
                write!(
                    f,
                    "ambiguous constructor '{name}': qualified alternatives are [{}]",
                    alternatives.join(", ")
                )
            }
            Self::ProfileMismatch { expected, found } => {
                write!(
                    f,
                    "profile mismatch: expected '{expected}', found '{found}'"
                )
            }
            Self::ItemNotAllowed(item) => write!(f, "item not allowed in v2: {item}"),
            Self::UndeclaredDependency { rule, param } => {
                write!(f, "rule '{rule}' has undeclared dependency '{param}'")
            }
            Self::UndeclaredFactRead { rule, fact } => {
                write!(f, "rule '{rule}' reads undeclared fact '{fact}'")
            }
            Self::ForwardOrSelfDependency { rule, depends_on } => {
                write!(
                    f,
                    "rule '{rule}' has forward or self dependency on '{depends_on}'"
                )
            }
            Self::UnresolvedReference(name) => write!(f, "unresolved reference: {name}"),
            Self::NonExhaustiveMatch { sum, missing } => {
                write!(f, "non-exhaustive match on '{sum}', missing: {missing:?}")
            }
            Self::DefaultArmNotAllowed => write!(f, "default arm not allowed in match"),
            Self::WildcardArmNotLast => {
                write!(f, "wildcard arm '_' must be the last arm of a match")
            }
            Self::AscriptionMismatch { expected, found } => {
                write!(
                    f,
                    "type ascription mismatch: expected {expected}, found {found}"
                )
            }
            Self::UnreachableWildcardArm { sum } => write!(
                f,
                "unreachable wildcard arm: every variant of '{sum}' is already matched"
            ),
            Self::NestedPatternNotAllowed => write!(f, "nested pattern not allowed in match"),
            Self::DivisionNotAllowed => write!(f, "{}", division_not_admitted_reason()),
            Self::FloatLiteralNotAllowed(lit) => write!(f, "float literal not allowed: {lit}"),
            Self::IntegerOverflow(lit) => write!(f, "integer literal overflow: {lit}"),
            Self::Unsupported(feature) => write!(f, "unsupported feature: {feature}"),
            Self::FunctionArityMismatch {
                func,
                expected,
                found,
            } => {
                write!(
                    f,
                    "function '{func}' expected {expected} argument(s), found {found}"
                )
            }
            Self::DuplicateMatchBinder(name) => {
                write!(f, "duplicate match pattern binder: '{name}'")
            }
            Self::ListFormShape { form, detail } => {
                write!(
                    f,
                    "'{form}' requires the form '{form}(list, x => expr)': {detail}"
                )
            }
            Self::LambdaNotAllowed => write!(
                f,
                "a lambda 'x => expr' is fold/filter/map syntax only and cannot appear here"
            ),
        }
    }
}

impl std::error::Error for L3V2LowerError {}

/// Lower a module into a v2 plan, or reject it with the reason it falls
/// outside the fragment.
///
/// Deliberately total and side-effect free: this builds a plan, it does not
/// run one. Nothing here can mint a certificate.
pub fn lower_l3_plan_v2(module: &ast::Module, profile: &str) -> Result<L3PlanV2, L3V2LowerError> {
    if profile != L3_PROFILE_MARKER_V2 {
        return Err(L3V2LowerError::ProfileMismatch {
            expected: L3_PROFILE_MARKER_V2.to_string(),
            found: profile.to_string(),
        });
    }

    // Pass 0 — item admissibility. Every rejected item is named, never
    // dropped, which is the discipline v1 established in its §6.1.
    for item in &module.items {
        match item {
            ast::Item::Config(_) | ast::Item::Let(_) | ast::Item::Rule(_) => {}
            ast::Item::Fn(c) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("fn {}", c.name)))
            }
            ast::Item::Regime(r) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("regime {}", r.name)))
            }
            ast::Item::Show(_) => return Err(L3V2LowerError::ItemNotAllowed("show".to_string())),
            // Imports are resolved before lowering; one arriving here means
            // resolution was skipped.
            ast::Item::Use(path) | ast::Item::UseWorld(path) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("use {path}")))
            }
            ast::Item::Witness { name, .. } => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("witness {name}")))
            }
            ast::Item::Propose(p) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!(
                    "propose {}",
                    p.name
                )))
            }
            ast::Item::Commit(c) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("commit {}", c.name)))
            }
            ast::Item::Input(i) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("input {}", i.name)))
            }
            ast::Item::Decide(d) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("decide {}", d.name)))
            }
            ast::Item::Export(_) => {
                return Err(L3V2LowerError::ItemNotAllowed("export".to_string()))
            }
            ast::Item::RelInput(r) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!(
                    "rel input {}",
                    r.name
                )))
            }
            ast::Item::RelDerived(r) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!(
                    "rel derived {}",
                    r.name
                )))
            }
            ast::Item::Query(q) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("query {}", q.name)))
            }
            ast::Item::Newtype(n) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!(
                    "newtype {}",
                    n.name
                )))
            }
            ast::Item::TypeDef(t) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("type {}", t.name)))
            }
            ast::Item::Assume(name) => {
                return Err(L3V2LowerError::ItemNotAllowed(format!("assume {name}")))
            }
        }
    }

    // Names visible to a body, accumulated in declaration order so a forward
    // reference is a *rejection* rather than a silent resolution.
    let mut lets: BTreeSet<String> = BTreeSet::new();
    let mut rules_so_far: BTreeSet<String> = BTreeSet::new();
    // Every declared variant, for constructor application; and the nullary
    // subset, for a bare reference. A payload-bearing constructor is not a
    // value on its own, so the two are not interchangeable.
    let mut variants_of: BTreeMap<String, String> = BTreeMap::new();
    let mut nullary: BTreeMap<String, String> = BTreeMap::new();
    let mut items = Vec::new();

    for item in &module.items {
        match item {
            ast::Item::Config(c) => {
                if let ast::ConfigBody::Sum(variants) = &c.body {
                    for v in variants {
                        if NumericBuiltinV2::from_name(&v.name).is_some() {
                            return Err(L3V2LowerError::Unsupported(format!(
                                "constructor '{}' shadows a reserved numeric builtin",
                                v.name
                            )));
                        }
                        variants_of.insert(v.name.clone(), c.name.clone());
                        if v.params.is_empty() {
                            nullary.insert(v.name.clone(), c.name.clone());
                        }
                    }
                }
                // Carry the declaration's real shape. An empty stub here
                // would make the plan silently disagree with the module it
                // claims to be a lowering of — and Stage B's exhaustiveness
                // check reads exactly this.
                //
                // Payload TYPES are not resolved in Stage A (that is the
                // evaluator's business), so variant arities are carried and
                // their element types are left to Stage B rather than being
                // guessed here.
                let body = match &c.body {
                    ast::ConfigBody::Sum(variants) => L3ConfigBodyV2::Sum(
                        variants
                            .iter()
                            .map(|v| (v.name.clone(), v.params.len()))
                            .collect(),
                    ),
                    ast::ConfigBody::Record(fields) => {
                        L3ConfigBodyV2::Record(fields.iter().map(|f| f.name.clone()).collect())
                    }
                };
                items.push(L3PlanItemV2::Config(L3ConfigDeclV2 {
                    name: c.name.clone(),
                    body,
                }));
            }
            ast::Item::Let(l) => {
                let value = lower_expr_v2(
                    &l.value,
                    &lets,
                    &BTreeSet::new(),
                    &rules_so_far,
                    &nullary,
                    &variants_of,
                    &BTreeMap::new(),
                    false,
                    false,
                )?;
                lets.insert(l.name.clone());
                items.push(L3PlanItemV2::Let {
                    name: l.name.clone(),
                    value,
                });
            }
            ast::Item::Rule(r) => {
                // The parameter list IS the dependency list. Each parameter
                // names an earlier rule and binds that rule's committed fact,
                // so `depends_on` is DECLARED rather than extracted from the
                // body — the plan cannot disagree with what the body reads.
                //
                // A parameter here is not a schema variable: it names exactly
                // one rule and binds exactly one fact, so there is no
                // quantification domain to supply. ADR-0027 §7's grounding
                // problem is about parameters ranging over *values*, which v2
                // still does not have.
                let mut depends_on: Vec<String> = Vec::new();
                for param in &r.params {
                    if param.name == r.name {
                        return Err(L3V2LowerError::ForwardOrSelfDependency {
                            rule: r.name.clone(),
                            depends_on: param.name.clone(),
                        });
                    }
                    if !rules_so_far.contains(&param.name) {
                        return Err(L3V2LowerError::UndeclaredDependency {
                            rule: r.name.clone(),
                            param: param.name.clone(),
                        });
                    }
                    if !depends_on.contains(&param.name) {
                        depends_on.push(param.name.clone());
                    }
                }
                // Only the declared dependencies are readable in the body.
                let readable: BTreeSet<String> = depends_on.iter().cloned().collect();
                let body = lower_expr_v2(
                    &r.body,
                    &lets,
                    &BTreeSet::new(),
                    &readable,
                    &nullary,
                    &variants_of,
                    &BTreeMap::new(),
                    true,
                    false,
                )
                .map_err(|e| match e {
                    // A bare reference to a rule that exists but was not
                    // declared as a parameter: named as the undeclared
                    // read it is, rather than as an unresolved name.
                    L3V2LowerError::UnresolvedReference(n) if rules_so_far.contains(&n) => {
                        L3V2LowerError::UndeclaredFactRead {
                            rule: r.name.clone(),
                            fact: n,
                        }
                    }
                    other => other,
                })?;
                rules_so_far.insert(r.name.clone());
                items.push(L3PlanItemV2::Rule {
                    name: r.name.clone(),
                    body,
                    depends_on,
                });
            }
            _ => unreachable!("pass 0 admitted only config/let/rule"),
        }
    }

    Ok(L3PlanV2 {
        profile: profile.to_string(),
        format: L3_PLAN_FORMAT_V2,
        items,
    })
}

/// Validate and destructure a `form(list_expr, binder => body_expr)` call
/// site shared by `sum`/`count`/`all`/`any`/`min`/`max`/`filter`/`map`
/// (ADR-0037, ADR-0040). `form` is the reserved name that matched, supplied
/// by the caller so the diagnostic names it even though the callee is a
/// runtime `&String`.
fn expect_list_form<'a>(
    form: &'static str,
    args: &'a [ast::Expr],
) -> Result<(&'a ast::Expr, &'a str, &'a ast::Expr), L3V2LowerError> {
    if args.len() != 2 {
        return Err(L3V2LowerError::FunctionArityMismatch {
            func: form.to_string(),
            expected: 2,
            found: args.len(),
        });
    }
    match &args[1] {
        ast::Expr::Lambda { param, body } => Ok((&args[0], param.as_str(), body.as_ref())),
        _ => Err(L3V2LowerError::ListFormShape {
            form,
            detail: "expected a binder of the form `x => expr` as the second argument",
        }),
    }
}

/// Lower one surface expression into the v2 IR.
///
/// `in_rule` distinguishes a rule body — which may read earlier rules' facts —
/// from a `let` value, which may not: a `let` is a closed static binding, and
/// letting it depend on a committed fact would make plan construction depend
/// on run order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_expr_v2(
    e: &ast::Expr,
    lets: &BTreeSet<String>,
    locals: &BTreeSet<String>,
    rules: &BTreeSet<String>,
    nullary: &BTreeMap<String, String>,
    variants_of: &BTreeMap<String, String>,
    functions: &BTreeMap<String, usize>,
    in_rule: bool,
    helper_enabled: bool,
) -> Result<L3ExprV2, L3V2LowerError> {
    let empty_ambiguous = BTreeMap::new();
    lower_expr_v2_impl(
        e,
        lets,
        locals,
        rules,
        nullary,
        variants_of,
        functions,
        in_rule,
        helper_enabled,
        &empty_ambiguous,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_expr_v2_with_ambiguous(
    e: &ast::Expr,
    lets: &BTreeSet<String>,
    locals: &BTreeSet<String>,
    rules: &BTreeSet<String>,
    nullary: &BTreeMap<String, String>,
    variants_of: &BTreeMap<String, String>,
    functions: &BTreeMap<String, usize>,
    in_rule: bool,
    helper_enabled: bool,
    ambiguous_ctors: &BTreeMap<String, Vec<String>>,
) -> Result<L3ExprV2, L3V2LowerError> {
    lower_expr_v2_impl(
        e,
        lets,
        locals,
        rules,
        nullary,
        variants_of,
        functions,
        in_rule,
        helper_enabled,
        ambiguous_ctors,
    )
}

#[allow(clippy::too_many_arguments)]
fn lower_expr_v2_impl(
    e: &ast::Expr,
    lets: &BTreeSet<String>,
    locals: &BTreeSet<String>,
    rules: &BTreeSet<String>,
    nullary: &BTreeMap<String, String>,
    variants_of: &BTreeMap<String, String>,
    functions: &BTreeMap<String, usize>,
    in_rule: bool,
    helper_enabled: bool,
    ambiguous_ctors: &BTreeMap<String, Vec<String>>,
) -> Result<L3ExprV2, L3V2LowerError> {
    match e {
        ast::Expr::Num(s) => {
            if let Ok(n) = s.parse::<i64>() {
                Ok(L3ExprV2::Int(n))
            } else if s.parse::<f64>().is_ok() {
                Err(L3V2LowerError::FloatLiteralNotAllowed(s.clone()))
            } else {
                Err(L3V2LowerError::IntegerOverflow(s.clone()))
            }
        }
        ast::Expr::Str(s) => Ok(L3ExprV2::Str(s.clone())),
        ast::Expr::Bool(b) => Ok(L3ExprV2::Bool(*b)),
        ast::Expr::Var(name) => {
            if helper_enabled && locals.contains(name) {
                return Ok(L3ExprV2::LetRef(name.clone()));
            }
            if let Some(alts) = ambiguous_ctors.get(name) {
                return Err(L3V2LowerError::AmbiguousConstructor {
                    name: name.clone(),
                    alternatives: alts.clone(),
                });
            }
            if helper_enabled {
                // In helper-enabled lowering, parameters and match binders take lexical precedence.
                if locals.contains(name) {
                    return Ok(L3ExprV2::LetRef(name.clone()));
                }
                if let Some(sum) = nullary.get(name) {
                    if is_protected_authority_type(sum) || is_protected_authority_type(name) {
                        return Err(L3V2LowerError::ProtectedAuthorityType(name.clone()));
                    }
                    let simple_variant = name.rsplit_once("::").map(|(_, v)| v).unwrap_or(name);
                    return Ok(L3ExprV2::NullaryVariant {
                        nominal_sum: sum.clone(),
                        variant: simple_variant.to_string(),
                    });
                }
                if lets.contains(name) {
                    return Ok(L3ExprV2::LetRef(name.clone()));
                }
            } else {
                // Function-free profiles retain prior precedence: nullary constructors resolve first.
                if let Some(sum) = nullary.get(name) {
                    if is_protected_authority_type(sum) || is_protected_authority_type(name) {
                        return Err(L3V2LowerError::ProtectedAuthorityType(name.clone()));
                    }
                    let simple_variant = name.rsplit_once("::").map(|(_, v)| v).unwrap_or(name);
                    return Ok(L3ExprV2::NullaryVariant {
                        nominal_sum: sum.clone(),
                        variant: simple_variant.to_string(),
                    });
                }
                if locals.contains(name) || lets.contains(name) {
                    return Ok(L3ExprV2::LetRef(name.clone()));
                }
            }
            // The derivation form. Only a rule body may read a fact, and only
            // from a rule declared before it — so the dependency graph is
            // acyclic and order-respecting by construction rather than by a
            // later check.
            if rules.contains(name) {
                if !in_rule {
                    return Err(L3V2LowerError::UnresolvedReference(name.clone()));
                }
                return Ok(L3ExprV2::RuleFact(name.clone()));
            }
            Err(L3V2LowerError::UnresolvedReference(name.clone()))
        }
        ast::Expr::Field(base, field) => Ok(L3ExprV2::Field(
            Box::new(lower_expr_v2_impl(
                base,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?),
            field.clone(),
        )),
        ast::Expr::Record { config, fields } => {
            if is_protected_authority_type(config) {
                return Err(L3V2LowerError::ProtectedAuthorityType(config.clone()));
            }
            let mut out = Vec::new();
            for (name, value) in fields {
                out.push((
                    name.clone(),
                    lower_expr_v2_impl(
                        value,
                        lets,
                        locals,
                        rules,
                        nullary,
                        variants_of,
                        functions,
                        in_rule,
                        helper_enabled,
                        ambiguous_ctors,
                    )?,
                ));
            }
            out.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(L3ExprV2::Record {
                nominal_config: config.clone(),
                fields: out,
            })
        }
        ast::Expr::Call { func, args } => {
            // Native Date literal (Beta 1). The lowest-priority resolution of
            // the name `date`: any declared callable or constructor named
            // `date` keeps its meaning and its frozen identity.
            if func == "date"
                && !functions.contains_key(func)
                && !variants_of.contains_key(func)
                && args.len() == 1
            {
                if let ast::Expr::Str(text) = &args[0] {
                    return brix_canon::Date::parse_iso(text)
                        .map(L3ExprV2::Date)
                        .map_err(|e| {
                            L3V2LowerError::Unsupported(format!(
                                "invalid native Date literal {text:?}: {e}"
                            ))
                        });
                }
            }
            if let Some(op) = NumericBuiltinV2::from_name(func) {
                if args.len() != op.arity() {
                    return Err(L3V2LowerError::FunctionArityMismatch {
                        func: func.clone(),
                        expected: op.arity(),
                        found: args.len(),
                    });
                }
                let args = args
                    .iter()
                    .map(|a| {
                        lower_expr_v2_impl(
                            a,
                            lets,
                            locals,
                            rules,
                            nullary,
                            variants_of,
                            functions,
                            in_rule,
                            helper_enabled,
                            ambiguous_ctors,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                return Ok(L3ExprV2::NumericBuiltin(op, args));
            }

            // Reserved names resolve first and unconditionally. Nothing can
            // shadow them: a helper or constructor claiming one of these names
            // is refused where it is declared, so this branch is never a
            // silent override of something the author wrote.
            if let Some(op) = FoldOpV2::from_name(func) {
                let (list_expr, binder, body_expr) = expect_list_form(op.name(), args)?;
                let list = Box::new(lower_expr_v2_impl(
                    list_expr,
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
                let mut body_locals = locals.clone();
                body_locals.insert(binder.to_string());
                let body = Box::new(lower_expr_v2_impl(
                    body_expr,
                    lets,
                    &body_locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
                return Ok(L3ExprV2::Fold {
                    op,
                    list,
                    binder: binder.to_string(),
                    body,
                });
            }
            if func == "filter" {
                let (list_expr, binder, cond_expr) = expect_list_form("filter", args)?;
                let list = Box::new(lower_expr_v2_impl(
                    list_expr,
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
                let mut body_locals = locals.clone();
                body_locals.insert(binder.to_string());
                let cond = Box::new(lower_expr_v2_impl(
                    cond_expr,
                    lets,
                    &body_locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
                return Ok(L3ExprV2::Filter {
                    list,
                    binder: binder.to_string(),
                    cond,
                });
            }
            if func == "map" {
                let (list_expr, binder, body_expr) = expect_list_form("map", args)?;
                let list = Box::new(lower_expr_v2_impl(
                    list_expr,
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
                let mut body_locals = locals.clone();
                body_locals.insert(binder.to_string());
                let body = Box::new(lower_expr_v2_impl(
                    body_expr,
                    lets,
                    &body_locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
                return Ok(L3ExprV2::Map {
                    list,
                    binder: binder.to_string(),
                    body,
                });
            }
            if func == "len" {
                if args.len() != 1 {
                    return Err(L3V2LowerError::FunctionArityMismatch {
                        func: func.clone(),
                        expected: 1,
                        found: args.len(),
                    });
                }
                let inner = lower_expr_v2_impl(
                    &args[0],
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?;
                return Ok(L3ExprV2::Len(Box::new(inner)));
            }
            if func == "distinct" {
                if args.len() != 1 {
                    return Err(L3V2LowerError::FunctionArityMismatch {
                        func: func.clone(),
                        expected: 1,
                        found: args.len(),
                    });
                }
                let inner = lower_expr_v2_impl(
                    &args[0],
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?;
                return Ok(L3ExprV2::Distinct(Box::new(inner)));
            }
            if func == "only" {
                if args.len() != 1 {
                    return Err(L3V2LowerError::FunctionArityMismatch {
                        func: func.clone(),
                        expected: 1,
                        found: args.len(),
                    });
                }
                let inner = lower_expr_v2_impl(
                    &args[0],
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?;
                return Ok(L3ExprV2::Only(Box::new(inner)));
            }
            if let Some(op) = DivModOpV2::from_name(func) {
                if args.len() != 2 {
                    return Err(L3V2LowerError::FunctionArityMismatch {
                        func: func.clone(),
                        expected: 2,
                        found: args.len(),
                    });
                }
                let mut out = Vec::new();
                for a in args {
                    out.push(lower_expr_v2_impl(
                        a,
                        lets,
                        locals,
                        rules,
                        nullary,
                        variants_of,
                        functions,
                        in_rule,
                        helper_enabled,
                        ambiguous_ctors,
                    )?);
                }
                let mut it = out.into_iter();
                let lhs = it.next().expect("arity checked above");
                let rhs = it.next().expect("arity checked above");
                return Ok(L3ExprV2::IntDivMod(op, Box::new(lhs), Box::new(rhs)));
            }
            if let Some(alts) = ambiguous_ctors.get(func) {
                return Err(L3V2LowerError::AmbiguousConstructor {
                    name: func.clone(),
                    alternatives: alts.clone(),
                });
            }
            if is_protected_authority_type(func)
                || func == "Satisfied"
                || func == "Violated"
                || func == "Unknown"
                || func.ends_with("::Satisfied")
                || func.ends_with("::Violated")
                || func.ends_with("::Unknown")
            {
                return Err(L3V2LowerError::ProtectedAuthorityType(func.clone()));
            }
            if let Some(sum) = variants_of.get(func).cloned() {
                if is_protected_authority_type(&sum) {
                    return Err(L3V2LowerError::ProtectedAuthorityType(func.clone()));
                }
                let mut out = Vec::new();
                for a in args {
                    out.push(lower_expr_v2_impl(
                        a,
                        lets,
                        locals,
                        rules,
                        nullary,
                        variants_of,
                        functions,
                        in_rule,
                        helper_enabled,
                        ambiguous_ctors,
                    )?);
                }
                let simple_variant = func.rsplit_once("::").map(|(_, v)| v).unwrap_or(func);
                Ok(L3ExprV2::Ctor {
                    nominal_sum: sum,
                    variant: simple_variant.to_string(),
                    args: out,
                })
            } else if let Some(&expected_arity) = functions.get(func) {
                if args.len() != expected_arity {
                    return Err(L3V2LowerError::FunctionArityMismatch {
                        func: func.clone(),
                        expected: expected_arity,
                        found: args.len(),
                    });
                }
                let mut out = Vec::new();
                for a in args {
                    out.push(lower_expr_v2_impl(
                        a,
                        lets,
                        locals,
                        rules,
                        nullary,
                        variants_of,
                        functions,
                        in_rule,
                        helper_enabled,
                        ambiguous_ctors,
                    )?);
                }
                Ok(L3ExprV2::Call {
                    func: func.clone(),
                    args: out,
                })
            } else {
                Err(L3V2LowerError::UnresolvedReference(func.clone()))
            }
        }
        ast::Expr::Bin { op, lhs, rhs } => {
            let l = Box::new(lower_expr_v2_impl(
                lhs,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?);
            let r = Box::new(lower_expr_v2_impl(
                rhs,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?);
            match op {
                ast::BinOp::Add => Ok(L3ExprV2::Arith(ArithOpV2::Add, l, r)),
                ast::BinOp::Sub => Ok(L3ExprV2::Arith(ArithOpV2::Sub, l, r)),
                ast::BinOp::Mul => Ok(L3ExprV2::Arith(ArithOpV2::Mul, l, r)),
                ast::BinOp::Div => {
                    if matches!((&*l, &*r), (L3ExprV2::Int(_), L3ExprV2::Int(_))) {
                        Err(L3V2LowerError::DivisionNotAllowed)
                    } else {
                        Ok(L3ExprV2::Arith(ArithOpV2::Div, l, r))
                    }
                }
                ast::BinOp::Lt => Ok(L3ExprV2::Cmp(CmpOpV2::Lt, l, r)),
                ast::BinOp::Le => Ok(L3ExprV2::Cmp(CmpOpV2::Le, l, r)),
                ast::BinOp::Gt => Ok(L3ExprV2::Cmp(CmpOpV2::Gt, l, r)),
                ast::BinOp::Ge => Ok(L3ExprV2::Cmp(CmpOpV2::Ge, l, r)),
                ast::BinOp::Eq => Ok(L3ExprV2::Cmp(CmpOpV2::Eq, l, r)),
                ast::BinOp::Ne => Ok(L3ExprV2::Cmp(CmpOpV2::Ne, l, r)),
                ast::BinOp::AndAnd => Ok(L3ExprV2::And(l, r)),
                ast::BinOp::OrOr => Ok(L3ExprV2::Or(l, r)),
                ast::BinOp::In => Ok(L3ExprV2::In(l, r)),
                ast::BinOp::Then | ast::BinOp::And => Err(L3V2LowerError::Unsupported(
                    "witness composition has no executable meaning in v2".to_string(),
                )),
            }
        }
        ast::Expr::Match {
            scrutinee, arms, ..
        } => {
            let s = Box::new(lower_expr_v2_impl(
                scrutinee,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?);
            let mut out = Vec::new();
            let last_arm = arms.len().saturating_sub(1);
            for (arm_index, arm) in arms.iter().enumerate() {
                let pat = match &arm.pattern {
                    ast::Pattern::Ctor { name, args } => {
                        if let Some(alts) = ambiguous_ctors.get(name) {
                            return Err(L3V2LowerError::AmbiguousConstructor {
                                name: name.clone(),
                                alternatives: alts.clone(),
                            });
                        }
                        let mut binders = Vec::new();
                        let mut seen_binders = BTreeSet::new();
                        for a in args {
                            match a {
                                ast::Pattern::Wildcard => binders.push(None),
                                ast::Pattern::Var(x) => {
                                    if helper_enabled && !seen_binders.insert(x.clone()) {
                                        return Err(L3V2LowerError::DuplicateMatchBinder(
                                            x.clone(),
                                        ));
                                    }
                                    binders.push(Some(x.clone()));
                                }
                                ast::Pattern::Ctor { .. } => {
                                    return Err(L3V2LowerError::NestedPatternNotAllowed);
                                }
                            }
                        }
                        let simple_variant = name.rsplit_once("::").map(|(_, v)| v).unwrap_or(name);
                        let nominal = if name == "true" || name == "false" {
                            Some("Bool".to_string())
                        } else {
                            nullary.get(name).or_else(|| variants_of.get(name)).cloned()
                        };
                        L3PatternV2::Ctor {
                            nominal_sum: nominal.clone(),
                            // Qualified patterns retain their nominal owner.
                            // Legacy bare patterns keep their frozen encoding.
                            variant: if name.contains("::") {
                                let nom = nominal.ok_or_else(|| {
                                    L3V2LowerError::UnresolvedReference(name.clone())
                                })?;
                                format!("{nom}::{simple_variant}")
                            } else {
                                simple_variant.to_string()
                            },
                            binders,
                        }
                    }
                    // A single *final* `_` is the one admitted catch-all (it
                    // binds nothing). A variable binder at the top level would
                    // bind the whole scrutinee, which has no meaning here, and
                    // stays refused; so does a `_` that is not last.
                    ast::Pattern::Wildcard if arm_index == last_arm => L3PatternV2::Wildcard,
                    ast::Pattern::Wildcard => {
                        return Err(L3V2LowerError::WildcardArmNotLast);
                    }
                    ast::Pattern::Var(_) => {
                        return Err(L3V2LowerError::DefaultArmNotAllowed);
                    }
                };
                // The arm's binders are in scope in its body. Without this,
                // `match b { MkBox(v) => v }` reports `v` unresolved — the
                // pattern binds it and the body could not see it.
                let mut arm_locals = locals.clone();
                if let L3PatternV2::Ctor { binders, .. } = &pat {
                    for b in binders.iter().flatten() {
                        arm_locals.insert(b.clone());
                    }
                }
                out.push((
                    pat,
                    lower_expr_v2_impl(
                        &arm.body,
                        lets,
                        &arm_locals,
                        rules,
                        nullary,
                        variants_of,
                        functions,
                        in_rule,
                        helper_enabled,
                        ambiguous_ctors,
                    )?,
                ));
            }
            Ok(L3ExprV2::Match {
                scrutinee: s,
                arms: out,
            })
        }
        ast::Expr::Not(inner) => {
            let expr = Box::new(lower_expr_v2_impl(
                inner,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?);
            Ok(L3ExprV2::Not(expr))
        }
        ast::Expr::Prove(_) => Err(L3V2LowerError::Unsupported("prove".to_string())),
        ast::Expr::Why(_) => Err(L3V2LowerError::Unsupported("why".to_string())),
        ast::Expr::Audit(_) => Err(L3V2LowerError::Unsupported("audit".to_string())),
        // A lambda reaches lowering directly only when it appears somewhere
        // other than the recognized second argument of a fold/filter/map
        // call — every valid occurrence is consumed structurally above,
        // before recursing. Lambdas are fold syntax only (ADR-0037): they
        // cannot escape, be stored, or be passed as ordinary function values.
        ast::Expr::Lambda { .. } => Err(L3V2LowerError::LambdaNotAllowed),
        ast::Expr::ListLit(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(lower_expr_v2_impl(
                    item,
                    lets,
                    locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?);
            }
            Ok(L3ExprV2::ListLit(out))
        }
        ast::Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            let mut gen_locals = locals.clone();
            let mut out_generators = Vec::with_capacity(generators.len());
            for (binder, source) in generators {
                let source_lowered = lower_expr_v2_impl(
                    source,
                    lets,
                    &gen_locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?;
                out_generators.push((binder.clone(), source_lowered));
                // A later generator or the `where` clause may reference an
                // earlier binder — the join case ADR-0040 names — so each
                // binder joins scope before the next generator's source is
                // lowered.
                gen_locals.insert(binder.clone());
            }
            let where_lowered = match where_clause {
                Some(w) => Some(Box::new(lower_expr_v2_impl(
                    w,
                    lets,
                    &gen_locals,
                    rules,
                    nullary,
                    variants_of,
                    functions,
                    in_rule,
                    helper_enabled,
                    ambiguous_ctors,
                )?)),
                None => None,
            };
            let yield_lowered = Box::new(lower_expr_v2_impl(
                yield_expr,
                lets,
                &gen_locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?);
            Ok(L3ExprV2::Comprehension {
                generators: out_generators,
                where_clause: where_lowered,
                yield_expr: yield_lowered,
            })
        }
        ast::Expr::AnonRecord(_) => {
            Err(L3V2LowerError::Unsupported("anonymous record".to_string()))
        }
        ast::Expr::Validate { ty, arg } => {
            let target_name = match ty.as_ref() {
                ast::Ty::Named(name) => name.clone(),
                ast::Ty::App(name, _) => name.clone(),
                other => return Err(L3V2LowerError::Unsupported(format!("validate<{other:?}>"))),
            };
            let unqualified = target_name.rsplit("::").next().unwrap_or(&target_name);
            if unqualified != "DocumentedStep" && unqualified != "RuntimeOutcome" {
                return Err(L3V2LowerError::Unsupported(format!(
                    "validate<{target_name}>: only DocumentedStep and RuntimeOutcome are admitted"
                )));
            }
            let lowered_arg = lower_expr_v2_impl(
                arg,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?;
            Ok(L3ExprV2::Validate {
                target_type: unqualified.to_string(),
                arg: Box::new(lowered_arg),
            })
        }
        ast::Expr::Ascribe { expr, ty } => {
            // Only `List<T>` is admitted as an ascription; that is what gives a
            // bare `[]` an element type. The annotation is checked against the
            // lowered expression and then erased: the plan, its canonical
            // bytes and the evaluated value are exactly those of the
            // unannotated expression, so old identities cannot move.
            let element = match ty.as_ref() {
                ast::Ty::App(name, args) if name == "List" && args.len() == 1 => &args[0],
                other => {
                    return Err(L3V2LowerError::AscriptionMismatch {
                        expected: "List<T>".to_string(),
                        found: format!("{other:?}"),
                    })
                }
            };
            let element_schema = ast_ty_to_schema_type(element)?;
            let inner = lower_expr_v2_impl(
                expr,
                lets,
                locals,
                rules,
                nullary,
                variants_of,
                functions,
                in_rule,
                helper_enabled,
                ambiguous_ctors,
            )?;
            let is_redundant = check_list_ascription(&inner, &element_schema)?;
            if is_redundant {
                Ok(inner)
            } else {
                Ok(L3ExprV2::Ascribe {
                    expr: Box::new(inner),
                    element: element_schema,
                })
            }
        }
        ast::Expr::CollectTake { .. } => Err(L3V2LowerError::Unsupported(
            "grouped collect take".to_string(),
        )),
    }
}

// ---------------------------------------------------------------------------
// Stage B — the evaluator (ADR-0027 §10)
// ---------------------------------------------------------------------------

/// A v2 value: what a rule body evaluates to, and what a committed fact
/// carries.
///
/// Record and constructor identity include the declaring nominal config, so
/// structurally identical values from different declarations never collapse —
/// the discipline v1 established for `L3ValueV1`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum L3ValueV2 {
    Int(i64),
    Str(String),
    Bool(bool),
    Ctor {
        nominal_sum: String,
        variant: String,
        args: Vec<L3ValueV2>,
    },
    Record {
        nominal_config: String,
        fields: Vec<(String, L3ValueV2)>,
    },
    /// A bounded list value (ADR-0037, ADR-0040). Elements carry their own
    /// nominal identity as usual; the list itself has none — it is a
    /// structural sequence, in evaluation order.
    ///
    /// Shared, not owned: reading a list input or fact, or binding it in a
    /// fold, costs a reference-count increment rather than a deep copy.
    /// Equality, ordering, and every canonical encoding depend only on the
    /// elements.
    List(Arc<[L3ValueV2]>),
    F64(brix_canon::FiniteF64),
    Decimal(brix_canon::Decimal),
    /// A validated native calendar date (Beta 1).
    Date(brix_canon::Date),
}

/// Why an evaluation could not produce a value.
///
/// **Every variant is a refusal, never a weaker result.** ADR-0027 §9 requires
/// a runtime fault to surface as `Unknown(EvaluationFault)` through a
/// distinguished path — never as an empty frontier, never as quiescence, and
/// never as a refutation. Absence of a value is not evidence of anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalFault {
    /// Checked arithmetic overflowed.
    ///
    /// Not wrapped, not saturated, not truncated (ADR-0027 §9.7). A wrapping
    /// result would be a *false record*: the fact would claim a value the
    /// arithmetic did not produce.
    Overflow(ArithOpV2),
    /// A binding or fact that is not in scope at evaluation time.
    Unbound(String),
    /// A field projected from something that is not a record, or a field the
    /// record does not have.
    NoSuchField(String),
    /// A `match` whose scrutinee matched no arm.
    ///
    /// Reachable only if exhaustiveness was not established — which is why
    /// `check_exhaustive` exists and runs before a plan is accepted.
    NoMatchingArm,
    /// An operator applied to operands of the wrong shape.
    ///
    /// Total rather than a panic: the evaluator must stay total on any plan it
    /// is handed, including one whose types were never checked.
    OperandShape(&'static str),
    /// A division or modulo by zero (ADR-0035).
    ///
    /// Its own variant rather than an `Overflow`: the quotient does not exist
    /// at all, which is a different fact from one that exists and does not
    /// fit.
    DivisionByZero(DivModOpV2),
    /// A quotient that is mathematically defined but does not fit in `i64`
    /// (ADR-0035) — reachable only at `i64::MIN / -1`.
    ///
    /// `mod_euclid` never raises this: its result is bounded by `|b|`, so
    /// `mod_euclid(i64::MIN, -1)` is `0` rather than a fault.
    DivisionOverflow(DivModOpV2),
    /// A function call exceeded the maximum call stack depth.
    CallDepthExceeded { limit: usize, func: String },
    /// Evaluation exceeded maximum allowed computational steps.
    ResourceExhausted { limit: usize, detail: String },
    /// A contract violation at function call boundary.
    ContractViolation {
        func: String,
        param: Option<String>,
        expected: Box<str>,
        found: Box<str>,
        path: Option<Box<str>>,
    },
    /// `min`/`max` of an empty list (ADR-0040). Never a default value: an
    /// empty aggregate has no minimum or maximum to report, so this is a
    /// typed evaluation fault rather than `0` or any other placeholder.
    EmptyAggregate(FoldOpV2),
    /// `only(xs)` over a list that does not hold exactly one element
    /// (checkpoint 3 / R9). Carries the actual cardinality; like
    /// [`Self::EmptyAggregate`] it is never replaced by a default value.
    NotSingleton { found: usize },
    /// An invalid numeric value, overflow, zero divisor, or inexact decimal result.
    Numeric(String),
}

impl fmt::Display for EvalFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow(op) => write!(f, "arithmetic overflow ({op:?})"),
            Self::Numeric(detail) => write!(f, "numeric fault: {detail}"),
            Self::Unbound(name) => write!(f, "unbound identifier: {name}"),
            Self::NoSuchField(field) => write!(f, "no such field: {field}"),
            Self::NoMatchingArm => write!(f, "no matching arm in match expression"),
            Self::OperandShape(detail) => write!(f, "operand shape error: {detail}"),
            Self::DivisionByZero(op) => {
                write!(f, "division by zero in {}", op.name())
            }
            Self::DivisionOverflow(op) => {
                write!(f, "quotient does not fit in Int in {}", op.name())
            }
            Self::CallDepthExceeded { limit, func } => {
                write!(f, "call depth limit ({limit}) exceeded calling '{func}'")
            }
            Self::ResourceExhausted { limit, detail } => {
                write!(f, "resource limit ({limit}) exhausted: {detail}")
            }
            Self::NotSingleton { found } => {
                write!(f, "only() requires exactly one element, found {found}")
            }
            Self::ContractViolation {
                func,
                param,
                expected,
                found,
                path,
            } => {
                let location = path
                    .as_deref()
                    .map(|p| format!(" at {p}"))
                    .unwrap_or_default();
                if let Some(p) = param {
                    write!(
                        f,
                        "contract violation in function '{func}' for parameter '{p}'{location}: expected {expected}, found {found}"
                    )
                } else {
                    write!(
                        f,
                        "return contract violation in function '{func}'{location}: expected {expected}, found {found}"
                    )
                }
            }
            Self::EmptyAggregate(op) => {
                write!(f, "{}() of an empty list has no value", op.name())
            }
        }
    }
}

impl std::error::Error for EvalFault {}

/// Status of an entry in the documentary evidence registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentaryDisposition {
    Satisfied,
    Violated(String),
    Unknown(String),
}

/// A single documentary evidence record inside an immutable [`DocumentarySnapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentaryEntry {
    pub evidence_id: String,
    pub content_digest: Digest,
    pub evidence_kind: String,
    pub authority_scope: String,
    pub disposition: DocumentaryDisposition,
}

/// An immutable snapshot of documentary evidence records verified against an
/// independently supplied expected snapshot digest before admission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentarySnapshot {
    entries: BTreeMap<String, DocumentaryEntry>,
}

impl DocumentarySnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_entry(mut self, entry: DocumentaryEntry) -> Self {
        self.insert(entry);
        self
    }

    pub fn insert(&mut self, entry: DocumentaryEntry) {
        self.entries.insert(entry.evidence_id.clone(), entry);
    }

    pub fn entries(&self) -> &BTreeMap<String, DocumentaryEntry> {
        &self.entries
    }

    pub fn get(&self, evidence_id: &str) -> Option<&DocumentaryEntry> {
        self.entries.get(evidence_id)
    }

    /// Canonical digest over all documentary entries in key order.
    pub fn digest(&self) -> Digest {
        let mut w = CanonWriter::new();
        w.write_tag("brix.evidence.documentary-snapshot@1");
        w.write_uint(self.entries.len() as u64);
        for (id, entry) in &self.entries {
            w.write_str(id);
            w.write_str(&entry.evidence_id);
            w.write_bytes(entry.content_digest.as_bytes());
            w.write_str(&entry.evidence_kind);
            w.write_str(&entry.authority_scope);
            match &entry.disposition {
                DocumentaryDisposition::Satisfied => w.write_uint(0),
                DocumentaryDisposition::Violated(reason) => {
                    w.write_uint(1);
                    w.write_str(reason);
                }
                DocumentaryDisposition::Unknown(reason) => {
                    w.write_uint(2);
                    w.write_str(reason);
                }
            }
        }
        w.digest(Domain::Snapshot)
    }
}

pub const ADMITTED_DOCUMENTED_STEP_KINDS: &[&str] = &[
    "documentary",
    "documented-step",
    "policy-clause",
    "standard-clause",
    "regulatory-clause",
    "specification",
    "audit-record",
    "attestation",
    "checklist-item",
    "certification",
    "approval",
    "sign-off",
];

pub fn is_admitted_documented_step_kind(kind: &str) -> bool {
    let k = kind.to_ascii_lowercase();
    if k.contains("runtime") || k.contains("decision") || k.contains("outcome") {
        return false;
    }
    ADMITTED_DOCUMENTED_STEP_KINDS.contains(&k.as_str())
}

pub fn is_admitted_documented_step_scope(scope: &str) -> bool {
    let s = scope.to_ascii_lowercase();
    if s.is_empty()
        || s == "any"
        || s == "*"
        || s == "none"
        || s.contains("runtime")
        || s.contains("decision")
        || s.contains("outcome")
    {
        return false;
    }
    true
}

fn parse_digest_hex(hex: &str) -> Option<Digest> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        *byte = ((hi << 4) | lo) as u8;
    }
    Some(Digest::from_bytes(out))
}

/// Complete runtime claim target fields extracted from an input record passed to
/// `validate<RuntimeOutcome>(...)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeClaimQuery {
    pub decide: String,
    pub entity: String,
    pub world: Digest,
    pub program: Option<Digest>,
    pub revision: u64,
    pub revision_digest: Option<Digest>,
    pub candidate: String,
    pub result: Digest,
    pub caller: Option<String>,
    pub release: String,
    pub grants: Vec<String>,
}

/// Verified documentary and runtime evidence registry.
///
/// `Default::default()` and `new()` construct an **empty** registry with no
/// built-in fixture URIs or runtime claims.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentaryRegistry {
    snapshot: Option<(DocumentarySnapshot, Digest)>,
    runtime_claims: Vec<crate::evidence::VerifiedDecisionClaim>,
}

/// Trusted embedding boundary for runtime claims. Implementations are part of
/// the host's trusted computing base, not evidence supplied by a Brix program.
/// Production hosts should use brix-kb's opaque VerifiedDecisionEvidence,
/// whose private fields are created only after complete independent replay.
/// Implementing this trait is an explicit host trust decision; it does not mint
/// a verified handle. Neither input decoding nor validate<T> implements it.
pub trait TrustedRuntimeEvidenceProvider {
    fn runtime_claim(&self) -> &crate::evidence::VerifiedDecisionClaim;
}

impl DocumentaryRegistry {
    /// Install a claim from a trusted host adapter. Do not implement an adapter
    /// over unverified input; use the brix-kb verifier's handle and admit_into.
    pub fn admit_trusted_runtime_provider(
        &mut self,
        provider: &impl TrustedRuntimeEvidenceProvider,
    ) {
        let claim = provider.runtime_claim();
        if !self.runtime_claims.contains(claim) {
            self.runtime_claims.push(claim.clone());
            self.runtime_claims.sort();
        }
    }

    /// Construct an empty registry with no documentary snapshot and no runtime claims.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a registry from an immutable documentary snapshot after verifying
    /// its canonical digest against `expected_digest`.
    pub fn from_snapshot(
        snapshot: DocumentarySnapshot,
        expected_digest: Digest,
    ) -> Result<Self, String> {
        let mut reg = Self::new();
        reg.with_verified_snapshot(snapshot, expected_digest)?;
        Ok(reg)
    }

    /// Load an immutable documentary snapshot after verifying `snapshot.digest() == expected_digest`.
    pub fn with_verified_snapshot(
        &mut self,
        snapshot: DocumentarySnapshot,
        expected_digest: Digest,
    ) -> Result<(), String> {
        let actual = snapshot.digest();
        if actual != expected_digest {
            return Err(format!(
                "documentary snapshot digest mismatch: expected {}, found {}",
                expected_digest.to_hex(),
                actual.to_hex()
            ));
        }
        self.snapshot = Some((snapshot, expected_digest));
        Ok(())
    }

    /// Retired prototype admission API. Prototype handles are always refused;
    /// use brix-kb VerifiedDecisionEvidence::admit_into after complete replay.
    pub fn admit_runtime_evidence(
        &mut self,
        evidence: crate::evidence::VerifiedDecisionEvidence,
    ) -> Result<(), String> {
        if !evidence.authentic()
            || evidence.receipt().authority != crate::evidence::Authority::RuntimeCheck
        {
            return Err("unauthentic or non-runtime decision evidence rejected".to_string());
        }
        self.runtime_claims.push(evidence.claim().clone());
        Ok(())
    }

    /// Canonical identity of this evidence environment (`None` when completely empty).
    pub fn environment_digest(&self) -> Option<Digest> {
        if self.snapshot.is_none() && self.runtime_claims.is_empty() {
            return None;
        }
        let mut w = CanonWriter::new();
        w.write_tag("brix.evidence.environment@1");
        match &self.snapshot {
            Some((_, snap_digest)) => {
                w.write_uint(1);
                w.write_bytes(snap_digest.as_bytes());
            }
            None => w.write_uint(0),
        }
        w.write_uint(self.runtime_claims.len() as u64);
        for c in &self.runtime_claims {
            w.write_bytes(c.world.as_bytes());
            w.write_bytes(c.program.as_bytes());
            w.write_uint(c.revision);
            w.write_bytes(c.revision_digest.as_bytes());
            w.write_str(&c.decide);
            w.write_str(&c.entity);
            w.write_str(&c.candidate);
            w.write_bytes(c.value_digest.as_bytes());
            match &c.caller {
                Some(caller) => {
                    w.write_uint(1);
                    w.write_str(caller);
                }
                None => w.write_uint(0),
            }
            w.write_str(&c.release);
            w.write_uint(c.grants.len() as u64);
            for g in &c.grants {
                w.write_str(g);
            }
        }
        Some(w.digest(Domain::Snapshot))
    }

    /// Resolve a documentary evidence reference in the checked snapshot and verify its kind and scope.
    pub fn lookup_documentary(
        &self,
        uri: &str,
        expected_kind: Option<&str>,
        expected_scope: Option<&str>,
    ) -> Result<&DocumentaryEntry, DocumentaryDisposition> {
        if !uri.starts_with("doc://") {
            return Err(DocumentaryDisposition::Unknown(format!(
                "invalid or untrusted documentary uri scheme: {uri}"
            )));
        }
        let Some((snapshot, _)) = &self.snapshot else {
            return Err(DocumentaryDisposition::Unknown(format!(
                "no verified documentary registry snapshot loaded while resolving {uri}"
            )));
        };
        let Some(entry) = snapshot.get(uri) else {
            return Err(DocumentaryDisposition::Unknown(format!(
                "documentary evidence uri not found in verified snapshot: {uri}"
            )));
        };
        match &entry.disposition {
            DocumentaryDisposition::Unknown(reason) => {
                return Err(DocumentaryDisposition::Unknown(reason.clone()));
            }
            DocumentaryDisposition::Violated(reason) => {
                return Err(DocumentaryDisposition::Violated(reason.clone()));
            }
            DocumentaryDisposition::Satisfied => {}
        }
        if entry.evidence_kind.is_empty() || entry.authority_scope.is_empty() {
            return Err(DocumentaryDisposition::Violated(format!(
                "documentary snapshot entry '{uri}' has empty kind or authority scope"
            )));
        }
        if !is_admitted_documented_step_kind(&entry.evidence_kind)
            || !is_admitted_documented_step_scope(&entry.authority_scope)
        {
            return Err(DocumentaryDisposition::Violated(format!(
                "documentary snapshot entry '{uri}' kind '{}' / scope '{}' is not admitted as DocumentedStep authority",
                entry.evidence_kind, entry.authority_scope
            )));
        }
        let Some(kind) = expected_kind else {
            return Err(DocumentaryDisposition::Violated(format!(
                "documentary evidence reference for '{uri}' is missing required evidence kind"
            )));
        };
        if !is_admitted_documented_step_kind(kind) {
            return Err(DocumentaryDisposition::Violated(format!(
                "evidence kind '{kind}' is not admitted as DocumentedStep authority"
            )));
        }
        if kind != entry.evidence_kind {
            return Err(DocumentaryDisposition::Violated(format!(
                "documentary evidence kind mismatch for '{uri}': expected '{}', found '{kind}'",
                entry.evidence_kind
            )));
        }
        let Some(scope) = expected_scope else {
            return Err(DocumentaryDisposition::Violated(format!(
                "documentary evidence reference for '{uri}' is missing required authority scope"
            )));
        };
        if !is_admitted_documented_step_scope(scope) {
            return Err(DocumentaryDisposition::Violated(format!(
                "authority scope '{scope}' is not admitted as DocumentedStep authority"
            )));
        }
        if scope != entry.authority_scope {
            return Err(DocumentaryDisposition::Violated(format!(
                "documentary authority scope mismatch for '{uri}': expected '{}', found '{scope}'",
                entry.authority_scope
            )));
        }
        Ok(entry)
    }

    /// Look up an admitted runtime decision claim matching the exact qualified decision,
    /// entity, world, revision, result digest, caller, release, and grants.
    pub fn lookup_runtime_claim(
        &self,
        query: &RuntimeClaimQuery,
    ) -> Result<&crate::evidence::VerifiedDecisionClaim, DocumentaryDisposition> {
        if !query.decide.contains("::") {
            return Err(DocumentaryDisposition::Unknown(format!(
                "runtime decision name '{}' must be fully qualified",
                query.decide
            )));
        }
        // Locate admitted evidence for the exact (decide, entity, world, revision) subject.
        let Some(admitted) = self.runtime_claims.iter().find(|c| {
            c.decide == query.decide
                && c.entity == query.entity
                && c.world == query.world
                && c.revision == query.revision
        }) else {
            return Err(DocumentaryDisposition::Unknown(format!(
                "runtime decision evidence for ({}, entity={}, world={}, rev={}) not found in verified registry",
                query.decide,
                query.entity,
                query.world.to_hex(),
                query.revision
            )));
        };

        let Some(expected_prog) = query.program else {
            return Err(DocumentaryDisposition::Unknown(
                "runtime decision claim query is missing required program digest pin".to_string(),
            ));
        };
        if admitted.program != expected_prog {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime program digest mismatch for ({}, {}): admitted {}, claimed {}",
                query.decide,
                query.entity,
                admitted.program.to_hex(),
                expected_prog.to_hex()
            )));
        }
        let Some(expected_rev_digest) = query.revision_digest else {
            return Err(DocumentaryDisposition::Unknown(
                "runtime decision claim query is missing required revision digest pin".to_string(),
            ));
        };
        if admitted.revision_digest != expected_rev_digest {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime revision digest mismatch for ({}, {}): admitted {}, claimed {}",
                query.decide,
                query.entity,
                admitted.revision_digest.to_hex(),
                expected_rev_digest.to_hex()
            )));
        }

        // Check every predicate / result / authority field against the admitted claim.
        if admitted.candidate != query.candidate {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime candidate mismatch for ({}, {}): admitted '{}', claimed '{}'",
                query.decide, query.entity, admitted.candidate, query.candidate
            )));
        }
        if admitted.value_digest != query.result {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime result digest mismatch for ({}, {}): admitted {}, claimed {}",
                query.decide,
                query.entity,
                admitted.value_digest.to_hex(),
                query.result.to_hex()
            )));
        }
        if admitted.caller != query.caller {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime caller mismatch for ({}, {}): admitted {:?}, claimed {:?}",
                query.decide, query.entity, admitted.caller, query.caller
            )));
        }
        if admitted.release != query.release {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime release mismatch for ({}, {}): admitted '{}', claimed '{}'",
                query.decide, query.entity, admitted.release, query.release
            )));
        }
        if admitted.grants != query.grants {
            return Err(DocumentaryDisposition::Violated(format!(
                "runtime grants mismatch for ({}, {}): admitted {:?}, claimed {:?}",
                query.decide, query.entity, admitted.grants, query.grants
            )));
        }

        Ok(admitted)
    }
}

/// The bindings an evaluation runs under: prior `let` values, and the facts
/// earlier rules have committed.
///
/// The two are separate on purpose. A `let` is a closed static binding fixed
/// when the plan is built; a fact exists only once its rule has committed, and
/// reading one is precisely what ⟨D-DERIVE⟩ admits.
#[derive(Clone, Debug, Default)]
pub struct EvalEnv {
    // Inputs, lets, and facts are fixed for a whole evaluation and shared
    // behind `Arc`, so the per-element environment a fold, filter, map, or
    // match arm builds copies only `locals`, not every value in scope.
    inputs: Arc<BTreeMap<String, L3ValueV2>>,
    lets: Arc<BTreeMap<String, L3ValueV2>>,
    facts: Arc<BTreeMap<String, L3ValueV2>>,
    locals: BTreeMap<String, L3ValueV2>,
    /// Steps spent so far by every evaluation in the enclosing run, if the
    /// caller bounds a whole run (see [`MAX_RUN_STEPS`]).
    run_work: Option<Arc<std::sync::atomic::AtomicUsize>>,
    functions: Arc<BTreeMap<String, L3FunctionDef>>,
    schemas: Arc<BTreeMap<String, L3Schema>>,
    documentary_registry: Arc<DocumentaryRegistry>,
    checked_constructors: bool,
}

impl EvalEnv {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_input(mut self, name: impl Into<String>, v: L3ValueV2) -> Self {
        Arc::make_mut(&mut self.inputs).insert(name.into(), v);
        self
    }

    pub fn with_let(mut self, name: impl Into<String>, v: L3ValueV2) -> Self {
        Arc::make_mut(&mut self.lets).insert(name.into(), v);
        self
    }

    pub fn with_fact(mut self, rule: impl Into<String>, v: L3ValueV2) -> Self {
        Arc::make_mut(&mut self.facts).insert(rule.into(), v);
        self
    }

    pub fn with_function(mut self, name: impl Into<String>, def: L3FunctionDef) -> Self {
        let mut map = (*self.functions).clone();
        map.insert(name.into(), def);
        self.functions = Arc::new(map);
        self
    }

    /// Share one work counter across every evaluation that uses this
    /// environment (or a clone of it), bounding their total steps by
    /// [`MAX_RUN_STEPS`].
    pub fn with_run_work(mut self, counter: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        self.run_work = Some(counter);
        self
    }

    pub fn with_functions(mut self, functions: Arc<BTreeMap<String, L3FunctionDef>>) -> Self {
        self.functions = functions;
        self
    }

    pub fn with_schemas(mut self, schemas: Arc<BTreeMap<String, L3Schema>>) -> Self {
        self.schemas = schemas;
        self
    }

    /// Attach an already-owned immutable row binding map without cloning its values.
    pub(crate) fn with_shared_lets(mut self, lets: Arc<BTreeMap<String, L3ValueV2>>) -> Self {
        self.lets = lets;
        self
    }

    pub fn with_documentary_registry(mut self, registry: Arc<DocumentaryRegistry>) -> Self {
        self.documentary_registry = registry;
        self
    }

    pub fn documentary_registry(&self) -> &DocumentaryRegistry {
        &self.documentary_registry
    }

    pub fn documentary_registry_arc(&self) -> Arc<DocumentaryRegistry> {
        self.documentary_registry.clone()
    }

    /// World values must be well-typed even when an intermediate constructor
    /// is consumed by a field projection or match rather than returned.
    pub(crate) fn with_checked_constructors(mut self) -> Self {
        self.checked_constructors = true;
        self
    }

    /// Bound external inputs in the environment.
    pub fn inputs(&self) -> &BTreeMap<String, L3ValueV2> {
        &self.inputs
    }

    /// Registered functions in the environment.
    pub fn functions(&self) -> &Arc<BTreeMap<String, L3FunctionDef>> {
        &self.functions
    }

    pub fn schemas(&self) -> &Arc<BTreeMap<String, L3Schema>> {
        &self.schemas
    }

    /// Whether every rule in `deps` has committed a fact — the eligibility
    /// condition ⟨D-DERIVE⟩ states.
    pub fn satisfies(&self, deps: &[String]) -> bool {
        deps.iter().all(|d| self.facts.contains_key(d))
    }

    /// Bind a name into the local scope (function parameters, `match`-arm
    /// binders). Mirrors exactly what [`eval_internal_body`]'s `Call` and
    /// `Match` cases already do to `locals` inline; exposed so an
    /// explanation builder can reconstruct the identical scope a helper
    /// body or taken arm actually ran under, without duplicating evaluation
    /// logic. Never consulted by `eval` itself beyond the `locals` map it
    /// already reads — purely a scope-construction helper.
    pub(crate) fn with_local(mut self, name: impl Into<String>, v: L3ValueV2) -> Self {
        self.locals.insert(name.into(), v);
        self
    }

    /// Whether `name` resolves through the local scope (a function
    /// parameter or `match`-arm binder) — never a top-level `let`, rule
    /// fact, or external input.
    ///
    /// Provenance only, for an explanation to decide whether a reference is
    /// "already shown" via its call/arm site or is a top-level fact worth
    /// listing on its own. Never used to decide a *value*, so it cannot
    /// change evaluation semantics.
    pub(crate) fn is_local(&self, name: &str) -> bool {
        self.locals.contains_key(name)
    }

    /// Whether `name` resolves to a top-level `let` binding (and is not
    /// shadowed by a local). See [`Self::is_local`].
    pub(crate) fn is_let_binding(&self, name: &str) -> bool {
        !self.locals.contains_key(name) && self.lets.contains_key(name)
    }

    /// Whether `name` resolves to a bound external input (and is not
    /// shadowed by a local). See [`Self::is_local`].
    pub(crate) fn is_bound_input(&self, name: &str) -> bool {
        !self.locals.contains_key(name)
            && !self.lets.contains_key(name)
            && self.inputs.contains_key(name)
    }
}

/// Evaluate a v2 expression to a value.
///
/// **Big-step, and deliberately so.** A rule body evaluates atomically inside
/// one commit, which is what keeps every committed step *realizing* and leaves
/// `𝒢_τ = ∅` — so ⟨D-TAUZERO⟩ and the O(Δ) gate carry over from v1 unchanged
/// (ADR-0027 §2 erratum). A small-step machine would put administrative steps
/// in the journal and forfeit both, to guard a non-termination case
/// ⟨D-DERIVE⟩ has already made unreachable.
///
/// Operands evaluate **left to right**, which is ABI: it fixes which fault a
/// program with two faulty operands reports.
/// Execution bounds tracker for function-enabled evaluations (ADR-0032).
#[derive(Clone, Debug)]
struct EvalBudget {
    pub steps: usize,
    pub max_steps: usize,
    pub recursion_depth: usize,
    pub max_recursion_depth: usize,
    pub call_depth: usize,
    pub max_call_depth: usize,
    pub allocated_nodes: usize,
    pub max_nodes: usize,
    pub allocated_bytes: usize,
    pub max_bytes: usize,
    pub max_value_depth: usize,
    run_work: Option<Arc<std::sync::atomic::AtomicUsize>>,
    unflushed_steps: usize,
}

impl Default for EvalBudget {
    fn default() -> Self {
        Self {
            steps: 0,
            max_steps: MAX_CALL_STEPS,
            recursion_depth: 0,
            max_recursion_depth: MAX_EVAL_RECURSION_DEPTH,
            call_depth: 0,
            max_call_depth: MAX_CALL_DEPTH,
            allocated_nodes: 0,
            max_nodes: MAX_EVAL_VALUE_NODES,
            allocated_bytes: 0,
            max_bytes: MAX_EVAL_VALUE_BYTES,
            max_value_depth: MAX_VALUE_DEPTH,
            run_work: None,
            unflushed_steps: 0,
        }
    }
}

impl EvalBudget {
    /// Charge reading or binding a value the evaluation already holds: one
    /// step of work, and nothing against the allocation budgets. Lists are
    /// shared ([`L3ValueV2::List`]) and any other copy is transient, so
    /// counting reads as allocation would refuse a join of two list inputs
    /// on memory it never keeps. Newly built values are charged in full by
    /// [`Self::charge_value`].
    fn charge_clone(&mut self, _val: &L3ValueV2) -> Result<(), EvalFault> {
        self.tick_step()
    }

    fn charge_allocation(&mut self, nodes: usize, bytes: usize) -> Result<(), EvalFault> {
        if nodes > self.max_nodes.saturating_sub(self.allocated_nodes) {
            return Err(EvalFault::ResourceExhausted {
                limit: self.max_nodes,
                detail: "value node budget exhausted".into(),
            });
        }
        if bytes > self.max_bytes.saturating_sub(self.allocated_bytes) {
            return Err(EvalFault::ResourceExhausted {
                limit: self.max_bytes,
                detail: "value byte budget exhausted".into(),
            });
        }
        self.allocated_nodes += nodes;
        self.allocated_bytes += bytes;
        Ok(())
    }

    /// Charge a newly built value in full: its node count, byte size, and
    /// depth, walked iteratively so a deep value cannot overflow the stack.
    fn charge_value(&mut self, val: &L3ValueV2, depth: usize) -> Result<(), EvalFault> {
        let mut stack: Vec<(&L3ValueV2, usize)> = vec![(val, depth)];
        let mut count = 0usize;
        let mut bytes = 0usize;
        let mut max_depth_seen = 1usize;

        while let Some((node, depth)) = stack.pop() {
            if depth > max_depth_seen {
                max_depth_seen = depth;
            }
            if max_depth_seen > self.max_value_depth {
                return Err(EvalFault::ResourceExhausted {
                    limit: self.max_value_depth,
                    detail: format!(
                        "value nesting depth limit exceeded ({max_depth_seen} > {})",
                        self.max_value_depth
                    ),
                });
            }
            count += 1;
            if self.allocated_nodes + count > self.max_nodes {
                return Err(EvalFault::ResourceExhausted {
                    limit: self.max_nodes,
                    detail: format!(
                        "value node allocation limit exceeded ({} > {})",
                        self.allocated_nodes + count,
                        self.max_nodes
                    ),
                });
            }

            match node {
                L3ValueV2::Int(_)
                | L3ValueV2::Bool(_)
                | L3ValueV2::F64(_)
                | L3ValueV2::Decimal(_)
                | L3ValueV2::Date(_) => {
                    bytes += 8;
                }
                L3ValueV2::Str(s) => {
                    bytes += 8 + s.len();
                }
                L3ValueV2::Ctor {
                    args,
                    nominal_sum,
                    variant,
                } => {
                    bytes += 16 + nominal_sum.len() + variant.len();
                    for a in args {
                        stack.push((a, depth + 1));
                    }
                }
                L3ValueV2::Record {
                    fields,
                    nominal_config,
                } => {
                    bytes += 16 + nominal_config.len();
                    for (f, v) in fields {
                        bytes += f.len();
                        stack.push((v, depth + 1));
                    }
                }
                L3ValueV2::List(items) => {
                    bytes += 16;
                    for item in items.iter() {
                        stack.push((item, depth + 1));
                    }
                }
            }

            if self.allocated_bytes + bytes > self.max_bytes {
                return Err(EvalFault::ResourceExhausted {
                    limit: self.max_bytes,
                    detail: format!(
                        "value byte allocation limit exceeded ({} > {})",
                        self.allocated_bytes + bytes,
                        self.max_bytes
                    ),
                });
            }
        }

        self.allocated_nodes += count;
        self.allocated_bytes += bytes;
        Ok(())
    }

    pub fn tick_step(&mut self) -> Result<(), EvalFault> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return Err(EvalFault::ResourceExhausted {
                limit: self.max_steps,
                detail: "evaluation step limit exceeded".to_string(),
            });
        }
        self.unflushed_steps += 1;
        if self.unflushed_steps >= RUN_WORK_FLUSH_STEPS {
            self.flush_run_work()?;
        }
        Ok(())
    }

    /// Add this evaluation's unreported steps to the shared run counter and
    /// fail once the run as a whole passes [`MAX_RUN_STEPS`].
    fn flush_run_work(&mut self) -> Result<(), EvalFault> {
        let pending = std::mem::take(&mut self.unflushed_steps);
        let Some(counter) = &self.run_work else {
            return Ok(());
        };
        let total = counter
            .fetch_add(pending, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(pending);
        if total > MAX_RUN_STEPS {
            return Err(EvalFault::ResourceExhausted {
                limit: MAX_RUN_STEPS,
                detail: "run step limit exceeded".to_string(),
            });
        }
        Ok(())
    }
}

/// Evaluate a v2 expression to a value.
///
/// **Big-step, and deliberately so.** A rule body evaluates atomically inside
/// one commit, which is what keeps every committed step *realizing* and leaves
/// `𝒢_τ = ∅` — so ⟨D-TAUZERO⟩ and the O(Δ) gate carry over from v1 unchanged
/// (ADR-0027 §2 erratum). A small-step machine would put administrative steps
/// in the journal and forfeit both, to guard a non-termination case
/// ⟨D-DERIVE⟩ has already made unreachable.
///
/// Operands evaluate **left to right**, which is ABI: it fixes which fault a
/// program with two faulty operands reports.
pub fn eval(e: &L3ExprV2, env: &EvalEnv) -> Result<L3ValueV2, EvalFault> {
    if env.functions.is_empty() && env.schemas.is_empty() && !expr_has_list_form(e) {
        // No helpers in scope and no list/relational form anywhere in `e`:
        // nothing here can recurse through a `Call`, and there is no
        // cartesian-product-shaped multiplier either, so the fast, unbudgeted
        // path this profile has always used is unchanged.
        let mut budget = None;
        return eval_internal(e, env, &mut budget, None);
    }
    eval_with_budget(e, env, None).map(|(val, _)| val)
}

/// Evaluate a v2 expression to a value with explicit step limit and step accounting.
pub fn eval_with_budget(
    e: &L3ExprV2,
    env: &EvalEnv,
    max_steps: Option<usize>,
) -> Result<(L3ValueV2, usize), EvalFault> {
    let steps_counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let steps_c = steps_counter.clone();
    let max = max_steps.unwrap_or(MAX_CALL_STEPS);
    let budgeted = move || {
        let mut budget = Some(EvalBudget {
            max_steps: max,
            run_work: env.run_work.clone(),
            ..EvalBudget::default()
        });
        let value = eval_internal(e, env, &mut budget, None)?;
        let spent = budget.as_ref().map_or(0, |b| b.steps);
        steps_c.store(spent, std::sync::atomic::Ordering::Relaxed);
        budget.as_mut().map_or(Ok(()), EvalBudget::flush_run_work)?;
        Ok(value)
    };
    let value = if env.functions.is_empty() {
        budgeted()?
    } else {
        with_eval_stack(budgeted).unwrap_or_else(|| {
            Err(EvalFault::ResourceExhausted {
                limit: EVAL_THREAD_STACK_BYTES,
                detail: "the bounded evaluation thread could not run".to_string(),
            })
        })?
    };
    let steps = steps_counter.load(std::sync::atomic::Ordering::Relaxed);
    Ok((value, steps))
}

/// Whether `e` reaches a list/relational form anywhere in its tree
/// (ADR-0037, ADR-0040).
///
/// A finite-decision program without functions or nominal schemas otherwise
/// runs with no evaluator work budget at all, exactly reproducing its
/// pre-ADR-0032 behavior. List iteration can multiply the work a *bounded*
/// expression performs well past its own static node count — a large
/// cartesian product is the sharpest case — so any expression that reaches
/// one of these forms must have the shared budget active regardless of
/// whether it also uses functions or schemas. Programs that use none of these
/// forms are unaffected: this returns `false` for exactly the expressions
/// [`eval`] treated as unbounded before this change.
fn expr_has_list_form(e: &L3ExprV2) -> bool {
    match e {
        L3ExprV2::Fold { .. }
        | L3ExprV2::Filter { .. }
        | L3ExprV2::Map { .. }
        | L3ExprV2::Comprehension { .. }
        | L3ExprV2::ListLit(_)
        | L3ExprV2::In(..)
        | L3ExprV2::Len(_)
        | L3ExprV2::Distinct(_)
        | L3ExprV2::Only(_)
        | L3ExprV2::Ascribe { .. } => true,
        L3ExprV2::Int(_)
        | L3ExprV2::Str(_)
        | L3ExprV2::Bool(_)
        | L3ExprV2::Date(_)
        | L3ExprV2::LetRef(_)
        | L3ExprV2::RuleFact(_)
        | L3ExprV2::NullaryVariant { .. } => false,
        L3ExprV2::Ctor { args, .. }
        | L3ExprV2::Call { args, .. }
        | L3ExprV2::NumericBuiltin(_, args) => args.iter().any(expr_has_list_form),
        L3ExprV2::Record { fields, .. } => fields.iter().any(|(_, v)| expr_has_list_form(v)),
        L3ExprV2::Field(base, _) | L3ExprV2::Not(base) | L3ExprV2::Validate { arg: base, .. } => {
            expr_has_list_form(base)
        }
        L3ExprV2::Arith(_, a, b)
        | L3ExprV2::Cmp(_, a, b)
        | L3ExprV2::IntDivMod(_, a, b)
        | L3ExprV2::And(a, b)
        | L3ExprV2::Or(a, b) => expr_has_list_form(a) || expr_has_list_form(b),
        L3ExprV2::Match { scrutinee, arms } => {
            expr_has_list_form(scrutinee) || arms.iter().any(|(_, body)| expr_has_list_form(body))
        }
    }
}

fn numeric_fault(error: brix_canon::NumericError) -> EvalFault {
    EvalFault::Numeric(error.to_string())
}

/// Arithmetic never coerces values between numeric domains.
pub(crate) fn eval_numeric_arith(
    op: ArithOpV2,
    x: L3ValueV2,
    y: L3ValueV2,
) -> Result<L3ValueV2, EvalFault> {
    use brix_canon::{decimal_add, decimal_div_exact, decimal_mul, decimal_sub};
    match (x, y) {
        (L3ValueV2::Int(x), L3ValueV2::Int(y)) => {
            let result = match op {
                ArithOpV2::Add => x.checked_add(y),
                ArithOpV2::Sub => x.checked_sub(y),
                ArithOpV2::Mul => x.checked_mul(y),
                ArithOpV2::Div => {
                    return Err(EvalFault::OperandShape(
                        "Int division requires div_floor, div_ceil, or div_half_even",
                    ))
                }
            };
            result.map(L3ValueV2::Int).ok_or(EvalFault::Overflow(op))
        }
        (L3ValueV2::F64(x), L3ValueV2::F64(y)) => {
            let result = match op {
                ArithOpV2::Add => x.checked_add(y),
                ArithOpV2::Sub => x.checked_sub(y),
                ArithOpV2::Mul => x.checked_mul(y),
                ArithOpV2::Div => x.checked_div(y),
            };
            result.map(L3ValueV2::F64).map_err(numeric_fault)
        }
        (L3ValueV2::Decimal(x), L3ValueV2::Decimal(y)) => {
            let result = match op {
                ArithOpV2::Add => decimal_add(x, y),
                ArithOpV2::Sub => decimal_sub(x, y),
                ArithOpV2::Mul => decimal_mul(x, y),
                ArithOpV2::Div => decimal_div_exact(x, y),
            };
            result.map(L3ValueV2::Decimal).map_err(numeric_fault)
        }
        _ => Err(EvalFault::OperandShape(
            "arithmetic requires operands of the same numeric type",
        )),
    }
}

fn numeric_order(x: &L3ValueV2, y: &L3ValueV2) -> Result<std::cmp::Ordering, EvalFault> {
    match (x, y) {
        (L3ValueV2::Int(x), L3ValueV2::Int(y)) => Ok(x.cmp(y)),
        (L3ValueV2::F64(x), L3ValueV2::F64(y)) => Ok(x.cmp(y)),
        (L3ValueV2::Decimal(x), L3ValueV2::Decimal(y)) => Ok(x.cmp(y)),
        // Native Date: validated ISO order is chronological (owner D-CMP-1).
        (L3ValueV2::Date(x), L3ValueV2::Date(y)) => Ok(x.cmp(y)),
        _ => Err(EvalFault::OperandShape(
            "ordering requires operands of the same numeric type",
        )),
    }
}

pub(crate) fn eval_numeric_builtin(
    op: NumericBuiltinV2,
    args: &[L3ValueV2],
) -> Result<L3ValueV2, EvalFault> {
    use brix_canon::{decimal_div_round, decimal_from_i64, decimal_neg, decimal_parse, FiniteF64};
    match (op, args) {
        (NumericBuiltinV2::F64, [L3ValueV2::Str(text)]) => text
            .parse::<FiniteF64>()
            .map(L3ValueV2::F64)
            .map_err(numeric_fault),
        (NumericBuiltinV2::Decimal, [L3ValueV2::Str(text)]) => decimal_parse(text)
            .map(L3ValueV2::Decimal)
            .map_err(numeric_fault),
        (NumericBuiltinV2::F64FromInt, [L3ValueV2::Int(value)]) => {
            Ok(L3ValueV2::F64(FiniteF64::from_i64(*value)))
        }
        (NumericBuiltinV2::DecimalFromInt, [L3ValueV2::Int(value)]) => {
            Ok(L3ValueV2::Decimal(decimal_from_i64(*value)))
        }
        (
            NumericBuiltinV2::DecimalDiv,
            [L3ValueV2::Decimal(a), L3ValueV2::Decimal(b), L3ValueV2::Int(scale), L3ValueV2::Str(mode)],
        ) => {
            let scale = u8::try_from(*scale)
                .ok()
                .filter(|scale| *scale <= 18)
                .ok_or_else(|| EvalFault::Numeric("decimal scale must be in 0..=18".into()))?;
            decimal_div_round(*a, *b, scale, mode)
                .map(L3ValueV2::Decimal)
                .map_err(numeric_fault)
        }
        (NumericBuiltinV2::F64Neg, [L3ValueV2::F64(value)]) => value
            .checked_neg()
            .map(L3ValueV2::F64)
            .map_err(numeric_fault),
        (NumericBuiltinV2::DecimalNeg, [L3ValueV2::Decimal(value)]) => decimal_neg(*value)
            .map(L3ValueV2::Decimal)
            .map_err(numeric_fault),
        _ => Err(EvalFault::OperandShape(
            "invalid numeric builtin argument types or arity",
        )),
    }
}

fn eval_internal(
    e: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    if let Some(b) = budget.as_mut() {
        b.tick_step()?;
        b.recursion_depth += 1;
        if b.recursion_depth > b.max_recursion_depth {
            b.recursion_depth -= 1;
            return Err(EvalFault::CallDepthExceeded {
                limit: b.max_recursion_depth,
                func: current_func
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "<eval>".to_string()),
            });
        }
    }

    let res = eval_internal_body(e, env, budget, current_func);

    if let Some(b) = budget.as_mut() {
        b.recursion_depth = b.recursion_depth.saturating_sub(1);
    }

    res
}

fn eval_internal_body(
    e: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    match e {
        L3ExprV2::Int(n) => Ok(L3ValueV2::Int(*n)),
        L3ExprV2::Str(s) => {
            if let Some(b) = budget.as_mut() {
                b.charge_allocation(1, s.len())?;
            }
            Ok(L3ValueV2::Str(s.clone()))
        }
        L3ExprV2::Bool(b) => Ok(L3ValueV2::Bool(*b)),
        L3ExprV2::Date(d) => Ok(L3ValueV2::Date(*d)),
        L3ExprV2::LetRef(name) => {
            let val = env
                .locals
                .get(name)
                .or_else(|| env.lets.get(name))
                .or_else(|| env.inputs.get(name))
                .ok_or_else(|| EvalFault::Unbound(name.clone()))?;
            if let Some(b) = budget.as_mut() {
                b.charge_clone(val)?;
            }
            Ok(val.clone())
        }
        L3ExprV2::RuleFact(rule) => {
            let val = env
                .facts
                .get(rule)
                .ok_or_else(|| EvalFault::Unbound(rule.clone()))?;
            if let Some(b) = budget.as_mut() {
                b.charge_clone(val)?;
            }
            Ok(val.clone())
        }
        L3ExprV2::NullaryVariant {
            nominal_sum,
            variant,
        } => {
            if let Some(b) = budget.as_mut() {
                b.charge_allocation(1, nominal_sum.len() + variant.len())?;
            }
            {
                let value = L3ValueV2::Ctor {
                    nominal_sum: nominal_sum.clone(),
                    variant: variant.clone(),
                    args: Vec::new(),
                };
                if env.checked_constructors && !nominal_sum.is_empty() {
                    validate_l3_value(
                        &value,
                        &L3SchemaType::Named(nominal_sum.clone()),
                        &env.schemas,
                        "<constructor>",
                    )
                    .map_err(|detail| EvalFault::ContractViolation {
                        func: nominal_sum.clone(),
                        param: None,
                        expected: "declared constructor shape".into(),
                        found: detail.into(),
                        path: None,
                    })?;
                }
                Ok(value)
            }
        }
        L3ExprV2::Ctor {
            nominal_sum,
            variant,
            args,
        } => {
            if let Some(b) = budget.as_mut() {
                b.charge_allocation(
                    1,
                    nominal_sum.len()
                        + variant.len()
                        + args.len().saturating_mul(std::mem::size_of::<L3ValueV2>()),
                )?;
            }
            let mut out = Vec::with_capacity(args.len());
            for a in args {
                let value = eval_internal(a, env, budget, current_func)?;
                if let Some(b) = budget.as_mut() {
                    b.charge_value(&value, 2)?;
                }
                out.push(value);
            }
            {
                let value = L3ValueV2::Ctor {
                    nominal_sum: nominal_sum.clone(),
                    variant: variant.clone(),
                    args: out,
                };
                if env.checked_constructors && !nominal_sum.is_empty() {
                    validate_l3_value(
                        &value,
                        &L3SchemaType::Named(nominal_sum.clone()),
                        &env.schemas,
                        "<constructor>",
                    )
                    .map_err(|detail| EvalFault::ContractViolation {
                        func: nominal_sum.clone(),
                        param: None,
                        expected: "declared constructor shape".into(),
                        found: detail.into(),
                        path: None,
                    })?;
                }
                Ok(value)
            }
        }
        L3ExprV2::Record {
            nominal_config,
            fields,
        } => {
            if let Some(b) = budget.as_mut() {
                b.charge_allocation(
                    1,
                    nominal_config.len()
                        + fields
                            .len()
                            .saturating_mul(std::mem::size_of::<(String, L3ValueV2)>()),
                )?;
            }
            let mut out = Vec::with_capacity(fields.len());
            for (name, expr) in fields {
                if let Some(b) = budget.as_mut() {
                    b.charge_allocation(0, name.len())?;
                }
                let value = eval_internal(expr, env, budget, current_func)?;
                if let Some(b) = budget.as_mut() {
                    b.charge_value(&value, 2)?;
                }
                out.push((name.clone(), value));
            }
            {
                let value = L3ValueV2::Record {
                    nominal_config: nominal_config.clone(),
                    fields: out,
                };
                if env.checked_constructors && !nominal_config.is_empty() {
                    validate_l3_value(
                        &value,
                        &L3SchemaType::Named(nominal_config.clone()),
                        &env.schemas,
                        "<constructor>",
                    )
                    .map_err(|detail| EvalFault::ContractViolation {
                        func: nominal_config.clone(),
                        param: None,
                        expected: "declared constructor shape".into(),
                        found: detail.into(),
                        path: None,
                    })?;
                }
                Ok(value)
            }
        }
        L3ExprV2::Field(base, field) => match eval_internal(base, env, budget, current_func)? {
            L3ValueV2::Record { fields, .. } => fields
                .into_iter()
                .find(|(n, _)| n == field)
                .map(|(_, v)| v)
                .ok_or_else(|| EvalFault::NoSuchField(field.clone())),
            _ => Err(EvalFault::NoSuchField(field.clone())),
        },
        L3ExprV2::Arith(op, a, b) => {
            let (x, y) = (
                eval_internal(a, env, budget, current_func)?,
                eval_internal(b, env, budget, current_func)?,
            );
            eval_numeric_arith(*op, x, y)
        }
        L3ExprV2::Cmp(op, a, b) => {
            let (x, y) = (
                eval_internal(a, env, budget, current_func)?,
                eval_internal(b, env, budget, current_func)?,
            );
            // Numeric domains never coerce, including equality. Existing
            // nonnumeric structural equality retains its historical behavior.
            if (matches!(
                x,
                L3ValueV2::F64(_) | L3ValueV2::Decimal(_) | L3ValueV2::Date(_)
            ) || matches!(
                y,
                L3ValueV2::F64(_) | L3ValueV2::Decimal(_) | L3ValueV2::Date(_)
            )) && type_of_value(&x) != type_of_value(&y)
            {
                return Err(EvalFault::OperandShape(
                    "comparison requires operands of the same numeric type",
                ));
            }
            let out = match op {
                CmpOpV2::Eq => x == y,
                CmpOpV2::Ne => x != y,
                _ => {
                    let ordering = numeric_order(&x, &y)?;
                    match op {
                        CmpOpV2::Lt => ordering.is_lt(),
                        CmpOpV2::Le => ordering.is_le(),
                        CmpOpV2::Gt => ordering.is_gt(),
                        CmpOpV2::Ge => ordering.is_ge(),
                        CmpOpV2::Eq | CmpOpV2::Ne => unreachable!("handled above"),
                    }
                }
            };
            Ok(L3ValueV2::Bool(out))
        }
        L3ExprV2::And(a, b) => {
            let val_a = eval_internal(a, env, budget, current_func)?;
            let L3ValueV2::Bool(bool_a) = val_a else {
                return Err(EvalFault::OperandShape(
                    "logical AND requires Bool operands",
                ));
            };
            if !bool_a {
                return Ok(L3ValueV2::Bool(false));
            }
            let val_b = eval_internal(b, env, budget, current_func)?;
            let L3ValueV2::Bool(bool_b) = val_b else {
                return Err(EvalFault::OperandShape(
                    "logical AND requires Bool operands",
                ));
            };
            Ok(L3ValueV2::Bool(bool_b))
        }
        L3ExprV2::Or(a, b) => {
            let val_a = eval_internal(a, env, budget, current_func)?;
            let L3ValueV2::Bool(bool_a) = val_a else {
                return Err(EvalFault::OperandShape("logical OR requires Bool operands"));
            };
            if bool_a {
                return Ok(L3ValueV2::Bool(true));
            }
            let val_b = eval_internal(b, env, budget, current_func)?;
            let L3ValueV2::Bool(bool_b) = val_b else {
                return Err(EvalFault::OperandShape("logical OR requires Bool operands"));
            };
            Ok(L3ValueV2::Bool(bool_b))
        }
        L3ExprV2::NumericBuiltin(op, args) => {
            if args.len() != op.arity() {
                return Err(EvalFault::OperandShape("numeric builtin arity mismatch"));
            }
            let args = args
                .iter()
                .map(|a| eval_internal(a, env, budget, current_func))
                .collect::<Result<Vec<_>, _>>()?;
            eval_numeric_builtin(*op, &args)
        }
        L3ExprV2::IntDivMod(op, a, b) => {
            let (x, y) = (
                eval_internal(a, env, budget, current_func)?,
                eval_internal(b, env, budget, current_func)?,
            );
            let (L3ValueV2::Int(x), L3ValueV2::Int(y)) = (x, y) else {
                return Err(EvalFault::OperandShape(
                    "integer division requires Int operands",
                ));
            };
            eval_div_mod(*op, x, y).map(L3ValueV2::Int)
        }
        L3ExprV2::Not(a) => {
            let val_a = eval_internal(a, env, budget, current_func)?;
            let L3ValueV2::Bool(bool_a) = val_a else {
                return Err(EvalFault::OperandShape("logical NOT requires Bool operand"));
            };
            Ok(L3ValueV2::Bool(!bool_a))
        }
        L3ExprV2::Match { scrutinee, arms } => {
            let v = eval_internal(scrutinee, env, budget, current_func)?;
            let args = match &v {
                L3ValueV2::Ctor { args, .. } => args.as_slice(),
                L3ValueV2::Bool(_) => [].as_slice(),
                _ => return Err(EvalFault::OperandShape("match requires a sum value")),
            };
            // A wildcard must not swallow a constructor of another nominal
            // type. Resolve and enforce the expected nominal regardless of spelling.
            let expected_nominal = arms.iter().find_map(|(pat, _)| match pat {
                L3PatternV2::Ctor {
                    nominal_sum,
                    variant,
                    ..
                } => nominal_sum
                    .as_deref()
                    .or_else(|| variant.rsplit_once("::").map(|(owner, _)| owner)),
                L3PatternV2::Wildcard => None,
            });
            if let Some(expected_nominal) = expected_nominal {
                match &v {
                    L3ValueV2::Ctor { nominal_sum, .. }
                        if !nominal_matches(nominal_sum, expected_nominal) =>
                    {
                        return Err(EvalFault::OperandShape(
                            "match scrutinee belongs to a different sum than its arms",
                        ));
                    }
                    L3ValueV2::Bool(_) if expected_nominal != "Bool" => {
                        return Err(EvalFault::OperandShape(
                            "match scrutinee belongs to a different sum than its arms",
                        ));
                    }
                    _ => {}
                }
            }
            for (pat, body) in arms {
                let binders = match pat {
                    L3PatternV2::Ctor { binders, .. } => {
                        if !pat.matches_value(&v) {
                            continue;
                        }
                        binders
                    }
                    // Final catch-all: binds nothing, matches the validated sum
                    // value that reached this point.
                    L3PatternV2::Wildcard => {
                        return eval_internal(body, env, budget, current_func);
                    }
                };
                if binders.len() != args.len() {
                    return Err(EvalFault::OperandShape("constructor arity mismatch"));
                }
                // Cloning the environment copies only `locals`; inputs, lets,
                // and facts are shared (see `EvalEnv`).
                if let Some(b) = budget.as_mut() {
                    for (name, value) in env.locals.iter() {
                        b.charge_allocation(0, name.len())?;
                        b.charge_clone(value)?;
                    }
                }
                let mut arm_env = env.clone();
                for (b, a) in binders.iter().zip(args.iter()) {
                    if let Some(name) = b {
                        if let Some(b_budget) = budget.as_mut() {
                            b_budget.charge_clone(a)?;
                        }
                        arm_env.locals.insert(name.clone(), a.clone());
                    }
                }
                return eval_internal(body, &arm_env, budget, current_func);
            }
            Err(EvalFault::NoMatchingArm)
        }
        L3ExprV2::Call { func, args } => {
            if matches!(
                func.as_str(),
                crate::world_expr::SUM_INT_IF | crate::world_expr::SUM_DECIMAL_IF
            ) {
                let [predicate, value] = args.as_slice() else {
                    return Err(EvalFault::OperandShape("conditional sum arity mismatch"));
                };
                return match eval_internal(predicate, env, budget, current_func)? {
                    L3ValueV2::Bool(true) => eval_internal(value, env, budget, current_func),
                    L3ValueV2::Bool(false) if func == crate::world_expr::SUM_INT_IF => {
                        Ok(L3ValueV2::Int(0))
                    }
                    L3ValueV2::Bool(false) => Ok(L3ValueV2::Decimal(brix_canon::Decimal::ZERO)),
                    _ => Err(EvalFault::OperandShape(
                        "conditional sum predicate must be Bool",
                    )),
                };
            }
            if let Some(builtin) = crate::world_expr::TextBuiltin::from_internal_name(func) {
                let args = args
                    .iter()
                    .map(|argument| eval_internal(argument, env, budget, current_func))
                    .collect::<Result<Vec<_>, _>>()?;
                let result = builtin.evaluate(&args)?;
                if let Some(budget) = budget.as_mut() {
                    budget.charge_value(&result, 0)?;
                }
                return Ok(result);
            }
            // Borrow def directly without cloning from functions map.
            let def = match env.functions.get(func) {
                Some(d) => d,
                None => return Err(EvalFault::Unbound(func.clone())),
            };
            if def.params.len() != args.len() {
                return Err(EvalFault::OperandShape("function arity mismatch"));
            }

            // Eager call-by-value argument evaluation in caller's environment.
            // Charge the result slots before reserving the vector so a large
            // arity cannot bypass the value-growth limits through container
            // capacity alone.
            if let Some(b) = budget.as_mut() {
                b.charge_allocation(
                    args.len(),
                    args.len().saturating_mul(std::mem::size_of::<L3ValueV2>()),
                )?;
            }
            let mut evaluated_args = Vec::with_capacity(args.len());
            for a in args {
                evaluated_args.push(eval_internal(a, env, budget, current_func)?);
            }

            // Parameter contract checks.
            for (val, (param_name, contract)) in evaluated_args.iter_mut().zip(def.params.iter()) {
                if let Some(expected_ty) = contract {
                    specialize_nominal_value(val, expected_ty, &def.schemas);
                    if let Err(detail) = validate_l3_value(val, expected_ty, &def.schemas, "<root>")
                    {
                        let path = if matches!(
                            expected_ty,
                            L3SchemaType::Int | L3SchemaType::Bool | L3SchemaType::Str
                        ) {
                            None
                        } else {
                            Some(detail.into_boxed_str())
                        };
                        return Err(EvalFault::ContractViolation {
                            func: func.clone(),
                            param: Some(param_name.clone()),
                            expected: expected_ty.display_name().into_boxed_str(),
                            found: type_of_value(val).to_string().into_boxed_str(),
                            path,
                        });
                    }
                }
            }

            if let Some(b) = budget.as_mut() {
                b.call_depth += 1;
                if b.call_depth > b.max_call_depth {
                    b.call_depth -= 1;
                    return Err(EvalFault::CallDepthExceeded {
                        limit: b.max_call_depth,
                        func: func.clone(),
                    });
                }
            }

            // Closed execution environment for function body:
            // only binds parameters into locals, with access to functions.
            // Caller locals, lets, facts, and inputs are not accessible.
            if let Some(b) = budget.as_mut() {
                let key_bytes = def
                    .params
                    .iter()
                    .fold(0usize, |total, (name, _)| total.saturating_add(name.len()));
                b.charge_allocation(
                    def.params.len(),
                    key_bytes.saturating_add(
                        def.params
                            .len()
                            .saturating_mul(std::mem::size_of::<(String, L3ValueV2)>()),
                    ),
                )?;
            }
            let mut fn_locals = BTreeMap::new();
            for ((param_name, _), val) in def.params.iter().zip(evaluated_args) {
                fn_locals.insert(param_name.clone(), val);
            }
            let fn_env = EvalEnv {
                inputs: Arc::default(),
                lets: Arc::default(),
                facts: Arc::default(),
                locals: fn_locals,
                run_work: env.run_work.clone(),
                functions: env.functions.clone(),
                schemas: def.schemas.clone(),
                documentary_registry: env.documentary_registry.clone(),
                checked_constructors: env.checked_constructors,
            };

            let ret_res = eval_internal(&def.body, &fn_env, budget, Some(func.as_str()));

            if let Some(b) = budget.as_mut() {
                b.call_depth -= 1;
            }

            let mut ret_val = ret_res?;

            // Return contract check.
            if let Some(expected_ret_ty) = &def.ret_contract {
                specialize_nominal_value(&mut ret_val, expected_ret_ty, &def.schemas);
                if let Err(detail) =
                    validate_l3_value(&ret_val, expected_ret_ty, &def.schemas, "<root>")
                {
                    let path = if matches!(
                        expected_ret_ty,
                        L3SchemaType::Int | L3SchemaType::Bool | L3SchemaType::Str
                    ) {
                        None
                    } else {
                        Some(detail.into_boxed_str())
                    };
                    return Err(EvalFault::ContractViolation {
                        func: func.clone(),
                        param: None,
                        expected: expected_ret_ty.display_name().into_boxed_str(),
                        found: type_of_value(&ret_val).to_string().into_boxed_str(),
                        path,
                    });
                }
            }

            Ok(ret_val)
        }
        L3ExprV2::Fold {
            op,
            list,
            binder,
            body,
        } => eval_fold(*op, list, binder, body, env, budget, current_func),
        L3ExprV2::Filter { list, binder, cond } => {
            eval_filter(list, binder, cond, env, budget, current_func)
        }
        L3ExprV2::Map { list, binder, body } => {
            eval_map(list, binder, body, env, budget, current_func)
        }
        L3ExprV2::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => eval_comprehension(
            generators,
            where_clause,
            yield_expr,
            env,
            budget,
            current_func,
        ),
        L3ExprV2::ListLit(items) => eval_list_lit(items, env, budget, current_func),
        L3ExprV2::In(needle, haystack) => eval_in(needle, haystack, env, budget, current_func),
        L3ExprV2::Len(list) => eval_len(list, env, budget, current_func),
        L3ExprV2::Distinct(list) => eval_distinct(list, env, budget, current_func),
        L3ExprV2::Only(list) => eval_only(list, env, budget, current_func),
        L3ExprV2::Ascribe { expr, element } => {
            eval_ascribe(expr, element, env, budget, current_func)
        }
        L3ExprV2::Validate { target_type, arg } => {
            eval_validate_v2(target_type, arg, env, budget, current_func)
        }
    }
}

// The list/relational evaluators below are pulled out of `eval_internal_body`
// (rather than inlined as match arms, as every other form in this evaluator
// is) so that function's own per-call stack frame — which every recursive
// evaluation depth is charged against, including deep non-list recursion
// such as chained helper calls — stays close to its pre-ADR-0037 size. A
// debug build does not reuse one match arm's stack slots for another, so a
// large arm here would otherwise widen every recursive call in this
// evaluator, including ones that never touch a list, and a bound like
// `MAX_EVAL_RECURSION_DEPTH` is only as tight as the frame size it was
// chosen against.
#[inline(never)]
fn eval_fold(
    op: FoldOpV2,
    list: &L3ExprV2,
    binder: &str,
    body: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let list_val = eval_internal(list, env, budget, current_func)?;
    let L3ValueV2::List(items) = list_val else {
        return Err(EvalFault::OperandShape("fold requires a List operand"));
    };
    match op {
        FoldOpV2::Sum => {
            let mut acc: i64 = 0;
            for item in items.iter().cloned() {
                if let Some(b) = budget.as_mut() {
                    b.charge_clone(&item)?;
                }
                let mut item_env = env.clone();
                item_env.locals.insert(binder.to_string(), item);
                let v = eval_internal(body, &item_env, budget, current_func)?;
                let L3ValueV2::Int(n) = v else {
                    return Err(EvalFault::OperandShape("sum body must evaluate to Int"));
                };
                acc = acc
                    .checked_add(n)
                    .ok_or(EvalFault::Overflow(ArithOpV2::Add))?;
            }
            Ok(L3ValueV2::Int(acc))
        }
        FoldOpV2::Count => {
            let mut acc: i64 = 0;
            for item in items.iter().cloned() {
                if let Some(b) = budget.as_mut() {
                    b.charge_clone(&item)?;
                }
                let mut item_env = env.clone();
                item_env.locals.insert(binder.to_string(), item);
                let v = eval_internal(body, &item_env, budget, current_func)?;
                let L3ValueV2::Bool(keep) = v else {
                    return Err(EvalFault::OperandShape("count body must evaluate to Bool"));
                };
                if keep {
                    acc = acc
                        .checked_add(1)
                        .ok_or(EvalFault::Overflow(ArithOpV2::Add))?;
                }
            }
            Ok(L3ValueV2::Int(acc))
        }
        FoldOpV2::All => {
            for item in items.iter().cloned() {
                if let Some(b) = budget.as_mut() {
                    b.charge_clone(&item)?;
                }
                let mut item_env = env.clone();
                item_env.locals.insert(binder.to_string(), item);
                let v = eval_internal(body, &item_env, budget, current_func)?;
                let L3ValueV2::Bool(keep) = v else {
                    return Err(EvalFault::OperandShape("all body must evaluate to Bool"));
                };
                if !keep {
                    return Ok(L3ValueV2::Bool(false));
                }
            }
            Ok(L3ValueV2::Bool(true))
        }
        FoldOpV2::Any => {
            for item in items.iter().cloned() {
                if let Some(b) = budget.as_mut() {
                    b.charge_clone(&item)?;
                }
                let mut item_env = env.clone();
                item_env.locals.insert(binder.to_string(), item);
                let v = eval_internal(body, &item_env, budget, current_func)?;
                let L3ValueV2::Bool(keep) = v else {
                    return Err(EvalFault::OperandShape("any body must evaluate to Bool"));
                };
                if keep {
                    return Ok(L3ValueV2::Bool(true));
                }
            }
            Ok(L3ValueV2::Bool(false))
        }
        FoldOpV2::Min | FoldOpV2::Max => {
            if items.is_empty() {
                return Err(EvalFault::EmptyAggregate(op));
            }
            let mut acc: Option<i64> = None;
            for item in items.iter().cloned() {
                if let Some(b) = budget.as_mut() {
                    b.charge_clone(&item)?;
                }
                let mut item_env = env.clone();
                item_env.locals.insert(binder.to_string(), item);
                let v = eval_internal(body, &item_env, budget, current_func)?;
                let L3ValueV2::Int(n) = v else {
                    return Err(EvalFault::OperandShape("min/max body must evaluate to Int"));
                };
                acc = Some(match acc {
                    None => n,
                    Some(cur) if op == FoldOpV2::Min => cur.min(n),
                    Some(cur) => cur.max(n),
                });
            }
            Ok(L3ValueV2::Int(acc.expect("non-empty checked above")))
        }
    }
}

#[inline(never)]
fn eval_filter(
    list: &L3ExprV2,
    binder: &str,
    cond: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let list_val = eval_internal(list, env, budget, current_func)?;
    let L3ValueV2::List(items) = list_val else {
        return Err(EvalFault::OperandShape("filter requires a List operand"));
    };
    let mut out = Vec::new();
    for item in items.iter().cloned() {
        if let Some(b) = budget.as_mut() {
            b.charge_clone(&item)?;
        }
        let mut item_env = env.clone();
        item_env.locals.insert(binder.to_string(), item.clone());
        let v = eval_internal(cond, &item_env, budget, current_func)?;
        let L3ValueV2::Bool(keep) = v else {
            return Err(EvalFault::OperandShape(
                "filter condition must evaluate to Bool",
            ));
        };
        if keep {
            if out.len() >= MAX_DERIVED_LIST_LEN {
                return Err(EvalFault::ResourceExhausted {
                    limit: MAX_DERIVED_LIST_LEN,
                    detail: "derived list length limit exceeded".to_string(),
                });
            }
            out.push(item);
        }
    }
    Ok(L3ValueV2::List(out.into()))
}

#[inline(never)]
fn eval_map(
    list: &L3ExprV2,
    binder: &str,
    body: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let list_val = eval_internal(list, env, budget, current_func)?;
    let L3ValueV2::List(items) = list_val else {
        return Err(EvalFault::OperandShape("map requires a List operand"));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items.iter().cloned() {
        if let Some(b) = budget.as_mut() {
            b.charge_clone(&item)?;
        }
        let mut item_env = env.clone();
        item_env.locals.insert(binder.to_string(), item);
        let v = eval_internal(body, &item_env, budget, current_func)?;
        if out.len() >= MAX_DERIVED_LIST_LEN {
            return Err(EvalFault::ResourceExhausted {
                limit: MAX_DERIVED_LIST_LEN,
                detail: "derived list length limit exceeded".to_string(),
            });
        }
        out.push(v);
    }
    Ok(L3ValueV2::List(out.into()))
}

/// Nested generator loops, left to right, evaluated recursively so a later
/// generator's environment already carries every earlier binder — the join
/// case ADR-0040 names. Its own function (not nested inside
/// [`eval_comprehension`]) for the same stack-frame-size reason the sibling
/// `eval_*` functions here are pulled out of `eval_internal_body`.
#[inline(never)]
fn eval_comprehension_generators(
    gens: &[(String, L3ExprV2)],
    where_clause: &Option<Box<L3ExprV2>>,
    yield_expr: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
    out: &mut Vec<L3ValueV2>,
) -> Result<(), EvalFault> {
    match gens.split_first() {
        None => {
            let keep = match where_clause {
                None => true,
                Some(w) => {
                    let v = eval_internal(w, env, budget, current_func)?;
                    let L3ValueV2::Bool(b) = v else {
                        return Err(EvalFault::OperandShape(
                            "comprehension 'where' must evaluate to Bool",
                        ));
                    };
                    b
                }
            };
            if keep {
                let v = eval_internal(yield_expr, env, budget, current_func)?;
                if out.len() >= MAX_DERIVED_LIST_LEN {
                    return Err(EvalFault::ResourceExhausted {
                        limit: MAX_DERIVED_LIST_LEN,
                        detail: "derived list length limit exceeded".to_string(),
                    });
                }
                out.push(v);
            }
            Ok(())
        }
        Some(((binder, source), rest)) => {
            let list_val = eval_internal(source, env, budget, current_func)?;
            let L3ValueV2::List(items) = list_val else {
                return Err(EvalFault::OperandShape(
                    "comprehension generator requires a List operand",
                ));
            };
            for item in items.iter().cloned() {
                if let Some(b) = budget.as_mut() {
                    b.charge_clone(&item)?;
                }
                let mut next_env = env.clone();
                next_env.locals.insert(binder.clone(), item);
                eval_comprehension_generators(
                    rest,
                    where_clause,
                    yield_expr,
                    &next_env,
                    budget,
                    current_func,
                    out,
                )?;
            }
            Ok(())
        }
    }
}

#[inline(never)]
fn eval_comprehension(
    generators: &[(String, L3ExprV2)],
    where_clause: &Option<Box<L3ExprV2>>,
    yield_expr: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let mut out = Vec::new();
    eval_comprehension_generators(
        generators,
        where_clause,
        yield_expr,
        env,
        budget,
        current_func,
        &mut out,
    )?;
    Ok(L3ValueV2::List(out.into()))
}

#[inline(never)]
fn eval_list_lit(
    items: &[L3ExprV2],
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    if items.len() > MAX_DERIVED_LIST_LEN {
        return Err(EvalFault::ResourceExhausted {
            limit: MAX_DERIVED_LIST_LEN,
            detail: "derived list length limit exceeded".to_string(),
        });
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let v = eval_internal(item, env, budget, current_func)?;
        if let Some(b) = budget.as_mut() {
            b.charge_value(&v, 2)?;
        }
        out.push(v);
    }
    Ok(L3ValueV2::List(out.into()))
}

#[inline(never)]
fn eval_in(
    needle: &L3ExprV2,
    haystack: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let needle_val = eval_internal(needle, env, budget, current_func)?;
    let haystack_val = eval_internal(haystack, env, budget, current_func)?;
    let L3ValueV2::List(items) = haystack_val else {
        return Err(EvalFault::OperandShape(
            "'in' requires a List right operand",
        ));
    };
    let mut found = false;
    for item in items.iter() {
        if let Some(b) = budget.as_mut() {
            b.tick_step()?;
        }
        if *item == needle_val {
            found = true;
            break;
        }
    }
    Ok(L3ValueV2::Bool(found))
}

#[inline(never)]
fn eval_len(
    list: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let list_val = eval_internal(list, env, budget, current_func)?;
    let L3ValueV2::List(items) = list_val else {
        return Err(EvalFault::OperandShape("len requires a List operand"));
    };
    Ok(L3ValueV2::Int(items.len() as i64))
}

#[inline(never)]
fn eval_distinct(
    list: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let list_val = eval_internal(list, env, budget, current_func)?;
    let L3ValueV2::List(items) = list_val else {
        return Err(EvalFault::OperandShape("distinct requires a List operand"));
    };
    // First occurrence kept, order otherwise preserved (ADR-0040). A
    // `BTreeSet` gives an O(log n) membership check without a hash map
    // (`disallowed_types`); the insertion-ordered `out` is the value this
    // expression actually produces.
    let mut seen: BTreeSet<L3ValueV2> = BTreeSet::new();
    let mut out = Vec::new();
    for item in items.iter().cloned() {
        if let Some(b) = budget.as_mut() {
            b.tick_step()?;
            b.charge_clone(&item)?;
        }
        if seen.insert(item.clone()) {
            if out.len() >= MAX_DERIVED_LIST_LEN {
                return Err(EvalFault::ResourceExhausted {
                    limit: MAX_DERIVED_LIST_LEN,
                    detail: "derived list length limit exceeded".to_string(),
                });
            }
            out.push(item);
        }
    }
    Ok(L3ValueV2::List(out.into()))
}

pub fn ast_ty_to_schema_type(ty: &ast::Ty) -> Result<L3SchemaType, L3V2LowerError> {
    match ty {
        ast::Ty::Named(name) => match name.as_str() {
            "Int" => Ok(L3SchemaType::Int),
            "Bool" => Ok(L3SchemaType::Bool),
            "Str" => Ok(L3SchemaType::Str),
            "F64" => Ok(L3SchemaType::F64),
            "Decimal" => Ok(L3SchemaType::Decimal),
            other => Ok(L3SchemaType::Named(other.to_string())),
        },
        ast::Ty::App(name, args) => {
            if name == "List" {
                if args.len() != 1 {
                    return Err(L3V2LowerError::AscriptionMismatch {
                        expected: "List requires 1 type argument".to_string(),
                        found: format!("List with {} arguments", args.len()),
                    });
                }
                let inner = ast_ty_to_schema_type(&args[0])?;
                Ok(L3SchemaType::List(Box::new(inner)))
            } else {
                let mut resolved_args = Vec::with_capacity(args.len());
                for a in args {
                    resolved_args.push(ast_ty_to_schema_type(a)?);
                }
                let key = format!(
                    "{}<{}>",
                    name,
                    resolved_args
                        .iter()
                        .map(|a| a.display_name())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                Ok(L3SchemaType::Named(key))
            }
        }
        other => Err(L3V2LowerError::AscriptionMismatch {
            expected: "a named or generic type".to_string(),
            found: format!("{other:?}"),
        }),
    }
}

/// Check a `List<element>` ascription against a lowered expression.
///
/// Returns `Ok(true)` if the annotation is proven redundant (such as on an
/// empty list `[]: List<T>`), allowing lowering to erase the wrapper.
/// Returns `Ok(false)` if the annotation must be retained for runtime validation.
fn check_list_ascription(inner: &L3ExprV2, element: &L3SchemaType) -> Result<bool, L3V2LowerError> {
    let mismatch = |found: &str| L3V2LowerError::AscriptionMismatch {
        expected: format!("List<{}>", element.display_name()),
        found: found.to_string(),
    };
    match inner {
        L3ExprV2::ListLit(items) => {
            if items.is_empty() {
                return Ok(true);
            }
            for item in items {
                let found: Option<L3SchemaType> = match item {
                    L3ExprV2::Int(_) => Some(L3SchemaType::Int),
                    L3ExprV2::Str(_) => Some(L3SchemaType::Str),
                    L3ExprV2::Bool(_) => Some(L3SchemaType::Bool),
                    L3ExprV2::NumericBuiltin(NumericBuiltinV2::Decimal, _) => {
                        Some(L3SchemaType::Decimal)
                    }
                    L3ExprV2::NumericBuiltin(NumericBuiltinV2::F64, _) => Some(L3SchemaType::F64),
                    L3ExprV2::NullaryVariant { nominal_sum, .. }
                    | L3ExprV2::Ctor { nominal_sum, .. } => {
                        Some(L3SchemaType::Named(nominal_sum.clone()))
                    }
                    L3ExprV2::Record { nominal_config, .. } => {
                        Some(L3SchemaType::Named(nominal_config.clone()))
                    }
                    _ => None,
                };
                if let Some(found) = found {
                    let matches_elem = match (&found, element) {
                        (L3SchemaType::Named(a), L3SchemaType::Named(b)) => nominal_matches(a, b),
                        (a, b) => a == b,
                    };
                    if !matches_elem {
                        return Err(mismatch(&format!("List<{}>", found.display_name())));
                    }
                }
            }
            Ok(false)
        }
        L3ExprV2::Int(_) => Err(mismatch("Int")),
        L3ExprV2::Str(_) => Err(mismatch("Str")),
        L3ExprV2::Bool(_) => Err(mismatch("Bool")),
        L3ExprV2::Arith(..)
        | L3ExprV2::IntDivMod(..)
        | L3ExprV2::Cmp(..)
        | L3ExprV2::And(..)
        | L3ExprV2::Or(..)
        | L3ExprV2::Not(_)
        | L3ExprV2::Len(_)
        | L3ExprV2::In(..)
        | L3ExprV2::Fold { .. }
        | L3ExprV2::NumericBuiltin(..) => Err(mismatch("a non-list value")),
        L3ExprV2::NullaryVariant { nominal_sum, .. } | L3ExprV2::Ctor { nominal_sum, .. } => {
            Err(mismatch(nominal_sum))
        }
        L3ExprV2::Record { nominal_config, .. } => Err(mismatch(nominal_config)),
        _ => Ok(false),
    }
}

/// Parse an element type string (e.g. `Int`, `Decimal`, `Ship`, `List<Str>`) into an [`L3SchemaType`].
pub fn parse_schema_type_from_str(s: &str) -> L3SchemaType {
    let s = s.trim();
    match s {
        "Int" => L3SchemaType::Int,
        "Bool" => L3SchemaType::Bool,
        "Str" => L3SchemaType::Str,
        "F64" => L3SchemaType::F64,
        "Decimal" => L3SchemaType::Decimal,
        other => {
            if let Some(inner) = other
                .strip_prefix("List<")
                .and_then(|r| r.strip_suffix('>'))
            {
                L3SchemaType::List(Box::new(parse_schema_type_from_str(inner)))
            } else {
                L3SchemaType::Named(other.to_string())
            }
        }
    }
}

/// `only(xs)`: evaluate `xs` once and return its single element.
///
/// The element is returned as-is (no coercion). A list of any other length is
/// a typed fault carrying the real cardinality — never a default, a `false`
/// predicate, or a fallback decision.
fn eval_only(
    list: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let list_val = eval_internal(list, env, budget, current_func)?;
    let L3ValueV2::List(items) = list_val else {
        return Err(EvalFault::OperandShape("only requires a List operand"));
    };
    if let Some(b) = budget.as_mut() {
        b.tick_step()?;
    }
    match items.as_ref() {
        [only] => {
            if let Some(b) = budget.as_mut() {
                b.charge_clone(only)?;
            }
            Ok(only.clone())
        }
        other => Err(EvalFault::NotSingleton { found: other.len() }),
    }
}

fn eval_ascribe(
    expr: &L3ExprV2,
    element: &L3SchemaType,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    let val = eval_internal(expr, env, budget, current_func)?;
    let L3ValueV2::List(items) = &val else {
        return Err(EvalFault::OperandShape("ascription requires a List value"));
    };
    let mut specialized = Vec::with_capacity(items.len());
    for item in items.iter() {
        let mut item = item.clone();
        specialize_nominal_value(&mut item, element, &env.schemas);
        if validate_l3_value(&item, element, &env.schemas, "<ascribe>").is_err() {
            return Err(EvalFault::OperandShape(
                "ascribed list element type mismatch",
            ));
        }
        specialized.push(item);
    }
    Ok(L3ValueV2::List(specialized.into()))
}

fn eval_validate_v2(
    target_type: &str,
    arg: &L3ExprV2,
    env: &EvalEnv,
    budget: &mut Option<EvalBudget>,
    current_func: Option<&str>,
) -> Result<L3ValueV2, EvalFault> {
    if let Some(b) = budget.as_mut() {
        b.tick_step()?;
    }
    let arg_val = eval_internal(arg, env, budget, current_func)?;
    let target_unqualified = target_type.rsplit("::").next().unwrap_or(target_type);

    match target_unqualified {
        "DocumentedStep" => {
            let (uri_opt, kind_opt, scope_opt) = match &arg_val {
                L3ValueV2::Record { fields, .. } => {
                    let mut uri = None;
                    let mut kind = None;
                    let mut scope = None;
                    for (k, v) in fields {
                        if let L3ValueV2::Str(s) = v {
                            match k.as_str() {
                                "uri" | "evidence_id" => uri = Some(s.clone()),
                                "kind" | "evidence_kind" => kind = Some(s.clone()),
                                "scope" | "authority_scope" => scope = Some(s.clone()),
                                _ => {}
                            }
                        }
                    }
                    (uri, kind, scope)
                }
                L3ValueV2::Str(s) => (Some(s.clone()), None, None),
                _ => (None, None, None),
            };

            let Some(uri) = uri_opt else {
                return Ok(L3ValueV2::Ctor {
                    nominal_sum: "ValidationOutcome".to_string(),
                    variant: "Unknown".to_string(),
                    args: vec![L3ValueV2::Str(
                        "missing or malformed uri in evidence reference".to_string(),
                    )],
                });
            };

            match env.documentary_registry.lookup_documentary(
                &uri,
                kind_opt.as_deref(),
                scope_opt.as_deref(),
            ) {
                Err(DocumentaryDisposition::Violated(reason)) => Ok(L3ValueV2::Ctor {
                    nominal_sum: "ValidationOutcome".to_string(),
                    variant: "Violated".to_string(),
                    args: vec![L3ValueV2::Str(reason)],
                }),
                Err(DocumentaryDisposition::Unknown(reason)) => Ok(L3ValueV2::Ctor {
                    nominal_sum: "ValidationOutcome".to_string(),
                    variant: "Unknown".to_string(),
                    args: vec![L3ValueV2::Str(reason)],
                }),
                Err(DocumentaryDisposition::Satisfied) => unreachable!(),
                Ok(entry) => {
                    let digest_hex = entry.content_digest.to_hex();
                    let mut fields = Vec::new();
                    if let Some(schema) = env.schemas.get("DocumentedStep") {
                        if let L3SchemaBody::Record(declared_fields) = &schema.body {
                            for f_name in declared_fields.keys() {
                                match f_name.as_str() {
                                    "uri" | "evidence_id" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(entry.evidence_id.clone()),
                                    )),
                                    "digest" | "content_digest" => fields
                                        .push((f_name.clone(), L3ValueV2::Str(digest_hex.clone()))),
                                    "kind" | "evidence_kind" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(entry.evidence_kind.clone()),
                                    )),
                                    "scope" | "authority_scope" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(entry.authority_scope.clone()),
                                    )),
                                    "status" => fields.push((
                                        "status".to_string(),
                                        L3ValueV2::Str("Satisfied".to_string()),
                                    )),
                                    _ => {}
                                }
                            }
                        }
                    }
                    if fields.is_empty() {
                        fields = vec![
                            ("digest".to_string(), L3ValueV2::Str(digest_hex)),
                            (
                                "status".to_string(),
                                L3ValueV2::Str("Satisfied".to_string()),
                            ),
                            ("uri".to_string(), L3ValueV2::Str(entry.evidence_id.clone())),
                        ];
                    }
                    let step_record = L3ValueV2::Record {
                        nominal_config: "DocumentedStep".to_string(),
                        fields,
                    };
                    Ok(L3ValueV2::Ctor {
                        nominal_sum: "ValidationOutcome".to_string(),
                        variant: "Satisfied".to_string(),
                        args: vec![step_record],
                    })
                }
            }
        }
        "RuntimeOutcome" => {
            let query = match &arg_val {
                L3ValueV2::Record { fields, .. } => {
                    // Never inspect or trust caller-supplied `status` text.
                    let mut decide_opt = None;
                    let mut entity_opt = None;
                    let mut world_hex_opt = None;
                    let mut program_hex_opt = None;
                    let mut revision_opt = None;
                    let mut revision_digest_hex_opt = None;
                    let mut candidate_opt = None;
                    let mut result_hex_opt = None;
                    let mut caller_opt: Option<Option<String>> = None;
                    let mut release_opt = None;
                    let mut grants_opt = None;

                    for (k, v) in fields {
                        match (k.as_str(), v) {
                            ("decision_name" | "target" | "decide", L3ValueV2::Str(s)) => {
                                decide_opt = Some(s.clone());
                            }
                            ("entity" | "question", L3ValueV2::Str(s)) => {
                                entity_opt = Some(s.clone());
                            }
                            ("world" | "world_digest", L3ValueV2::Str(s)) => {
                                world_hex_opt = Some(s.clone());
                            }
                            ("program" | "program_digest", L3ValueV2::Str(s)) => {
                                program_hex_opt = Some(s.clone());
                            }
                            ("revision" | "seq", L3ValueV2::Int(n)) => {
                                revision_opt = u64::try_from(*n).ok();
                            }
                            ("revision_digest", L3ValueV2::Str(s)) => {
                                revision_digest_hex_opt = Some(s.clone());
                            }
                            ("candidate", L3ValueV2::Str(s)) => {
                                candidate_opt = Some(s.clone());
                            }
                            ("result" | "value_digest", L3ValueV2::Str(s)) => {
                                result_hex_opt = Some(s.clone());
                            }
                            ("caller", L3ValueV2::Str(s)) => {
                                caller_opt =
                                    Some(if s.is_empty() { None } else { Some(s.clone()) });
                            }
                            ("release" | "release_id", L3ValueV2::Str(s)) => {
                                release_opt = Some(s.clone());
                            }
                            ("grants", L3ValueV2::List(items)) => {
                                let mut gs = Vec::with_capacity(items.len());
                                let mut all_str = true;
                                for item in items.iter() {
                                    if let L3ValueV2::Str(s) = item {
                                        gs.push(s.clone());
                                    } else {
                                        all_str = false;
                                        break;
                                    }
                                }
                                if all_str {
                                    grants_opt = Some(gs);
                                }
                            }
                            _ => {}
                        }
                    }

                    let world = if let Some(ref hex) = world_hex_opt {
                        match parse_digest_hex(hex) {
                            Some(d) => Some(d),
                            None => {
                                return Ok(L3ValueV2::Ctor {
                                    nominal_sum: "ValidationOutcome".to_string(),
                                    variant: "Violated".to_string(),
                                    args: vec![L3ValueV2::Str(format!(
                                        "invalid world digest hex in runtime claim: {hex}"
                                    ))],
                                });
                            }
                        }
                    } else {
                        None
                    };

                    let program = if let Some(ref hex) = program_hex_opt {
                        match parse_digest_hex(hex) {
                            Some(d) => Some(d),
                            None => {
                                return Ok(L3ValueV2::Ctor {
                                    nominal_sum: "ValidationOutcome".to_string(),
                                    variant: "Violated".to_string(),
                                    args: vec![L3ValueV2::Str(format!(
                                        "invalid program digest hex in runtime claim: {hex}"
                                    ))],
                                });
                            }
                        }
                    } else {
                        None
                    };

                    let revision_digest = if let Some(ref hex) = revision_digest_hex_opt {
                        match parse_digest_hex(hex) {
                            Some(d) => Some(d),
                            None => {
                                return Ok(L3ValueV2::Ctor {
                                    nominal_sum: "ValidationOutcome".to_string(),
                                    variant: "Violated".to_string(),
                                    args: vec![L3ValueV2::Str(format!(
                                        "invalid revision_digest hex in runtime claim: {hex}"
                                    ))],
                                });
                            }
                        }
                    } else {
                        None
                    };

                    let result = if let Some(ref hex) = result_hex_opt {
                        match parse_digest_hex(hex) {
                            Some(d) => Some(d),
                            None => {
                                return Ok(L3ValueV2::Ctor {
                                    nominal_sum: "ValidationOutcome".to_string(),
                                    variant: "Violated".to_string(),
                                    args: vec![L3ValueV2::Str(format!(
                                        "invalid result digest hex in runtime claim: {hex}"
                                    ))],
                                });
                            }
                        }
                    } else {
                        None
                    };

                    let (
                        Some(decide),
                        Some(entity),
                        Some(world),
                        Some(program),
                        Some(revision),
                        Some(revision_digest),
                        Some(candidate),
                        Some(result),
                        Some(caller),
                        Some(release),
                        Some(grants),
                    ) = (
                        decide_opt,
                        entity_opt,
                        world,
                        program,
                        revision_opt,
                        revision_digest,
                        candidate_opt,
                        result,
                        caller_opt,
                        release_opt,
                        grants_opt,
                    )
                    else {
                        return Ok(L3ValueV2::Ctor {
                            nominal_sum: "ValidationOutcome".to_string(),
                            variant: "Unknown".to_string(),
                            args: vec![L3ValueV2::Str(
                                "runtime claim is missing required target fields (decision_name, entity, world, program, revision, revision_digest, candidate, result, caller, release, grants)".to_string(),
                            )],
                        });
                    };

                    RuntimeClaimQuery {
                        decide,
                        entity,
                        world,
                        program: Some(program),
                        revision,
                        revision_digest: Some(revision_digest),
                        candidate,
                        result,
                        caller,
                        release,
                        grants,
                    }
                }
                _ => {
                    return Ok(L3ValueV2::Ctor {
                        nominal_sum: "ValidationOutcome".to_string(),
                        variant: "Unknown".to_string(),
                        args: vec![L3ValueV2::Str(
                            "unverified runtime evidence: raw value cannot establish runtime authority".to_string(),
                        )],
                    });
                }
            };

            match env.documentary_registry.lookup_runtime_claim(&query) {
                Err(DocumentaryDisposition::Violated(reason)) => Ok(L3ValueV2::Ctor {
                    nominal_sum: "ValidationOutcome".to_string(),
                    variant: "Violated".to_string(),
                    args: vec![L3ValueV2::Str(reason)],
                }),
                Err(DocumentaryDisposition::Unknown(reason)) => Ok(L3ValueV2::Ctor {
                    nominal_sum: "ValidationOutcome".to_string(),
                    variant: "Unknown".to_string(),
                    args: vec![L3ValueV2::Str(reason)],
                }),
                Err(DocumentaryDisposition::Satisfied) => unreachable!(),
                Ok(admitted) => {
                    let mut fields = Vec::new();
                    if let Some(schema) = env.schemas.get("RuntimeOutcome") {
                        if let L3SchemaBody::Record(declared_fields) = &schema.body {
                            for f_name in declared_fields.keys() {
                                match f_name.as_str() {
                                    "candidate" => fields.push((
                                        "candidate".to_string(),
                                        L3ValueV2::Str(admitted.candidate.clone()),
                                    )),
                                    "decision_name" | "target" | "decide" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.decide.clone()),
                                    )),
                                    "entity" | "question" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.entity.clone()),
                                    )),
                                    "world" | "world_digest" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.world.to_hex()),
                                    )),
                                    "program" | "program_digest" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.program.to_hex()),
                                    )),
                                    "revision" | "seq" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Int(admitted.revision as i64),
                                    )),
                                    "revision_digest" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.revision_digest.to_hex()),
                                    )),
                                    "result" | "value_digest" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.value_digest.to_hex()),
                                    )),
                                    "caller" => fields.push((
                                        "caller".to_string(),
                                        L3ValueV2::Str(admitted.caller.clone().unwrap_or_default()),
                                    )),
                                    "release" | "release_id" => fields.push((
                                        f_name.clone(),
                                        L3ValueV2::Str(admitted.release.clone()),
                                    )),
                                    "grants" => fields.push((
                                        "grants".to_string(),
                                        L3ValueV2::List(
                                            admitted
                                                .grants
                                                .iter()
                                                .cloned()
                                                .map(L3ValueV2::Str)
                                                .collect::<Vec<_>>()
                                                .into(),
                                        ),
                                    )),
                                    "status" => fields.push((
                                        "status".to_string(),
                                        L3ValueV2::Str("Satisfied".to_string()),
                                    )),
                                    _ => {}
                                }
                            }
                        }
                    }
                    if fields.is_empty() {
                        fields = vec![
                            (
                                "candidate".to_string(),
                                L3ValueV2::Str(admitted.candidate.clone()),
                            ),
                            (
                                "decision_name".to_string(),
                                L3ValueV2::Str(admitted.decide.clone()),
                            ),
                            (
                                "status".to_string(),
                                L3ValueV2::Str("Satisfied".to_string()),
                            ),
                        ];
                    }
                    let outcome_record = L3ValueV2::Record {
                        nominal_config: "RuntimeOutcome".to_string(),
                        fields,
                    };
                    Ok(L3ValueV2::Ctor {
                        nominal_sum: "ValidationOutcome".to_string(),
                        variant: "Satisfied".to_string(),
                        args: vec![outcome_record],
                    })
                }
            }
        }
        _ => Err(EvalFault::OperandShape("unsupported validate target type")),
    }
}

/// Check that every `match` in `plan` is exhaustive over its scrutinee's sum.
///
/// ADR-0027 §5 requires exhaustiveness, and Stage A deliberately declared no
/// error for it because Stage A could not check it. This is that check, using
/// the variant universe the plan now carries.
///
/// Deliberately **conservative about what it can see**: a `match` whose
/// scrutinee's sum cannot be determined from the plan is left alone rather
/// than guessed at. It will fault at evaluation as `NoMatchingArm` if a case
/// is missing, which is a refusal, not a wrong answer.
pub fn check_exhaustive(plan: &L3PlanV2) -> Result<(), L3V2LowerError> {
    let mut sum_of_variant: BTreeMap<String, String> = BTreeMap::new();
    let mut variants_of_sum: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in &plan.items {
        if let L3PlanItemV2::Config(c) = item {
            if let L3ConfigBodyV2::Sum(variants) = &c.body {
                for (v, _) in variants {
                    sum_of_variant.insert(v.clone(), c.name.clone());
                }
                variants_of_sum.insert(
                    c.name.clone(),
                    variants.iter().map(|(v, _)| v.clone()).collect(),
                );
            }
        }
    }
    // `Bool` is a builtin two-variant sum; a boolean match must cover both.
    variants_of_sum.insert("Bool".to_string(), vec!["false".into(), "true".into()]);
    sum_of_variant.insert("true".to_string(), "Bool".to_string());
    sum_of_variant.insert("false".to_string(), "Bool".to_string());

    for item in &plan.items {
        let body = match item {
            L3PlanItemV2::Let { value, .. } => value,
            L3PlanItemV2::Rule { body, .. } => body,
            L3PlanItemV2::Config(_) => continue,
        };
        check_exhaustive_expr(body, &sum_of_variant, &variants_of_sum)?;
    }
    Ok(())
}

pub(crate) fn check_exhaustive_expr(
    e: &L3ExprV2,
    sum_of_variant: &BTreeMap<String, String>,
    variants_of_sum: &BTreeMap<String, Vec<String>>,
) -> Result<(), L3V2LowerError> {
    match e {
        L3ExprV2::Match { scrutinee, arms } => {
            check_exhaustive_expr(scrutinee, sum_of_variant, variants_of_sum)?;
            for (_, body) in arms {
                check_exhaustive_expr(body, sum_of_variant, variants_of_sum)?;
            }
            let has_wildcard = arms
                .iter()
                .any(|(pat, _)| matches!(pat, L3PatternV2::Wildcard));
            let covered: BTreeSet<&str> = arms
                .iter()
                .filter_map(|(pat, _)| match pat {
                    L3PatternV2::Ctor { variant, .. } => {
                        let bare = variant
                            .rsplit_once("::")
                            .map_or(variant.as_str(), |(_, v)| v);
                        Some(bare)
                    }
                    L3PatternV2::Wildcard => None,
                })
                .collect();
            // The sum is identified from the arms, not from the scrutinee:
            // Stage A does not type expressions, and an arm's constructor
            // names its sum unambiguously.
            let Some(first) = arms.first() else {
                return Err(L3V2LowerError::NonExhaustiveMatch {
                    sum: "<empty match>".to_string(),
                    missing: Vec::new(),
                });
            };
            let L3PatternV2::Ctor { variant, .. } = &first.0 else {
                // A wildcard-only match names no sum from its arms. The
                // scrutinee is still evaluated and shape-checked at run time.
                return Ok(());
            };
            let Some(sum) = sum_of_variant.get(variant) else {
                return Ok(()); // unknown sum — left alone rather than guessed
            };
            let Some(all) = variants_of_sum.get(sum) else {
                return Ok(());
            };
            let missing: Vec<String> = all
                .iter()
                .filter(|v| !covered.contains(v.as_str()))
                .cloned()
                .collect();
            if has_wildcard {
                // A catch-all covers whatever is missing; it is only an error
                // when there is nothing left for it to catch.
                return if missing.is_empty() {
                    Err(L3V2LowerError::UnreachableWildcardArm { sum: sum.clone() })
                } else {
                    Ok(())
                };
            }
            if missing.is_empty() {
                Ok(())
            } else {
                Err(L3V2LowerError::NonExhaustiveMatch {
                    sum: sum.clone(),
                    missing,
                })
            }
        }
        L3ExprV2::Ctor { args, .. }
        | L3ExprV2::Call { args, .. }
        | L3ExprV2::NumericBuiltin(_, args) => {
            for a in args {
                check_exhaustive_expr(a, sum_of_variant, variants_of_sum)?;
            }
            Ok(())
        }
        L3ExprV2::Record { fields, .. } => {
            for (_, v) in fields {
                check_exhaustive_expr(v, sum_of_variant, variants_of_sum)?;
            }
            Ok(())
        }
        L3ExprV2::Field(b, _) => check_exhaustive_expr(b, sum_of_variant, variants_of_sum),
        L3ExprV2::Arith(_, a, b)
        | L3ExprV2::Cmp(_, a, b)
        | L3ExprV2::IntDivMod(_, a, b)
        | L3ExprV2::And(a, b)
        | L3ExprV2::Or(a, b) => {
            check_exhaustive_expr(a, sum_of_variant, variants_of_sum)?;
            check_exhaustive_expr(b, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Not(a) => check_exhaustive_expr(a, sum_of_variant, variants_of_sum),
        L3ExprV2::In(a, b) => {
            check_exhaustive_expr(a, sum_of_variant, variants_of_sum)?;
            check_exhaustive_expr(b, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Len(a) | L3ExprV2::Distinct(a) | L3ExprV2::Only(a) => {
            check_exhaustive_expr(a, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Ascribe { expr, .. } | L3ExprV2::Validate { arg: expr, .. } => {
            check_exhaustive_expr(expr, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::ListLit(items) => {
            for item in items {
                check_exhaustive_expr(item, sum_of_variant, variants_of_sum)?;
            }
            Ok(())
        }
        L3ExprV2::Fold { list, body, .. } => {
            check_exhaustive_expr(list, sum_of_variant, variants_of_sum)?;
            check_exhaustive_expr(body, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Filter { list, cond, .. } => {
            check_exhaustive_expr(list, sum_of_variant, variants_of_sum)?;
            check_exhaustive_expr(cond, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Map { list, body, .. } => {
            check_exhaustive_expr(list, sum_of_variant, variants_of_sum)?;
            check_exhaustive_expr(body, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            for (_, source) in generators {
                check_exhaustive_expr(source, sum_of_variant, variants_of_sum)?;
            }
            if let Some(w) = where_clause {
                check_exhaustive_expr(w, sum_of_variant, variants_of_sum)?;
            }
            check_exhaustive_expr(yield_expr, sum_of_variant, variants_of_sum)
        }
        L3ExprV2::Int(_)
        | L3ExprV2::Str(_)
        | L3ExprV2::Bool(_)
        | L3ExprV2::Date(_)
        | L3ExprV2::LetRef(_)
        | L3ExprV2::RuleFact(_)
        | L3ExprV2::NullaryVariant { .. } => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Stage C — the runner (ADR-0027 §10)
// ---------------------------------------------------------------------------

/// One committed fact: a rule's body evaluated, published, and available for
/// later rules to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedFactV2 {
    /// Commit order, from zero. Part of the record rather than derived from
    /// position, so a reader never has to trust the container's ordering.
    pub ordinal: u64,
    pub rule: String,
    pub value: L3ValueV2,
    /// The facts this one was derived from, as declared in the plan.
    pub depends_on: Vec<String>,
}

/// Why a v2 run stopped.
///
/// **None of these is a quiescence certificate**, and the names deliberately
/// avoid borrowing that word. ADR-0012 §5 makes `Quiescent` the only decided
/// negative *and* makes it certificate-backed: an empty frontier is a decided
/// negative only when a checker can re-derive that it was empty. This runner
/// produces no certificate — it is driven directly rather than through
/// `run_saturated` — so it reports what it observed and claims nothing more.
/// Wiring it to the saturated driver, and earning the certificate, is a later
/// stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunStopV2 {
    /// Every rule in the plan committed.
    AllRulesCommitted,
    /// No rule is eligible, and some remain uncommitted.
    ///
    /// Reachable when a rule depends on one that faulted. Not an error in
    /// itself — it is the honest report that the run ran out of eligible work
    /// with obligations outstanding, which ADR-0012 ⟨D-RESIDUE⟩ treats as a
    /// result that MUST qualify the output rather than be presented as
    /// success.
    NoEligibleRule { pending: Vec<String> },
    /// A rule's body faulted. The run stops: a later rule may depend on this
    /// fact, and continuing would silently publish a world in which the
    /// dependency never resolved.
    Faulted { rule: String, fault: EvalFault },
}

/// The result of running a v2 plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct L3RunV2 {
    pub facts: Vec<CommittedFactV2>,
    pub stop: RunStopV2,
}

/// Run a v2 plan to completion.
///
/// **Terminates structurally** (ADR-0027 §4 ⟨D-TERMINATES⟩): each rule commits
/// at most once over an acyclic dependency graph, so a plan of `N` rules
/// admits at most `N` commits. There is no budget parameter because there is
/// no unbounded case to bound — a measure would be machinery guarding a case
/// that cannot arise.
///
/// **Deterministic.** Among eligible rules the runner always takes the one
/// declared earliest, so the same plan produces the same fact order every
/// time. That ordering is semantic: it is what a later stage's journal and
/// certificate identities would be built from.
pub fn run_l3_plan_v2(plan: &L3PlanV2) -> L3RunV2 {
    // Rules in declaration order, which is also the selection order.
    let rules: Vec<(&str, &L3ExprV2, &[String])> = plan
        .items
        .iter()
        .filter_map(|i| match i {
            L3PlanItemV2::Rule {
                name,
                body,
                depends_on,
            } => Some((name.as_str(), body, depends_on.as_slice())),
            _ => None,
        })
        .collect();

    // `let` bindings are closed and evaluated once, before any rule runs.
    let mut env = EvalEnv::new();
    for item in &plan.items {
        if let L3PlanItemV2::Let { name, value } = item {
            match eval(value, &env) {
                Ok(v) => env = env.with_let(name.clone(), v),
                Err(fault) => {
                    return L3RunV2 {
                        facts: Vec::new(),
                        stop: RunStopV2::Faulted {
                            rule: name.clone(),
                            fault,
                        },
                    }
                }
            }
        }
    }

    let mut committed: BTreeSet<String> = BTreeSet::new();
    let mut facts: Vec<CommittedFactV2> = Vec::new();

    loop {
        // Eligibility is exactly ⟨D-DERIVE⟩'s condition: uncommitted, and
        // every declared dependency already committed.
        let next = rules
            .iter()
            .find(|(name, _, deps)| {
                !committed.contains(*name) && deps.iter().all(|d| committed.contains(d))
            })
            .copied();

        let Some((name, body, deps)) = next else {
            let pending: Vec<String> = rules
                .iter()
                .filter(|(n, _, _)| !committed.contains(*n))
                .map(|(n, _, _)| (*n).to_string())
                .collect();
            return L3RunV2 {
                facts,
                stop: if pending.is_empty() {
                    RunStopV2::AllRulesCommitted
                } else {
                    RunStopV2::NoEligibleRule { pending }
                },
            };
        };

        match eval(body, &env) {
            Ok(value) => {
                facts.push(CommittedFactV2 {
                    ordinal: facts.len() as u64,
                    rule: name.to_string(),
                    value: value.clone(),
                    depends_on: deps.to_vec(),
                });
                env = env.with_fact(name.to_string(), value);
                committed.insert(name.to_string());
            }
            Err(fault) => {
                return L3RunV2 {
                    facts,
                    stop: RunStopV2::Faulted {
                        rule: name.to_string(),
                        fault,
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_charge_value_counts_scalar_children_and_does_not_skip_large_lists() {
        let mut budget = EvalBudget::default();
        // A list of 4,097 strings of 300 bytes each:
        // In broken code, items.len() > MAX_DERIVED_LIST_LEN (4096) skipped scalar children,
        // charging only 16 bytes.
        // In fixed code, all 4,097 strings are walked and charged: 4,097 * (8 + 300) = 1,261,876 bytes > MAX_EVAL_VALUE_BYTES (1,000,000).
        let s = "x".repeat(300);
        let items: Vec<L3ValueV2> = (0..=MAX_DERIVED_LIST_LEN)
            .map(|_| L3ValueV2::Str(s.clone()))
            .collect();
        let list_val = L3ValueV2::List(items.into());
        let err = budget
            .charge_value(&list_val, 1)
            .expect_err("must charge all scalar children and reject over-budget string list");
        match err {
            EvalFault::ResourceExhausted { limit, detail } => {
                assert_eq!(limit, budget.max_bytes);
                assert!(
                    detail.contains("byte allocation limit exceeded"),
                    "{detail}"
                );
            }
            other => panic!("expected ResourceExhausted, got {other:?}"),
        }

        // Also test node allocation: 10,001 integer elements > MAX_EVAL_VALUE_NODES (10,000).
        let mut budget2 = EvalBudget::default();
        let int_items: Vec<L3ValueV2> = (0..=MAX_EVAL_VALUE_NODES)
            .map(|i| L3ValueV2::Int(i as i64))
            .collect();
        let int_list = L3ValueV2::List(int_items.into());
        let err2 = budget2
            .charge_value(&int_list, 1)
            .expect_err("must charge all nodes and reject over-budget node count");
        match err2 {
            EvalFault::ResourceExhausted { limit, detail } => {
                assert_eq!(limit, budget2.max_nodes);
                assert!(
                    detail.contains("node allocation limit exceeded"),
                    "{detail}"
                );
            }
            other => panic!("expected ResourceExhausted, got {other:?}"),
        }
    }

    #[test]
    fn test_charge_value_charges_string_bytes_of_list_elements() {
        let mut budget = EvalBudget::default();
        // 100 strings of 10,001 bytes = 1,000,100 bytes > MAX_EVAL_VALUE_BYTES (1,000,000)
        let s = "a".repeat(10_001);
        let items: Vec<L3ValueV2> = (0..100).map(|_| L3ValueV2::Str(s.clone())).collect();
        let list_val = L3ValueV2::List(items.into());
        let err = budget
            .charge_value(&list_val, 1)
            .expect_err("must charge all string bytes");
        match err {
            EvalFault::ResourceExhausted { limit, detail } => {
                assert_eq!(limit, budget.max_bytes);
                assert!(
                    detail.contains("byte allocation limit exceeded"),
                    "{detail}"
                );
            }
            other => panic!("expected ResourceExhausted, got {other:?}"),
        }
    }
}
