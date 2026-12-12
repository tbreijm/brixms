//! Finite-decision alpha plan lowering and canonical program identity (ADR-0030, ADR-0031, ADR-0032).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use brix_canon::{CanonWriter, Canonical, Digest, Domain};
use brix_syntax::ast;

use crate::l3_v2::{
    check_exhaustive_expr, is_reserved_list_operation_name, lower_expr_v2_with_ambiguous,
    DivModOpV2, L3ConfigBodyV2, L3ConfigDeclV2, L3ExprV2, L3PatternV2, L3Schema, L3SchemaBody,
    L3SchemaType, L3V2LowerError, L3ValueType, NumericBuiltinV2,
};

pub const MAX_SCHEMA_COUNT: usize = 128;
pub const MAX_SCHEMA_DEPTH: usize = 32;
pub const MAX_SCHEMA_EDGES: usize = 1024;

/// The profile marker for finite-decision alpha (ADR-0030 ⟨D-PROFILE⟩).
pub const FINITE_DECISION_PROFILE: &str = "brix.l3.finite-decision@1";

/// Maximum number of functions declared in a finite-decision module.
pub const MAX_FUNCTION_COUNT: usize = 256;

/// Maximum number of `commit` declarations in a finite-decision module (ADR-0039).
pub const MAX_COMMIT_COUNT: usize = 64;

/// Maximum number of `decide` declarations in a finite-decision module (ADR-0043).
pub const MAX_DECIDE_COUNT: usize = 64;

/// Maximum total number of per-entity instances across every `decide` block
/// in a module, summed over every block's own list length (ADR-0043). Each
/// block's own list is already bounded by an input's declared `max` (≤256)
/// or the derived-list cap (`MAX_DERIVED_LIST_LEN` = 4,096); this is an
/// additional, program-wide ceiling on how much per-entity deliberation work
/// one run can ask for, independent of how many blocks it is spread across.
pub const MAX_TOTAL_DECIDE_INSTANCES: usize = 4096;

/// Maximum number of parameters declared by a single function.
pub const MAX_FUNCTION_PARAMS: usize = 32;

/// Maximum nesting depth of expressions.
pub const MAX_EXPR_DEPTH: usize = 128;

/// Maximum number of AST expression nodes per expression.
pub const MAX_EXPR_NODES: usize = 4096;

/// A declared external input in a finite-decision plan (ADR-0031, ADR-0037).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionInput {
    pub ordinal: u64,
    pub name: String,
    pub ty: L3ValueType,
    /// Present exactly when `ty` is `L3ValueType::List`: the declared
    /// element type and maximum length of `List<T> max N` (ADR-0037).
    pub list: Option<FiniteDecisionListDecl>,
}

/// The declaration payload of a `List<T> max N` external input (ADR-0037).
///
/// `element` is a scalar or closed nominal schema type — never itself a list
/// (nested lists are refused at lowering, per ADR-0037 §Scope) — expressed as
/// [`L3SchemaType`] rather than [`L3ValueType`] because that is already the
/// vocabulary the rest of the codebase uses for "a scalar or a named schema"
/// (record fields, sum payloads, helper contracts), and reusing it here means
/// element validation reuses [`crate::l3_v2::validate_l3_value`] unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionListDecl {
    pub element: L3SchemaType,
    pub max: u64,
}

/// A declared function parameter or return contract (ADR-0032).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionContract {
    pub ty: L3ValueType,
    pub grade: Option<ast::Grade>,
    pub schema_ty: Option<L3SchemaType>,
}

/// A parameter in a finite-decision function definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionFnParam {
    pub name: String,
    pub contract: Option<FiniteDecisionContract>,
}

/// A normalized pure function definition in a finite-decision plan (ADR-0032).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionFunction {
    pub ordinal: u64,
    pub name: String,
    pub params: Vec<FiniteDecisionFnParam>,
    pub ret_contract: Option<FiniteDecisionContract>,
    pub body: L3ExprV2,
}

/// A normalized rule in a finite-decision plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionRule {
    pub ordinal: u64,
    pub name: String,
    pub body: L3ExprV2,
    pub depends_on: Vec<String>,
}

/// A candidate proposal in a finite-decision plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionProposal {
    pub ordinal: u64,
    pub name: String,
    pub deps: Vec<String>,
    pub priority: u64,
    pub guard: L3ExprV2,
    pub value: L3ExprV2,
}

/// The single commit block in a finite-decision plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionCommit {
    pub name: String,
    pub candidates: Vec<String>,
}

/// A `decide NAME for BINDER in LIST_EXPR { propose ... }` block (ADR-0043):
/// a commit pool instantiated once per element of `list`, in list order.
/// Every proposal's `guard`/`value` may read `binder` (bound to the current
/// element) in addition to everything an ordinary top-level `propose` can
/// read; a proposal's *name* is still checked for uniqueness program-wide,
/// exactly like a top-level `propose`, even though it is only ever a
/// candidate within this block's own per-entity pools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionDecide {
    pub name: String,
    pub binder: String,
    pub list: L3ExprV2,
    /// The block's candidate proposals, in declaration order. Every element
    /// of the instantiated list deliberates independently among exactly
    /// these candidates.
    pub proposals: Vec<FiniteDecisionProposal>,
}

/// A lowered finite-decision plan (ADR-0030, ADR-0031, ADR-0032).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiniteDecisionPlan {
    pub profile: String,
    pub configs: Vec<L3ConfigDeclV2>,
    pub inputs: Vec<FiniteDecisionInput>,
    pub functions: Vec<FiniteDecisionFunction>,
    pub lets: Vec<(String, L3ExprV2)>,
    pub rules: Vec<FiniteDecisionRule>,
    pub proposals: Vec<FiniteDecisionProposal>,
    /// The module's commit pools, in declaration order (ADR-0039). A
    /// finite-decision module declares at least one; a proposal may be a
    /// candidate in at most one of them ([`FiniteDecisionLowerError::ProposalInMultipleCommits`]).
    pub commits: Vec<FiniteDecisionCommit>,
    /// The module's per-entity `decide` blocks, in declaration order
    /// (ADR-0043). Possibly empty — a module that declares none keeps a
    /// byte-identical program id to before this feature existed.
    pub decides: Vec<FiniteDecisionDecide>,
    pub shows: Vec<L3ExprV2>,
    pub schemas: BTreeMap<String, L3Schema>,
    /// Declared type parameters of every `config` that has any (ADR-0042), in
    /// declaration order: `(config name, parameter names)`. A parameterized
    /// config's values are ordinary nominal constructors/records at runtime —
    /// type parameters are erased for evaluation, exactly like the `let`
    /// lane's `Stack<T>`/`Tree<T>` — so `configs` above (arity-only) is
    /// unaffected. This is carried separately, and bound into program
    /// identity only when nonempty (see
    /// [`finite_decision_program_preimage`]), purely so two configs that
    /// differ only in whether/how they are parameterized are not silently
    /// identified — a config's own arity-based encoding already distinguishes
    /// its variants and fields.
    pub generic_configs: Vec<(String, Vec<String>)>,
}

impl FiniteDecisionPlan {
    /// Look up an input by declared name.
    pub fn find_input(&self, name: &str) -> Option<&FiniteDecisionInput> {
        self.inputs.iter().find(|i| i.name == name)
    }

    /// Look up a function by declared name.
    pub fn find_function(&self, name: &str) -> Option<&FiniteDecisionFunction> {
        self.functions.iter().find(|f| f.name == name)
    }

    /// Look up a proposal by candidate name.
    pub fn find_proposal(&self, name: &str) -> Option<&FiniteDecisionProposal> {
        self.proposals.iter().find(|p| p.name == name)
    }

    /// Look up a commit pool by its declared name.
    pub fn find_commit(&self, name: &str) -> Option<&FiniteDecisionCommit> {
        self.commits.iter().find(|c| c.name == name)
    }

    /// The commit pool that lists `candidate` among its members, if any. A
    /// candidate is a member of at most one pool ([`FiniteDecisionLowerError::ProposalInMultipleCommits`]
    /// is rejected during lowering), so this is unambiguous.
    pub fn commit_of_candidate(&self, candidate: &str) -> Option<&FiniteDecisionCommit> {
        self.commits
            .iter()
            .find(|c| c.candidates.iter().any(|c| c == candidate))
    }

    /// Look up a `decide` block by its declared name (ADR-0043).
    pub fn find_decide(&self, name: &str) -> Option<&FiniteDecisionDecide> {
        self.decides.iter().find(|d| d.name == name)
    }

    /// The `decide` block that declares `candidate` as one of its own
    /// proposals, if any (ADR-0043). Proposal names are unique
    /// program-wide, so this is unambiguous.
    pub fn decide_of_candidate(&self, candidate: &str) -> Option<&FiniteDecisionDecide> {
        self.decides
            .iter()
            .find(|d| d.proposals.iter().any(|p| p.name == candidate))
    }

    /// Look up a proposal by candidate name, searching both top-level
    /// `commit` pools and every `decide` block (ADR-0043).
    pub fn find_any_proposal(&self, name: &str) -> Option<&FiniteDecisionProposal> {
        self.find_proposal(name).or_else(|| {
            self.decides
                .iter()
                .find_map(|d| d.proposals.iter().find(|p| p.name == name))
        })
    }
}

/// Errors occurring during finite-decision lowering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FiniteDecisionLowerError {
    BooleanOperandType {
        operator: &'static str,
        found: String,
    },
    /// A `filter`/`where`/`count`/`all`/`any` condition or a `sum`/`min`/
    /// `max` body has a statically known type other than the one it
    /// requires (ADR-0040, following the precedent ADR-0034 set for `&&`/
    /// `||`/`!` operands).
    ListBodyType {
        form: &'static str,
        expected: &'static str,
        found: String,
    },
    /// String concatenation and lexical less-than are outside the released
    /// expression profile. They are rejected during lowering rather than at
    /// the first runtime evaluation.
    UnsupportedStringOperator {
        operator: &'static str,
    },
    BooleanTypeAnalysisLimit,
    ProfileMismatch {
        expected: String,
        found: String,
    },
    ItemNotAllowed(String),
    NoCommit,
    /// More `commit` declarations than [`MAX_COMMIT_COUNT`] (ADR-0039). A
    /// module may declare multiple independent commit pools; this bounds how
    /// many, the way [`Self::TooManyFunctions`] bounds functions.
    TooManyCommits {
        limit: usize,
        count: usize,
    },
    /// Two `commit` declarations shared the same name (ADR-0039). Commit
    /// pool names must be unique within a module — they are readable facts
    /// (`show <commit name>`) and CLI/`brix test` selectors.
    DuplicateCommitName(String),
    EmptyCommit(String),
    /// More `decide` declarations than [`MAX_DECIDE_COUNT`] (ADR-0043).
    TooManyDecides {
        limit: usize,
        count: usize,
    },
    /// Two `decide` declarations shared the same name, or a `decide` shared a
    /// name with a `commit` (ADR-0043) — both are readable only via `show`
    /// and so occupy the same namespace.
    DuplicateDecideName(String),
    /// A `decide` block declared no `propose` members.
    EmptyDecide(String),
    /// A `commit` candidate list named a proposal declared inside a `decide`
    /// block (ADR-0043): a `decide`-scoped proposal is implicitly owned by
    /// its own block's per-entity pool and can never also be a `commit`
    /// candidate.
    CandidateOwnedByDecide {
        commit: String,
        candidate: String,
        decide: String,
    },
    /// Two `otherwise` proposals landed in the same `decide` block
    /// (ADR-0043, following ADR-0038's per-pool rule).
    MultipleOtherwiseInDecide {
        decide: String,
    },
    /// An `otherwise` proposal and an explicit `priority
    /// 18446744073709551615` proposal landed in the same `decide` block
    /// (ADR-0043, following ADR-0038's per-pool rule).
    AmbiguousFallbackPriorityInDecide {
        decide: String,
        otherwise: String,
        explicit: String,
    },
    DuplicateProposalName(String),
    DuplicateInputName(String),
    DuplicateFunctionName(String),
    /// A declaration claimed a name reserved for a built-in operation
    /// (ADR-0035, ADR-0040) or the built-in `List` type (ADR-0037). Refused
    /// where it is declared rather than silently losing to the built-in at
    /// every use.
    ReservedOperationName {
        name: String,
        kind: &'static str,
    },
    NumericOperandType {
        operation: &'static str,
        expected: String,
        found: String,
    },
    DuplicateItemName(String),
    DuplicateFunctionParameter {
        func: String,
        param: String,
    },
    TooManyFunctions {
        limit: usize,
        count: usize,
    },
    TooManyFunctionParams {
        func: String,
        limit: usize,
        count: usize,
    },
    FunctionArityMismatch {
        func: String,
        expected: usize,
        found: usize,
    },
    RuleFactReadInFunction {
        func: String,
        fact: String,
    },
    InputReadInFunction {
        func: String,
        input: String,
    },
    GlobalLetReadInFunction {
        func: String,
        binding: String,
    },
    UnsupportedContractType {
        ty: String,
        detail: String,
    },
    UnsupportedContractGrade {
        grade: ast::Grade,
        detail: String,
    },
    UnknownContractType {
        name: String,
    },
    InvalidSchema {
        name: String,
        detail: String,
    },
    SchemaDepthExceeded {
        limit: usize,
    },
    SchemaLimitExceeded {
        limit: usize,
        kind: &'static str,
    },
    ExpressionDepthExceeded {
        limit: usize,
    },
    ExpressionNodeLimitExceeded {
        limit: usize,
    },
    InputNameTooLong {
        limit: usize,
    },
    UnsupportedInputType {
        name: String,
        ty: String,
    },
    /// A `List<T> max N` input declared `N` outside `0..=256` (ADR-0037).
    ListMaxOutOfRange {
        name: String,
        max: u64,
        limit: u64,
    },
    /// A `List<T>` input whose element type `T` is itself `List<...>`
    /// (ADR-0037 §Scope: nested lists are deferred).
    NestedListNotAllowed {
        name: String,
    },
    /// A `List<T>` input whose element type `T` is not an admitted scalar
    /// (`Int`, `Bool`, `Str`, `F64`, `Decimal`) or a closed nominal schema.
    UnsupportedListElementType {
        name: String,
        ty: String,
    },
    UnknownCandidateInCommit {
        commit: String,
        candidate: String,
    },
    DuplicateCandidateInCommit {
        commit: String,
        candidate: String,
    },
    UndeclaredDependency {
        proposal: String,
        dep: String,
    },
    ForwardOrSelfDependency {
        proposal: String,
        dep: String,
    },
    UndeclaredFactRead {
        proposal: String,
        fact: String,
    },
    /// An inferred rule body, proposal guard, or proposal value read a rule
    /// declared at or after the reader itself (ADR-0038). Only reachable
    /// when the dependency list was omitted — an explicit (even empty)
    /// dependency list keeps today's `UndeclaredDependency`/
    /// `ForwardOrSelfDependency`/`UndeclaredFactRead` behavior unchanged.
    ForwardRuleRead {
        reader_kind: &'static str,
        reader: String,
        dep: String,
    },
    /// Two `otherwise` proposals landed in the same commit pool (ADR-0038).
    MultipleOtherwiseInCommit {
        commit: String,
    },
    /// An `otherwise` proposal and an explicit `priority
    /// 18446744073709551615` proposal landed in the same commit pool
    /// (ADR-0038): both would be the pool's fallback, so which one applies
    /// is ambiguous.
    AmbiguousFallbackPriority {
        commit: String,
        otherwise: String,
        explicit: String,
    },
    /// A candidate proposal appears in more than one `commit` pool
    /// (ADR-0039): a proposal may be committed by at most one pool.
    ProposalInMultipleCommits {
        candidate: String,
        first_commit: String,
        second_commit: String,
    },
    FunctionConstructorCollision {
        func: String,
        constructor: String,
    },
    DuplicateMatchBinder(String),
    RuleDependencyError(L3V2LowerError),
    ExprError(L3V2LowerError),
    UnresolvedImport(String),
}

