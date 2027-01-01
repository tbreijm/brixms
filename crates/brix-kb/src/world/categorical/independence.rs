//! Independence of two concrete rules (contract C-3, F1 `independent`).
//!
//! A pair is independent only if **both concrete orders** are checked
//! sequences (every step applies, passes the schema gates and the supplied
//! guards, and so does the joint prefix result) and reach byte-identical
//! rows. `Parallel` adds a conservative footprint filter (overlap is a
//! conflict) on top of that mandatory two-order execution; disjoint footprints
//! alone never confirm. On any conflict the original order stays
//! the only order: [`IndependenceProof::swap_permitted`] is false.
//!
//! A proof keeps the verdict, both orders' step traces.
//! [`verify_independence_proof`] re-derives all of it from the retained base
//! rows and rules; the claimed verdict is compared, never believed.

use std::collections::BTreeSet;

use super::super::transition_contract::{
    AtStep, FailureKind, Id, Indep, InputError, Limit, Meter, OrderMode, Pin, Refusal, Rule2, Run,
    D,
};
use super::super::transition_preview::{Rows, Schema};
use super::compose::{
    compose_with, rows_digest, Applier, Composition, FailStage, Guard, SeqFailure,
};
use super::dpo::{deleted_ids, read_ids, write_ids, DpoRefusal};
use super::match_search::PinnedStore;
use super::pattern::stop;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndependenceProof {
    pub mode: OrderMode,
    /// Digest of the base rows judged.
    pub base: D,
    /// The original order, always retained.
    pub original: [Rule2; 2],
    pub verdict: Indep,
    /// Traces of the steps that fully passed in order `a;b` and `b;a`.
    pub order_ab: Vec<AtStep>,
    pub order_ba: Vec<AtStep>,
}

