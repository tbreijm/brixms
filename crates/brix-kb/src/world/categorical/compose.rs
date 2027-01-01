//! Composition of concrete [`Rule2`] sequences into one checked unit.
//!
//! A sequence is applied step by step through [`apply_rule2`] (exact match,
//! freshness, complement, gluing, types, equations). After every step the
//! schema's gates and the caller's [`Guard`]s run on the step (`before`,
//! `after`) **and** on the cumulative result (`base`, `after`), so a limit
//! that every pair satisfies but the whole sequence breaks is refused at the
//! step that breaks it (contract C-3: pairwise success does not establish
//! joint success). The trace is the step-indexed [`AtStep`] list; the net
//! effect is derived from the base and the final rows only.

use std::collections::BTreeSet;

use brix_canon::{CanonWriter, Domain};

use super::super::transition_contract::{AtStep, Id, Lease, Limit, Meter, Rule2, D};
use super::super::transition_preview::{check_gates, PreviewError, Rows, Schema, Violation};
use super::delta::row_bytes;
use super::dpo::{apply_rule2, deleted_ids, write_ids, DpoRefusal};

type GuardFn = dyn Fn(&Rows, &Rows) -> Result<(), BTreeSet<Id>>;

/// A caller-supplied integrity or policy obligation on a `(before, after)`
/// pair of row sets. It runs on each step and on each cumulative prefix, so
/// the final call sees `(base, joint result)`. `Err` names the offending rows.
/// The verifier must be given equivalent guards: a guard is evaluated, never
/// trusted from retained data.
pub struct Guard {
    name: String,
    check: Box<GuardFn>,
}