impl fmt::Display for FiniteDecisionLowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BooleanOperandType { operator, found } => {
                write!(
                    f,
                    "logical {operator} requires Bool operands, found {found}"
                )
            }
            Self::ListBodyType {
                form,
                expected,
                found,
            } => {
                write!(f, "'{form}' requires a {expected} body, found {found}")
            }
            Self::BooleanTypeAnalysisLimit => {
                write!(
                    f,
                    "resource limit exceeded during Boolean operand type analysis"
                )
            }
            Self::UnsupportedStringOperator { operator } => write!(
                f,
                "operator '{operator}' is unsupported for Str operands in this profile"
            ),
            Self::ProfileMismatch { expected, found } => {
                write!(
                    f,
                    "profile mismatch: expected '{expected}', found '{found}'"
                )
            }
            Self::ItemNotAllowed(item) => write!(f, "item not allowed in finite-decision: {item}"),
            Self::NoCommit => write!(
                f,
                "finite-decision module must contain exactly one commit declaration, found none"
            ),
            Self::TooManyCommits { limit, count } => write!(
                f,
                "finite-decision module declares {count} commit pools, exceeding the limit of {limit}"
            ),
            Self::DuplicateCommitName(name) => {
                write!(f, "duplicate commit declaration name: '{name}'")
            }
            Self::EmptyCommit(name) => {
                write!(f, "commit declaration '{name}' has no candidate members")
            }
            Self::TooManyDecides { limit, count } => write!(
                f,
                "finite-decision module declares {count} decide blocks, exceeding the limit of {limit}"
            ),
            Self::DuplicateDecideName(name) => {
                write!(f, "duplicate decide/commit declaration name: '{name}'")
            }
            Self::EmptyDecide(name) => {
                write!(f, "decide block '{name}' has no propose members")
            }
            Self::CandidateOwnedByDecide {
                commit,
                candidate,
                decide,
            } => write!(
                f,
                "commit '{commit}' references '{candidate}', which is declared inside decide block '{decide}' and cannot also be a commit candidate"
            ),
            Self::MultipleOtherwiseInDecide { decide } => write!(
                f,
                "decide '{decide}' has more than one 'otherwise' proposal; at most one is allowed per decide block"
            ),
            Self::AmbiguousFallbackPriorityInDecide {
                decide,
                otherwise,
                explicit,
            } => write!(
                f,
                "decide '{decide}' has both an 'otherwise' proposal ('{otherwise}') and a proposal with explicit priority 18446744073709551615 ('{explicit}'); the fallback is ambiguous"
            ),
            Self::DuplicateProposalName(name) => write!(f, "duplicate proposal name: '{name}'"),
            Self::DuplicateInputName(name) => write!(f, "duplicate input name: '{name}'"),
            Self::DuplicateFunctionName(name) => write!(f, "duplicate function name: '{name}'"),
            Self::ReservedOperationName { name, kind } => write!(
                f,
                "{kind} '{name}' uses a name reserved for a built-in; rename it"
            ),
            Self::NumericOperandType { operation, expected, found } => write!(f,
                "{operation} requires {expected}; found {found}"),
            Self::DuplicateItemName(name) => write!(f, "duplicate top-level item name: '{name}'"),
            Self::DuplicateFunctionParameter { func, param } => {
                write!(f, "duplicate parameter '{param}' in function '{func}'")
            }
            Self::TooManyFunctions { limit, count } => {
                write!(f, "function count exceeds limit ({count} > {limit})")
            }
            Self::TooManyFunctionParams { func, limit, count } => {
                write!(
                    f,
                    "parameter count in function '{func}' exceeds limit ({count} > {limit})"
                )
            }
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
            Self::RuleFactReadInFunction { func, fact } => {
                write!(
                    f,
                    "function '{func}' reads rule fact '{fact}'; pure helpers cannot access rule facts"
                )
            }
            Self::InputReadInFunction { func, input } => {
                write!(
                    f,
                    "function '{func}' reads input '{input}'; pure helpers cannot access external inputs directly"
                )
            }
            Self::GlobalLetReadInFunction { func, binding } => {
                write!(
                    f,
                    "function '{func}' reads global binding '{binding}'; pure helpers must take all data as parameters"
                )
            }
            Self::UnsupportedContractType { ty, detail } => {
                write!(f, "unsupported contract type '{ty}': {detail}")
            }
            Self::UnsupportedContractGrade { grade, detail } => {
                write!(f, "unsupported contract grade '{grade:?}': {detail}")
            }
            Self::UnknownContractType { name } => {
                write!(f, "unknown contract type '{name}'")
            }
            Self::InvalidSchema { name, detail } => write!(f, "invalid schema '{name}': {detail}"),
            Self::SchemaDepthExceeded { limit } => {
                write!(f, "schema dependency depth exceeds limit ({limit})")
            }
            Self::SchemaLimitExceeded { limit, kind } => {
                write!(f, "schema {kind} exceeds limit ({limit})")
            }
            Self::ExpressionDepthExceeded { limit } => {
                write!(f, "expression nesting depth exceeds limit ({limit})")
            }
            Self::ExpressionNodeLimitExceeded { limit } => {
                write!(f, "expression node count exceeds limit ({limit})")
            }
            Self::InputNameTooLong { limit } => {
                write!(f, "input name exceeds length limit ({limit} bytes)")
            }
            Self::UnsupportedInputType { name, ty } => {
                write!(f, "unsupported input type for '{name}': '{ty}' (expected Int, Bool, Str, F64, Decimal, Date, a closed nominal schema, or a bounded List)")
            }
            Self::ListMaxOutOfRange { name, max, limit } => {
                write!(
                    f,
                    "input '{name}' declares 'max {max}', which exceeds the limit of {limit}"
                )
            }
            Self::NestedListNotAllowed { name } => {
                write!(
                    f,
                    "input '{name}' declares a nested list element type, which is not supported"
                )
            }
            Self::UnsupportedListElementType { name, ty } => {
                write!(
                    f,
                    "unsupported list element type for input '{name}': '{ty}' (only Int, Bool, Str, F64, Decimal, or a closed nominal schema are supported)"
                )
            }
            Self::UnknownCandidateInCommit { commit, candidate } => {
                write!(
                    f,
                    "commit '{commit}' references undeclared proposal '{candidate}'"
                )
            }
            Self::DuplicateCandidateInCommit { commit, candidate } => {
                write!(
                    f,
                    "commit '{commit}' contains duplicate candidate '{candidate}'"
                )
            }
            Self::UndeclaredDependency { proposal, dep } => {
                write!(f, "proposal '{proposal}' declares dependency '{dep}' which is not an earlier rule")
            }
            Self::ForwardOrSelfDependency { proposal, dep } => {
                write!(
                    f,
                    "proposal '{proposal}' has forward or self-dependency on '{dep}'"
                )
            }
            Self::UndeclaredFactRead { proposal, fact } => {
                write!(f, "proposal '{proposal}' reads fact '{fact}' without declaring it as a dependency")
            }
            Self::ForwardRuleRead {
                reader_kind,
                reader,
                dep,
            } => {
                if dep == reader {
                    write!(
                        f,
                        "{reader_kind} '{reader}' reads itself; rules can only read rules declared above them"
                    )
                } else {
                    write!(
                        f,
                        "{reader_kind} '{reader}' reads rule '{dep}', which is declared below it; rules can only read rules declared above them"
                    )
                }
            }
            Self::MultipleOtherwiseInCommit { commit } => {
                write!(
                    f,
                    "commit '{commit}' has more than one 'otherwise' proposal; at most one is allowed per commit"
                )
            }
            Self::AmbiguousFallbackPriority {
                commit,
                otherwise,
                explicit,
            } => {
                write!(
                    f,
                    "commit '{commit}' has both an 'otherwise' proposal ('{otherwise}') and a proposal with explicit priority 18446744073709551615 ('{explicit}'); the fallback is ambiguous"
                )
            }
            Self::ProposalInMultipleCommits {
                candidate,
                first_commit,
                second_commit,
            } => {
                write!(
                    f,
                    "proposal '{candidate}' is a candidate in more than one commit ('{first_commit}' and '{second_commit}'); a proposal may be committed by at most one commit pool"
                )
            }
            Self::FunctionConstructorCollision { func, constructor } => {
                write!(
                    f,
                    "function '{func}' collides with declared constructor '{constructor}'"
                )
            }
            Self::DuplicateMatchBinder(binder) => {
                write!(f, "duplicate binder '{binder}' in match pattern")
            }
            // `{err}`, not `{err:?}`: the inner error's `Display` is where the
            // explanation lives (which operator, which replacement, which
            // name), and rendering the Debug form discarded all of it at the
            // one boundary a user actually reads.
            Self::RuleDependencyError(err) => write!(f, "rule dependency error: {err}"),
            Self::ExprError(err) => write!(f, "expression lowering error: {err}"),
            Self::UnresolvedImport(path) => write!(f, "unresolved import: {path}"),
        }
    }
}

impl std::error::Error for FiniteDecisionLowerError {}

impl FiniteDecisionLowerError {
    /// What this error is about, as `(item name, specific identifier)` — a
    /// subject a [`brix_syntax::SourceMap`] built alongside the AST can
    /// resolve to a line/column without the AST itself carrying spans.
    ///
    /// The item name identifies which top-level declaration to look up; the
    /// identifier, when present, narrows the location to a specific token
    /// inside it (e.g. proposal `a`'s dependency `y`). `None` overall means
    /// this error is not naturally about one declaration (a module-wide
    /// admissibility or resource-limit failure).
    pub fn location_subject(&self) -> Option<(&str, Option<&str>)> {
        match self {
            Self::EmptyCommit(name) => Some((name, None)),
            Self::DuplicateProposalName(name) => Some((name, None)),
            Self::DuplicateInputName(name) => Some((name, None)),
            Self::DuplicateFunctionName(name) => Some((name, None)),
            Self::DuplicateItemName(name) => Some((name, None)),
            Self::UnknownCandidateInCommit { commit, candidate } => Some((commit, Some(candidate))),
            Self::DuplicateCandidateInCommit { commit, candidate } => {
                Some((commit, Some(candidate)))
            }
            Self::UndeclaredDependency { proposal, dep } => Some((proposal, Some(dep))),
            Self::ForwardOrSelfDependency { proposal, dep } => Some((proposal, Some(dep))),
            Self::UndeclaredFactRead { proposal, fact } => Some((proposal, Some(fact))),
            Self::DuplicateFunctionParameter { func, param } => Some((func, Some(param))),
            Self::TooManyFunctionParams { func, .. } => Some((func, None)),
            Self::FunctionArityMismatch { func, .. } => Some((func, None)),
            Self::RuleFactReadInFunction { func, fact } => Some((func, Some(fact))),
            Self::InputReadInFunction { func, input } => Some((func, Some(input))),
            Self::GlobalLetReadInFunction { func, binding } => Some((func, Some(binding))),
            Self::UnknownContractType { name } => Some((name, None)),
            Self::InvalidSchema { name, .. } => Some((name, None)),
            Self::UnsupportedInputType { name, .. } => Some((name, None)),
            Self::FunctionConstructorCollision { func, .. } => Some((func, None)),
            Self::ReservedOperationName { name, .. } => Some((name, None)),
            Self::DuplicateCommitName(name) => Some((name, None)),
            Self::DuplicateDecideName(name) => Some((name, None)),
            Self::EmptyDecide(name) => Some((name, None)),
            Self::TooManyDecides { .. } => None,
            Self::CandidateOwnedByDecide {
                commit, candidate, ..
            } => Some((commit, Some(candidate))),
            Self::MultipleOtherwiseInDecide { decide } => Some((decide, None)),
            Self::AmbiguousFallbackPriorityInDecide {
                decide, explicit, ..
            } => Some((decide, Some(explicit))),
            Self::ForwardRuleRead { reader, dep, .. } => Some((reader, Some(dep))),
            Self::MultipleOtherwiseInCommit { commit } => Some((commit, None)),
            Self::AmbiguousFallbackPriority {
                commit, explicit, ..
            } => Some((commit, Some(explicit))),
            Self::ProposalInMultipleCommits {
                candidate,
                second_commit,
                ..
            } => Some((second_commit, Some(candidate))),
            _ => None,
        }
    }
}