impl IndependenceProof {
    /// The swapped order may be used only on a confirmed verdict; otherwise
    /// the original order is the only order.
    pub fn swap_permitted(&self) -> bool {
        self.verdict == Indep::Confirmed
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofError {
    BaseMismatch,
    /// The re-derived proof differs from the claimed one.
    Mismatch,
    Input(InputError),
    Limit(Limit),
}

fn conflict(reason: impl Into<String>, rows: BTreeSet<Id>) -> Indep {
    Indep::Conflict {
        reason: reason.into(),
        rows,
    }
}

fn swap_reason(
    err: &DpoRefusal,
    freed_by_other: &BTreeSet<Id>,
    default: &'static str,
) -> &'static str {
    match err {
        DpoRefusal::KeyOccupied(id) if freed_by_other.contains(id) => "freed_key_reuse",
        _ => default,
    }
}

/// Map a sequence failure to the conflict vocabulary. `names` are the
/// per-step reasons for `Apply`/`Gate` failures at steps 0 and 1.
fn failure_conflict(
    f: &SeqFailure,
    order: &str,
    apply: [&'static str; 2],
    gate: [&'static str; 2],
    freed_by_other: &BTreeSet<Id>,
    extra_rows: &BTreeSet<Id>,
) -> Indep {
    let at = f.step.min(1) as usize;
    match f.stage {
        FailStage::Apply => {
            let refusal = f.refusal.as_ref().expect("apply failures carry a refusal");
            let mut rows = f.rows.clone();
            if f.step == 0 {
                rows.extend(extra_rows.iter().cloned());
            }
            conflict(swap_reason(refusal, freed_by_other, apply[at]), rows)
        }
        FailStage::Gate => conflict(gate[at], f.rows.clone()),
        FailStage::Guard => conflict(
            format!("{order}_{}", f.reason.replace("guard:", "guard_failed:")),
            f.rows.clone(),
        ),
        FailStage::Net => conflict(format!("{order}_net_failed:{}", f.reason), f.rows.clone()),
    }
}

struct Outcome {
    verdict: Indep,
    ab: Vec<AtStep>,
    ba: Vec<AtStep>,
}

#[allow(clippy::too_many_arguments)]
fn classify(
    ap: &mut Applier<'_>,
    schema: &Schema,
    rows: &Rows,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    guards: &[Guard],
) -> Result<Outcome, Limit> {
    let freed_a = deleted_ids(a);
    let freed_b = deleted_ids(b);
    let none = BTreeSet::new();
    let ab = match compose_with(ap, schema, rows, &[a.clone(), b.clone()], guards)? {
        Composition::Composed(u) => u,
        Composition::Failed { trace, failure } => {
            let verdict = failure_conflict(
                &failure,
                "ab",
                ["first_not_applicable", "second_not_applicable_after_first"],
                ["first_gate_failed", "second_gate_failed_after_first"],
                &freed_a,
                &none,
            );
            return Ok(Outcome {
                verdict,
                ab: trace,
                ba: Vec::new(),
            });
        }
    };
    let ba = match compose_with(ap, schema, rows, &[b.clone(), a.clone()], guards)? {
        Composition::Composed(u) => u,
        Composition::Failed { trace, failure } => {
            // `b` alone failing at the base: its swap needs `a` first.
            let verdict = if failure.step == 0 {
                failure_conflict(
                    &failure,
                    "ba",
                    ["swap_not_applicable", "swap_not_applicable"],
                    ["swap_first_gate_failed", "swap_second_gate_failed"],
                    &freed_a,
                    &freed_a,
                )
            } else {
                failure_conflict(
                    &failure,
                    "ba",
                    ["swap_not_applicable", "swap_not_applicable"],
                    ["swap_first_gate_failed", "swap_second_gate_failed"],
                    &freed_b,
                    &none,
                )
            };
            return Ok(Outcome {
                verdict,
                ab: ab.trace,
                ba: trace,
            });
        }
    };
    let finish = |verdict| Outcome {
        verdict,
        ab: ab.trace.clone(),
        ba: ba.trace.clone(),
    };
    if ab.result != ba.result {
        let ids: BTreeSet<Id> = ab
            .result
            .keys()
            .chain(ba.result.keys())
            .filter(|i| ab.result.get(*i) != ba.result.get(*i))
            .cloned()
            .collect();
        return Ok(finish(conflict("order_dependent", ids)));
    }
    if mode == OrderMode::Parallel {
        let (wa, wb) = (write_ids(a), write_ids(b));
        let (ra, rb) = (read_ids(a), read_ids(b));
        let mut overlap: BTreeSet<Id> = BTreeSet::new();
        overlap.extend(wa.intersection(&wb).cloned());
        overlap.extend(wa.intersection(&rb).cloned());
        overlap.extend(wb.intersection(&ra).cloned());
        if !overlap.is_empty() {
            return Ok(finish(conflict("write_overlap", overlap)));
        }
    }
    Ok(finish(Indep::Confirmed))
}

/// Pure independence on ground rows: both concrete orders executed and
/// checked, plus the conservative footprint filter for `Parallel`. No guards.
///
/// The final row-equality comparison in `classify` is a defensive backstop:
/// for concrete ground rules, two orders that both apply commute (freed-key
/// reuse already fails as `KeyOccupied` in the other order), so no public
/// input reaches it today. Keep it; it guards future rule forms.
pub fn independent_rows(
    schema: &Schema,
    rows: &Rows,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
) -> Indep {
    independent_rows_metered(schema, rows, a, b, mode, None)
        .expect("unmetered independence cannot exhaust a limit")
}

fn independent_rows_metered(
    schema: &Schema,
    rows: &Rows,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    meter: Option<&mut Meter>,
) -> Result<Indep, Limit> {
    let mut ap = Applier::new(meter);
    classify(&mut ap, schema, rows, a, b, mode, &[]).map(|o| o.verdict)
}

/// Strict classifier with a retained, replayable proof. `Parallel` is
/// `Confirmed` only after both concrete orders were executed and agreed.
#[allow(clippy::too_many_arguments)]
pub fn prove_independence(
    schema: &Schema,
    rows: &Rows,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    guards: &[Guard],
    meter: Option<&mut Meter>,
) -> Result<IndependenceProof, ProofError> {
    let mut ap = Applier::new(meter);
    let o = classify(&mut ap, schema, rows, a, b, mode, guards).map_err(ProofError::Limit)?;
    Ok(IndependenceProof {
        mode,
        base: rows_digest(rows),
        original: [a.clone(), b.clone()],
        verdict: o.verdict,
        order_ab: o.ab,
        order_ba: o.ba,
    })
}

/// Fresh-verifier replay: re-derive the whole proof from the retained base
/// rows and rules and require equality with the claim.
pub fn verify_independence_proof(
    schema: &Schema,
    rows: &Rows,
    proof: &IndependenceProof,
    guards: &[Guard],
    meter: Option<&mut Meter>,
) -> Result<(), ProofError> {
    if rows_digest(rows) != proof.base {
        return Err(ProofError::BaseMismatch);
    }
    let [a, b] = &proof.original;
    let fresh = prove_independence(schema, rows, a, b, proof.mode, guards, meter)?;
    if &fresh == proof {
        Ok(())
    } else {
        Err(ProofError::Mismatch)
    }
}

/// F1 `independent`: resolve the rows at `base` through the pinned store
/// (charging `Rows`/`Work` before the scan) and classify.
pub fn independent(
    p: &PinnedStore,
    base: Pin,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    m: &mut Meter,
) -> Result<Run<Indep>, Box<Refusal>> {
    let (rows, _lease) = match p.rows_at(&base, m) {
        Err(why) => return Err(Refusal::before_apply(FailureKind::StoreError, why)),
        Ok(Err(limit)) => return Ok(Run::Unfinished(stop(limit, Vec::new()))),
        Ok(Ok(r)) => r,
    };
    // Four applications, each linear in the rows and rule sizes.
    let cost = 4
        * (1 + rows.len() as u64
            + (a.left.len() + a.right.len() + b.left.len() + b.right.len()) as u64);
    if let Err(limit) = m.charge(Limit::Work, cost) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    match independent_rows_metered(p.catalogue().schema(), &rows, a, b, mode, Some(m)) {
        Ok(result) => Ok(Run::Finished(result)),
        Err(limit) => Ok(Run::Unfinished(stop(limit, Vec::new()))),
    }
}

/// Store entry point for the strict, replayable classifier.
#[allow(clippy::too_many_arguments)]
pub fn independent_checked(
    p: &PinnedStore,
    base: Pin,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    guards: &[Guard],
    m: &mut Meter,
) -> Result<Run<IndependenceProof>, Box<Refusal>> {
    let (rows, _lease) = match p.rows_at(&base, m) {
        Err(why) => return Err(Refusal::before_apply(FailureKind::StoreError, why)),
        Ok(Err(limit)) => return Ok(Run::Unfinished(stop(limit, Vec::new()))),
        Ok(Ok(r)) => r,
    };
    let cost = 4
        * (1 + rows.len() as u64
            + (a.left.len() + a.right.len() + b.left.len() + b.right.len()) as u64);
    if let Err(limit) = m.charge(Limit::Work, cost) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    match prove_independence(p.catalogue().schema(), &rows, a, b, mode, guards, Some(m)) {
        Ok(proof) => Ok(Run::Finished(proof)),
        Err(ProofError::Limit(limit)) => Ok(Run::Unfinished(stop(limit, Vec::new()))),
        Err(why) => Err(Refusal::before_apply(
            FailureKind::Invalid,
            format!("{why:?}"),
        )),
    }
}

// ---------------------------------------------------------------------------
// Whole-sequence qualification (C-3: ForEach is an ordered list unless the
// whole sequence qualifies)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SequenceVerdict {
    /// The candidate permutation is a fully checked sequence reaching the
    /// canonical result byte for byte.
    Reorderable,
    /// The canonical order stays the only order.
    CanonicalOnly { reason: String, rows: BTreeSet<Id> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceProof {
    pub base: D,
    /// Canonical order, always retained.
    pub canonical: Vec<Rule2>,
    /// Candidate permutation of canonical indices.
    pub candidate: Vec<usize>,
    pub verdict: SequenceVerdict,
    pub canonical_trace: Vec<AtStep>,
    pub candidate_trace: Vec<AtStep>,
}

impl SequenceProof {
    pub fn reorder_permitted(&self) -> bool {
        self.verdict == SequenceVerdict::Reorderable
    }
}

fn is_permutation(order: &[usize], n: usize) -> bool {
    let mut seen = vec![false; n];
    order.len() == n
        && order
            .iter()
            .all(|&i| i < n && !std::mem::replace(&mut seen[i], true))
}

/// Qualify `candidate` (indices into `rules`) as a reordering of the
/// canonical sequence. Pairwise independence is not consulted: the canonical
/// sequence and the whole permuted sequence are each composed (all steps,
/// prefixes and net under gates and guards) and must reach identical rows.
pub fn qualify_sequence(
    schema: &Schema,
    rows: &Rows,
    rules: &[Rule2],
    candidate: &[usize],
    guards: &[Guard],
    meter: Option<&mut Meter>,
) -> Result<SequenceProof, ProofError> {
    let mut ap = Applier::new(meter);
    let base = rows_digest(rows);
    let mk = |verdict, canonical_trace, candidate_trace| SequenceProof {
        base,
        canonical: rules.to_vec(),
        candidate: candidate.to_vec(),
        verdict,
        canonical_trace,
        candidate_trace,
    };
    let only = |reason: &str, rows| SequenceVerdict::CanonicalOnly {
        reason: reason.into(),
        rows,
    };
    if !is_permutation(candidate, rules.len()) {
        return Ok(mk(
            only("not_a_permutation", BTreeSet::new()),
            Vec::new(),
            Vec::new(),
        ));
    }
    let canon =
        match compose_with(&mut ap, schema, rows, rules, guards).map_err(ProofError::Limit)? {
            Composition::Composed(u) => u,
            Composition::Failed { trace, failure } => {
                return Ok(mk(
                    only("canonical_failed", failure.rows),
                    trace,
                    Vec::new(),
                ));
            }
        };
    let permuted: Vec<Rule2> = candidate.iter().map(|&i| rules[i].clone()).collect();
    let cand =
        match compose_with(&mut ap, schema, rows, &permuted, guards).map_err(ProofError::Limit)? {
            Composition::Composed(u) => u,
            Composition::Failed { trace, failure } => {
                return Ok(mk(
                    only(
                        &format!("permuted_step_{}_failed", failure.step),
                        failure.rows,
                    ),
                    canon.trace,
                    trace,
                ));
            }
        };
    if canon.result != cand.result {
        let ids: BTreeSet<Id> = canon
            .result
            .keys()
            .chain(cand.result.keys())
            .filter(|i| canon.result.get(*i) != cand.result.get(*i))
            .cloned()
            .collect();
        return Ok(mk(only("order_dependent", ids), canon.trace, cand.trace));
    }
    Ok(mk(SequenceVerdict::Reorderable, canon.trace, cand.trace))
}

/// Fresh-verifier replay of a [`SequenceProof`].
pub fn verify_sequence_proof(
    schema: &Schema,
    rows: &Rows,
    proof: &SequenceProof,
    guards: &[Guard],
    meter: Option<&mut Meter>,
) -> Result<(), ProofError> {
    if rows_digest(rows) != proof.base {
        return Err(ProofError::BaseMismatch);
    }
    let fresh = qualify_sequence(
        schema,
        rows,
        &proof.canonical,
        &proof.candidate,
        guards,
        meter,
    )?;
    if &fresh == proof {
        Ok(())
    } else {
        Err(ProofError::Mismatch)
    }
}
