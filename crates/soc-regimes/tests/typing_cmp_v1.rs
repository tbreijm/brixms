//! Lane T, regime half: the `brix.typing.cmp@1` comparison closure over a
//! materialized V2 context, the pinned endpoint identities re-derived from this
//! crate's encoder, and forged-endpoint refusals.
//!
//! `HasType` only: nothing here proves a comparison holds.

use std::path::PathBuf;

use brix_elaborate::{
    elaborate_tree_certified, elaborate_tree_certified_in_profile, verify_tree_proof,
    verify_tree_proof_in_profile, LeafStatus, RealizesTree, TreeElaboration, TreeObj,
    TreeProofError,
};
use brix_kernel::{
    pinned_bool_sum, typing_cmp_v1, Budget, ExplicitTerm, PinnedCmpSort, TermKind, TypingProfile,
    KERNEL_PROFILE_V1, TYPING_CMP_PROFILE_V1,
};
use brix_semantic::{
    encode_context_model_v2, ArtifactRefV2, Authority, ContextDimensionsV2, ContextId,
    ContextModelV2, ContextResolverV2, Judgement, ModelLimits, Outcome, PropositionId,
    ScenarioModeV2, Support, TreeDerivation,
};
use soc_regimes::context_validation::{
    audited_type_check_tree_in_context_v2, typed_assumption, typing_profile_of,
};
use soc_regimes::type_realization::{
    bool_ty, g_cmp, g_var, typing_grounds, typing_registry, CmpOp, Expr, Ty,
};

fn dimensions(kernel_profile: &str) -> ContextDimensionsV2 {
    ContextDimensionsV2 {
        parent: None,
        program: None,
        world: None,
        namespace: "n".into(),
        tenant: "t".into(),
        principal: "p".into(),
        capability_view: "c".into(),
        scenario_mode: ScenarioModeV2::Production,
        branch: None,
        valid_time_start: 1,
        valid_time_end: 9,
        transaction_time: None,
        correction_time: None,
        simulation_time: None,
        observation_profile: "obs@1".into(),
        redaction_profile: "redact@1".into(),
        kernel_profile: kernel_profile.into(),
        regime_profile: "brix.type@1".into(),
        axiom_profile: "none".into(),
        validity_start: 1,
        validity_end: 9,
        step_budget: 100,
        depth_budget: 10,
    }
}

struct NoResolver;
impl ContextResolverV2 for NoResolver {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }
    fn artifact_bytes(&self, _: &ArtifactRefV2) -> Option<Vec<u8>> {
        None
    }
}

fn budget() -> Budget {
    Budget::new(10_000, 256)
}

fn le(a: &str, b: &str) -> Expr {
    Expr::Cmp(
        CmpOp::Le,
        Box::new(Expr::Var(a.into())),
        Box::new(Expr::Var(b.into())),
    )
}

type Elaborated = (
    ContextModelV2,
    Judgement,
    TreeDerivation,
    ContextDimensionsV2,
);

fn audited(kernel_profile: &str, ty: &Ty, expr: &Expr) -> Elaborated {
    let d = dimensions(kernel_profile);
    let model = ContextModelV2::new(
        d.clone(),
        vec![typed_assumption("x", ty), typed_assumption("y", ty)],
    )
    .unwrap();
    let (j, t) = audited_type_check_tree_in_context_v2(
        expr,
        &encode_context_model_v2(&model),
        model.id(),
        &d,
        ModelLimits::default(),
        &NoResolver,
    )
    .unwrap();
    (model, j, t, d)
}

/// Re-derivation (⟨D-REDERIVE⟩): each kernel-pinned comparison identity equals
/// the digest this crate's encoder produces for the value it names, and the
/// frozen manifest says the same thing readably.
#[test]
fn typing_cmp_pinned_identities_rederive_from_the_regime() {
    let regime = |sort: PinnedCmpSort| -> Ty {
        match sort {
            PinnedCmpSort::NativeDate => Ty::NativeDate,
            other => Ty::Con(other.name()),
        }
    };
    let manifest = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("vectors")
            .join("primitive_relation_typing_cmp_v1.json"),
    )
    .expect("committed TypingCmpV1 manifest");
    for sort in PinnedCmpSort::ALL {
        let derived = regime(sort).config_id().digest();
        assert_eq!(
            sort.proposition_id().digest(),
            derived,
            "{}: kernel constant drifted from the regime encoder",
            sort.name()
        );
        assert!(
            manifest.contains(&format!(
                "\"sort\": \"{}\", \"type_id\": \"{}\"",
                sort.name(),
                derived.to_hex()
            )),
            "{}: manifest disagrees with the regime",
            sort.name()
        );
    }
    assert_eq!(pinned_bool_sum().digest(), bool_ty().config_id().digest());
    // Native Date is not the raw constant and not a nominal Date.
    let native = Ty::NativeDate.config_id();
    assert_ne!(native, Ty::Con("Date").config_id());
    assert_ne!(
        native,
        Ty::Sum("Date".into(), vec![("D".into(), vec![])]).config_id()
    );
    // The regime's frozen v1 numeric pins are untouched.
    assert_eq!(
        PinnedCmpSort::Int.proposition_id().to_hex(),
        "389d44164f1d264cc524fa8f12e62fc6eda07e04e549c411926abe230bb61cb1"
    );
}