/// Helper function checking that expression nesting depth and node limits are respected.
fn check_expr_bounds(
    e: &ast::Expr,
    depth: usize,
    node_count: &mut usize,
) -> Result<(), FiniteDecisionLowerError> {
    if depth > MAX_EXPR_DEPTH {
        return Err(FiniteDecisionLowerError::ExpressionDepthExceeded {
            limit: MAX_EXPR_DEPTH,
        });
    }
    *node_count += 1;
    if *node_count > MAX_EXPR_NODES {
        return Err(FiniteDecisionLowerError::ExpressionNodeLimitExceeded {
            limit: MAX_EXPR_NODES,
        });
    }
    match e {
        ast::Expr::Num(_) | ast::Expr::Str(_) | ast::Expr::Bool(_) | ast::Expr::Var(_) => Ok(()),
        ast::Expr::Field(base, _)
        | ast::Expr::Prove(base)
        | ast::Expr::Why(base)
        | ast::Expr::Audit(base)
        | ast::Expr::Not(base) => check_expr_bounds(base, depth + 1, node_count),
        ast::Expr::CollectTake { collection, limit } => {
            check_expr_bounds(collection, depth + 1, node_count)?;
            check_expr_bounds(limit, depth + 1, node_count)
        }
        ast::Expr::Record { fields, .. } => {
            for (_, val) in fields {
                check_expr_bounds(val, depth + 1, node_count)?;
            }
            Ok(())
        }
        ast::Expr::Call { args, .. } => {
            for a in args {
                check_expr_bounds(a, depth + 1, node_count)?;
            }
            Ok(())
        }
        ast::Expr::Bin { lhs, rhs, .. } => {
            check_expr_bounds(lhs, depth + 1, node_count)?;
            check_expr_bounds(rhs, depth + 1, node_count)
        }
        ast::Expr::Match {
            scrutinee, arms, ..
        } => {
            check_expr_bounds(scrutinee, depth + 1, node_count)?;
            for arm in arms {
                check_expr_bounds(&arm.body, depth + 1, node_count)?;
            }
            Ok(())
        }
        ast::Expr::Lambda { body, .. } => check_expr_bounds(body, depth + 1, node_count),
        ast::Expr::ListLit(items) => {
            for item in items {
                check_expr_bounds(item, depth + 1, node_count)?;
            }
            Ok(())
        }
        ast::Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            for (_, source) in generators {
                check_expr_bounds(source, depth + 1, node_count)?;
            }
            if let Some(w) = where_clause {
                check_expr_bounds(w, depth + 1, node_count)?;
            }
            check_expr_bounds(yield_expr, depth + 1, node_count)
        }
        ast::Expr::AnonRecord(fields) => {
            for (_, val) in fields {
                check_expr_bounds(val, depth + 1, node_count)?;
            }
            Ok(())
        }
        ast::Expr::Validate { arg, .. } => check_expr_bounds(arg, depth + 1, node_count),
        ast::Expr::Ascribe { expr, .. } => check_expr_bounds(expr, depth + 1, node_count),
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct InstantiationKey {
    pub decl: String,
    pub args: Vec<L3SchemaType>,
}

impl InstantiationKey {
    pub fn display_name(&self) -> String {
        if self.args.is_empty() {
            self.decl.clone()
        } else {
            format!(
                "{}<{}>",
                self.decl,
                self.args
                    .iter()
                    .map(|a| a.display_name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

fn has_config_reference(ty: &ast::Ty, configs: &BTreeMap<String, &ast::ConfigDecl>) -> bool {
    match ty {
        ast::Ty::Named(name) => configs.contains_key(name),
        ast::Ty::App(name, args) if name == "List" => {
            args.iter().any(|arg| has_config_reference(arg, configs))
        }
        ast::Ty::App(name, _) => configs.contains_key(name),
        ast::Ty::Graded(inner, _) => has_config_reference(inner, configs),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_schema_type(
    ty: &ast::Ty,
    owner: &str,
    configs: &BTreeMap<String, &ast::ConfigDecl>,
    type_env: &BTreeMap<String, L3SchemaType>,
    schemas: &mut BTreeMap<String, L3Schema>,
    visiting: &mut BTreeSet<InstantiationKey>,
    expansions: &mut usize,
    edges: &mut usize,
    depth: usize,
) -> Result<L3SchemaType, FiniteDecisionLowerError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(FiniteDecisionLowerError::SchemaDepthExceeded {
            limit: MAX_SCHEMA_DEPTH,
        });
    }
    match ty {
        ast::Ty::Named(name) => {
            if let Some(concrete) = type_env.get(name) {
                return Ok(concrete.clone());
            }
            match name.as_str() {
                "Int" => Ok(L3SchemaType::Int),
                "Bool" => Ok(L3SchemaType::Bool),
                "Str" => Ok(L3SchemaType::Str),
                "F64" => Ok(L3SchemaType::F64),
                "Decimal" => Ok(L3SchemaType::Decimal),
                // A declared config named `Date` keeps its meaning (Beta 1).
                "Date" if !configs.contains_key("Date") => Ok(L3SchemaType::Date),
                other => {
                    let Some(config) = configs.get(other) else {
                        return Err(FiniteDecisionLowerError::InvalidSchema {
                            name: owner.to_string(),
                            detail: format!("unknown field or payload type '{other}'"),
                        });
                    };
                    if !config.params.is_empty() {
                        return Err(FiniteDecisionLowerError::InvalidSchema {
                            name: other.to_string(),
                            detail: "a generic config (ADR-0042) may be used as an internal value, but cannot \
                                     be validated as an input or helper-contract schema: type parameters are \
                                     erased at evaluation, so there is nothing left to check a payload against"
                                .to_string(),
                        });
                    }
                    let key = InstantiationKey {
                        decl: other.to_string(),
                        args: Vec::new(),
                    };
                    let next_depth = depth + 1;
                    if next_depth > MAX_SCHEMA_DEPTH {
                        return Err(FiniteDecisionLowerError::SchemaDepthExceeded {
                            limit: MAX_SCHEMA_DEPTH,
                        });
                    }
                    if !schemas.contains_key(other) {
                        instantiate_schema(
                            &key, config, configs, schemas, visiting, expansions, edges, next_depth,
                        )?;
                    }
                    Ok(L3SchemaType::Named(other.to_string()))
                }
            }
        }
        ast::Ty::App(name, args) => {
            if name == "List" {
                if args.len() != 1 {
                    return Err(FiniteDecisionLowerError::InvalidSchema {
                        name: owner.to_string(),
                        detail: format!("List requires 1 type argument, found {}", args.len()),
                    });
                }
                let elem = resolve_schema_type(
                    &args[0], owner, configs, type_env, schemas, visiting, expansions, edges, depth,
                )?;
                Ok(L3SchemaType::List(Box::new(elem)))
            } else {
                let Some(config) = configs.get(name) else {
                    return Err(FiniteDecisionLowerError::InvalidSchema {
                        name: owner.to_string(),
                        detail: format!("unknown generic config '{name}'"),
                    });
                };
                if args.len() != config.params.len() {
                    return Err(FiniteDecisionLowerError::InvalidSchema {
                        name: owner.to_string(),
                        detail: format!(
                            "generic config '{name}' requires {} type argument(s), found {}",
                            config.params.len(),
                            args.len()
                        ),
                    });
                }
                let mut resolved_args = Vec::with_capacity(args.len());
                for arg in args {
                    let r = resolve_schema_type(
                        arg, owner, configs, type_env, schemas, visiting, expansions, edges, depth,
                    )?;
                    resolved_args.push(r);
                }
                let key = InstantiationKey {
                    decl: name.clone(),
                    args: resolved_args,
                };
                let display_name = key.display_name();
                let next_depth = depth + 1;
                if next_depth > MAX_SCHEMA_DEPTH {
                    return Err(FiniteDecisionLowerError::SchemaDepthExceeded {
                        limit: MAX_SCHEMA_DEPTH,
                    });
                }
                if !schemas.contains_key(&display_name) {
                    instantiate_schema(
                        &key, config, configs, schemas, visiting, expansions, edges, next_depth,
                    )?;
                }
                Ok(L3SchemaType::Named(display_name))
            }
        }
        ast::Ty::Graded(_, grade) => Err(FiniteDecisionLowerError::InvalidSchema {
            name: owner.to_string(),
            detail: format!("graded schema component is unsupported ({grade:?})"),
        }),
        ast::Ty::Record(_) => Err(FiniteDecisionLowerError::InvalidSchema {
            name: owner.to_string(),
            detail: "anonymous record schema components are unsupported".to_string(),
        }),
        ast::Ty::Refine { .. } | ast::Ty::Scalar(_) | ast::Ty::Given { .. } => {
            Err(FiniteDecisionLowerError::InvalidSchema {
                name: owner.to_string(),
                detail: "evidence-profile types are not finite-decision schemas (ADR-0048)"
                    .to_string(),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn instantiate_schema(
    key: &InstantiationKey,
    config: &ast::ConfigDecl,
    configs: &BTreeMap<String, &ast::ConfigDecl>,
    schemas: &mut BTreeMap<String, L3Schema>,
    visiting: &mut BTreeSet<InstantiationKey>,
    expansions: &mut usize,
    edges: &mut usize,
    depth: usize,
) -> Result<(), FiniteDecisionLowerError> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(FiniteDecisionLowerError::SchemaDepthExceeded {
            limit: MAX_SCHEMA_DEPTH,
        });
    }
    *expansions = expansions.saturating_add(1);
    if *expansions > MAX_SCHEMA_COUNT {
        return Err(FiniteDecisionLowerError::SchemaLimitExceeded {
            limit: MAX_SCHEMA_COUNT,
            kind: "expansions",
        });
    }
    if !visiting.insert(key.clone()) {
        return Err(FiniteDecisionLowerError::InvalidSchema {
            name: key.display_name(),
            detail: "recursive schemas are unsupported".to_string(),
        });
    }
    let mut type_env = BTreeMap::new();
    for (param_name, arg_ty) in config.params.iter().zip(&key.args) {
        type_env.insert(param_name.clone(), arg_ty.clone());
    }

    let body = match &config.body {
        ast::ConfigBody::Sum(variants) => {
            let mut out = Vec::with_capacity(variants.len());
            for variant in variants {
                let mut payloads = Vec::with_capacity(variant.params.len());
                for ty in &variant.params {
                    *edges = edges.saturating_add(1);
                    if *edges > MAX_SCHEMA_EDGES {
                        return Err(FiniteDecisionLowerError::SchemaLimitExceeded {
                            limit: MAX_SCHEMA_EDGES,
                            kind: "edges",
                        });
                    }
                    let payload = resolve_schema_type(
                        ty,
                        &key.display_name(),
                        configs,
                        &type_env,
                        schemas,
                        visiting,
                        expansions,
                        edges,
                        depth,
                    )?;
                    payloads.push(payload);
                }
                out.push((variant.name.clone(), payloads));
            }
            L3SchemaBody::Sum(out)
        }
        ast::ConfigBody::Record(fields) => {
            let mut out = BTreeMap::new();
            for field in fields {
                *edges = edges.saturating_add(1);
                if *edges > MAX_SCHEMA_EDGES {
                    return Err(FiniteDecisionLowerError::SchemaLimitExceeded {
                        limit: MAX_SCHEMA_EDGES,
                        kind: "edges",
                    });
                }
                let field_type = resolve_schema_type(
                    &field.ty,
                    &key.display_name(),
                    configs,
                    &type_env,
                    schemas,
                    visiting,
                    expansions,
                    edges,
                    depth,
                )?;
                if out.insert(field.name.clone(), field_type).is_some() {
                    return Err(FiniteDecisionLowerError::InvalidSchema {
                        name: key.display_name(),
                        detail: format!("duplicate field '{}'", field.name),
                    });
                }
            }
            L3SchemaBody::Record(out)
        }
    };
    visiting.remove(key);
    let name = key.display_name();
    schemas.insert(name.clone(), L3Schema { name, body });
    if schemas.len() > MAX_SCHEMA_COUNT {
        return Err(FiniteDecisionLowerError::SchemaLimitExceeded {
            limit: MAX_SCHEMA_COUNT,
            kind: "count",
        });
    }
    Ok(())
}

fn collect_ascribe_schemas_from_expr(
    expr: &ast::Expr,
    configs: &BTreeMap<String, &ast::ConfigDecl>,
    type_env: &BTreeMap<String, L3SchemaType>,
    schemas: &mut BTreeMap<String, L3Schema>,
    visiting: &mut BTreeSet<InstantiationKey>,
    expansions: &mut usize,
    edges: &mut usize,
) -> Result<(), FiniteDecisionLowerError> {
    match expr {
        ast::Expr::Ascribe { expr, ty } => {
            let _ = resolve_schema_type(
                ty, "ascribe", configs, type_env, schemas, visiting, expansions, edges, 0,
            )?;
            collect_ascribe_schemas_from_expr(
                expr, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        ast::Expr::Bin { lhs, rhs, .. } => {
            collect_ascribe_schemas_from_expr(
                lhs, configs, type_env, schemas, visiting, expansions, edges,
            )?;
            collect_ascribe_schemas_from_expr(
                rhs, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        ast::Expr::Not(expr)
        | ast::Expr::Prove(expr)
        | ast::Expr::Why(expr)
        | ast::Expr::Audit(expr) => {
            collect_ascribe_schemas_from_expr(
                expr, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        ast::Expr::Validate { arg, .. } => {
            collect_ascribe_schemas_from_expr(
                arg, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        ast::Expr::Call { args, .. } => {
            for a in args {
                collect_ascribe_schemas_from_expr(
                    a, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
        }
        ast::Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_ascribe_schemas_from_expr(
                scrutinee, configs, type_env, schemas, visiting, expansions, edges,
            )?;
            for arm in arms {
                collect_ascribe_schemas_from_expr(
                    &arm.body, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
        }
        ast::Expr::Record { fields, .. } => {
            for (_, f_expr) in fields {
                collect_ascribe_schemas_from_expr(
                    f_expr, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
        }
        ast::Expr::AnonRecord(fields) => {
            for (_, f_expr) in fields {
                collect_ascribe_schemas_from_expr(
                    f_expr, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
        }
        ast::Expr::Lambda { body, .. } => {
            collect_ascribe_schemas_from_expr(
                body, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        ast::Expr::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            for (_, g_expr) in generators {
                collect_ascribe_schemas_from_expr(
                    g_expr, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
            if let Some(w) = where_clause {
                collect_ascribe_schemas_from_expr(
                    w, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
            collect_ascribe_schemas_from_expr(
                yield_expr, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        ast::Expr::ListLit(items) => {
            for item in items {
                collect_ascribe_schemas_from_expr(
                    item, configs, type_env, schemas, visiting, expansions, edges,
                )?;
            }
        }
        ast::Expr::Field(base, _) => {
            collect_ascribe_schemas_from_expr(
                base, configs, type_env, schemas, visiting, expansions, edges,
            )?;
        }
        _ => {}
    }
    Ok(())
}

fn collect_reachable_schemas(
    module: &ast::Module,
) -> Result<BTreeMap<String, L3Schema>, FiniteDecisionLowerError> {
    let configs: BTreeMap<String, &ast::ConfigDecl> = module
        .items
        .iter()
        .filter_map(|item| match item {
            ast::Item::Config(config) => Some((config.name.clone(), config)),
            _ => None,
        })
        .collect();

    let mut schemas = BTreeMap::new();
    let mut visiting = BTreeSet::new();
    let mut expansions = 0;
    let mut edges = 0;
    let type_env = BTreeMap::new();

    for item in &module.items {
        match item {
            ast::Item::Input(input) => {
                if has_config_reference(&input.ty, &configs) {
                    let _ = resolve_schema_type(
                        &input.ty,
                        &input.name,
                        &configs,
                        &type_env,
                        &mut schemas,
                        &mut visiting,
                        &mut expansions,
                        &mut edges,
                        0,
                    )?;
                }
            }
            ast::Item::Fn(function) => {
                for parameter in &function.params {
                    if let Some(ty) = &parameter.ty {
                        if has_config_reference(ty, &configs) {
                            let _ = resolve_schema_type(
                                ty,
                                &function.name,
                                &configs,
                                &type_env,
                                &mut schemas,
                                &mut visiting,
                                &mut expansions,
                                &mut edges,
                                0,
                            )?;
                        }
                    }
                }
                if let Some(ty) = &function.ret {
                    if has_config_reference(ty, &configs) {
                        let _ = resolve_schema_type(
                            ty,
                            &function.name,
                            &configs,
                            &type_env,
                            &mut schemas,
                            &mut visiting,
                            &mut expansions,
                            &mut edges,
                            0,
                        )?;
                    }
                }
                collect_ascribe_schemas_from_expr(
                    &function.body,
                    &configs,
                    &type_env,
                    &mut schemas,
                    &mut visiting,
                    &mut expansions,
                    &mut edges,
                )?;
            }
            ast::Item::Let(l) => {
                collect_ascribe_schemas_from_expr(
                    &l.value,
                    &configs,
                    &type_env,
                    &mut schemas,
                    &mut visiting,
                    &mut expansions,
                    &mut edges,
                )?;
            }
            ast::Item::Rule(r) => {
                collect_ascribe_schemas_from_expr(
                    &r.body,
                    &configs,
                    &type_env,
                    &mut schemas,
                    &mut visiting,
                    &mut expansions,
                    &mut edges,
                )?;
            }
            ast::Item::Propose(p) => {
                collect_ascribe_schemas_from_expr(
                    &p.guard,
                    &configs,
                    &type_env,
                    &mut schemas,
                    &mut visiting,
                    &mut expansions,
                    &mut edges,
                )?;
                collect_ascribe_schemas_from_expr(
                    &p.value,
                    &configs,
                    &type_env,
                    &mut schemas,
                    &mut visiting,
                    &mut expansions,
                    &mut edges,
                )?;
            }
            ast::Item::Decide(d) => {
                collect_ascribe_schemas_from_expr(
                    &d.list,
                    &configs,
                    &type_env,
                    &mut schemas,
                    &mut visiting,
                    &mut expansions,
                    &mut edges,
                )?;
                for p in &d.proposals {
                    collect_ascribe_schemas_from_expr(
                        &p.guard,
                        &configs,
                        &type_env,
                        &mut schemas,
                        &mut visiting,
                        &mut expansions,
                        &mut edges,
                    )?;
                    collect_ascribe_schemas_from_expr(
                        &p.value,
                        &configs,
                        &type_env,
                        &mut schemas,
                        &mut visiting,
                        &mut expansions,
                        &mut edges,
                    )?;
                }
            }
            _ => {}
        }
    }

    Ok(schemas)
}

fn resolve_type_ast_simple(
    ty: &ast::Ty,
    schemas: &BTreeMap<String, L3Schema>,
) -> Result<L3SchemaType, FiniteDecisionLowerError> {
    match ty {
        ast::Ty::Named(name) => match name.as_str() {
            "Int" => Ok(L3SchemaType::Int),
            "Bool" => Ok(L3SchemaType::Bool),
            "Str" => Ok(L3SchemaType::Str),
            "F64" => Ok(L3SchemaType::F64),
            "Decimal" => Ok(L3SchemaType::Decimal),
            "Date" if !schemas.contains_key("Date") => Ok(L3SchemaType::Date),
            other if schemas.contains_key(other) => Ok(L3SchemaType::Named(other.to_string())),
            other => Err(FiniteDecisionLowerError::UnknownContractType {
                name: other.to_string(),
            }),
        },
        ast::Ty::App(name, args) if name == "List" => {
            if args.len() != 1 {
                return Err(FiniteDecisionLowerError::InvalidSchema {
                    name: "List".to_string(),
                    detail: "List requires 1 type argument".to_string(),
                });
            }
            let elem = resolve_type_ast_simple(&args[0], schemas)?;
            Ok(L3SchemaType::List(Box::new(elem)))
        }
        ast::Ty::App(name, args) => {
            let mut resolved = Vec::with_capacity(args.len());
            for a in args {
                resolved.push(resolve_type_ast_simple(a, schemas)?);
            }
            let key = InstantiationKey {
                decl: name.clone(),
                args: resolved,
            };
            let display_name = key.display_name();
            if !schemas.contains_key(&display_name) {
                return Err(FiniteDecisionLowerError::UnsupportedContractType {
                    ty: format!("{name}<...>"),
                    detail: "a parameterized type cannot appear in a function contract or input \
                             declaration (ADR-0042): type parameters are erased at evaluation, so \
                             there is no payload shape left to check against — write the contract \
                             without a return/parameter annotation instead, or use the type only \
                             as an internal (uncontracted) value"
                        .to_string(),
                });
            }
            Ok(L3SchemaType::Named(display_name))
        }
        other => Err(FiniteDecisionLowerError::InvalidSchema {
            name: "type".to_string(),
            detail: format!("unsupported type expression: {other:?}"),
        }),
    }
}

/// Parse and validate a contract type and optional grade annotation (ADR-0032).
fn parse_contract(
    ty: &ast::Ty,
    declared_sum_configs: &BTreeSet<String>,
    declared_record_configs: &BTreeSet<String>,
    schemas: &BTreeMap<String, L3Schema>,
) -> Result<FiniteDecisionContract, FiniteDecisionLowerError> {
    let (inner_ty, grade) = match ty {
        ast::Ty::Graded(inner, g) => match g {
            ast::Grade::Derived => (inner.as_ref(), Some(ast::Grade::Derived)),
            ast::Grade::Proven | ast::Grade::Audited => {
                return Err(FiniteDecisionLowerError::UnsupportedContractGrade {
                    grade: *g,
                    detail: "helpers cannot declare or elevate to @Proven or @Audited".to_string(),
                });
            }
        },
        other => (other, None),
    };

    let (value_type, schema_ty) = match inner_ty {
        ast::Ty::Named(name) => match name.as_str() {
            "Int" => (L3ValueType::Int, None),
            "Bool" => (L3ValueType::Bool, None),
            "Str" => (L3ValueType::Str, None),
            "F64" => (L3ValueType::F64, None),
            "Decimal" => (L3ValueType::Decimal, None),
            "Date"
                if !(declared_sum_configs.contains("Date")
                    || declared_record_configs.contains("Date")
                    || schemas.contains_key("Date")) =>
            {
                (L3ValueType::Date, None)
            }
            "Float" => {
                return Err(FiniteDecisionLowerError::UnsupportedContractType {
                    ty: "Float".to_string(),
                    detail: "Float is not supported in finite-decision".to_string(),
                });
            }
            n if declared_sum_configs.contains(n)
                || declared_record_configs.contains(n)
                || schemas.contains_key(n) =>
            {
                let Some(schema) = schemas.get(n) else {
                    return Err(FiniteDecisionLowerError::UnknownContractType {
                        name: n.to_string(),
                    });
                };
                match &schema.body {
                    L3SchemaBody::Sum(_) => (
                        L3ValueType::Sum(n.to_string()),
                        Some(L3SchemaType::Named(n.to_string())),
                    ),
                    L3SchemaBody::Record(_) => (
                        L3ValueType::Record(n.to_string()),
                        Some(L3SchemaType::Named(n.to_string())),
                    ),
                }
            }
            n => {
                return Err(FiniteDecisionLowerError::UnknownContractType {
                    name: n.to_string(),
                });
            }
        },
        ast::Ty::Record(_) => {
            return Err(FiniteDecisionLowerError::UnsupportedContractType {
                ty: "anonymous record".to_string(),
                detail: "anonymous record types are not supported in function contracts"
                    .to_string(),
            });
        }
        ast::Ty::App(name, args) if name == "List" => {
            if args.len() != 1 {
                return Err(FiniteDecisionLowerError::UnsupportedContractType {
                    ty: format!("List<{} args>", args.len()),
                    detail: "List requires exactly one type argument".to_string(),
                });
            }
            let elem_schema = resolve_type_ast_simple(&args[0], schemas)?;
            (
                L3ValueType::List,
                Some(L3SchemaType::List(Box::new(elem_schema))),
            )
        }
        ast::Ty::App(name, args) => {
            let mut resolved_args = Vec::with_capacity(args.len());
            for arg in args {
                let sub_schema = resolve_type_ast_simple(arg, schemas)?;
                resolved_args.push(sub_schema);
            }
            let key = InstantiationKey {
                decl: name.clone(),
                args: resolved_args,
            };
            let display_name = key.display_name();
            let Some(schema) = schemas.get(&display_name) else {
                return Err(FiniteDecisionLowerError::UnsupportedContractType {
                    ty: format!("{name}<...>"),
                    detail: "a parameterized type cannot appear in a function contract or input \
                             declaration (ADR-0042): type parameters are erased at evaluation, so \
                             there is no payload shape left to check against — write the contract \
                             without a return/parameter annotation instead, or use the type only \
                             as an internal (uncontracted) value"
                        .to_string(),
                });
            };
            let val_ty = match &schema.body {
                L3SchemaBody::Sum(_) => L3ValueType::Sum(display_name.clone()),
                L3SchemaBody::Record(_) => L3ValueType::Record(display_name.clone()),
            };
            (val_ty, Some(L3SchemaType::Named(display_name)))
        }
        ast::Ty::Graded(_, _) => {
            return Err(FiniteDecisionLowerError::UnsupportedContractType {
                ty: "nested graded type".to_string(),
                detail: "nested grade annotations are not supported".to_string(),
            });
        }
        ast::Ty::Refine { .. } | ast::Ty::Scalar(_) | ast::Ty::Given { .. } => {
            return Err(FiniteDecisionLowerError::UnsupportedContractType {
                ty: "evidence profile type".to_string(),
                detail: "nominal, refinement, and evidence types are checked by the evidence profile, not as finite-decision contracts (ADR-0048)".to_string(),
            });
        }
    };

    Ok(FiniteDecisionContract {
        ty: value_type,
        grade,
        schema_ty,
    })
}

/// Collect every `RuleFact` name read by a lowered rule body, proposal guard,
/// or proposal value whose dependency list was inferred (ADR-0038).
///
/// Written as an exhaustive match with **no wildcard arm**: a new
/// [`L3ExprV2`] variant must be handled here explicitly, so an expression
/// form this walker does not yet know about is a compile error at merge
/// rather than a silently-missed dependency.
fn collect_rule_fact_reads(e: &L3ExprV2, out: &mut BTreeSet<String>) {
    match e {
        L3ExprV2::Int(_)
        | L3ExprV2::Str(_)
        | L3ExprV2::Bool(_)
        | L3ExprV2::Date(_)
        | L3ExprV2::LetRef(_)
        | L3ExprV2::NullaryVariant { .. } => {}
        L3ExprV2::RuleFact(rule) => {
            out.insert(rule.clone());
        }
        L3ExprV2::Ctor { args, .. } => {
            for a in args {
                collect_rule_fact_reads(a, out);
            }
        }
        L3ExprV2::Record { fields, .. } => {
            for (_, v) in fields {
                collect_rule_fact_reads(v, out);
            }
        }
        L3ExprV2::Field(base, _) => collect_rule_fact_reads(base, out),
        L3ExprV2::Arith(_, a, b)
        | L3ExprV2::Cmp(_, a, b)
        | L3ExprV2::IntDivMod(_, a, b)
        | L3ExprV2::And(a, b)
        | L3ExprV2::Or(a, b) => {
            collect_rule_fact_reads(a, out);
            collect_rule_fact_reads(b, out);
        }
        L3ExprV2::Not(a) => collect_rule_fact_reads(a, out),
        L3ExprV2::Match { scrutinee, arms } => {
            collect_rule_fact_reads(scrutinee, out);
            for (_, body) in arms {
                collect_rule_fact_reads(body, out);
            }
        }
        L3ExprV2::Call { args, .. }
        | L3ExprV2::ListLit(args)
        | L3ExprV2::NumericBuiltin(_, args) => {
            for a in args {
                collect_rule_fact_reads(a, out);
            }
        }
        // Binders lower to `LetRef`, so only the list and body expressions
        // can read rule facts (ADR-0040).
        L3ExprV2::Fold { list, body, .. }
        | L3ExprV2::Filter {
            list, cond: body, ..
        }
        | L3ExprV2::Map { list, body, .. } => {
            collect_rule_fact_reads(list, out);
            collect_rule_fact_reads(body, out);
        }
        L3ExprV2::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => {
            for (_, source) in generators {
                collect_rule_fact_reads(source, out);
            }
            if let Some(w) = where_clause {
                collect_rule_fact_reads(w, out);
            }
            collect_rule_fact_reads(yield_expr, out);
        }
        L3ExprV2::In(a, b) => {
            collect_rule_fact_reads(a, out);
            collect_rule_fact_reads(b, out);
        }
        L3ExprV2::Len(a)
        | L3ExprV2::Distinct(a)
        | L3ExprV2::Only(a)
        | L3ExprV2::Ascribe { expr: a, .. }
        | L3ExprV2::Validate { arg: a, .. } => collect_rule_fact_reads(a, out),
    }
}

/// Canonicalize an inferred dependency list (ADR-0038): the declared entries
/// as written (already deduplicated by the caller), then every rule actually
/// read but not already declared, in rule declaration order — `rules_in_order`
/// is the plan's already-lowered rules, so this is simply a filter.
fn canonical_dependency_list(
    declared: &[String],
    read: &BTreeSet<String>,
    rules_in_order: &[FiniteDecisionRule],
) -> Vec<String> {
    let mut out = declared.to_vec();
    let declared_set: BTreeSet<&String> = declared.iter().collect();
    for rule in rules_in_order {
        if read.contains(&rule.name) && !declared_set.contains(&rule.name) {
            out.push(rule.name.clone());
        }
    }
    out
}

/// Validate the `otherwise` fallback discipline within one commit pool
/// (ADR-0038): at most one `otherwise` proposal, and it cannot coexist with
/// an explicit `priority 18446744073709551615` proposal in the same pool.
///
/// Candidates that do not name a declared proposal are skipped here — that
/// is reported separately by [`FiniteDecisionLowerError::UnknownCandidateInCommit`].
fn check_otherwise_pool(
    commit_name: &str,
    candidates: &[String],
    module: &ast::Module,
) -> Result<(), FiniteDecisionLowerError> {
    let propose_decls: BTreeMap<&str, &ast::ProposeDecl> = module
        .items
        .iter()
        .filter_map(|item| match item {
            ast::Item::Propose(p) => Some((p.name.as_str(), p)),
            _ => None,
        })
        .collect();

    let mut otherwise_in_pool: Option<&str> = None;
    let mut explicit_max_in_pool: Option<&str> = None;
    for cand in candidates {
        let Some(decl) = propose_decls.get(cand.as_str()) else {
            continue;
        };
        if decl.otherwise {
            if otherwise_in_pool.is_some() {
                return Err(FiniteDecisionLowerError::MultipleOtherwiseInCommit {
                    commit: commit_name.to_string(),
                });
            }
            otherwise_in_pool = Some(cand.as_str());
        } else if decl.priority == u64::MAX && explicit_max_in_pool.is_none() {
            explicit_max_in_pool = Some(cand.as_str());
        }
    }
    if let (Some(otherwise_name), Some(explicit_name)) = (otherwise_in_pool, explicit_max_in_pool) {
        return Err(FiniteDecisionLowerError::AmbiguousFallbackPriority {
            commit: commit_name.to_string(),
            otherwise: otherwise_name.to_string(),
            explicit: explicit_name.to_string(),
        });
    }
    Ok(())
}

/// Validate the `otherwise` fallback discipline within one `decide` block
/// (ADR-0043, following ADR-0038's per-pool rule): at most one `otherwise`
/// proposal, and it cannot coexist with an explicit `priority
/// 18446744073709551615` proposal in the same block.
///
/// Unlike [`check_otherwise_pool`], this reads directly from the block's own
/// `ast::ProposeDecl`s rather than re-resolving names through `module.items`
/// — a `decide` block's proposals are never top-level `ast::Item::Propose`s.
fn check_otherwise_decide(
    decide_name: &str,
    proposals: &[ast::ProposeDecl],
) -> Result<(), FiniteDecisionLowerError> {
    let mut otherwise_in: Option<&str> = None;
    let mut explicit_max_in: Option<&str> = None;
    for p in proposals {
        if p.otherwise {
            if otherwise_in.is_some() {
                return Err(FiniteDecisionLowerError::MultipleOtherwiseInDecide {
                    decide: decide_name.to_string(),
                });
            }
            otherwise_in = Some(p.name.as_str());
        } else if p.priority == u64::MAX && explicit_max_in.is_none() {
            explicit_max_in = Some(p.name.as_str());
        }
    }
    if let (Some(otherwise_name), Some(explicit_name)) = (otherwise_in, explicit_max_in) {
        return Err(
            FiniteDecisionLowerError::AmbiguousFallbackPriorityInDecide {
                decide: decide_name.to_string(),
                otherwise: otherwise_name.to_string(),
                explicit: explicit_name.to_string(),
            },
        );
    }
    Ok(())
}

/// Map an `L3V2LowerError` from lowering a `decide` block's proposal
/// guard/value into the matching [`FiniteDecisionLowerError`], mirroring the
/// closures `ast::Item::Propose` lowering uses inline (ADR-0038, ADR-0043).
fn map_decide_propose_err(
    e: L3V2LowerError,
    proposal: &str,
    rule_names: &BTreeSet<String>,
    all_rule_names: &BTreeSet<String>,
    deps_declared: bool,
) -> FiniteDecisionLowerError {
    match e {
        L3V2LowerError::UnresolvedReference(n) if rule_names.contains(&n) => {
            FiniteDecisionLowerError::UndeclaredFactRead {
                proposal: proposal.to_string(),
                fact: n,
            }
        }
        L3V2LowerError::UnresolvedReference(n) if !deps_declared && all_rule_names.contains(&n) => {
            FiniteDecisionLowerError::ForwardRuleRead {
                reader_kind: "proposal",
                reader: proposal.to_string(),
                dep: n,
            }
        }
        L3V2LowerError::FunctionArityMismatch {
            func,
            expected,
            found,
        } => FiniteDecisionLowerError::FunctionArityMismatch {
            func,
            expected,
            found,
        },
        L3V2LowerError::DuplicateMatchBinder(binder) => {
            FiniteDecisionLowerError::DuplicateMatchBinder(binder)
        }
        other => FiniteDecisionLowerError::ExprError(other),
    }
}

/// Finite-decision does not enforce `requires`, `ensures`, `converts`, or
/// callable type parameters. Reject them here so a later pass cannot execute
/// the body and drop the clause.
fn unsupported_evidence_clause(callable: &ast::Callable) -> Option<&'static str> {
    if callable.requires.is_some() {
        Some("requires")
    } else if callable.ensures.is_some() {
        Some("ensures")
    } else if callable.converts.is_some() {
        Some("converts")
    } else if !callable.type_params.is_empty() {
        Some("type parameters")
    } else {
        None
    }
}

/// Lower a parsed syntax module into a validated [`FiniteDecisionPlan`].
pub fn lower_finite_decision_plan(
    module: &ast::Module,
    profile: &str,
) -> Result<FiniteDecisionPlan, FiniteDecisionLowerError> {
    if profile != FINITE_DECISION_PROFILE {
        return Err(FiniteDecisionLowerError::ProfileMismatch {
            expected: FINITE_DECISION_PROFILE.to_string(),
            found: profile.to_string(),
        });
    }

    // Pass 0: check item admissibility.
    let mut commit_items: Vec<&ast::CommitDecl> = Vec::new();
    let mut decide_items: Vec<&ast::DecideDecl> = Vec::new();
    let mut fn_count = 0;
    for item in &module.items {
        match item {
            ast::Item::Config(_)
            | ast::Item::Let(_)
            | ast::Item::Propose(_)
            | ast::Item::Show(_)
            | ast::Item::Input(_) => {}
            ast::Item::Rule(rule) => {
                if let Some(clause) = unsupported_evidence_clause(rule) {
                    return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                        "rule {} {clause}",
                        rule.name
                    )));
                }
            }
            ast::Item::Fn(fun) => {
                if let Some(clause) = unsupported_evidence_clause(fun) {
                    return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                        "fn {} {clause}",
                        fun.name
                    )));
                }
                fn_count += 1;
            }
            ast::Item::Commit(c) => {
                commit_items.push(c);
            }
            ast::Item::Decide(d) => {
                decide_items.push(d);
            }
            ast::Item::Regime(r) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "regime {}",
                    r.name
                )));
            }
            ast::Item::Witness { name, .. } => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "witness {name}"
                )));
            }
            ast::Item::Use(path) | ast::Item::UseWorld(path) => {
                return Err(FiniteDecisionLowerError::UnresolvedImport(path.clone()));
            }
            ast::Item::Export(_) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(
                    "export".to_string(),
                ));
            }
            ast::Item::RelInput(r) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "rel input {}",
                    r.name
                )));
            }
            ast::Item::RelDerived(r) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "rel derived {}",
                    r.name
                )));
            }
            ast::Item::Query(q) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "query {}",
                    q.name
                )));
            }
            ast::Item::Newtype(n) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "newtype {}",
                    n.name
                )));
            }
            ast::Item::TypeDef(t) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "type {}",
                    t.name
                )));
            }
            ast::Item::Assume(name) => {
                return Err(FiniteDecisionLowerError::ItemNotAllowed(format!(
                    "assume {name}"
                )));
            }
        }
    }

    let has_functions = fn_count > 0;

    if fn_count > MAX_FUNCTION_COUNT {
        return Err(FiniteDecisionLowerError::TooManyFunctions {
            limit: MAX_FUNCTION_COUNT,
            count: fn_count,
        });
    }

    // At least one nonempty commit, OR at least one decide block (ADR-0030,
    // ADR-0043); ADR-0039 lifts the earlier "exactly one" restriction on
    // `commit` to "one or more, up to MAX_COMMIT_COUNT", each independently
    // nonempty, uniquely named, and — across the whole module — claiming
    // disjoint sets of candidates. A module made up entirely of `decide`
    // blocks (no top-level `commit` at all) is valid: each block is already
    // its own implicit per-entity commit pool.
    if commit_items.is_empty() && decide_items.is_empty() {
        return Err(FiniteDecisionLowerError::NoCommit);
    }
    if commit_items.len() > MAX_COMMIT_COUNT {
        return Err(FiniteDecisionLowerError::TooManyCommits {
            limit: MAX_COMMIT_COUNT,
            count: commit_items.len(),
        });
    }
    let mut commit_names_seen: BTreeSet<String> = BTreeSet::new();
    // candidate name -> the (first, in declaration order) commit that claims it.
    let mut candidate_owner: BTreeMap<String, String> = BTreeMap::new();
    for commit_decl in &commit_items {
        if !commit_names_seen.insert(commit_decl.name.clone()) {
            return Err(FiniteDecisionLowerError::DuplicateCommitName(
                commit_decl.name.clone(),
            ));
        }
        if commit_decl.candidates.is_empty() {
            return Err(FiniteDecisionLowerError::EmptyCommit(
                commit_decl.name.clone(),
            ));
        }
        let mut commit_candidates_seen = BTreeSet::new();
        for cand in &commit_decl.candidates {
            if !commit_candidates_seen.insert(cand.clone()) {
                return Err(FiniteDecisionLowerError::DuplicateCandidateInCommit {
                    commit: commit_decl.name.clone(),
                    candidate: cand.clone(),
                });
            }
            if let Some(first_commit) = candidate_owner.get(cand) {
                return Err(FiniteDecisionLowerError::ProposalInMultipleCommits {
                    candidate: cand.clone(),
                    first_commit: first_commit.clone(),
                    second_commit: commit_decl.name.clone(),
                });
            }
            candidate_owner.insert(cand.clone(), commit_decl.name.clone());
        }
    }

    // `decide` blocks (ADR-0043): zero or more, each an independent
    // per-entity commit pool. A bound like `commit`'s, and unique names in
    // the same namespace `commit` names occupy (both are readable only via
    // `show`).
    if decide_items.len() > MAX_DECIDE_COUNT {
        return Err(FiniteDecisionLowerError::TooManyDecides {
            limit: MAX_DECIDE_COUNT,
            count: decide_items.len(),
        });
    }
    let mut decide_names_seen: BTreeSet<String> = BTreeSet::new();
    for decide_decl in &decide_items {
        if commit_names_seen.contains(&decide_decl.name)
            || !decide_names_seen.insert(decide_decl.name.clone())
        {
            return Err(FiniteDecisionLowerError::DuplicateDecideName(
                decide_decl.name.clone(),
            ));
        }
        if decide_decl.proposals.is_empty() {
            return Err(FiniteDecisionLowerError::EmptyDecide(
                decide_decl.name.clone(),
            ));
        }
    }

    // Scopes and discovery.
    let mut all_input_names: BTreeSet<String> = BTreeSet::new();
    let mut all_rule_names: BTreeSet<String> = BTreeSet::new();
    let mut all_let_names: BTreeSet<String> = BTreeSet::new();
    let mut sum_configs: BTreeSet<String> = BTreeSet::new();
    let mut record_configs: BTreeSet<String> = BTreeSet::new();
    let mut variants_of: BTreeMap<String, String> = BTreeMap::new();
    let mut nullary: BTreeMap<String, String> = BTreeMap::new();
    let mut constructor_owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut sum_of_variant: BTreeMap<String, String> = BTreeMap::new();
    let mut variants_of_sum: BTreeMap<String, Vec<String>> = BTreeMap::new();

    // Pre-scan configs and top-level item names.
    for item in &module.items {
        match item {
            ast::Item::Input(inp) => {
                all_input_names.insert(inp.name.clone());
            }
            ast::Item::Rule(r) => {
                all_rule_names.insert(r.name.clone());
            }
            ast::Item::Let(l) => {
                all_let_names.insert(l.name.clone());
            }
            // `List<T> max N` is the built-in bounded list in a decision
            // program (ADR-0037); a user `config List` would be shadowed at
            // every use, so it is refused here instead.
            ast::Item::Config(c) if matches!(c.name.as_str(), "List" | "F64" | "Decimal") => {
                return Err(FiniteDecisionLowerError::ReservedOperationName {
                    name: c.name.clone(),
                    kind: "config",
                });
            }
            ast::Item::Config(c) => match &c.body {
                ast::ConfigBody::Sum(variants) => {
                    sum_configs.insert(c.name.clone());
                    let mut var_names = Vec::new();
                    for v in variants {
                        if DivModOpV2::from_name(&v.name).is_some()
                            || is_reserved_list_operation_name(&v.name)
                            || NumericBuiltinV2::from_name(&v.name).is_some()
                        {
                            return Err(FiniteDecisionLowerError::ReservedOperationName {
                                name: v.name.clone(),
                                kind: "constructor",
                            });
                        }
                        constructor_owners
                            .entry(v.name.clone())
                            .or_default()
                            .push(format!("{}::{}", c.name, v.name));
                        variants_of.insert(format!("{}::{}", c.name, v.name), c.name.clone());
                        sum_of_variant.insert(format!("{}::{}", c.name, v.name), c.name.clone());
                        if v.params.is_empty() {
                            nullary.insert(format!("{}::{}", c.name, v.name), c.name.clone());
                        }
                        variants_of.insert(v.name.clone(), c.name.clone());
                        sum_of_variant.insert(v.name.clone(), c.name.clone());
                        var_names.push(v.name.clone());
                        if v.params.is_empty() {
                            nullary.insert(v.name.clone(), c.name.clone());
                        }
                    }
                    variants_of_sum.insert(c.name.clone(), var_names);
                }
                ast::ConfigBody::Record(_) => {
                    record_configs.insert(c.name.clone());
                }
            },
            _ => {}
        }
    }

    let ambiguous_ctors: BTreeMap<_, _> = constructor_owners
        .into_iter()
        .filter_map(|(name, mut owners)| {
            owners.sort();
            owners.dedup();
            (owners.len() > 1).then_some((name, owners))
        })
        .collect();

    let schemas = collect_reachable_schemas(module)?;
    let bounded = has_functions || !schemas.is_empty();

    // Builtin Bool sum for exhaustiveness checking.
    variants_of_sum.insert("Bool".to_string(), vec!["false".into(), "true".into()]);
    sum_of_variant.insert("true".to_string(), "Bool".to_string());
    sum_of_variant.insert("false".to_string(), "Bool".to_string());

    // Builtin ValidationOutcome sum for validate expressions (ADR-0048 R7).
    variants_of_sum.insert(
        "ValidationOutcome".to_string(),
        vec!["Satisfied".into(), "Violated".into(), "Unknown".into()],
    );
    sum_of_variant.insert("Satisfied".to_string(), "ValidationOutcome".to_string());
    sum_of_variant.insert("Violated".to_string(), "ValidationOutcome".to_string());
    sum_of_variant.insert("Unknown".to_string(), "ValidationOutcome".to_string());
    sum_of_variant.insert(
        "ValidationOutcome::Satisfied".to_string(),
        "ValidationOutcome".to_string(),
    );
    sum_of_variant.insert(
        "ValidationOutcome::Violated".to_string(),
        "ValidationOutcome".to_string(),
    );
    sum_of_variant.insert(
        "ValidationOutcome::Unknown".to_string(),
        "ValidationOutcome".to_string(),
    );

    variants_of.insert("Satisfied".to_string(), "ValidationOutcome".to_string());
    variants_of.insert("Violated".to_string(), "ValidationOutcome".to_string());
    variants_of.insert("Unknown".to_string(), "ValidationOutcome".to_string());
    variants_of.insert(
        "ValidationOutcome::Satisfied".to_string(),
        "ValidationOutcome".to_string(),
    );
    variants_of.insert(
        "ValidationOutcome::Violated".to_string(),
        "ValidationOutcome".to_string(),
    );
    variants_of.insert(
        "ValidationOutcome::Unknown".to_string(),
        "ValidationOutcome".to_string(),
    );

    // Pre-scan functions: validate parameters, contracts, arities, and uniqueness.
    let mut fn_names: BTreeSet<String> = BTreeSet::new();
    let mut function_arities: BTreeMap<String, usize> = BTreeMap::new();
    let mut parsed_signatures: BTreeMap<
        String,
        (Vec<FiniteDecisionFnParam>, Option<FiniteDecisionContract>),
    > = BTreeMap::new();

    for item in &module.items {
        if let ast::Item::Fn(f) = item {
            if DivModOpV2::from_name(&f.name).is_some()
                || is_reserved_list_operation_name(&f.name)
                || NumericBuiltinV2::from_name(&f.name).is_some()
            {
                return Err(FiniteDecisionLowerError::ReservedOperationName {
                    name: f.name.clone(),
                    kind: "function",
                });
            }
            if variants_of.contains_key(&f.name) || f.name == "true" || f.name == "false" {
                return Err(FiniteDecisionLowerError::FunctionConstructorCollision {
                    func: f.name.clone(),
                    constructor: f.name.clone(),
                });
            }
            if !fn_names.insert(f.name.clone()) {
                return Err(FiniteDecisionLowerError::DuplicateFunctionName(
                    f.name.clone(),
                ));
            }
            if f.params.len() > MAX_FUNCTION_PARAMS {
                return Err(FiniteDecisionLowerError::TooManyFunctionParams {
                    func: f.name.clone(),
                    limit: MAX_FUNCTION_PARAMS,
                    count: f.params.len(),
                });
            }
            let mut param_names = BTreeSet::new();
            let mut params = Vec::with_capacity(f.params.len());
            for p in &f.params {
                if !param_names.insert(p.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateFunctionParameter {
                        func: f.name.clone(),
                        param: p.name.clone(),
                    });
                }
                let contract = if let Some(ty) = &p.ty {
                    Some(parse_contract(ty, &sum_configs, &record_configs, &schemas)?)
                } else {
                    None
                };
                params.push(FiniteDecisionFnParam {
                    name: p.name.clone(),
                    contract,
                });
            }

            let ret_contract = if let Some(ret_ty) = &f.ret {
                Some(parse_contract(
                    ret_ty,
                    &sum_configs,
                    &record_configs,
                    &schemas,
                )?)
            } else {
                None
            };

            function_arities.insert(f.name.clone(), f.params.len());
            parsed_signatures.insert(f.name.clone(), (params, ret_contract));
        }
    }

    // For function-free modules, restore source-order config visibility to preserve
    // backward compatibility with alpha.2 and alpha.3.
    if !has_functions {
        variants_of.clear();
        nullary.clear();
        variants_of.insert("Satisfied".to_string(), "ValidationOutcome".to_string());
        variants_of.insert("Violated".to_string(), "ValidationOutcome".to_string());
        variants_of.insert("Unknown".to_string(), "ValidationOutcome".to_string());
        variants_of.insert(
            "ValidationOutcome::Satisfied".to_string(),
            "ValidationOutcome".to_string(),
        );
        variants_of.insert(
            "ValidationOutcome::Violated".to_string(),
            "ValidationOutcome".to_string(),
        );
        variants_of.insert(
            "ValidationOutcome::Unknown".to_string(),
            "ValidationOutcome".to_string(),
        );
    }

    let generic_config_names: BTreeSet<String> = module
        .items
        .iter()
        .filter_map(|item| match item {
            ast::Item::Config(c) if !c.params.is_empty() => Some(c.name.clone()),
            _ => None,
        })
        .collect();

    // Lowering state.
    let mut input_names: BTreeSet<String> = BTreeSet::new();
    let mut let_names: BTreeSet<String> = BTreeSet::new();
    let mut rule_names: BTreeSet<String> = BTreeSet::new();
    let mut proposal_names: BTreeSet<String> = BTreeSet::new();
    let mut all_top_level_names: BTreeSet<String> = BTreeSet::new();

    let mut configs = Vec::new();
    let mut generic_configs: Vec<(String, Vec<String>)> = Vec::new();
    let mut inputs = Vec::new();
    let mut functions = Vec::new();
    let mut lets = Vec::new();
    let mut rules = Vec::new();
    let mut proposals = Vec::new();
    let mut shows = Vec::new();
    let mut decides: Vec<FiniteDecisionDecide> = Vec::new();

    let map_lower_err = |e: L3V2LowerError| match e {
        L3V2LowerError::FunctionArityMismatch {
            func,
            expected,
            found,
        } => FiniteDecisionLowerError::FunctionArityMismatch {
            func,
            expected,
            found,
        },
        L3V2LowerError::DuplicateMatchBinder(binder) => {
            FiniteDecisionLowerError::DuplicateMatchBinder(binder)
        }
        other => FiniteDecisionLowerError::ExprError(other),
    };

    for item in &module.items {
        match item {
            ast::Item::Input(inp) => {
                if inp.name.len() > crate::input::MAX_INPUT_NAME_BYTES {
                    return Err(FiniteDecisionLowerError::InputNameTooLong {
                        limit: crate::input::MAX_INPUT_NAME_BYTES,
                    });
                }
                if !input_names.insert(inp.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateInputName(
                        inp.name.clone(),
                    ));
                }
                if !all_top_level_names.insert(inp.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(
                        inp.name.clone(),
                    ));
                }
                let resolve_named = |name: &str| -> Result<L3ValueType, FiniteDecisionLowerError> {
                    if generic_config_names.contains(name) {
                        return Err(FiniteDecisionLowerError::InvalidSchema {
                            name: name.to_string(),
                            detail: "a generic config (ADR-0042) may be used as an internal value, but cannot \
                                     be validated as an input or helper-contract schema: type parameters are \
                                     erased at evaluation, so there is nothing left to check a payload against"
                                .to_string(),
                        });
                    }
                    Ok(match name {
                        "Int" => L3ValueType::Int,
                        "Bool" => L3ValueType::Bool,
                        "Str" => L3ValueType::Str,
                        "F64" => L3ValueType::F64,
                        "Decimal" => L3ValueType::Decimal,
                        "Date" if !schemas.contains_key("Date") => L3ValueType::Date,
                        name if schemas
                            .get(name)
                            .is_some_and(|schema| matches!(&schema.body, L3SchemaBody::Sum(_))) =>
                        {
                            L3ValueType::Sum(name.to_string())
                        }
                        name if schemas.get(name).is_some_and(|schema| {
                            matches!(&schema.body, L3SchemaBody::Record(_))
                        }) =>
                        {
                            L3ValueType::Record(name.to_string())
                        }
                        other => {
                            return Err(FiniteDecisionLowerError::UnsupportedInputType {
                                name: inp.name.clone(),
                                ty: other.to_string(),
                            });
                        }
                    })
                };
                let (ty, list) = match &inp.ty {
                    // `List<T> max N` (ADR-0037).
                    ast::Ty::App(app_name, args) if app_name == "List" => {
                        if args.len() != 1 {
                            return Err(FiniteDecisionLowerError::UnsupportedInputType {
                                name: inp.name.clone(),
                                ty: format!("List<{} args>", args.len()),
                            });
                        }
                        let element = match &args[0] {
                            ast::Ty::Named(n) => match resolve_named(n)? {
                                L3ValueType::Int => L3SchemaType::Int,
                                L3ValueType::Bool => L3SchemaType::Bool,
                                L3ValueType::Str => L3SchemaType::Str,
                                L3ValueType::F64 => L3SchemaType::F64,
                                L3ValueType::Decimal => L3SchemaType::Decimal,
                                L3ValueType::Date => L3SchemaType::Date,
                                L3ValueType::Sum(name) | L3ValueType::Record(name) => {
                                    L3SchemaType::Named(name)
                                }
                                L3ValueType::List => {
                                    unreachable!("resolve_named never returns List")
                                }
                            },
                            ast::Ty::App(inner, _) if inner == "List" => {
                                return Err(FiniteDecisionLowerError::NestedListNotAllowed {
                                    name: inp.name.clone(),
                                });
                            }
                            ast::Ty::App(_, _) => resolve_type_ast_simple(&args[0], &schemas)?,
                            other => {
                                return Err(FiniteDecisionLowerError::UnsupportedListElementType {
                                    name: inp.name.clone(),
                                    ty: format!("{other:?}"),
                                });
                            }
                        };
                        // The parser requires `max` on every `List<T>` input
                        // declaration (a missing bound is a parse error), so
                        // `list_max` is always `Some` here.
                        let max = inp
                            .list_max
                            .expect("parser requires 'max' on every List<T> input declaration");
                        if max > crate::input::MAX_INPUT_LIST_MAX {
                            return Err(FiniteDecisionLowerError::ListMaxOutOfRange {
                                name: inp.name.clone(),
                                max,
                                limit: crate::input::MAX_INPUT_LIST_MAX,
                            });
                        }
                        (
                            L3ValueType::List,
                            Some(FiniteDecisionListDecl { element, max }),
                        )
                    }
                    ast::Ty::App(_, _) => {
                        let schema_ty = resolve_type_ast_simple(&inp.ty, &schemas)?;
                        let L3SchemaType::Named(display_name) = schema_ty else {
                            return Err(FiniteDecisionLowerError::UnsupportedInputType {
                                name: inp.name.clone(),
                                ty: format!("{:?}", inp.ty),
                            });
                        };
                        let Some(schema) = schemas.get(&display_name) else {
                            return Err(FiniteDecisionLowerError::UnsupportedInputType {
                                name: inp.name.clone(),
                                ty: display_name,
                            });
                        };
                        let val_ty = match &schema.body {
                            L3SchemaBody::Sum(_) => L3ValueType::Sum(display_name),
                            L3SchemaBody::Record(_) => L3ValueType::Record(display_name),
                        };
                        (val_ty, None)
                    }
                    ast::Ty::Named(n) => (resolve_named(n)?, None),
                    other => {
                        return Err(FiniteDecisionLowerError::UnsupportedInputType {
                            name: inp.name.clone(),
                            ty: format!("{other:?}"),
                        });
                    }
                };
                inputs.push(FiniteDecisionInput {
                    ordinal: inputs.len() as u64,
                    name: inp.name.clone(),
                    ty,
                    list,
                });
            }
            ast::Item::Config(c) => {
                if !all_top_level_names.insert(c.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(c.name.clone()));
                }
                // A parameterized config (ADR-0042): its values are ordinary
                // nominal constructors/records at runtime, so nothing else in
                // this loop treats `c.params` specially — the type
                // parameters are erased for evaluation. Only recorded so
                // identity distinguishes it (see `generic_configs` doc).
                if !c.params.is_empty() {
                    generic_configs.push((c.name.clone(), c.params.clone()));
                }
                if !has_functions {
                    if let ast::ConfigBody::Sum(variants) = &c.body {
                        for v in variants {
                            variants_of.insert(format!("{}::{}", c.name, v.name), c.name.clone());
                            if v.params.is_empty() {
                                nullary.insert(format!("{}::{}", c.name, v.name), c.name.clone());
                            }
                            variants_of.insert(v.name.clone(), c.name.clone());
                            if v.params.is_empty() {
                                nullary.insert(v.name.clone(), c.name.clone());
                            }
                        }
                    }
                }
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
                configs.push(L3ConfigDeclV2 {
                    name: c.name.clone(),
                    body,
                });
            }
            ast::Item::Fn(f) => {
                if !all_top_level_names.insert(f.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(f.name.clone()));
                }
                let mut node_count = 0;
                check_expr_bounds(&f.body, 0, &mut node_count)?;

                let param_set: BTreeSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
                let body = lower_expr_v2_with_ambiguous(
                    &f.body,
                    &param_set,
                    &param_set,
                    &BTreeSet::new(),
                    &nullary,
                    &variants_of,
                    &function_arities,
                    false,
                    true,
                    &ambiguous_ctors,
                )
                .map_err(|e| match e {
                    L3V2LowerError::UnresolvedReference(n) if all_input_names.contains(&n) => {
                        FiniteDecisionLowerError::InputReadInFunction {
                            func: f.name.clone(),
                            input: n,
                        }
                    }
                    L3V2LowerError::UnresolvedReference(n) if all_rule_names.contains(&n) => {
                        FiniteDecisionLowerError::RuleFactReadInFunction {
                            func: f.name.clone(),
                            fact: n,
                        }
                    }
                    L3V2LowerError::UnresolvedReference(n) if all_let_names.contains(&n) => {
                        FiniteDecisionLowerError::GlobalLetReadInFunction {
                            func: f.name.clone(),
                            binding: n,
                        }
                    }
                    L3V2LowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    } => FiniteDecisionLowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    },
                    L3V2LowerError::DuplicateMatchBinder(binder) => {
                        FiniteDecisionLowerError::DuplicateMatchBinder(binder)
                    }
                    other => FiniteDecisionLowerError::ExprError(other),
                })?;

                let (params, ret_contract) = parsed_signatures.remove(&f.name).unwrap();
                functions.push(FiniteDecisionFunction {
                    ordinal: functions.len() as u64,
                    name: f.name.clone(),
                    params,
                    ret_contract,
                    body,
                });
            }
            ast::Item::Let(l) => {
                if !all_top_level_names.insert(l.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(l.name.clone()));
                }
                if bounded {
                    let mut node_count = 0;
                    check_expr_bounds(&l.value, 0, &mut node_count)?;
                }

                let mut visible_bindings = let_names.clone();
                visible_bindings.extend(input_names.iter().cloned());
                let value = lower_expr_v2_with_ambiguous(
                    &l.value,
                    &visible_bindings,
                    &BTreeSet::new(),
                    &BTreeSet::new(),
                    &nullary,
                    &variants_of,
                    &function_arities,
                    false,
                    has_functions,
                    &ambiguous_ctors,
                )
                .map_err(map_lower_err)?;

                check_exhaustive_expr(&value, &sum_of_variant, &variants_of_sum)
                    .map_err(FiniteDecisionLowerError::ExprError)?;

                let_names.insert(l.name.clone());
                lets.push((l.name.clone(), value));
            }
            ast::Item::Rule(r) => {
                if !all_top_level_names.insert(r.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(r.name.clone()));
                }
                if bounded {
                    let mut node_count = 0;
                    check_expr_bounds(&r.body, 0, &mut node_count)?;
                }

                // Explicit (even empty `()`) dependency list: keep today's
                // meaning exactly — only the declared rules are readable, and
                // every entry must already name an earlier rule. An omitted
                // list instead infers from every rule the body actually
                // reads (ADR-0038).
                let mut declared_deps: Vec<String> = Vec::new();
                if r.params_declared {
                    for param in &r.params {
                        if param.name == r.name {
                            return Err(FiniteDecisionLowerError::RuleDependencyError(
                                L3V2LowerError::ForwardOrSelfDependency {
                                    rule: r.name.clone(),
                                    depends_on: param.name.clone(),
                                },
                            ));
                        }
                        if !rule_names.contains(&param.name) {
                            return Err(FiniteDecisionLowerError::RuleDependencyError(
                                L3V2LowerError::UndeclaredDependency {
                                    rule: r.name.clone(),
                                    param: param.name.clone(),
                                },
                            ));
                        }
                        if !declared_deps.contains(&param.name) {
                            declared_deps.push(param.name.clone());
                        }
                    }
                }
                let readable: BTreeSet<String> = if r.params_declared {
                    declared_deps.iter().cloned().collect()
                } else {
                    // Every rule declared above this one is readable; the
                    // walk below over the lowered body recovers exactly
                    // which ones were actually read.
                    rule_names.clone()
                };
                let mut visible_bindings = let_names.clone();
                visible_bindings.extend(input_names.iter().cloned());
                let body = lower_expr_v2_with_ambiguous(
                    &r.body,
                    &visible_bindings,
                    &BTreeSet::new(),
                    &readable,
                    &nullary,
                    &variants_of,
                    &function_arities,
                    true,
                    has_functions,
                    &ambiguous_ctors,
                )
                .map_err(|e| match e {
                    L3V2LowerError::UnresolvedReference(n) if rule_names.contains(&n) => {
                        FiniteDecisionLowerError::RuleDependencyError(
                            L3V2LowerError::UndeclaredFactRead {
                                rule: r.name.clone(),
                                fact: n,
                            },
                        )
                    }
                    L3V2LowerError::UnresolvedReference(n)
                        if !r.params_declared && all_rule_names.contains(&n) =>
                    {
                        FiniteDecisionLowerError::ForwardRuleRead {
                            reader_kind: "rule",
                            reader: r.name.clone(),
                            dep: n,
                        }
                    }
                    L3V2LowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    } => FiniteDecisionLowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    },
                    L3V2LowerError::DuplicateMatchBinder(binder) => {
                        FiniteDecisionLowerError::DuplicateMatchBinder(binder)
                    }
                    other => FiniteDecisionLowerError::ExprError(other),
                })?;

                check_exhaustive_expr(&body, &sum_of_variant, &variants_of_sum)
                    .map_err(FiniteDecisionLowerError::ExprError)?;

                let depends_on = if r.params_declared {
                    declared_deps
                } else {
                    let mut read = BTreeSet::new();
                    collect_rule_fact_reads(&body, &mut read);
                    canonical_dependency_list(&[], &read, &rules)
                };

                rule_names.insert(r.name.clone());
                rules.push(FiniteDecisionRule {
                    ordinal: rules.len() as u64,
                    name: r.name.clone(),
                    body,
                    depends_on,
                });
            }
            ast::Item::Propose(p) => {
                if !proposal_names.insert(p.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateProposalName(
                        p.name.clone(),
                    ));
                }
                if !all_top_level_names.insert(p.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(p.name.clone()));
                }
                if bounded {
                    let mut node_count = 0;
                    check_expr_bounds(&p.guard, 0, &mut node_count)?;
                    node_count = 0;
                    check_expr_bounds(&p.value, 0, &mut node_count)?;
                }

                // Same explicit-vs-inferred split as `rule` (ADR-0038).
                let mut declared_deps: Vec<String> = Vec::new();
                if p.deps_declared {
                    for dep in &p.deps {
                        if dep == &p.name {
                            return Err(FiniteDecisionLowerError::ForwardOrSelfDependency {
                                proposal: p.name.clone(),
                                dep: dep.clone(),
                            });
                        }
                        if !rule_names.contains(dep) {
                            return Err(FiniteDecisionLowerError::UndeclaredDependency {
                                proposal: p.name.clone(),
                                dep: dep.clone(),
                            });
                        }
                        if !declared_deps.contains(dep) {
                            declared_deps.push(dep.clone());
                        }
                    }
                }
                let readable: BTreeSet<String> = if p.deps_declared {
                    declared_deps.iter().cloned().collect()
                } else {
                    rule_names.clone()
                };
                let mut visible_bindings = let_names.clone();
                visible_bindings.extend(input_names.iter().cloned());
                let guard = lower_expr_v2_with_ambiguous(
                    &p.guard,
                    &visible_bindings,
                    &BTreeSet::new(),
                    &readable,
                    &nullary,
                    &variants_of,
                    &function_arities,
                    true,
                    has_functions,
                    &ambiguous_ctors,
                )
                .map_err(|e| match e {
                    L3V2LowerError::UnresolvedReference(n) if rule_names.contains(&n) => {
                        FiniteDecisionLowerError::UndeclaredFactRead {
                            proposal: p.name.clone(),
                            fact: n,
                        }
                    }
                    L3V2LowerError::UnresolvedReference(n)
                        if !p.deps_declared && all_rule_names.contains(&n) =>
                    {
                        FiniteDecisionLowerError::ForwardRuleRead {
                            reader_kind: "proposal",
                            reader: p.name.clone(),
                            dep: n,
                        }
                    }
                    L3V2LowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    } => FiniteDecisionLowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    },
                    L3V2LowerError::DuplicateMatchBinder(binder) => {
                        FiniteDecisionLowerError::DuplicateMatchBinder(binder)
                    }
                    other => FiniteDecisionLowerError::ExprError(other),
                })?;

                check_exhaustive_expr(&guard, &sum_of_variant, &variants_of_sum)
                    .map_err(FiniteDecisionLowerError::ExprError)?;

                let value = lower_expr_v2_with_ambiguous(
                    &p.value,
                    &visible_bindings,
                    &BTreeSet::new(),
                    &readable,
                    &nullary,
                    &variants_of,
                    &function_arities,
                    true,
                    has_functions,
                    &ambiguous_ctors,
                )
                .map_err(|e| match e {
                    L3V2LowerError::UnresolvedReference(n) if rule_names.contains(&n) => {
                        FiniteDecisionLowerError::UndeclaredFactRead {
                            proposal: p.name.clone(),
                            fact: n,
                        }
                    }
                    L3V2LowerError::UnresolvedReference(n)
                        if !p.deps_declared && all_rule_names.contains(&n) =>
                    {
                        FiniteDecisionLowerError::ForwardRuleRead {
                            reader_kind: "proposal",
                            reader: p.name.clone(),
                            dep: n,
                        }
                    }
                    L3V2LowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    } => FiniteDecisionLowerError::FunctionArityMismatch {
                        func,
                        expected,
                        found,
                    },
                    L3V2LowerError::DuplicateMatchBinder(binder) => {
                        FiniteDecisionLowerError::DuplicateMatchBinder(binder)
                    }
                    other => FiniteDecisionLowerError::ExprError(other),
                })?;

                check_exhaustive_expr(&value, &sum_of_variant, &variants_of_sum)
                    .map_err(FiniteDecisionLowerError::ExprError)?;

                let deps = if p.deps_declared {
                    declared_deps
                } else {
                    let mut read = BTreeSet::new();
                    collect_rule_fact_reads(&guard, &mut read);
                    collect_rule_fact_reads(&value, &mut read);
                    canonical_dependency_list(&[], &read, &rules)
                };

                proposals.push(FiniteDecisionProposal {
                    ordinal: proposals.len() as u64,
                    name: p.name.clone(),
                    deps,
                    priority: p.priority,
                    guard,
                    value,
                });
            }
            ast::Item::Show(expr) => {
                if bounded {
                    let mut node_count = 0;
                    check_expr_bounds(expr, 0, &mut node_count)?;
                }

                let mut visible_bindings = let_names.clone();
                visible_bindings.extend(input_names.iter().cloned());
                // A `show` runs conceptually *after* the full deliberation
                // cycle (see `FiniteDecisionRuntime::evaluate_shows_exprs`),
                // so it can additionally name the commit's own declaration —
                // `show shipping` for `commit shipping from (...)` reads the
                // decided candidate's value, exactly like an ordinary rule
                // fact reference (`RuleFact`). It resolves once evaluation
                // binds a fact under the commit's name; a quiescent run
                // (no candidate selected) leaves that name unbound, which
                // faults the show rather than the committed decision. A
                // `decide` block's own name is readable the same way
                // (ADR-0043): `show status` for `decide status for o in
                // orders {...}` reads the list of decided values in element
                // order, bound once every instance has settled.
                let mut show_readable = rule_names.clone();
                show_readable.extend(commit_items.iter().map(|c| c.name.clone()));
                show_readable.extend(decide_items.iter().map(|d| d.name.clone()));
                let show = lower_expr_v2_with_ambiguous(
                    expr,
                    &visible_bindings,
                    &BTreeSet::new(),
                    &show_readable,
                    &nullary,
                    &variants_of,
                    &function_arities,
                    true,
                    has_functions,
                    &ambiguous_ctors,
                )
                .map_err(map_lower_err)?;

                check_exhaustive_expr(&show, &sum_of_variant, &variants_of_sum)
                    .map_err(FiniteDecisionLowerError::ExprError)?;

                shows.push(show);
            }
            ast::Item::Commit(_) => {
                // Handled via commit_decl.
            }
            ast::Item::Decide(d) => {
                // The block's own name lives in the same namespace as a
                // commit pool's name (both are readable only via `show`);
                // the pass-0 uniqueness check above already rejected a
                // collision with another `decide` or `commit`, so this only
                // guards against colliding with an ordinary top-level item.
                if !all_top_level_names.insert(d.name.clone()) {
                    return Err(FiniteDecisionLowerError::DuplicateItemName(d.name.clone()));
                }
                if bounded {
                    let mut node_count = 0;
                    check_expr_bounds(&d.list, 0, &mut node_count)?;
                }

                let mut visible_bindings = let_names.clone();
                visible_bindings.extend(input_names.iter().cloned());
                let list = lower_expr_v2_with_ambiguous(
                    &d.list,
                    &visible_bindings,
                    &BTreeSet::new(),
                    &rule_names,
                    &nullary,
                    &variants_of,
                    &function_arities,
                    true,
                    has_functions,
                    &ambiguous_ctors,
                )
                .map_err(map_lower_err)?;

                check_exhaustive_expr(&list, &sum_of_variant, &variants_of_sum)
                    .map_err(FiniteDecisionLowerError::ExprError)?;

                check_otherwise_decide(&d.name, &d.proposals)?;

                let mut binder_locals = BTreeSet::new();
                binder_locals.insert(d.binder.clone());

                let mut block_proposals = Vec::with_capacity(d.proposals.len());
                for p in &d.proposals {
                    if !proposal_names.insert(p.name.clone()) {
                        return Err(FiniteDecisionLowerError::DuplicateProposalName(
                            p.name.clone(),
                        ));
                    }
                    if !all_top_level_names.insert(p.name.clone()) {
                        return Err(FiniteDecisionLowerError::DuplicateItemName(p.name.clone()));
                    }
                    if bounded {
                        let mut node_count = 0;
                        check_expr_bounds(&p.guard, 0, &mut node_count)?;
                        node_count = 0;
                        check_expr_bounds(&p.value, 0, &mut node_count)?;
                    }

                    let mut declared_deps: Vec<String> = Vec::new();
                    if p.deps_declared {
                        for dep in &p.deps {
                            if dep == &p.name {
                                return Err(FiniteDecisionLowerError::ForwardOrSelfDependency {
                                    proposal: p.name.clone(),
                                    dep: dep.clone(),
                                });
                            }
                            if !rule_names.contains(dep) {
                                return Err(FiniteDecisionLowerError::UndeclaredDependency {
                                    proposal: p.name.clone(),
                                    dep: dep.clone(),
                                });
                            }
                            if !declared_deps.contains(dep) {
                                declared_deps.push(dep.clone());
                            }
                        }
                    }
                    let readable: BTreeSet<String> = if p.deps_declared {
                        declared_deps.iter().cloned().collect()
                    } else {
                        rule_names.clone()
                    };

                    let guard = lower_expr_v2_with_ambiguous(
                        &p.guard,
                        &visible_bindings,
                        &binder_locals,
                        &readable,
                        &nullary,
                        &variants_of,
                        &function_arities,
                        true,
                        has_functions,
                        &ambiguous_ctors,
                    )
                    .map_err(|e| {
                        map_decide_propose_err(
                            e,
                            &p.name,
                            &rule_names,
                            &all_rule_names,
                            p.deps_declared,
                        )
                    })?;

                    check_exhaustive_expr(&guard, &sum_of_variant, &variants_of_sum)
                        .map_err(FiniteDecisionLowerError::ExprError)?;

                    let value = lower_expr_v2_with_ambiguous(
                        &p.value,
                        &visible_bindings,
                        &binder_locals,
                        &readable,
                        &nullary,
                        &variants_of,
                        &function_arities,
                        true,
                        has_functions,
                        &ambiguous_ctors,
                    )
                    .map_err(|e| {
                        map_decide_propose_err(
                            e,
                            &p.name,
                            &rule_names,
                            &all_rule_names,
                            p.deps_declared,
                        )
                    })?;

                    check_exhaustive_expr(&value, &sum_of_variant, &variants_of_sum)
                        .map_err(FiniteDecisionLowerError::ExprError)?;

                    let deps = if p.deps_declared {
                        declared_deps
                    } else {
                        let mut read = BTreeSet::new();
                        collect_rule_fact_reads(&guard, &mut read);
                        collect_rule_fact_reads(&value, &mut read);
                        canonical_dependency_list(&[], &read, &rules)
                    };

                    block_proposals.push(FiniteDecisionProposal {
                        ordinal: block_proposals.len() as u64,
                        name: p.name.clone(),
                        deps,
                        priority: p.priority,
                        guard,
                        value,
                    });
                }

                decides.push(FiniteDecisionDecide {
                    name: d.name.clone(),
                    binder: d.binder.clone(),
                    list,
                    proposals: block_proposals,
                });
            }
            _ => unreachable!("pass 0 filtered unexpected items"),
        }
    }

    // Direct and mutual recursion among functions is admitted (ADR-0042,
    // superseding ADR-0032's refusal): a call graph cycle is no longer a
    // lowering error. Termination is the evaluator's business — the shared
    // call-depth and step budgets in `l3_v2::EvalBudget` fail a
    // non-terminating (or merely too-deep) call chain closed to
    // `Unknown(EvalFault::CallDepthExceeded | ResourceExhausted)` rather than
    // refusing the program outright or overflowing the native stack.

    // Exhaustiveness check over all function bodies.
    for f in &functions {
        check_exhaustive_expr(&f.body, &sum_of_variant, &variants_of_sum)
            .map_err(FiniteDecisionLowerError::ExprError)?;
    }

    // Every candidate in every commit must reference a declared proposal
    // (ADR-0039: checked per pool, over all pools).
    for commit_decl in &commit_items {
        for cand in &commit_decl.candidates {
            if !proposal_names.contains(cand) {
                return Err(FiniteDecisionLowerError::UnknownCandidateInCommit {
                    commit: commit_decl.name.clone(),
                    candidate: cand.clone(),
                });
            }
            // A `decide`-scoped proposal (ADR-0043) is implicitly owned by
            // its own block's per-entity pools and can never also be a
            // `commit` candidate, even though its name is already known to
            // `proposal_names` above.
            if let Some(owner) = decides
                .iter()
                .find(|d| d.proposals.iter().any(|p| p.name == *cand))
            {
                return Err(FiniteDecisionLowerError::CandidateOwnedByDecide {
                    commit: commit_decl.name.clone(),
                    candidate: cand.clone(),
                    decide: owner.name.clone(),
                });
            }
        }

        // `otherwise` fallback validation (ADR-0038): at most one `otherwise`
        // proposal per commit pool, and it cannot coexist in the same pool
        // with an explicit `priority 18446744073709551615` — both would be
        // that pool's fallback of last resort, so which one applies is
        // ambiguous. Independent per pool (ADR-0039): each commit pool may
        // separately have its own `otherwise`.
        check_otherwise_pool(&commit_decl.name, &commit_decl.candidates, module)?;
    }

    let commits: Vec<FiniteDecisionCommit> = commit_items
        .iter()
        .map(|commit_decl| FiniteDecisionCommit {
            name: commit_decl.name.clone(),
            candidates: commit_decl.candidates.clone(),
        })
        .collect();

    let plan = FiniteDecisionPlan {
        profile: FINITE_DECISION_PROFILE.to_string(),
        configs,
        inputs,
        functions,
        lets,
        rules,
        proposals,
        commits,
        decides,
        shows,
        schemas,
        generic_configs,
    };
    super::boolean_types::check(&plan, module)?;
    Ok(plan)
}

