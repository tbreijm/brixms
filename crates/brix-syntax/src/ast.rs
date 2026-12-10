//! The Brix surface AST (SOC paradigm) — ADR-0010, L1.
//!
//! Design commitments this AST encodes (user-ratified 2026-07-31):
//! - **SOC is the spine**: `config` (configuration families), `regime`/`gen`
//!   (logged generators 𝒢), and `rule` (settlement rules that propose→commit)
//!   are first-class top-level items, not library calls.
//! - **Progressive disclosure**: grades (`@Derived`/`@Audited`/`@Proven`) and
//!   witnesses are *optional* surface — everyday `.brix` omits them entirely
//!   (they are inferred), power users opt in. Erasure is still checked even
//!   when grades are invisible, so [`Grade`] lives on [`Ty`] as an option, not
//!   a requirement.
//! - **Keyword composition ops**: witness composition is `then` (sequential ∘)
//!   and `and` (parallel ⊗) — see [`BinOp`]. Never `;`/`⊗`.
//!
//! This is intentionally a *surface* AST: it preserves what was written
//! (numeric/string literals as text, optional annotations) and defers all
//! semantics to L2 lowering (→ configs/generators/candidates). It is a fresh
//! design and deliberately NOT the legacy `soc_regimes::native` `NExpr`/`NTy`.

/// A parsed `.brix` module: an ordered list of top-level items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub items: Vec<Item>,
}

/// A top-level declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// `use brix.soc` — bring another package's declarations into scope.
    ///
    /// Carries the package name as written. Resolution is deliberately not the
    /// parser's business: the surface records what was asked for, and a loader
    /// decides what that names on disk.
    Use(String),
    /// A module import whose declarations seed a persistent world closure.
    UseWorld(String),
    /// `config Name = <body>` — a configuration family (algebraic).
    Config(ConfigDecl),
    /// `regime Name { gen … }` — a realization regime bundling generators.
    Regime(RegimeDecl),
    /// `rule name(params) [: Ty] = expr` — a settlement rule (propose→commit).
    Rule(Callable),
    /// `let name [: Ty] = expr` — a binding.
    Let(LetDecl),
    /// `fn name(params) [: Ty] = expr` — a pure (lax) helper, not a logged
    /// generator. Distinct from `gen`/`rule` so the lax/tight split is explicit.
    Fn(Callable),
    /// `show expr` — surface a committed fact (query/print).
    Show(Expr),
    /// `witness name = expr` — bind a witness value (power-user surface;
    /// sugar-equivalent to `let`, kept distinct for round-trip fidelity).
    Witness { name: String, value: Expr },
    /// `propose NAME(DEPS...) priority UINT when GUARD = VALUE` — finite-decision candidate proposal.
    Propose(ProposeDecl),
    /// `commit NAME from (CANDIDATE, ...)` — finite-decision commitment.
    Commit(CommitDecl),
    /// `input NAME: TYPE` — external input declaration (ADR-0031).
    Input(InputDecl),
    /// `decide NAME for BINDER in LIST_EXPR { propose ... }` — a per-entity
    /// commit pool, instantiated once per element of `LIST_EXPR` (ADR-0043).
    Decide(DecideDecl),
    /// `export <item>` — explicit export modifier on a top-level item (ADR-0046).
    Export(Box<Item>),
    /// `rel input name: Type key key_field` — relational input declaration (ADR-0046).
    RelInput(RelInputDecl),
    /// `rel derived name = select ... from ...` — relational derived declaration (ADR-0046).
    RelDerived(RelDerivedDecl),
    /// Versioned alpha.9 read-only named query declaration.
    Query(QueryDecl),
    /// `newtype Name[<Index>] = Repr` — a nominal type with an underlying
    /// representation (ADR-0048). Contextual at item position; `newtype` is
    /// not a reserved word.
    Newtype(NewtypeDecl),
    /// `type Name[<Param>] = { binder: Repr | predicate }` — a refinement
    /// alias (ADR-0048). Contextual at item position.
    TypeDef(TypeDefDecl),
    /// `assume name` — an explicit unchecked assumption. It may support a
    /// conditional receipt and cannot satisfy an unconditional requirement.
    Assume(String),
}

/// `rel input NAME: TYPE key KEY` or `key (KEY1, KEY2, ...)` (ADR-0046).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelInputDecl {
    pub name: String,
    pub ty: Ty,
    pub key_fields: Vec<String>,
    pub constraints: Vec<RelInputConstraint>,
    /// Optional valid-time interval fields, declared with `valid from FIELD [until FIELD]`.
    pub valid_time: Option<ValidTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelInputConstraint {
    pub name: String,
    pub predicate: Expr,
    pub message: String,
}

