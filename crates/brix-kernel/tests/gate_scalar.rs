use brix_canon::{Canonical, Date, Digest, Domain, ScalarError};
use brix_kernel::{
    acceptance, acceptance_in_context, check_gate_term, cmp_pred, gate_verifier, scalar_id,
    used_hypotheses, Budget, ContextAcceptanceError, ExplicitTerm, ObjectTerm, Prop, Scalar,
    ScalarOp, ScalarSort, TermKind, UsedSet, Var, Verdict, GATE_PROFILE_V1, KERNEL_PROFILE_V1,
    KERNEL_PROP_SCHEMA_V1,
};
use brix_semantic::{
    encode_context_model_v2, ArtifactRefV2, ContextDimensionsV2, ContextId, ContextModelV2,
    ContextResolverV2, ModelError, ModelLimits, PropositionId, ScenarioModeV2, TypedAssumptionV2,
};

const BUDGET: Budget = Budget {
    max_steps: 128,
    max_depth: 32,
};
const PROGRAM_KIND: &str = "brix.world.gate-program-summary@1";
const BINDING_KIND: &str = "brix.world.gate-binding@1";
const PROGRAM: &[u8] = b"program-summary";
const BINDING: &[u8] = b"gate-binding:revision-1";

struct Resolver<'a>(&'a [u8]);
impl ContextResolverV2 for Resolver<'_> {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }

    fn artifact_bytes(&self, reference: &ArtifactRefV2) -> Option<Vec<u8>> {
        match reference.kind.as_str() {
            PROGRAM_KIND => Some(PROGRAM.to_vec()),
            BINDING_KIND => Some(self.0.to_vec()),
            _ => None,
        }
    }
}

fn artifact(kind: &str, bytes: &[u8]) -> ArtifactRefV2 {
    ArtifactRefV2 {
        kind: kind.into(),
        digest: Digest::of(Domain::Value, bytes),
    }
}

fn context(binding: &[u8]) -> ContextModelV2 {
    let field = "brix.world.transition";
    ContextModelV2::new(
        ContextDimensionsV2 {
            parent: None,
            program: Some(artifact(PROGRAM_KIND, PROGRAM)),
            world: Some(artifact(BINDING_KIND, binding)),
            namespace: field.into(),
            tenant: field.into(),
            principal: field.into(),
            capability_view: field.into(),
            scenario_mode: ScenarioModeV2::Production,
            branch: None,
            valid_time_start: 0,
            valid_time_end: u64::MAX,
            transaction_time: None,
            correction_time: None,
            simulation_time: None,
            observation_profile: field.into(),
            redaction_profile: field.into(),
            kernel_profile: GATE_PROFILE_V1.into(),
            regime_profile: "brix.proof@1".into(),
            axiom_profile: "none".into(),
            validity_start: 0,
            validity_end: u64::MAX,
            step_budget: 128,
            depth_budget: 32,
        },
        vec![],
    )
    .unwrap()
}

fn applied(op: ScalarOp, lhs: &Scalar, rhs: &Scalar) -> Prop {
    Prop::Applied(
        cmp_pred(op, lhs.sort()),
        vec![
            ObjectTerm::Const(scalar_id(lhs).unwrap()),
            ObjectTerm::Const(scalar_id(rhs).unwrap()),
        ],
    )
}

fn comparison(
    model: &ContextModelV2,
    op: ScalarOp,
    lhs: Scalar,
    rhs: Scalar,
) -> (Prop, ExplicitTerm) {
    let proposition = applied(op, &lhs, &rhs);
    let term = ExplicitTerm::new(model.id(), TermKind::PrimScalarCmp { op, lhs, rhs });
    (proposition, term)
}

fn check(
    model: &ContextModelV2,
    resolver: &Resolver<'_>,
    proposition: &Prop,
    term: &ExplicitTerm,
    budget: Budget,
) -> Result<Verdict, ContextAcceptanceError> {
    check_gate_term(
        &encode_context_model_v2(model),
        model.id(),
        model.dimensions(),
        proposition,
        term,
        resolver,
        budget,
    )
    .map(|report| report.into_verdict())
}