// ---------------------------------------------------------------------------
// Canonical Program Identity (ADR-0030 ⟨D-PROGID⟩)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct FiniteDecisionProgramId(pub Digest);

impl FiniteDecisionProgramId {
    pub fn digest(&self) -> Digest {
        self.0
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex()
    }

    pub fn from_canon(payload: &[u8]) -> Self {
        FiniteDecisionProgramId(Digest::of(Domain::Value, payload))
    }
}

impl Canonical for FiniteDecisionProgramId {
    fn canon_write(&self, w: &mut CanonWriter) {
        w.write_bytes(self.0.as_bytes());
    }
}

fn encode_config_body_v2(w: &mut CanonWriter, body: &L3ConfigBodyV2) {
    match body {
        L3ConfigBodyV2::Sum(variants) => {
            w.write_enum(0, |w| {
                w.write_uint(variants.len() as u64);
                for (name, arity) in variants {
                    w.write_ident(name);
                    w.write_uint(*arity as u64);
                }
            });
        }
        L3ConfigBodyV2::Record(fields) => {
            w.write_enum(1, |w| {
                w.write_uint(fields.len() as u64);
                for f in fields {
                    w.write_ident(f);
                }
            });
        }
    }
}

fn encode_pattern_v2(w: &mut CanonWriter, pat: &L3PatternV2) {
    match pat {
        L3PatternV2::Ctor {
            variant, binders, ..
        } => {
            w.write_ident(variant);
            w.write_uint(binders.len() as u64);
            for b in binders {
                match b {
                    None => w.write_enum(0, |_| {}),
                    Some(name) => w.write_enum(1, |w| w.write_ident(name)),
                }
            }
        }
        // Append-only: patterns are untagged (a constructor name, then its
        // binder count). `_` is not a legal constructor name, so the pair
        // `("_", 0)` cannot collide with any existing pattern encoding.
        L3PatternV2::Wildcard => {
            w.write_ident("_");
            w.write_uint(0);
        }
    }
}