/// `rel derived NAME = select ... from ... [where ...] [group by ...]` (ADR-0046).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelDerivedDecl {
    pub name: String,
    pub query: RelQuery,
    pub check: Option<RelCheck>,
    /// Readable by direct imports without listing the view in the module's exports.
    pub internal: bool,
    /// Optional valid-time interval fields, declared with `valid from FIELD [until FIELD]`.
    pub valid_time: Option<ValidTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidTime {
    pub from: String,
    pub until: Option<String>,
}

/// An empty-relation expectation attached to a derived declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelCheck {
    pub severity: CheckSeverity,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckSeverity {
    Error,
    Warning,
    Report,
    Info,
}

impl CheckSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Report => "report",
            Self::Info => "info",
        }
    }
}

/// Read-only named query. This additive declaration has its own identity and
/// does not participate in persisted relational program identities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryDecl {
    pub name: String,
    pub params: Vec<QueryParam>,
    pub query: RelQuery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryParam {
    pub name: String,
    pub ty: Ty,
}

/// Names reserved for dimensions in the shared V2 context contract. Query
/// parameters cannot bind these names, so caller data cannot shadow host
/// context fields in language or admission APIs.
pub fn is_reserved_context_dimension_name(name: &str) -> bool {
    matches!(
        name,
        "parent"
            | "program"
            | "world"
            | "namespace"
            | "tenant"
            | "principal"
            | "capability_view"
            | "scenario_mode"
            | "branch"
            | "valid_time_start"
            | "valid_time_end"
            | "transaction_time"
            | "correction_time"
            | "simulation_time"
            | "observation_profile"
            | "redaction_profile"
            | "kernel_profile"
            | "regime_profile"
            | "axiom_profile"
            | "validity_start"
            | "validity_end"
            | "step_budget"
            | "depth_budget"
    )
}

/// A relational query in a `rel derived` declaration.
#[derive(Clone, PartialEq, Eq)]
pub struct RelQuery {
    /// `union a, b key ...`: the sources in `from` are merged without a
    /// projection. Keys must be disjoint at each committed batch boundary.
    pub union_keys: Option<Vec<String>>,
    /// `union distinct a, b[, c ...]`: set union over canonical typed row values.
    pub union_distinct: bool,
    pub select: Expr,
    pub from: Vec<RelBinding>,
    pub where_clause: Option<Expr>,
    /// Optional correlated existence predicate.
    pub exists: Option<RelExists>,
    /// Optional equality-joined right source. This is an additive alpha.10
    /// query feature; `None` preserves the alpha.9 debug/interface identity.
    pub optional: Option<Box<RelOptionalJoin>>,
    /// Explicit projection used exactly when the optional source has no match.
    pub otherwise: Option<Box<Expr>>,
    pub group_by: Vec<Expr>,
    /// Source bindings introduced by an explicit `cross join`.
    pub cross_joins: Vec<String>,
    /// Filter over the grouped projection's output fields.
    pub having: Option<Expr>,
    /// Projection per union source, applied before checking shape and key.
    pub union_projections: Vec<Option<Expr>>,
    pub closure: Option<RelClosure>,
}

impl std::fmt::Debug for RelQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("RelQuery");
        debug
            .field("union_keys", &self.union_keys)
            .field("union_distinct", &self.union_distinct)
            .field("select", &self.select)
            .field("from", &self.from)
            .field("where_clause", &self.where_clause)
            .field("not_exists", &self.exists);
        debug.field("group_by", &self.group_by);
        if self.optional.is_some() || self.otherwise.is_some() {
            debug
                .field("optional", &self.optional)
                .field("otherwise", &self.otherwise);
        }
        if !self.cross_joins.is_empty() {
            debug.field("cross_joins", &self.cross_joins);
        }
        if self.having.is_some() {
            debug.field("having", &self.having);
        }
        if !self.union_projections.is_empty() {
            debug.field("union_projections", &self.union_projections);
        }
        if self.closure.is_some() {
            debug.field("closure", &self.closure);
        }
        debug.finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelClosure {
    pub from: String,
    pub to: String,
    pub witness: bool,
}

/// A correlated existence predicate with equality keys.
#[derive(Clone, PartialEq, Eq)]
pub struct RelExists {
    pub negated: bool,
    pub binding: RelBinding,
    pub predicate: Expr,
}

impl std::fmt::Debug for RelExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Keep the debug shape used by existing named-query fingerprints.
        let name = if self.negated {
            "RelNotExists"
        } else {
            "RelExists"
        };
        f.debug_struct(name)
            .field("binding", &self.binding)
            .field("predicate", &self.predicate)
            .finish()
    }
}