impl Guard {
    pub fn new(
        name: impl Into<String>,
        check: impl Fn(&Rows, &Rows) -> Result<(), BTreeSet<Id>> + 'static,
    ) -> Guard {
        Guard {
            name: name.into(),
            check: Box::new(check),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn run(&self, before: &Rows, after: &Rows) -> Result<(), BTreeSet<Id>> {
        (self.check)(before, after)
    }
}

const ROWS_DIGEST_TAG: &str = "brix.world.compose.rows@1";

/// Canonical digest of a row set (the `before`/`after` of an [`AtStep`]).
pub fn rows_digest(rows: &Rows) -> D {
    let mut w = CanonWriter::new();
    w.write_tag(ROWS_DIGEST_TAG);
    w.write_uint(rows.len() as u64);
    for (id, fields) in rows {
        w.write_str(&id.relation);
        w.write_str(&id.key);
        w.write_uint(fields.len() as u64);
        for (f, v) in fields {
            w.write_str(f);
            w.write_str(v);
        }
    }
    w.digest(Domain::Value)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailStage {
    /// The step did not apply as a checked concrete application.
    Apply,
    /// A schema gate refused (or could not decide) the step.
    Gate,
    /// A [`Guard`] refused the step.
    Guard,
    /// A gate or guard refused the cumulative result of the prefix.
    Net,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeqFailure {
    pub step: u32,
    pub stage: FailStage,
    /// Short detail: `gate`, `guard:<name>` or the refusal class.
    pub reason: String,
    pub rows: BTreeSet<Id>,
    pub refusal: Option<DpoRefusal>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetEffect {
    pub added: BTreeSet<Id>,
    pub deleted: BTreeSet<Id>,
    pub updated: BTreeSet<Id>,
}

impl NetEffect {
    pub fn between(base: &Rows, result: &Rows) -> NetEffect {
        let mut n = NetEffect::default();
        for (id, f) in result {
            match base.get(id) {
                None => {
                    n.added.insert(id.clone());
                }
                Some(old) if old != f => {
                    n.updated.insert(id.clone());
                }
                _ => {}
            }
        }
        n.deleted = base
            .keys()
            .filter(|id| !result.contains_key(*id))
            .cloned()
            .collect();
        n
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposedUnit {
    pub steps: Vec<Rule2>,
    pub base: D,
    /// `trace[i]` is the digest pair around step `i`.
    pub trace: Vec<AtStep>,
    /// The intermediate instance after each step (`intermediates[i]` follows step `i`).
    pub intermediates: Vec<Rows>,
    pub net: NetEffect,
    pub result: Rows,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Composition {
    Composed(ComposedUnit),
    Failed {
        /// Steps that fully passed before the failure.
        trace: Vec<AtStep>,
        failure: SeqFailure,
    },
}

/// Applies rules, charging the run meter the same way for every application
/// (live-row reservations stay held until the operation ends).
pub(super) struct Applier<'m> {
    meter: Option<&'m mut Meter>,
    leases: Vec<Lease>,
}

impl<'m> Applier<'m> {
    pub(super) fn new(meter: Option<&'m mut Meter>) -> Self {
        Applier {
            meter,
            leases: Vec::new(),
        }
    }

    fn charge_work(&mut self, work: u64) -> Result<(), Limit> {
        if let Some(meter) = self.meter.as_deref_mut() {
            meter.charge(Limit::Work, work)?;
        }
        Ok(())
    }

    fn charge_snapshot(&mut self, rows: &Rows) -> Result<(), Limit> {
        if let Some(meter) = self.meter.as_deref_mut() {
            meter.charge(Limit::Bytes, ROWS_DIGEST_TAG.len() as u64 + 2)?;
            for (id, fields) in rows {
                meter.charge(Limit::Bytes, row_bytes(id, Some(fields)))?;
            }
        }
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        schema: &Schema,
        base: &Rows,
        rule: &Rule2,
    ) -> Result<Result<Rows, DpoRefusal>, Limit> {
        if let Some(m) = self.meter.as_deref_mut() {
            m.charge(Limit::Work, 1)?;
            for (id, fields) in base.iter().chain(
                rule.left
                    .iter()
                    .chain(&rule.interface)
                    .chain(&rule.right)
                    .map(|row| (&row.id, &row.fields)),
            ) {
                m.charge(Limit::Work, 1 + fields.len() as u64)?;
                m.charge(Limit::Bytes, row_bytes(id, Some(fields)))?;
            }
            let deleted = deleted_ids(rule);
            let added: BTreeSet<_> = rule.right.iter().map(|r| r.id.clone()).collect();
            let remaining = base.keys().filter(|id| !deleted.contains(*id)).count();
            let new = added
                .iter()
                .filter(|id| !base.contains_key(*id) || deleted.contains(*id))
                .count();
            self.leases
                .push(m.reserve(Limit::Rows, remaining.saturating_add(new) as u64)?);
        }
        Ok(apply_rule2(schema, base, rule))
    }
}

fn gate_rows(err: &PreviewError, rule: &Rule2) -> BTreeSet<Id> {
    if let PreviewError::Blocked(v) = err {
        if let Violation::GateDenied { row: Some(id), .. } = v.as_ref() {
            return BTreeSet::from([id.clone()]);
        }
    }
    write_ids(rule)
}

/// Compose `rules` in the given order at `rows`. Never reorders.
pub fn compose_sequence(
    schema: &Schema,
    rows: &Rows,
    rules: &[Rule2],
    guards: &[Guard],
    meter: Option<&mut Meter>,
) -> Result<Composition, Limit> {
    compose_with(&mut Applier::new(meter), schema, rows, rules, guards)
}

pub(super) fn compose_with(
    ap: &mut Applier<'_>,
    schema: &Schema,
    rows: &Rows,
    rules: &[Rule2],
    guards: &[Guard],
) -> Result<Composition, Limit> {
    ap.charge_work(1 + rows.len() as u64)?;
    ap.charge_snapshot(rows)?;
    let mut cur = rows.clone();
    let mut trace = Vec::new();
    let mut intermediates = Vec::new();
    let base = rows_digest(rows);
    let mut before_digest = base;
    for (i, rule) in rules.iter().enumerate() {
        let step = i as u32;
        let fail = |trace: Vec<AtStep>, stage, reason: String, rows, refusal| Composition::Failed {
            trace,
            failure: SeqFailure {
                step,
                stage,
                reason,
                rows,
                refusal,
            },
        };
        let next = match ap.apply(schema, &cur, rule)? {
            Ok(n) => n,
            Err(e) => {
                let reason = format!("{e:?}")
                    .split(['(', ' ', '{'])
                    .next()
                    .unwrap_or("refused")
                    .to_string();
                let rows = e.rows();
                return Ok(fail(trace, FailStage::Apply, reason, rows, Some(e)));
            }
        };
        ap.charge_work(1 + next.len() as u64 + schema.gates.len() as u64)?;
        if let Err(e) = check_gates(schema, &cur, &next) {
            let r = gate_rows(&e, rule);
            return Ok(fail(trace, FailStage::Gate, "gate".into(), r, None));
        }
        for g in guards {
            ap.charge_work(1)?;
            if let Err(r) = g.run(&cur, &next) {
                return Ok(fail(
                    trace,
                    FailStage::Guard,
                    format!("guard:{}", g.name()),
                    r,
                    None,
                ));
            }
        }
        // Whole-sequence obligations: the cumulative result of the prefix.
        if i > 0 {
            ap.charge_work(1 + rows.len() as u64 + schema.gates.len() as u64)?;
            if let Err(e) = check_gates(schema, rows, &next) {
                let r = gate_rows(&e, rule);
                return Ok(fail(trace, FailStage::Net, "gate".into(), r, None));
            }
        }
        for g in guards {
            ap.charge_work(1)?;
            if let Err(r) = g.run(rows, &next) {
                return Ok(fail(
                    trace,
                    FailStage::Net,
                    format!("guard:{}", g.name()),
                    r,
                    None,
                ));
            }
        }
        ap.charge_snapshot(&next)?;
        let after_digest = rows_digest(&next);
        trace.push(AtStep {
            step,
            before: before_digest,
            after: after_digest,
        });
        before_digest = after_digest;
        intermediates.push(next.clone());
        cur = next;
    }
    Ok(Composition::Composed(ComposedUnit {
        steps: rules.to_vec(),
        base,
        trace,
        intermediates,
        net: NetEffect::between(rows, &cur),
        result: cur,
    }))
}

/// Why a retained composition did not replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    BaseMismatch,
    Mismatch,
    Limit(Limit),
}

/// Re-derive a composition from the retained base rows and steps and compare
/// it with the claimed one. The claim is never trusted.
pub fn verify_composition(
    schema: &Schema,
    rows: &Rows,
    claimed: &Composition,
    steps: &[Rule2],
    guards: &[Guard],
    meter: Option<&mut Meter>,
) -> Result<(), ReplayError> {
    let fresh = compose_sequence(schema, rows, steps, guards, meter).map_err(ReplayError::Limit)?;
    if &fresh == claimed {
        Ok(())
    } else {
        Err(ReplayError::Mismatch)
    }
}