fn encode_expr_v2(w: &mut CanonWriter, e: &L3ExprV2) {
    match e {
        L3ExprV2::Int(n) => w.write_enum(0, |w| w.write_int(*n)),
        L3ExprV2::Str(s) => w.write_enum(1, |w| w.write_str(s)),
        L3ExprV2::Bool(b) => w.write_enum(2, |w| w.write_bool(*b)),
        L3ExprV2::LetRef(name) => w.write_enum(3, |w| w.write_ident(name)),
        L3ExprV2::RuleFact(rule) => w.write_enum(4, |w| w.write_ident(rule)),
        L3ExprV2::NullaryVariant {
            nominal_sum,
            variant,
        } => w.write_enum(5, |w| {
            w.write_ident(nominal_sum);
            w.write_ident(variant);
        }),
        L3ExprV2::Ctor {
            nominal_sum,
            variant,
            args,
        } => w.write_enum(6, |w| {
            w.write_ident(nominal_sum);
            w.write_ident(variant);
            w.write_uint(args.len() as u64);
            for a in args {
                encode_expr_v2(w, a);
            }
        }),
        L3ExprV2::Record {
            nominal_config,
            fields,
        } => w.write_enum(7, |w| {
            w.write_ident(nominal_config);
            w.write_uint(fields.len() as u64);
            for (name, value) in fields {
                w.write_ident(name);
                encode_expr_v2(w, value);
            }
        }),
        L3ExprV2::Field(base, field) => w.write_enum(8, |w| {
            encode_expr_v2(w, base);
            w.write_ident(field);
        }),
        L3ExprV2::Arith(op, a, b) => w.write_enum(9, |w| {
            w.write_uint(op.ordinal());
            encode_expr_v2(w, a);
            encode_expr_v2(w, b);
        }),
        L3ExprV2::Cmp(op, a, b) => w.write_enum(10, |w| {
            w.write_uint(op.ordinal());
            encode_expr_v2(w, a);
            encode_expr_v2(w, b);
        }),
        L3ExprV2::Match { scrutinee, arms } => w.write_enum(11, |w| {
            encode_expr_v2(w, scrutinee);
            w.write_uint(arms.len() as u64);
            for (pat, body) in arms {
                encode_pattern_v2(w, pat);
                encode_expr_v2(w, body);
            }
        }),
        L3ExprV2::Call { func, args } => w.write_enum(12, |w| {
            w.write_ident(func);
            w.write_uint(args.len() as u64);
            for a in args {
                encode_expr_v2(w, a);
            }
        }),
        L3ExprV2::And(a, b) => w.write_enum(13, |w| {
            encode_expr_v2(w, a);
            encode_expr_v2(w, b);
        }),
        L3ExprV2::Or(a, b) => w.write_enum(14, |w| {
            encode_expr_v2(w, a);
            encode_expr_v2(w, b);
        }),
        L3ExprV2::Not(a) => w.write_enum(15, |w| {
            encode_expr_v2(w, a);
        }),
        L3ExprV2::IntDivMod(op, a, b) => w.write_enum(16, |w| {
            w.write_uint(op.ordinal());
            encode_expr_v2(w, a);
            encode_expr_v2(w, b);
        }),
        // Ordinal 17 (ADR-0037): op (0=sum,1=count,2=all,3=any,4=min,5=max —
        // 4/5 are ADR-0040's extension), then the list expression, binder
        // identifier, and body expression.
        L3ExprV2::Fold {
            op,
            list,
            binder,
            body,
        } => w.write_enum(17, |w| {
            w.write_uint(op.ordinal());
            encode_expr_v2(w, list);
            w.write_ident(binder);
            encode_expr_v2(w, body);
        }),
        // Ordinals 18-24 (ADR-0040).
        L3ExprV2::Filter { list, binder, cond } => w.write_enum(18, |w| {
            encode_expr_v2(w, list);
            w.write_ident(binder);
            encode_expr_v2(w, cond);
        }),
        L3ExprV2::Map { list, binder, body } => w.write_enum(19, |w| {
            encode_expr_v2(w, list);
            w.write_ident(binder);
            encode_expr_v2(w, body);
        }),
        L3ExprV2::Comprehension {
            generators,
            where_clause,
            yield_expr,
        } => w.write_enum(20, |w| {
            w.write_uint(generators.len() as u64);
            for (binder, source) in generators {
                w.write_ident(binder);
                encode_expr_v2(w, source);
            }
            match where_clause {
                None => w.write_enum(0, |_| {}),
                Some(wc) => w.write_enum(1, |w| encode_expr_v2(w, wc)),
            }
            encode_expr_v2(w, yield_expr);
        }),
        L3ExprV2::ListLit(items) => w.write_enum(21, |w| {
            w.write_uint(items.len() as u64);
            for item in items {
                encode_expr_v2(w, item);
            }
        }),
        L3ExprV2::In(a, b) => w.write_enum(22, |w| {
            encode_expr_v2(w, a);
            encode_expr_v2(w, b);
        }),
        L3ExprV2::Len(a) => w.write_enum(23, |w| {
            encode_expr_v2(w, a);
        }),
        L3ExprV2::Distinct(a) => w.write_enum(24, |w| {
            encode_expr_v2(w, a);
        }),
        L3ExprV2::NumericBuiltin(op, args) => w.write_enum(25, |w| {
            w.write_enum(op.ordinal(), |_| {});
            w.write_uint(args.len() as u64);
            for arg in args {
                encode_expr_v2(w, arg);
            }
        }),
        // Append-only: a new ordinal, so no existing expression's bytes move.
        L3ExprV2::Only(a) => w.write_enum(26, |w| {
            encode_expr_v2(w, a);
        }),
        L3ExprV2::Ascribe { expr, element } => w.write_enum(27, |w| {
            encode_expr_v2(w, expr);
            w.write_ident(&element.display_name());
        }),
        L3ExprV2::Validate { target_type, arg } => w.write_enum(28, |w| {
            w.write_ident(target_type);
            encode_expr_v2(w, arg);
        }),
        // Append-only (Beta 1): native Date literal, one canonical ISO string.
        L3ExprV2::Date(d) => w.write_enum(29, |w| w.write_str(&d.as_iso())),
    }
}