/// One optional equality source, introduced by `optional VAR in REL on EQ`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelOptionalJoin {
    pub binding: RelBinding,
    pub predicate: Expr,
}

/// One binding in a relational `from` clause: `var in relation` or `relation`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelBinding {
    pub var: String,
    pub relation: String,
}

/// `decide NAME for BINDER in LIST_EXPR [per FIELD] { propose ... }` (ADR-0043,
/// `per` added ADR-0046): declares a commit pool that is instantiated once per
/// element of the list named by `list`, in list order. Every nested `propose`
/// is scoped to this block — its guard/value may additionally read `binder`,
/// bound to the current element — but its *name* is checked for uniqueness
/// program-wide, exactly like a top-level `propose`.
///
/// `per FIELD` explicitly names the field of the bound element that identifies
/// *which entity* this instance of the block is deciding about (decided
/// 2026-10-04). It is optional at the grammar level — the legacy
/// finite-decision profile (ADR-0043) never reads it — but the world profile
/// (ADR-0046) requires it at lowering for any `decide` whose `list` resolves
/// to a relational source; see `brix_lower::relation_dag::lower_relations`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecideDecl {
    pub name: String,
    pub binder: String,
    pub list: Expr,
    pub per: Option<String>,
    pub per_fields: Vec<String>,
    pub proposals: Vec<ProposeDecl>,
}

/// `newtype Name = Repr` or `newtype Name<Index, ...> = Repr` (ADR-0048).
///
/// The name is a distinct type. It does not inherit predicates from `repr`,
/// and two newtypes that share a representation are not interchangeable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewtypeDecl {
    pub name: String,
    /// Index parameter names. Empty keeps an unindexed newtype.
    pub params: Vec<String>,
    pub repr: Ty,
}

/// One parameter of a `type` alias. `sort` is `Some(Int)` when the parameter
/// is an immutable scalar index; `None` means a nominal tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexParam {
    pub name: String,
    pub sort: Option<Ty>,
}

/// `type Name = Body` (ADR-0048). The body is a refinement or another named
/// type in the evidence profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeDefDecl {
    pub name: String,
    pub params: Vec<IndexParam>,
    pub body: Ty,
}

/// `input NAME: TYPE` or `input NAME: List<TYPE> max N` (ADR-0037).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputDecl {
    pub name: String,
    pub ty: Ty,
    /// The declared bound for a `List<T> max N` input (ADR-0037). `None` for
    /// every non-list input declaration; `Some(n)` only when `ty` is
    /// `Ty::App("List", _)`, checked by the parser at the point `max` is read.
    pub list_max: Option<u64>,
}

/// `config Name = <body>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigDecl {
    pub name: String,
    /// Declared type parameters, `config List<T> = …`. Empty for an ordinary
    /// config, which keeps every existing declaration unchanged.
    pub params: Vec<String>,
    pub body: ConfigBody,
}

/// The right-hand side of a `config` declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigBody {
    /// `Zero | Succ(Nat)` — a sum of variants.
    Sum(Vec<Variant>),
    /// `{ name: Str, base: Money }` — a record of named fields.
    Record(Vec<FieldDecl>),
}

/// One variant of a sum config, e.g. `Succ(Nat)` or `Zero` (empty params).
///
/// A **named-field** variant — `MonsterData { frame: MonsterFrame, atk: Int }` —
/// is desugared here into a single positional parameter whose type is
/// [`Ty::Record`]. The two spellings mean the same thing, so keeping one
/// representation avoids a second source of truth about a variant's payload;
/// the surface distinction survives only in how it is written and constructed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Variant {
    pub name: String,
    pub params: Vec<Ty>,
}

/// One named field of a record config or record literal type position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDecl {
    pub name: String,
    pub ty: Ty,
}

/// `regime Name { gen … }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegimeDecl {
    pub name: String,
    pub gens: Vec<Callable>,
}

