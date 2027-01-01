//! `TypingCmpV1` and the `brix.typing.cmp@1` verification profile (contract F5,
//! ruling C-13, owner D-CMP-1): the kernel half.
//!
//! The relation is exactly `Tensor(Const(T), Const(T)) -> Const(bool_sum)` for
//! `T` in {Nat, Int, Rat, Real, Float, Str, NativeDate}. Complex and Bool are
//! absent. The relation resolves under the new profile only; legacy dispatch
//! treats its id as an unknown relation. The frozen manifest is
//! `vectors/primitive_relation_typing_cmp_v1.json` (regenerate deliberately
//! with `BLESS_VECTORS=1`).

use std::path::PathBuf;

use brix_kernel::{
    acceptance, acceptance_in_profile, close_cmp, pinned_bool_sum, resolve_in_profile,
    resolve_primitive_relation, typing_cmp_v1, typing_cmp_verifier, Budget, ExplicitTerm,
    JudgmentKind, ObjectTerm, PinnedCmpSort, PinnedNumericTy, Prop, RejectionReason, Scalar,
    ScalarOp, TermKind, TypingProfile, Verdict, TYPING_CMP_PROFILE_V1,
};
use brix_semantic::{ContextId, GeneratorId, PropositionId};

fn ctx() -> ContextId {
    ContextId::from_canon(b"typing_cmp_v1_tests")
}

fn budget() -> Budget {
    Budget::new(10_000, 256)
}

fn g_cmp() -> GeneratorId {
    GeneratorId::named("type.rule.cmp@1")
}

fn pair(a: PropositionId, b: PropositionId) -> ObjectTerm {
    ObjectTerm::Tensor(
        Box::new(ObjectTerm::Const(a)),
        Box::new(ObjectTerm::Const(b)),
    )
}

fn bool_sum() -> ObjectTerm {
    ObjectTerm::Const(pinned_bool_sum())
}

fn uniform(sort: PinnedCmpSort) -> ObjectTerm {
    let id = sort.proposition_id();
    pair(id, id)
}

fn prim(src: ObjectTerm, dst: ObjectTerm) -> (Prop, ExplicitTerm) {
    let prop = Prop::Realizes(
        ObjectTerm::Const(PropositionId(g_cmp().digest())),
        src.clone(),
        dst.clone(),
    );
    let term = ExplicitTerm::new(
        ctx(),
        TermKind::PrimRealizes {
            relation: typing_cmp_v1(),
            src,
            dst,
        },
    );
    (prop, term)
}

#[test]
fn row_set_is_exactly_the_seven_uniform_sorts() {
    let relation = resolve_in_profile(TypingProfile::CmpV1, &typing_cmp_v1()).expect("resolves");
    assert_eq!(relation.judgment_kind, JudgmentKind::Typing);
    assert_eq!(relation.generator, g_cmp());
    assert_eq!(relation.rows.len(), 7);
    let dst = pinned_bool_sum();
    for sort in PinnedCmpSort::ALL {
        let src = PropositionId::of(&uniform(sort));
        assert!(relation.admits(&src, &dst), "{} must close", sort.name());
    }
    // Excluded sorts have no row: Complex has no order, Bool-the-sum has no
    // ordering (owner D-CMP-1), and no mixed pair is a member.
    let complex = PinnedNumericTy::Complex.proposition_id();
    let boolean = pinned_bool_sum();
    for excluded in [pair(complex, complex), pair(boolean, boolean)] {
        assert!(!relation.admits(&PropositionId::of(&excluded), &dst));
    }
    for a in PinnedCmpSort::ALL {
        for b in PinnedCmpSort::ALL {
            if a != b {
                let mixed = pair(a.proposition_id(), b.proposition_id());
                assert!(
                    !relation.admits(&PropositionId::of(&mixed), &dst),
                    "{} x {} must not close",
                    a.name(),
                    b.name()
                );
            }
        }
    }
}

#[test]
fn the_relation_resolves_under_the_new_profile_only() {
    let id = typing_cmp_v1();
    assert!(resolve_primitive_relation(&id).is_none());
    assert!(resolve_in_profile(TypingProfile::Legacy, &id).is_none());
    assert!(resolve_in_profile(TypingProfile::CmpV1, &id).is_some());
    // Legacy relations stay visible under both profiles.
    let arith = brix_kernel::typing_arith_v2();
    assert!(resolve_in_profile(TypingProfile::Legacy, &arith).is_some());
    assert!(resolve_in_profile(TypingProfile::CmpV1, &arith).is_some());
}