#[test]
fn comparison_closure_retains_the_materialized_context() {
    for (ty, sort) in [(Ty::NativeDate, "Date"), (Ty::Con("Str"), "Str")] {
        let (model, source, tree, d) = audited(TYPING_CMP_PROFILE_V1, &ty, &le("x", "y"));
        assert_eq!(typing_profile_of(&d).unwrap(), TypingProfile::CmpV1);

        let TreeElaboration::Proven { proof, .. } =
            elaborate_tree_certified_in_profile(TypingProfile::CmpV1, &source, &tree, budget())
        else {
            panic!("{sort}: the comparison must elaborate in the admitted context")
        };
        // The materialized context is the proof's context, not the root.
        assert_eq!(*proof.context(), model.id(), "{sort}");
        assert_ne!(*proof.context(), ContextId::root());
        assert_eq!(proof.profile(), TypingProfile::CmpV1);
        let cmp: Vec<_> = proof
            .occurrences()
            .iter()
            .filter(|o| *o.generator() == g_cmp())
            .collect();
        assert_eq!(cmp.len(), 1);
        assert_eq!(
            cmp[0].status(),
            LeafStatus::Closed(typing_cmp_v1()),
            "{sort}"
        );
        // The proof is conditional on the remaining (structural) antecedents; it
        // is not an unconditional theorem and says nothing about truth.
        assert!(proof.remaining_occurrences().count() > 0);
        assert_eq!(
            proof.certificate().verifier,
            brix_kernel::typing_cmp_verifier()
        );
        let grounds = typing_grounds(Outcome::Proven, &tree, &proof).unwrap();
        assert!(grounds.obligations.is_empty(), "{sort}");
        assert_eq!(
            grounds
                .closed
                .iter()
                .filter(|g| g.generator == g_cmp())
                .count(),
            1
        );

        // Independent re-verification retains the exact context; another
        // context (root, or a sibling) fails.
        proof.recheck(&tree, &model.id(), budget()).unwrap();
        assert!(proof.recheck(&tree, &ContextId::root(), budget()).is_err());
        let sibling = ContextModelV2::new(d.clone(), vec![typed_assumption("z", &ty)]).unwrap();
        assert!(proof.recheck(&tree, &sibling.id(), budget()).is_err());

        // The same derivation under the legacy profile leaves the comparison
        // open, in the same context.
        let TreeElaboration::Proven { proof: legacy, .. } =
            elaborate_tree_certified(&source, &tree, budget())
        else {
            panic!("legacy elaboration still succeeds")
        };
        assert_eq!(*legacy.context(), model.id());
        assert!(legacy
            .occurrences()
            .iter()
            .filter(|o| *o.generator() == g_cmp())
            .all(|o| !o.is_closed()));
        assert_ne!(legacy.proposition_id(), proof.proposition_id());

        // A comparison proof never verifies under the legacy dispatcher.
        let refused = verify_tree_proof(&tree, &model.id(), proof.term(), budget());
        assert!(
            matches!(refused, Err(TreeProofError::PrimitiveNotAdmitted { .. })),
            "{sort}: {refused:?}"
        );
        verify_tree_proof_in_profile(
            TypingProfile::CmpV1,
            &tree,
            &model.id(),
            proof.term(),
            budget(),
        )
        .expect("the new profile re-verifies its own proof");
    }
}

/// Frozen from the pre-lane-T tree: a V1 context, its derivation, proposition
/// and certificate under the legacy dispatch. Replayed, never re-blessed.
#[test]
fn frozen_v1_context_and_legacy_comparison_replay_unchanged() {
    let (model, source, tree, d) = audited(KERNEL_PROFILE_V1, &Ty::Con("Int"), &le("x", "y"));
    assert_eq!(typing_profile_of(&d).unwrap(), TypingProfile::Legacy);
    assert_eq!(
        model.id().to_hex(),
        "8c825ed91f4885845c8f79d598a457c6dcdd78c1d917b3286041744c5d830ac0"
    );
    assert_eq!(
        tree.id().to_hex(),
        "3d63b916ce9df4a8991a905e19d15ca62aa310653443ede97a20bb78aa5b78c3"
    );
    let TreeElaboration::Proven { proof, .. } = elaborate_tree_certified(&source, &tree, budget())
    else {
        panic!("legacy replay")
    };
    assert_eq!(
        proof.proposition_id().to_hex(),
        "ff2c196172ac2ce00a3d5bd65f3193b0873d43dd42098bee1f9ee659c7d44f58"
    );
    assert_eq!(
        proof.certificate().certificate_id.to_hex(),
        "5b42218725054f4a6ff37d0d1bb0a31ea897808033b78834efa663521d09748b"
    );
    // A legacy context is not a native one: a native Date assumption cannot be
    // materialized under it (the legacy decoder rejects ordinal 9).
    let legacy_dims = dimensions(KERNEL_PROFILE_V1);
    let model = ContextModelV2::new(
        legacy_dims.clone(),
        vec![typed_assumption("x", &Ty::NativeDate)],
    );
    let model = model.expect("the envelope itself is well formed");
    let refused = soc_regimes::ty_context_from_model_v2(
        &encode_context_model_v2(&model),
        model.id(),
        &legacy_dims,
        ModelLimits::default(),
        &NoResolver,
    );
    assert!(
        refused.is_err(),
        "legacy contexts must not carry native Date"
    );
}