/// A `gen` / `rule` / `fn` — same shape, distinguished by the enclosing [`Item`]
/// / [`RegimeDecl`]. (`gen` appears in a regime; `rule` and `fn` at top level.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Callable {
    pub name: String,
    pub params: Vec<Param>,
    /// Optional declared return type (inferred when absent).
    pub ret: Option<Ty>,
    /// Explicit type parameters, `fn add<U>(...)`. Empty for an ordinary
    /// callable, which keeps every existing declaration unchanged.
    pub type_params: Vec<String>,
    /// `requires` predicate (ADR-0048). `None` when the source declares none.
    pub requires: Option<Expr>,
    /// `ensures` predicate. `result` names the returned value.
    pub ensures: Option<Expr>,
    /// `converts <rule>` — this function is an admitted nominal conversion,
    /// not a predicate proof.
    pub converts: Option<String>,
    pub body: Expr,
    /// Whether a parenthesized parameter list was written in the source.
    ///
    /// Always `true` for `fn`/`gen`, which always write `(...)`. For a
    /// `rule`, `false` means the source wrote `rule name = body` with no
    /// parentheses at all — distinct from `rule name() = body`, whose empty
    /// parenthesized list is `true` with zero `params`. Finite-decision
    /// lowering (ADR-0038) uses this to tell "no declared dependencies,
    /// infer them from the body" apart from "explicitly zero dependencies".
    pub params_declared: bool,
}

/// A parameter `name [: Ty]` (type inferred when absent).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub ty: Option<Ty>,
}

/// `let name [: Ty] = expr`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LetDecl {
    pub name: String,
    /// Optional type annotation, itself optionally grade-annotated. An
    /// annotation is an *assertion the checker must discharge*, never required.
    pub ty: Option<Ty>,
    pub value: Expr,
}

/// `propose NAME[(DEPS...)] priority UINT when GUARD = VALUE`, or the
/// `otherwise` fallback sugar `propose NAME[(DEPS...)] otherwise = VALUE`
/// (ADR-0038).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposeDecl {
    pub name: String,
    pub deps: Vec<String>,
    pub priority: u64,
    pub guard: Expr,
    pub value: Expr,
    /// Whether a parenthesized dependency list was written in the source.
    /// `false` means dependencies are inferred from what the guard and value
    /// read (ADR-0038); `true` (including an explicit empty `()`) keeps
    /// today's declare-everything-you-read meaning.
    pub deps_declared: bool,
    /// `true` when this proposal was written with the `otherwise` fallback
    /// keyword rather than an explicit `priority ... when ...` clause
    /// (ADR-0038). `priority`/`guard` are already desugared to
    /// `u64::MAX`/`true` in that case, so every other consumer of this
    /// struct can ignore the flag; it exists only so lowering can detect and
    /// reject an ambiguous fallback (two `otherwise`s, or an `otherwise`
    /// alongside an explicit `priority 18446744073709551615`, in the same
    /// commit pool).
    pub otherwise: bool,
}

/// `commit NAME from (CANDIDATE, ...)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDecl {
    pub name: String,
    pub candidates: Vec<String>,
}

impl CommitDecl {
    /// Nonempty ordered list of candidate members.
    pub fn members(&self) -> &[String] {
        &self.candidates
    }
}

/// A surface type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    /// A named type: `Money`, `Str`, `Item`, `Nat`, …
    Named(String),
    /// A grade-annotated type: `Ty @Grade`. Only the outermost annotation is
    /// meaningful at the surface; the graded modality wraps the payload type.
    Graded(Box<Ty>, Grade),
    /// An anonymous record type, `{ name: Str, atk: Int }`.
    ///
    /// Written directly in a type position, and also the desugaring target for
    /// a named-field sum variant (see [`Variant`]).
    Record(Vec<FieldDecl>),
    /// Type application, `List<Int>` — a parameterized config at a specific
    /// instantiation.
    App(String, Vec<Ty>),
    /// `{ binder: Base | predicate }` — values of `Base` satisfying `predicate`
    /// (ADR-0048). The predicate is a surface expression in the admitted
    /// fragment; it is not discharged by typing.
    Refine {
        binder: String,
        base: Box<Ty>,
        predicate: Box<Expr>,
    },
    /// An immutable scalar index, written as a numeral in a type argument
    /// (`BoundedIndex<4>`). Not a value type.
    Scalar(i64),
    /// `Ty given assumption, ...` — the payload type, plus assumptions the
    /// consumer has agreed to see. Absent assumptions means unconditional.
    Given {
        inner: Box<Ty>,
        assumptions: Vec<String>,
    },
}

/// An epistemic grade on the outcome lattice (`Derived → Audited → Proven`).
/// A modality on a type; erasure (dropping it) is a checked error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grade {
    Derived,
    Audited,
    Proven,
}

