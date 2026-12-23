//! The ONE evidence-eligibility rule (Beta 1 r3: R06, R07, R17, O3.2).
//!
//! Every path that can attach a grade, an exact-pin receipt, a verified
//! violation or a Rechecked label to a claim asks this module, so impact,
//! projection, edge impact and direct recheck cannot disagree. Inputs:
//! whether the program/endpoint rows were authenticated against the consuming
//! store, the point the evidence is at, and the polarity and completeness of
//! the independently re-derived dependency record.
//!
//! Grade-bearing values ([`Graded`]) are only built here, from an
//! [`Rows::Authenticated`]-tagged input.

use super::super::transition_contract::{Pin, Point, Ref, D};
use super::transport::{AtGrade, Destination, EvidenceValidity, VerifiedDeps, GRADE_REPLAYED};

/// Provenance of the rows an evidence record was verified against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowAuth {
    /// Read through the consuming store's authenticated reader at an exact pin.
    Authenticated,
    /// Supplied by a caller: never published-pin evidence.
    CallerSupplied,
}

impl RowAuth {
    pub(crate) fn from_flag(authenticated: bool) -> Self {
        if authenticated {
            RowAuth::Authenticated
        } else {
            RowAuth::CallerSupplied
        }
    }
    pub(crate) fn is_authenticated(self) -> bool {
        self == RowAuth::Authenticated
    }
}

/// Reason named on every withheld evidence column.
pub(crate) const CALLER_ROWS: &str = "caller_attested";
/// Reason named when extraction was not exhaustive.
pub(crate) const DEST_INCOMPLETE: &str = "destination_dependencies_incomplete";

fn grade(at: Pin, target: D, v: &VerifiedDeps, evidence: Ref) -> AtGrade {
    AtGrade {
        at,
        target,
        issuer: v.deps().extractor.digest.to_hex(),
        grade: GRADE_REPLAYED.into(),
        evidence,
    }
}

/// Exact-pin validity of a verified source record.
pub(crate) fn source_receipt(auth: RowAuth, at: &Point) -> EvidenceValidity {
    match (auth, at) {
        (RowAuth::CallerSupplied, _) => EvidenceValidity::Unverified {
            reason: CALLER_ROWS.into(),
        },
        (_, Point::Published(p)) => EvidenceValidity::ExactPin { value: *p },
        (_, Point::Simulated { .. }) => EvidenceValidity::Unverified {
            reason: "simulated_namespace_only".into(),
        },
        (_, Point::Candidate { .. }) => EvidenceValidity::Unverified {
            reason: "candidate_namespace_only".into(),
        },
    }
}

/// A source grade needs authenticated rows, a published point, a positive
/// judgment and a complete record.
pub(crate) fn source_grade(auth: RowAuth, at: &Point, v: &VerifiedDeps) -> Option<AtGrade> {
    match at {
        Point::Published(p) if auth.is_authenticated() && !v.violated() && v.deps().complete => {
            Some(grade(*p, v.claim().target_id, v, v.reference().clone()))
        }
        _ => None,
    }
}

/// A verified source violation (never a grade).
pub(crate) fn source_violation_eligible(auth: RowAuth, at: &Point, v: &VerifiedDeps) -> bool {
    auth.is_authenticated() && v.violated() && matches!(at, Point::Published(_))
}

/// The verdict at the destination. `source` is the verified source record, if
/// any; `Rechecked` needs a comparable POSITIVE complete source with the same
/// target (O3.2).
pub(crate) fn destination(
    auth: RowAuth,
    at: &Point,
    v: &VerifiedDeps,
    evidence: &Ref,
    source: Option<&VerifiedDeps>,
) -> Destination {
    if !auth.is_authenticated() {
        return Destination::Pending {
            reason: CALLER_ROWS.into(),
        };
    }
    if matches!(at, Point::Simulated { .. }) {
        return Destination::Pending {
            reason: "simulated_namespace_only".into(),
        };
    }
    if v.violated() {
        return Destination::Violated {
            target: super::transport::target_ref(&v.claim().target_id),
            evidence: evidence.clone(),
        };
    }
    if !v.deps().complete {
        return Destination::Pending {
            reason: DEST_INCOMPLETE.into(),
        };
    }
    match at {
        Point::Candidate { .. } | Point::Simulated { .. } => Destination::Pending {
            reason: "candidate_point_issues_no_published_grade".into(),
        },
        Point::Published(q) => {
            let g = grade(*q, v.claim().target_id, v, evidence.clone());
            let comparable = source.is_some_and(|s| {
                !s.violated() && s.deps().complete && s.claim().target_id == v.claim().target_id
            });
            if comparable {
                Destination::Rechecked { grade: g }
            } else {
                Destination::Established { grade: g }
            }
        }
    }
}

/// What a direct recheck may issue for a freshly derived record.
pub(crate) enum RecheckVerdict {
    Establish,
    Violate,
    Pending(&'static str),
}

pub(crate) fn recheck(violated: bool, complete: bool) -> RecheckVerdict {
    if violated {
        RecheckVerdict::Violate
    } else if !complete {
        RecheckVerdict::Pending(DEST_INCOMPLETE)
    } else {
        RecheckVerdict::Establish
    }
}
