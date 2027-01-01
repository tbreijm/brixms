//! The `brix.typing.cmp@1` verification profile (contract F5, owner D-CMP-1).
//!
//! A comparison occurrence is closed by the kernel-owned relation
//! `TypingCmpV1`, which only this profile resolves. Proofs accepted here carry
//! their own verifier and certificate domain, so a certificate minted under
//! this profile can never be confused with a legacy one, and legacy dispatch
//! ([`crate::acceptance`]) keeps rejecting the relation as unknown.
//!
//! This proves a *typing* judgement (`a <= b : Bool` is well typed). It
//! establishes no ordering theorem and no truth: truth is the separate
//! gate-profile scalar proof ([`crate::gate_verifier`]).

use brix_canon::{CanonWriter, Canonical};
use brix_semantic::{CertificateId, ContextId, VerifierId};

use crate::check::acceptance_with_gamma_in_profile;
use crate::prim_registry::{TypingProfile, TYPING_CMP_PROFILE_V1};
use crate::{Budget, ExplicitTerm, Prop, Verdict};

/// The verifier named by every certificate accepted under `brix.typing.cmp@1`.
pub fn typing_cmp_verifier() -> VerifierId {
    VerifierId::named(TYPING_CMP_PROFILE_V1)
}

fn typing_cmp_certificate_id(
    context: &ContextId,
    proposition: &Prop,
    term: &ExplicitTerm,
) -> CertificateId {
    let mut writer = CanonWriter::new();
    writer.write_bytes(b"brix.kernel.typing-cmp-certificate");
    writer.write_uint(1);
    typing_cmp_verifier().canon_write(&mut writer);
    context.canon_write(&mut writer);
    writer.write_bytes(&proposition.canon_bytes());
    writer.write_bytes(&term.canon_bytes());
    CertificateId::from_canon(&writer.finish())
}

/// Accept `term : proposition` in `context` under a typing profile.
///
/// `Legacy` is exactly [`crate::acceptance`]. `CmpV1` runs the same checker
/// with `TypingCmpV1` resolvable and issues a certificate under the
/// `brix.typing.cmp@1` verifier and certificate domain. Every other construct,
/// including `PrimScalarCmp`, behaves as in the legacy checker.
pub fn acceptance_in_profile(
    profile: TypingProfile,
    context: &ContextId,
    proposition: &Prop,
    term: &ExplicitTerm,
    budget: Budget,
) -> Verdict {
    match profile {
        TypingProfile::Legacy => crate::acceptance(context, proposition, term, budget),
        TypingProfile::CmpV1 => acceptance_with_gamma_in_profile(
            context,
            proposition,
            term,
            budget,
            Vec::new(),
            typing_cmp_verifier(),
            || typing_cmp_certificate_id(context, proposition, term),
            TypingProfile::CmpV1,
        ),
    }
}
