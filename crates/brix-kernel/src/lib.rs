//! `brix-kernel` — the dependent proof kernel for BrixMS (ADR-0003 Profile 1).
//!
//! Evaluates explicit proof terms against propositions in an assumption context
//! to produce an authoritative [`Verdict`].

mod certificate;
mod check;
mod context_validation;
mod gate_check;
mod gate_scalar;
mod prim_pinned;
mod prim_registry;
mod prim_schema;
mod term;
mod typing_cmp;
mod used_hypotheses;
mod verdict;

pub use certificate::{
    certificate_id_v1, decode_material_v1, encode_material_v1, gate_verifier, native_verifier,
    validate_material_v1, CertificateFormatError, CertificateMaterialV1, DecodedMaterialV1,
    CERTIFICATE_FORMAT_V1, CERTIFICATE_MARKER, GATE_PROFILE_V1, KERNEL_PROFILE_V1,
    NATIVE_VERIFIER_NAME,
};
pub use check::{acceptance, Budget};
pub use context_validation::{
    acceptance_in_context, check_gate_term, ContextAcceptance, ContextAcceptanceError,
    KernelAssumptionValidator, CONTEXT_VERIFIER_NAME_V1, KERNEL_PROP_SCHEMA_V1,
    NO_AXIOMS_PROFILE_V1, PROOF_REGIME_PROFILE_V1,
};
pub use gate_scalar::{cmp_pred, scalar_id, Scalar, ScalarOp, ScalarSort};
pub use prim_pinned::{
    pinned_bool_sum, PinnedArithOp, PinnedCmpSort, PinnedNumericTy, ARITH_OP_ADD, ARITH_OP_DIV,
    ARITH_OP_MUL, ARITH_OP_SUB, PINNED_ENDPOINT_MANIFEST_V1, PINNED_ENDPOINT_VERSION_V1,
    TY_BOOL_SUM, TY_CON_COMPLEX, TY_CON_FLOAT, TY_CON_INT, TY_CON_NAT, TY_CON_RAT, TY_CON_REAL,
    TY_CON_STR, TY_NATIVE_DATE,
};
pub use prim_registry::{
    close_cmp, resolve as resolve_primitive_relation, resolve_in_profile, typing_arith_input_v1,
    typing_arith_v2, typing_arith_v3, typing_cmp_v1, JudgmentKind, PrimitiveRelation,
    PrimitiveRelationId, Row, TypingProfile, PRIMITIVE_RELATION_MARKER_V1,
    PRIMITIVE_RELATION_VERSION_V1, TYPING_CMP_PROFILE_V1,
};
pub use prim_schema::{
    arith_typing_input_schema_id, numeric_result_type_schema_id, ArithOperatorV1,
    ArithTypingInputV1, CoercionEdgeV1, CoercionKind, NumericResultTypeV1, NumericTypeNameV1,
    SchemaId, ARITH_TYPING_INPUT_MARKER_V1, ARITH_TYPING_INPUT_VERSION_V1,
    NUMERIC_RESULT_TYPE_MARKER_V1, NUMERIC_RESULT_TYPE_VERSION_V1,
};
pub use term::{instantiate, ExplicitTerm, ObjectTerm, Prop, TermKind, Var};
pub use typing_cmp::{acceptance_in_profile, typing_cmp_verifier};
pub use used_hypotheses::{used_hypotheses, UsedSet};
pub use verdict::{
    Certificate, RejectionReason, ResourceBudgetReason, UnsupportedConstruct, Verdict,
};