#[test]
fn false_scalar_atom_cannot_be_proved_in_empty_gamma() {
    let model = context(BINDING);
    let (false_claim, false_term) =
        comparison(&model, ScalarOp::Lt, Scalar::Int(3), Scalar::Int(2));
    let (dual_claim, dual_term) = comparison(&model, ScalarOp::Ge, Scalar::Int(3), Scalar::Int(2));
    let resolver = Resolver(BINDING);
    assert!(matches!(
        check(&model, &resolver, &false_claim, &false_term, BUDGET),
        Ok(Verdict::Rejected(_))
    ));
    assert!(matches!(
        check(&model, &resolver, &false_claim, &dual_term, BUDGET),
        Ok(Verdict::Rejected(_))
    ));
    let accepted = check(&model, &resolver, &dual_claim, &dual_term, BUDGET).unwrap();
    assert!(matches!(&accepted, Verdict::Accepted(cert) if cert.verifier == gate_verifier()));
    assert_eq!(
        check(
            &model,
            &resolver,
            &dual_claim,
            &dual_term,
            Budget::new(4, 4)
        ),
        Ok(accepted.clone()),
    );
    assert!(matches!(
        check(
            &model,
            &resolver,
            &dual_claim,
            &dual_term,
            Budget::new(1, 4)
        ),
        Ok(Verdict::ResourceExhausted(_))
    ));

    let mut unselected = Prop::Atom(PropositionId::from_canon(b"false"));
    for _ in 0..8 {
        unselected = Prop::Sum(Box::new(dual_claim.clone()), Box::new(unselected));
    }
    let large_sum = Prop::Sum(Box::new(dual_claim.clone()), Box::new(unselected));
    let proof = ExplicitTerm::new(model.id(), TermKind::Inl(Box::new(dual_term.kind)));
    assert!(matches!(
        check(&model, &resolver, &large_sum, &proof, Budget::new(128, 4)),
        Ok(Verdict::ResourceExhausted(_))
    ));
    assert!(matches!(
        check(&model, &resolver, &large_sum, &proof, BUDGET),
        Ok(Verdict::Accepted(_))
    ));
}

#[test]
fn all_admitted_scalar_operators_compute_the_expected_truth_value() {
    let model = context(BINDING);
    for (low, high) in [
        (Scalar::Int(i64::MIN), Scalar::Int(i64::MAX)),
        (Scalar::Str("e\u{301}".into()), Scalar::Str("é".into())),
        (
            Scalar::Date(Date::parse_iso("2000-02-29").unwrap()),
            Scalar::Date(Date::parse_iso("2000-03-01").unwrap()),
        ),
    ] {
        for (op, expect) in [
            (ScalarOp::Lt, [true, false, false]),
            (ScalarOp::Le, [true, true, false]),
            (ScalarOp::Gt, [false, false, true]),
            (ScalarOp::Ge, [false, true, true]),
            (ScalarOp::Eq, [false, true, false]),
            (ScalarOp::Ne, [true, false, true]),
        ] {
            for ((lhs, rhs), holds) in [(&low, &high), (&low, &low), (&high, &low)]
                .into_iter()
                .zip(expect)
            {
                let (claim, proof) = comparison(&model, op, lhs.clone(), rhs.clone());
                let verdict = check(&model, &Resolver(BINDING), &claim, &proof, BUDGET).unwrap();
                if holds {
                    assert!(
                        matches!(verdict, Verdict::Accepted(_)),
                        "{op:?} {lhs:?} {rhs:?}"
                    );
                } else {
                    assert!(
                        matches!(verdict, Verdict::Rejected(_)),
                        "{op:?} {lhs:?} {rhs:?}"
                    );
                }
            }
        }
    }
    for (op, lhs, rhs) in [(ScalarOp::Eq, true, true), (ScalarOp::Ne, true, false)] {
        let (claim, proof) = comparison(&model, op, Scalar::Bool(lhs), Scalar::Bool(rhs));
        assert!(matches!(
            check(&model, &Resolver(BINDING), &claim, &proof, BUDGET),
            Ok(Verdict::Accepted(_))
        ));
    }
}

#[test]
fn mixed_sorts_bool_ordering_and_oversize_strings_are_rejected() {
    let model = context(BINDING);
    for (op, lhs, rhs) in [
        (ScalarOp::Ne, Scalar::Int(1), Scalar::Bool(true)),
        (ScalarOp::Lt, Scalar::Bool(false), Scalar::Bool(true)),
        (
            ScalarOp::Lt,
            Scalar::Str("a".repeat(4097)),
            Scalar::Str("b".into()),
        ),
    ] {
        let (_, valid) = comparison(&model, ScalarOp::Lt, Scalar::Int(0), Scalar::Int(1));
        let proposition = applied(ScalarOp::Lt, &Scalar::Int(0), &Scalar::Int(1));
        let forged = ExplicitTerm::new(valid.context, TermKind::PrimScalarCmp { op, lhs, rhs });
        assert!(matches!(
            check(&model, &Resolver(BINDING), &proposition, &forged, BUDGET),
            Ok(Verdict::Malformed(_))
        ));
    }
    assert_eq!(
        scalar_id(&Scalar::Str("é".repeat(2049))),
        Err(ScalarError::TooLong)
    );
    assert!(scalar_id(&Scalar::Str("é".repeat(2048))).is_ok());
}