fn encode_input_type(w: &mut CanonWriter, ty: &L3ValueType) {
    match ty {
        L3ValueType::Int => w.write_enum(0, |_| {}),
        L3ValueType::Bool => w.write_enum(1, |_| {}),
        L3ValueType::Str => w.write_enum(2, |_| {}),
        L3ValueType::F64 => w.write_enum(6, |_| {}),
        L3ValueType::Decimal => w.write_enum(7, |_| {}),
        L3ValueType::Date => w.write_enum(8, |_| {}),
        L3ValueType::Sum(nominal) => w.write_enum(3, |w| w.write_ident(nominal)),
        L3ValueType::Record(nominal) => w.write_enum(4, |w| w.write_ident(nominal)),
        // Ordinal 5 is encoded directly by the inputs loop in
        // `finite_decision_program_preimage`, which has access to the
        // input's `list` declaration (element type and `max`) that this flat
        // marker does not carry — see `FiniteDecisionInput::list`. Every
        // `FiniteDecisionInput` with `ty == List` is constructed with
        // `list: Some(_)`, so that call site never reaches this function with
        // a `List` value in the first place.
        L3ValueType::List => {
            unreachable!(
                "List input types are encoded via FiniteDecisionInput::list, not encode_input_type"
            )
        }
    }
}