/// Forged and mismatched endpoints: a comparison leaf whose endpoints are not
/// an exact `TypingCmpV1` row is never closed, and a term claiming the closure
/// is refused.
#[test]
fn mismatched_cmp_endpoints_are_never_closed() {
    let atom = |t: &Ty| TreeObj::Atom(t.config_id());
    let prod = |a: TreeObj, b: TreeObj| TreeObj::Prod(Box::new(a), Box::new(b));
    let boolean = atom(&bool_ty());
    let cases: Vec<(&str, TreeObj, TreeObj)> = vec![
        (
            "Int x Str",
            prod(atom(&Ty::Con("Int")), atom(&Ty::Con("Str"))),
            boolean.clone(),
        ),
        (
            "Date x Str",
            prod(atom(&Ty::NativeDate), atom(&Ty::Con("Str"))),
            boolean.clone(),
        ),
        (
            "raw Date x raw Date",
            prod(atom(&Ty::Con("Date")), atom(&Ty::Con("Date"))),
            boolean.clone(),
        ),
        (
            "Complex x Complex",
            prod(atom(&Ty::Con("Complex")), atom(&Ty::Con("Complex"))),
            boolean.clone(),
        ),
        (
            "Bool x Bool",
            prod(boolean.clone(), boolean.clone()),
            boolean.clone(),
        ),
        (
            "Int x Int -> Int",
            prod(atom(&Ty::Con("Int")), atom(&Ty::Con("Int"))),
            atom(&Ty::Con("Int")),
        ),
        ("bare Int", atom(&Ty::Con("Int")), boolean.clone()),
        (
            "nested",
            prod(
                prod(atom(&Ty::Con("Int")), atom(&Ty::Con("Int"))),
                atom(&Ty::Con("Int")),
            ),
            boolean.clone(),
        ),
    ];
    let registry = typing_registry();
    for (label, src, dst) in cases {
        let tree = RealizesTree::Leaf {
            generator: g_cmp(),
            src: src.clone(),
            dst: dst.clone(),
        };
        let derivation = TreeDerivation::recorded(tree.clone())
            .verify_structure(&src, &dst, &registry)
            .unwrap_or_else(|e| panic!("{label}: {e:?}"));
        let source = Judgement::publish(
            Authority::AuditChecker,
            ContextId::root(),
            PropositionId::from_canon(b"forged-cmp"),
            Outcome::Audited,
            Support::Tree(&derivation),
        )
        .unwrap();
        let TreeElaboration::Proven { proof, .. } = elaborate_tree_certified_in_profile(
            TypingProfile::CmpV1,
            &source,
            &derivation,
            budget(),
        ) else {
            panic!("{label}: conditional proof still elaborates")
        };
        assert!(
            proof.closed_occurrences().next().is_none(),
            "{label}: must stay a hypothesis"
        );

        // A hand-built term that claims the closure is refused by the verifier.
        let claim = ExplicitTerm::new(
            ContextId::root(),
            TermKind::PrimRealizes {
                relation: typing_cmp_v1(),
                src: brix_elaborate::tree_obj_to_object_term(&src),
                dst: brix_elaborate::tree_obj_to_object_term(&dst),
            },
        );
        let verdict = verify_tree_proof_in_profile(
            TypingProfile::CmpV1,
            &derivation,
            &ContextId::root(),
            &claim,
            budget(),
        );
        assert!(
            matches!(verdict, Err(TreeProofError::PrimitiveNotAdmitted { .. })),
            "{label}: {verdict:?}"
        );
    }

    // A leaf under a different generator never borrows the comparison row,
    // even with a member endpoint pair.
    let int = TreeObj::Atom(Ty::Con("Int").config_id());
    let member = prod(int.clone(), int.clone());
    let tree = RealizesTree::Leaf {
        generator: g_var(),
        src: member.clone(),
        dst: TreeObj::Atom(bool_ty().config_id()),
    };
    let derivation = TreeDerivation::recorded(tree)
        .verify_structure(&member, &TreeObj::Atom(bool_ty().config_id()), &registry)
        .unwrap();
    let claim = ExplicitTerm::new(
        ContextId::root(),
        TermKind::PrimRealizes {
            relation: typing_cmp_v1(),
            src: brix_elaborate::tree_obj_to_object_term(&member),
            dst: brix_elaborate::tree_obj_to_object_term(&TreeObj::Atom(bool_ty().config_id())),
        },
    );
    assert!(matches!(
        verify_tree_proof_in_profile(
            TypingProfile::CmpV1,
            &derivation,
            &ContextId::root(),
            &claim,
            budget()
        ),
        Err(TreeProofError::PrimitiveNotAdmitted { .. })
    ));
}
