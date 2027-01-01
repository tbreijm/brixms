//! Proof checking for the closed ground gate calculus.

use brix_semantic::ContextId;

use crate::certificate::gate_certificate_id;
use crate::check::CheckerState;
use crate::gate_scalar::prove_comparison;
use crate::{
    gate_verifier, Budget, Certificate, ExplicitTerm, ObjectTerm, Prop, RejectionReason, TermKind,
    Verdict,
};

pub(crate) fn check(
    context: ContextId,
    proposition: &Prop,
    term: &ExplicitTerm,
    budget: Budget,
) -> Verdict {
    if term.context != context {
        return Verdict::ContextMismatch {
            claimed: context,
            term_context: term.context,
        };
    }
    // Both branches of a proposition are serialized into the certificate. Bound
    // their size and depth even if a proof only uses one branch of a sum.
    let mut state = CheckerState::new(Budget::new(budget.max_steps, budget.max_depth.min(128)));
    if let Err(verdict) = ground(&mut state, proposition) {
        return verdict;
    }
    match verify(&mut state, proposition, &term.kind) {
        Ok(()) => Verdict::Accepted(Certificate {
            verifier: gate_verifier(),
            certificate_id: gate_certificate_id(&context, proposition, term),
        }),
        Err(verdict) => verdict,
    }
}

fn ground(state: &mut CheckerState, proposition: &Prop) -> Result<(), Verdict> {
    state.step()?;
    state.enter_depth()?;
    let result = match proposition {
        Prop::Prod(left, right) | Prop::Sum(left, right) => {
            ground(state, left).and_then(|()| ground(state, right))
        }
        Prop::Atom(_) | Prop::Eq(ObjectTerm::Const(_), ObjectTerm::Const(_)) => Ok(()),
        Prop::Applied(_, args)
            if matches!(
                args.as_slice(),
                [ObjectTerm::Const(_), ObjectTerm::Const(_)]
            ) =>
        {
            Ok(())
        }
        _ => Err(Verdict::Malformed(
            "gate proposition must use closed ground formulas".into(),
        )),
    };
    state.leave_depth(1);
    result
}

fn verify(state: &mut CheckerState, proposition: &Prop, term: &TermKind) -> Result<(), Verdict> {
    state.step()?;
    state.enter_depth()?;
    let result = match (term, proposition) {
        (TermKind::Pair { fst, snd }, Prop::Prod(left, right)) => {
            verify(state, left, fst).and_then(|()| verify(state, right, snd))
        }
        (TermKind::Inl(inner), Prop::Sum(left, _)) => verify(state, left, inner),
        (TermKind::Inr(inner), Prop::Sum(_, right)) => verify(state, right, inner),
        (TermKind::Refl(value @ ObjectTerm::Const(_)), Prop::Eq(a, b)) if value == a && a == b => {
            Ok(())
        }
        (TermKind::PrimScalarCmp { op, lhs, rhs }, Prop::Applied(..)) => {
            match prove_comparison(*op, lhs, rhs) {
                Ok(Some(proved)) if &proved == proposition => Ok(()),
                Ok(_) => Err(Verdict::Rejected(RejectionReason::ProofGoalNotReached)),
                Err(error) => Err(Verdict::Malformed(error.to_string())),
            }
        }
        _ => Err(Verdict::Rejected(RejectionReason::ProofGoalNotReached)),
    };
    state.leave_depth(1);
    result
}