/// A surface expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    /// Numeric literal, preserved as written (`10`, `1.2`) — interpretation
    /// deferred to lowering.
    Num(String),
    /// String literal.
    Str(String),
    /// Boolean literal, `true` or `false`.
    Bool(bool),
    /// A variable / nullary reference (also a nullary constructor like `Zero`).
    Var(String),
    /// Record literal: `Item { name: e, base: e }`.
    Record {
        config: String,
        fields: Vec<(String, Expr)>,
    },
    /// Field / role projection: `e.field`.
    Field(Box<Expr>, String),
    /// Bounded grouped collection projection: `collect(value[, sort]).take(n)`.
    /// This is distinct from the legacy `collect(...)` call so its truncation
    /// semantics and versioned identity remain explicit.
    CollectTake {
        collection: Box<Expr>,
        limit: Box<Expr>,
    },
    /// Application: `f(args)` — a call, a generator/rule invocation, or a
    /// constructor application (`Succ(k)`); disambiguated at lowering.
    Call { func: String, args: Vec<Expr> },
    /// Binary operator, including the witness composition ops `then`/`and`.
    Bin {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// `match e { pat => e, … } [proving exhaustive]`.
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
        /// `true` when the source wrote `proving exhaustive` after the match
        /// block — a request that exhaustiveness be kernel-certified.
        /// Semantics (coverage checking) are handled downstream; this field
        /// only carries the surface request.
        proving_exhaustive: bool,
    },
    /// `prove e` — power-user: elaborate to the kernel → a `@Proven` value.
    Prove(Box<Expr>),
    /// `why(e)` — power-user: the witness (derivation) behind `e`.
    Why(Box<Expr>),
    /// `audit e` — power-user: force replay-verification → `@Audited`.
    Audit(Box<Expr>),
    /// `!e` — logical NOT.
    Not(Box<Expr>),
    /// `ident => expr` — a hygienic binder introduced only as the trailing
    /// argument of a list fold/filter/map call (ADR-0037, ADR-0040). Not a
    /// first-class value: it cannot appear anywhere else, and lowering
    /// rejects it outside a recognized builtin call.
    Lambda { param: String, body: Box<Expr> },
    /// `[e1, e2, ...]` — a list literal (ADR-0040).
    ListLit(Vec<Expr>),
    /// `for x in xs, y in ys where cond yield e` — a relational comprehension
    /// (ADR-0040). Generators are evaluated left to right; a later generator
    /// or the `where` clause may reference an earlier binder, which is how a
    /// join is written.
    Comprehension {
        generators: Vec<(String, Expr)>,
        where_clause: Option<Box<Expr>>,
        yield_expr: Box<Expr>,
    },
    /// `{ field: expr, ... }` — an anonymous record literal (ADR-0046).
    AnonRecord(Vec<(String, Expr)>),
    /// `validate<Ty>(expr)` — an explicit runtime validation boundary
    /// (ADR-0048). The result is an outcome, not the refined value. Only the
    /// `Satisfied` arm binds that value, and the receipt is not a kernel proof.
    Validate { ty: Box<Ty>, arg: Box<Expr> },
    /// `e: Ty` — a type ascription (checkpoint 3 / R14.3), written for example
    /// `[]: List<Str>`. It is the loosest-binding expression form, so
    /// `a + b: Int` ascribes the whole sum; parenthesize or use a call
    /// argument/field position to scope it. Ascription is a *check*, never a
    /// coercion: lowering verifies the annotation against the expression and
    /// then erases it, so the value and its canonical identity are those of the
    /// unannotated expression.
    Ascribe { expr: Box<Expr>, ty: Box<Ty> },
}

/// Binary operators. Arithmetic ops are ordinary; `Then`/`And` are the witness
/// composition operators (sequential ∘ / parallel ⊗) — keyboard-friendly
/// keywords chosen over `;`/`⊗`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    /// `w1 then w2` — sequential witness composition (∘, kernel `RealizesComp`).
    Then,
    /// `wf and wx` — parallel witness composition (⊗, kernel `RealizesTensor`).
    And,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `&&` — logical AND (short-circuiting).
    AndAnd,
    /// `||` — logical OR (short-circuiting).
    OrOr,
    /// `e in xs` — list membership by structural equality (ADR-0040). Same
    /// precedence and non-associativity as the comparison operators.
    In,
}

impl BinOp {
    /// Whether this is a comparison, which types to `Bool` rather than to the
    /// type of its operands.
    pub const fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne
        )
    }

    /// Whether this is a boolean logical operator (`&&` or `||`).
    pub const fn is_logical(self) -> bool {
        matches!(self, BinOp::AndAnd | BinOp::OrOr)
    }
}

/// One arm of a `match`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub body: Expr,
}

/// A match pattern (exhaustiveness is a provable coverage property at lowering).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// `_`
    Wildcard,
    /// A binding pattern, `k`.
    Var(String),
    /// A constructor pattern, `Succ(k)` or `Zero` (empty args).
    Ctor { name: String, args: Vec<Pattern> },
}