fn encode_schema_type(w: &mut CanonWriter, ty: &L3SchemaType) {
    match ty {
        L3SchemaType::Int => w.write_enum(0, |_| {}),
        L3SchemaType::Bool => w.write_enum(1, |_| {}),
        L3SchemaType::Str => w.write_enum(2, |_| {}),
        L3SchemaType::Named(name) => w.write_enum(3, |w| w.write_ident(name)),
        L3SchemaType::F64 => w.write_enum(4, |_| {}),
        L3SchemaType::Decimal => w.write_enum(5, |_| {}),
        L3SchemaType::List(element) => w.write_enum(6, |w| encode_schema_type(w, element)),
        L3SchemaType::Date => w.write_enum(7, |_| {}),
    }
}

fn encode_schema_body(w: &mut CanonWriter, body: &L3SchemaBody) {
    match body {
        L3SchemaBody::Sum(variants) => w.write_enum(0, |w| {
            w.write_uint(variants.len() as u64);
            for (variant, payloads) in variants {
                w.write_ident(variant);
                w.write_uint(payloads.len() as u64);
                for payload in payloads {
                    encode_schema_type(w, payload);
                }
            }
        }),
        L3SchemaBody::Record(fields) => w.write_enum(1, |w| {
            w.write_uint(fields.len() as u64);
            for (field, ty) in fields {
                w.write_ident(field);
                encode_schema_type(w, ty);
            }
        }),
    }
}