#[test]
fn legacy_dispatch_rejects_the_relation_and_the_new_profile_accepts_it() {
    let (prop, term) = prim(uniform(PinnedCmpSort::Str), bool_sum());
    // Legacy `acceptance` and the Legacy profile: unknown relation, absence.
    for verdict in [
        acceptance(&ctx(), &prop, &term, budget()),
        acceptance_in_profile(TypingProfile::Legacy, &ctx(), &prop, &term, budget()),
    ] {
        assert!(
            matches!(
                verdict,
                Verdict::Rejected(RejectionReason::UnknownPrimitiveRelation(_))
            ),
            "{verdict:?}"
        );
    }
    // The comparison profile accepts under its own verifier and certificate.
    let accepted = acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &prop, &term, budget());
    let Verdict::Accepted(certificate) = accepted else {
        panic!("expected acceptance, got {accepted:?}");
    };
    assert_eq!(certificate.verifier, typing_cmp_verifier());
    assert_ne!(certificate.verifier, brix_kernel::native_verifier());
    assert_eq!(TYPING_CMP_PROFILE_V1, "brix.typing.cmp@1");
}

#[test]
fn nested_occurrences_are_rejected_by_legacy_dispatch_too() {
    let (_, inner) = prim(uniform(PinnedCmpSort::Int), bool_sum());
    let nested = ExplicitTerm::new(
        ctx(),
        TermKind::RealizesComp {
            left: Box::new(TermKind::RealizesId(uniform(PinnedCmpSort::Int))),
            right: Box::new(inner.kind),
        },
    );
    // The goal is the true composite `Realizes(id ; g_cmp, T, bool)`; under
    // the new profile it is derivable, so the legacy refusal below is *because
    // of the relation*, not because the goal was wrong.
    let composite = Prop::Realizes(
        ObjectTerm::Compose(
            Box::new(ObjectTerm::Const(PropositionId(g_cmp().digest()))),
            Box::new(ObjectTerm::Id(Box::new(uniform(PinnedCmpSort::Int)))),
        ),
        uniform(PinnedCmpSort::Int),
        bool_sum(),
    );
    let new_profile =
        acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &composite, &nested, budget());
    assert!(
        matches!(new_profile, Verdict::Accepted(_)),
        "control: the same nested term is accepted under the new profile: {new_profile:?}"
    );
    let legacy = acceptance(&ctx(), &composite, &nested, budget());
    assert!(
        matches!(
            legacy,
            Verdict::Rejected(RejectionReason::UnknownPrimitiveRelation(_))
        ),
        "legacy dispatch must reach the nested occurrence and refuse it: {legacy:?}"
    );
}

#[test]
fn mixed_and_non_uniform_endpoints_are_refused_by_the_kernel_itself() {
    let mixed = pair(
        PinnedCmpSort::Int.proposition_id(),
        PinnedCmpSort::Str.proposition_id(),
    );
    let (prop, term) = prim(mixed, bool_sum());
    let verdict = acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &prop, &term, budget());
    assert!(
        matches!(
            verdict,
            Verdict::Rejected(RejectionReason::PrimitiveRowNotFound { .. })
        ),
        "{verdict:?}"
    );
    // A wrong destination is also not a member.
    let (prop, term) = prim(
        uniform(PinnedCmpSort::Int),
        ObjectTerm::Const(PinnedCmpSort::Int.proposition_id()),
    );
    let verdict = acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &prop, &term, budget());
    assert!(matches!(
        verdict,
        Verdict::Rejected(RejectionReason::PrimitiveRowNotFound { .. })
    ));
    // The source must be the whole tensor, not a Const wrapping its digest.
    let flattened = ObjectTerm::Const(PropositionId::of(&uniform(PinnedCmpSort::Int)));
    let (prop, term) = prim(flattened, bool_sum());
    let verdict = acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &prop, &term, budget());
    assert!(matches!(
        verdict,
        Verdict::Rejected(RejectionReason::TypeMismatch { .. })
    ));
}

#[test]
fn close_cmp_selects_only_under_the_new_profile_generator_and_shape() {
    let bool_dst = bool_sum();
    for sort in PinnedCmpSort::ALL {
        let src = uniform(sort);
        assert_eq!(
            close_cmp(TypingProfile::CmpV1, &g_cmp(), &src, &bool_dst),
            Some(typing_cmp_v1()),
            "{}",
            sort.name()
        );
        assert_eq!(
            close_cmp(TypingProfile::Legacy, &g_cmp(), &src, &bool_dst),
            None
        );
    }
    let int = uniform(PinnedCmpSort::Int);
    // Another generator, even with a member endpoint pair, never closes.
    let other = GeneratorId::named("type.rule.arith@1");
    assert_eq!(
        close_cmp(TypingProfile::CmpV1, &other, &int, &bool_dst),
        None
    );
    let complex = PinnedNumericTy::Complex.proposition_id();
    assert_eq!(
        close_cmp(
            TypingProfile::CmpV1,
            &g_cmp(),
            &pair(complex, complex),
            &bool_dst
        ),
        None
    );
}