#[test]
fn authentic_context_and_profile_are_required() {
    let model = context(BINDING);
    let (claim, proof) = comparison(&model, ScalarOp::Lt, Scalar::Int(1), Scalar::Int(2));
    let next_binding = b"gate-binding:revision-2";
    let next = context(next_binding);
    assert!(matches!(
        check(&next, &Resolver(next_binding), &claim, &proof, BUDGET),
        Ok(Verdict::ContextMismatch { .. })
    ));
    let next_proof = ExplicitTerm::new(next.id(), proof.kind.clone());
    assert_ne!(
        check(&model, &Resolver(BINDING), &claim, &proof, BUDGET).unwrap(),
        check(&next, &Resolver(next_binding), &claim, &next_proof, BUDGET).unwrap(),
    );
    assert!(matches!(
        check(&model, &Resolver(next_binding), &claim, &proof, BUDGET),
        Err(ContextAcceptanceError::Model(ModelError::ArtifactMismatch(
            _
        )))
    ));

    let assumed = Prop::Atom(PropositionId::from_canon(b"assumed"));
    let with_assumption = ContextModelV2::new(
        model.dimensions().clone(),
        vec![TypedAssumptionV2 {
            name: "h".into(),
            schema: KERNEL_PROP_SCHEMA_V1.into(),
            canonical_value: assumed.canon_bytes(),
        }],
    )
    .unwrap();
    let hypothesis = ExplicitTerm::new(with_assumption.id(), TermKind::Hyp(Var::Named("h".into())));
    assert_eq!(
        check(
            &with_assumption,
            &Resolver(BINDING),
            &assumed,
            &hypothesis,
            BUDGET
        ),
        Err(ContextAcceptanceError::InvalidGateContext),
    );

    let mut legacy_dims = model.dimensions().clone();
    legacy_dims.kernel_profile = KERNEL_PROFILE_V1.into();
    let legacy = ContextModelV2::new(legacy_dims, vec![]).unwrap();
    let nested = ExplicitTerm::new(legacy.id(), TermKind::Inl(Box::new(proof.kind)));
    let sum = Prop::Sum(Box::new(claim.clone()), Box::new(claim));
    assert_eq!(
        check(&legacy, &Resolver(BINDING), &sum, &nested, BUDGET),
        Err(ContextAcceptanceError::UnsupportedKernelProfile),
    );
    assert!(matches!(
        acceptance(&legacy.id(), &sum, &nested, BUDGET),
        Verdict::Unsupported(_)
    ));
    let result = acceptance_in_context(
        &encode_context_model_v2(&legacy),
        legacy.id(),
        legacy.dimensions(),
        ScenarioModeV2::Production,
        ModelLimits::default(),
        &Resolver(BINDING),
        &sum,
        &nested,
        BUDGET,
    )
    .unwrap();
    assert!(matches!(result.verdict(), Verdict::Unsupported(_)));
}

#[test]
fn canonical_preimages_match_independently_assembled_bytes() {
    for (value, payload) in [
        (Scalar::Int(-1), [0, 0x7f, 0xfe].to_vec()),
        (Scalar::Str("é".into()), [1, 1, 1, 2, 0xc3, 0xa9].to_vec()),
        (Scalar::Bool(true), [1, 2, 1].to_vec()),
        (
            Scalar::Date(Date::parse_iso("2000-02-29").unwrap()),
            [b"\x01\x03\x01\x0a".as_slice(), b"2000-02-29"].concat(),
        ),
    ] {
        let expected = [b"\x01\x14brix.kernel.scalar@1".as_slice(), &payload].concat();
        assert_eq!(scalar_id(&value), Ok(PropositionId::from_canon(&expected)));
    }
    let predicate = b"\x01\x18brix.kernel.scalar-cmp@1\x01\x05\x01\x03";
    assert_eq!(
        cmp_pred(ScalarOp::Ne, ScalarSort::Date),
        PropositionId::from_canon(predicate)
    );
    let (_, term) = comparison(
        &context(BINDING),
        ScalarOp::Gt,
        Scalar::Int(0),
        Scalar::Int(-1),
    );
    assert_eq!(
        term.kind.canon_bytes(),
        [1, 19, 1, 2, 0, 0x80, 0, 0x7f, 0xfe]
    );
}

#[test]
fn used_hypotheses_distinguishes_proof_binders_and_external_references() {
    let hyp = |name: &str| Box::new(TermKind::Hyp(Var::Named(name.into())));
    let (_, scalar) = comparison(
        &context(BINDING),
        ScalarOp::Eq,
        Scalar::Int(1),
        Scalar::Int(1),
    );
    let term = ExplicitTerm::new(
        scalar.context,
        TermKind::Case {
            discriminant: hyp("choice"),
            left_var: Some("left".into()),
            left_body: Box::new(TermKind::Pair {
                fst: hyp("left"),
                snd: Box::new(scalar.kind),
            }),
            right_var: Some("right".into()),
            right_body: Box::new(TermKind::Unpack {
                scrutinee: hyp("right"),
                obj_var: Some("object".into()),
                proof_var: Some("proof".into()),
                body: Box::new(TermKind::Pair {
                    fst: hyp("object"),
                    snd: Box::new(TermKind::Hyp(Var::Index(1))),
                }),
            }),
        },
    );
    assert_eq!(
        used_hypotheses(&term),
        UsedSet::Named(["choice".into(), "object".into()].into())
    );
    let open = ExplicitTerm::new(
        term.context,
        TermKind::Lam {
            var_name: None,
            body: Box::new(TermKind::Hyp(Var::Index(1))),
        },
    );
    assert_eq!(used_hypotheses(&open), UsedSet::All);
}