fn encode_value_type(w: &mut CanonWriter, ty: &L3ValueType) {
    match ty {
        L3ValueType::Int => w.write_enum(0, |_| {}),
        L3ValueType::Bool => w.write_enum(1, |_| {}),
        L3ValueType::Str => w.write_enum(2, |_| {}),
        L3ValueType::F64 => w.write_enum(6, |_| {}),
        L3ValueType::Decimal => w.write_enum(7, |_| {}),
        L3ValueType::Date => w.write_enum(8, |_| {}),
        L3ValueType::Sum(nominal) => w.write_enum(3, |w| w.write_ident(nominal)),
        L3ValueType::Record(nominal) => w.write_enum(4, |w| w.write_ident(nominal)),
        L3ValueType::List => w.write_enum(5, |_| {}),
    }
}

fn encode_grade(w: &mut CanonWriter, grade: ast::Grade) {
    match grade {
        ast::Grade::Derived => w.write_enum(0, |_| {}),
        ast::Grade::Audited => w.write_enum(1, |_| {}),
        ast::Grade::Proven => w.write_enum(2, |_| {}),
    }
}

fn encode_contract(w: &mut CanonWriter, contract: &FiniteDecisionContract) {
    encode_value_type(w, &contract.ty);
    match contract.grade {
        None => w.write_enum(0, |_| {}),
        Some(g) => w.write_enum(1, |w| encode_grade(w, g)),
    }
}

fn encode_contract_opt(w: &mut CanonWriter, contract_opt: &Option<FiniteDecisionContract>) {
    match contract_opt {
        None => w.write_enum(0, |_| {}),
        Some(c) => w.write_enum(1, |w| encode_contract(w, c)),
    }
}

/// The canonical program preimage uniquely binding normalized rules, proposals,
/// guards, values, priorities, commit membership and order, show directives,
/// and profile marker (ADR-0030 ⟨D-PROGID⟩, ADR-0031 ⟨D-IDENTITY⟩, ADR-0032 ⟨D-IDENTITY⟩).
pub fn finite_decision_program_preimage(plan: &FiniteDecisionPlan) -> Vec<u8> {
    let mut w = CanonWriter::new();
    w.write_tag("brix.l3.finite-decision.program@1");
    w.write_str(&plan.profile);

    // Configs
    w.write_uint(plan.configs.len() as u64);
    for c in &plan.configs {
        w.write_ident(&c.name);
        encode_config_body_v2(&mut w, &c.body);
    }

    if !plan.schemas.is_empty() {
        w.write_tag("brix.l3.finite-decision.schemas@1");
        w.write_uint(plan.schemas.len() as u64);
        for (name, schema) in &plan.schemas {
            w.write_ident(name);
            encode_schema_body(&mut w, &schema.body);
        }
    }

    // Generic config declarations (ADR-0042):
    // Bound into program identity only when at least one config declares
    // type parameters. When none do, omitted to maintain byte-for-byte
    // preimage and ProgramId compatibility with every earlier program — type
    // parameters did not exist as a concept any earlier profile encoded.
    if !plan.generic_configs.is_empty() {
        w.write_tag("brix.l3.finite-decision.generic-configs@1");
        w.write_uint(plan.generic_configs.len() as u64);
        for (name, params) in &plan.generic_configs {
            w.write_ident(name);
            w.write_uint(params.len() as u64);
            for param in params {
                w.write_ident(param);
            }
        }
    }

    // Inputs (ADR-0031):
    // Bound into program identity when present. When empty, omitted to maintain
    // byte-for-byte preimage and ProgramId compatibility with alpha.2 programs.
    if !plan.inputs.is_empty() {
        w.write_tag("brix.l3.finite-decision.inputs@1");
        w.write_uint(plan.inputs.len() as u64);
        for inp in &plan.inputs {
            w.write_uint(inp.ordinal);
            w.write_ident(&inp.name);
            match (&inp.ty, &inp.list) {
                // Ordinal 5 (ADR-0037): the declared element type with the
                // existing scalar/nominal schema layout, then the maximum.
                (L3ValueType::List, Some(list_decl)) => w.write_enum(5, |w| {
                    encode_schema_type(w, &list_decl.element);
                    w.write_uint(list_decl.max);
                }),
                (ty, _) => encode_input_type(&mut w, ty),
            }
        }
    }

    // Functions (ADR-0032):
    // Bound into program identity when present. When empty, omitted to maintain
    // byte-for-byte preimage and ProgramId compatibility with alpha.2 and alpha.3 function-free programs.
    if !plan.functions.is_empty() {
        w.write_tag("brix.l3.finite-decision.functions@1");
        w.write_uint(plan.functions.len() as u64);
        for f in &plan.functions {
            w.write_uint(f.ordinal);
            w.write_ident(&f.name);
            w.write_uint(f.params.len() as u64);
            for p in &f.params {
                w.write_ident(&p.name);
                encode_contract_opt(&mut w, &p.contract);
            }
            encode_contract_opt(&mut w, &f.ret_contract);
            encode_expr_v2(&mut w, &f.body);
        }
    }

    // Lets
    w.write_uint(plan.lets.len() as u64);
    for (name, expr) in &plan.lets {
        w.write_ident(name);
        encode_expr_v2(&mut w, expr);
    }

    // Rules
    w.write_uint(plan.rules.len() as u64);
    for r in &plan.rules {
        w.write_uint(r.ordinal);
        w.write_ident(&r.name);
        w.write_uint(r.depends_on.len() as u64);
        for d in &r.depends_on {
            w.write_ident(d);
        }
        encode_expr_v2(&mut w, &r.body);
    }

    // Proposals
    w.write_uint(plan.proposals.len() as u64);
    for p in &plan.proposals {
        w.write_uint(p.ordinal);
        w.write_ident(&p.name);
        w.write_uint(p.deps.len() as u64);
        for d in &p.deps {
            w.write_ident(d);
        }
        w.write_uint(p.priority);
        encode_expr_v2(&mut w, &p.guard);
        encode_expr_v2(&mut w, &p.value);
    }

    // Commit membership and order. The first pool keeps ADR-0030's exact
    // single-commit slot, so every single-commit program's preimage (and
    // program id) is byte-identical to before ADR-0039. A module with no
    // `commit` at all (ADR-0043: valid when it declares at least one
    // `decide` block instead) omits this slot entirely — no program lowered
    // before ADR-0043 could ever have zero commits (`NoCommit` was
    // unconditional), so there is no prior byte layout to preserve here.
    if let Some(first) = plan.commits.first() {
        w.write_ident(&first.name);
        w.write_uint(first.candidates.len() as u64);
        for cand in &first.candidates {
            w.write_ident(cand);
        }
    }

    // Show directives
    w.write_uint(plan.shows.len() as u64);
    for s in &plan.shows {
        encode_expr_v2(&mut w, s);
    }

    // Additional commit pools (ADR-0039): appended in declaration order under
    // their own tag, and only when a module declares more than one pool.
    if plan.commits.len() > 1 {
        w.write_tag("brix.l3.finite-decision.commits@2");
        w.write_uint((plan.commits.len() - 1) as u64);
        for c in &plan.commits[1..] {
            w.write_ident(&c.name);
            w.write_uint(c.candidates.len() as u64);
            for cand in &c.candidates {
                w.write_ident(cand);
            }
        }
    }

    // `decide` blocks (ADR-0043): appended in declaration order under their
    // own tag, and only when the module declares at least one — a module
    // that declares none keeps a byte-identical preimage (and program id) to
    // one lowered before this feature existed, following exactly the
    // append-only discipline `brix.l3.finite-decision.commits@2` established
    // above.
    if !plan.decides.is_empty() {
        w.write_tag("brix.l3.finite-decision.decides@1");
        w.write_uint(plan.decides.len() as u64);
        for d in &plan.decides {
            w.write_ident(&d.name);
            w.write_ident(&d.binder);
            encode_expr_v2(&mut w, &d.list);
            w.write_uint(d.proposals.len() as u64);
            for p in &d.proposals {
                w.write_uint(p.ordinal);
                w.write_ident(&p.name);
                w.write_uint(p.deps.len() as u64);
                for dep in &p.deps {
                    w.write_ident(dep);
                }
                w.write_uint(p.priority);
                encode_expr_v2(&mut w, &p.guard);
                encode_expr_v2(&mut w, &p.value);
            }
        }
    }

    w.finish()
}

/// Compute the canonical program identity for a finite-decision plan.
pub fn finite_decision_program_id(plan: &FiniteDecisionPlan) -> FiniteDecisionProgramId {
    FiniteDecisionProgramId::from_canon(&finite_decision_program_preimage(plan))
}