#[test]
fn scalar_comparison_stays_gate_only_and_is_not_the_typing_target() {
    // `PrimScalarCmp` (ordinal 19) is the gate profile's truth term; the typing
    // profile does not accept it, so HasType and truth stay distinct targets.
    let term = ExplicitTerm::new(
        ctx(),
        TermKind::PrimScalarCmp {
            op: ScalarOp::Le,
            lhs: Scalar::Int(1),
            rhs: Scalar::Int(2),
        },
    );
    let proved = brix_kernel::cmp_pred(ScalarOp::Le, brix_kernel::ScalarSort::Int);
    let prop = Prop::Atom(proved);
    assert!(matches!(
        acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &prop, &term, budget()),
        Verdict::Unsupported(_)
    ));
}

fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("vectors")
        .join("primitive_relation_typing_cmp_v1.json")
}

fn build_manifest() -> String {
    let relation = resolve_in_profile(TypingProfile::CmpV1, &typing_cmp_v1()).unwrap();
    let mut out = String::from("{\n");
    out.push_str("  \"format\": \"brix.kernel.primitive-relation.typing-cmp\",\n");
    out.push_str("  \"version\": 1,\n");
    out.push_str(&format!("  \"profile\": \"{TYPING_CMP_PROFILE_V1}\",\n"));
    out.push_str("  \"contract\": \"beta1 F5 / C-13 / D-CMP-1\",\n");
    out.push_str(
        "  \"note\": \"Resolves under brix.typing.cmp@1 only. Sources are the whole typed \
         endpoint Tensor(Const(T), Const(T)); the destination is the Bool sum. Complex and \
         Bool are absent.\",\n",
    );
    out.push_str(&format!(
        "  \"relation_id\": \"{}\",\n",
        typing_cmp_v1().to_hex()
    ));
    out.push_str("  \"generator\": \"type.rule.cmp@1\",\n");
    out.push_str(&format!(
        "  \"bool_sum_id\": \"{}\",\n",
        pinned_bool_sum().to_hex()
    ));
    out.push_str("  \"rows\": [\n");
    let n = PinnedCmpSort::ALL.len();
    for (i, sort) in PinnedCmpSort::ALL.iter().enumerate() {
        let src = PropositionId::of(&uniform(*sort));
        assert!(relation.admits(&src, &pinned_bool_sum()));
        out.push_str(&format!(
            "    {{ \"sort\": \"{}\", \"type_id\": \"{}\", \"src\": \"{}\" }}{}\n",
            sort.name(),
            sort.proposition_id().to_hex(),
            src.to_hex(),
            if i + 1 == n { "" } else { "," }
        ));
    }
    out.push_str("  ]\n}\n");
    out
}

#[test]
fn typing_cmp_vectors_are_frozen() {
    let path = manifest_path();
    let generated = build_manifest();
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    if generated == committed {
        return;
    }
    if std::env::var_os("BLESS_VECTORS").is_some() {
        std::fs::write(&path, &generated).expect("manifest writable");
        return;
    }
    panic!(
        "TypingCmpV1 manifest drifted from {}.\n\ngenerated:\n{generated}",
        path.display()
    );
}

/// The manifest's row count and the registry agree, and the relation id is
/// bound to every row: dropping a row moves the id.
#[test]
fn relation_id_binds_the_row_set() {
    let mut relation = resolve_in_profile(TypingProfile::CmpV1, &typing_cmp_v1())
        .unwrap()
        .clone();
    assert_eq!(relation.id(), typing_cmp_v1());
    let dropped = *relation.rows.iter().next().unwrap();
    relation.rows.remove(&dropped);
    assert_ne!(relation.id(), typing_cmp_v1());
}

#[test]
fn review2_cmp_checks_term_and_expected_proposition_independently() {
    for a in PinnedCmpSort::ALL {
        let (goal, term) = prim(uniform(a), bool_sum());
        assert!(matches!(
            acceptance_in_profile(TypingProfile::CmpV1, &ctx(), &goal, &term, budget()),
            Verdict::Accepted(_)
        ));
        assert!(matches!(
            acceptance(&ctx(), &goal, &term, budget()),
            Verdict::Rejected(_)
        ));
        for b in PinnedCmpSort::ALL {
            if a == b {
                continue;
            }
            let (other, other_term) = prim(uniform(b), bool_sum());
            let (mixed, mixed_term) =
                prim(pair(a.proposition_id(), b.proposition_id()), bool_sum());
            for (p, t) in [(&other, &term), (&goal, &other_term), (&mixed, &mixed_term)] {
                assert!(matches!(
                    acceptance_in_profile(TypingProfile::CmpV1, &ctx(), p, t, budget()),
                    Verdict::Rejected(_)
                ));
            }
        }
    }
}
