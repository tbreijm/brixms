//! Planning a sequence of pinned-template operations under the full-ground
//! Plan ABI (F3 "Plot and finish", AR-14) and the ForEach reorder rule (C-3).
//!
//! * A template's `Fresh` key hashes the *actual* parent pin of the
//!   instantiation (`brix.world.template-fresh-key@1`). An operation whose
//!   expansion exists only after an earlier operation's effect would need the
//!   pin of a publication that has not happened, so it is never instantiated:
//!   the plot returns [`TemplateObligation::FutureParent`] and invents
//!   nothing. A separately published prerequisite is followed by a fresh plot
//!   at the actual child pin.
//! * A ForEach expansion is an ordered list. It is returned in canonical
//!   order unless the *whole* sequence qualifies
//!   ([`qualify_sequence`]) for the requested order.
//!
//! Reference semantics: CQL's explicit key-generation functions
//! (`~/Projects/brixms-refimpl/cql`) make a generated key a function of its
//! inputs only; a "future" input is therefore not available to a ground plan.

use super::super::transition_contract::{
    doc_digest, template_fresh_key, Engine, FreshKeyPreimage, KeyExpr, Match, MatchResult, Matches,
    Meter, Pin, Query, Ref, Require, Rule2, Run, Scoped, Selection, Stop, Template, WireDoc, D,
};
use super::super::transition_preview::Rows;
use super::dpo::{apply_rule2, DpoRefusal};
use super::independence::{qualify_sequence, SequenceVerdict};
use super::match_search::{find, Instance};
use super::template::{instantiate_detailed, CheckedTemplate};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// How the schedule wants an operation's ForEach expansion ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpansionOrder {
    /// The matcher's canonical order.
    Canonical,
    /// Ascending rule digest (what a step-id schedule would produce).
    ByRuleDigest,
}

#[derive(Clone, Debug)]
pub struct TemplateOp {
    pub template: CheckedTemplate,
    pub query: Query,
    pub selection: Selection,
    pub order: ExpansionOrder,
}

/// A named residual of a plot that cannot be a full ground plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TemplateObligation {
    /// The expansion needs an unallocated pin in a Fresh key.
    FutureParent {
        template: Ref,
        #[serde(with = "digest_vec")]
        prerequisite_steps: Vec<D>,
        slot: String,
    },
}

mod digest_vec {
    use super::D;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(v: &[D], s: S) -> Result<S::Ok, S::Error> {
        v.iter().map(D::to_hex).collect::<Vec<_>>().serialize(s)
    }
    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Vec<D>, De::Error> {
        Vec::<String>::deserialize(de)?
            .iter()
            .map(|t| {
                crate::world::transition_contract::parse_digest_hex(t)
                    .map_err(serde::de::Error::custom)
            })
            .collect()
    }
}

/// One generated key together with the actual pin it hashed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreshUse {
    pub op: usize,
    pub slot: String,
    pub relation: String,
    pub key: String,
    pub base: Pin,
}

/// A fully ground plan for a template sequence, bound to its actual parent.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplatePlan {
    pub base: Pin,
    /// Concrete rules in publication order.
    pub rules: Vec<Rule2>,
    pub fresh: Vec<FreshUse>,
    /// Per operation: the order actually used and the whole-sequence verdict
    /// when a reorder was requested.
    pub orders: Vec<(usize, Vec<usize>, Option<SequenceVerdict>)>,
}

#[derive(Debug)]
pub enum TemplatePlot {
    Ready(TemplatePlan),
    Blocked(Vec<TemplateObligation>),
    Unfinished(Stop),
}

fn matches_of(
    rows: &Rows,
    op: &TemplateOp,
    m: &mut Meter,
) -> Result<Run<(Vec<Match>, MatchResult)>, DpoRefusal> {
    let cat = op.template.catalogue();
    let inst = Instance::from_rows(cat, rows).map_err(DpoRefusal::Input)?;
    let found = find(&inst, op.template.left(), &op.query, Engine::Indexed, m)
        .map_err(DpoRefusal::Input)?;
    match &found.result {
        Run::Unfinished(s) => Ok(Run::Unfinished(s.clone())),
        Run::Finished(Matches::Exhaustive(v)) => Ok(Run::Finished((v.clone(), found))),
        Run::Finished(Matches::Witness(w)) => Ok(Run::Finished((vec![w.clone()], found))),
        Run::Finished(_) => Ok(Run::Finished((Vec::new(), found))),
    }
}

/// Membership of the *complete* match set (independent of the operation's
/// own selection), used to detect an expansion that only exists later.
fn full_matches(
    rows: &Rows,
    op: &TemplateOp,
    m: &mut Meter,
) -> Result<Run<Vec<Match>>, DpoRefusal> {
    let cat = op.template.catalogue();
    let inst = Instance::from_rows(cat, rows).map_err(DpoRefusal::Input)?;
    let q = Query {
        mode: op.query.mode,
        require: Require::All,
        seed: op.query.seed.clone(),
    };
    let found =
        find(&inst, op.template.left(), &q, Engine::Indexed, m).map_err(DpoRefusal::Input)?;
    Ok(match found.result {
        Run::Unfinished(s) => Run::Unfinished(s),
        Run::Finished(Matches::Exhaustive(v)) => Run::Finished(v),
        Run::Finished(_) => Run::Finished(Vec::new()),
    })
}

fn fresh_slots(t: &Template) -> Vec<(String, String)> {
    t.add
        .values()
        .filter_map(|r| match &r.key {
            KeyExpr::Fresh { slot } => Some((slot.clone(), r.relation.clone())),
            _ => None,
        })
        .collect()
}

macro_rules! done {
    ($run:expr) => {
        match $run {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(TemplatePlot::Unfinished(s)),
        }
    };
}

/// Plot `ops` over the actual parent `rows` at `at`. Every Fresh key in a
/// Ready plan hashes `at.at.pin`, the actual parent, and no other pin.
pub fn plot_templates(
    at: &Scoped,
    rows: &Rows,
    ops: &[TemplateOp],
    m: &mut Meter,
) -> Result<TemplatePlot, DpoRefusal> {
    let base = at.at.pin;
    let mut simulated = rows.clone();
    let mut rules: Vec<Rule2> = Vec::new();
    let mut fresh: Vec<FreshUse> = Vec::new();
    let mut orders = Vec::new();
    let mut blocked: Vec<TemplateObligation> = Vec::new();
    let mut prereq: Vec<D> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let slots = fresh_slots(op.template.template());
        // Is the whole expansion derivable from the actual parent? It is not
        // when the simulated state (after the earlier operations) matches
        // something the actual parent does not.
        let actual = done!(full_matches(rows, op, m)?);
        let sim = done!(full_matches(&simulated, op, m)?);
        let actual_set: BTreeSet<&Match> = actual.iter().collect();
        let gated = sim.iter().any(|x| !actual_set.contains(x));
        if gated && !slots.is_empty() {
            for (slot, _) in &slots {
                blocked.push(TemplateObligation::FutureParent {
                    template: Ref {
                        format: Template::FORMAT.into(),
                        digest: op.template.digest(),
                    },
                    prerequisite_steps: prereq.clone(),
                    slot: slot.clone(),
                });
            }
            continue;
        }
        // Gated without a Fresh slot: the ground rule does not need the pin,
        // so derive it on the simulated rows. Otherwise derive on the actual
        // parent rows (the pin is the actual one).
        let from = if gated { &simulated } else { rows };
        let (_, found) = done!(matches_of(from, op, m)?);
        let expansion = done!(instantiate_detailed(
            at,
            from,
            &op.template,
            &op.query,
            &op.selection,
            &found,
            m
        )?);
        // Reorder only when the whole sequence qualifies (C-3).
        let identity: Vec<usize> = (0..expansion.len()).collect();
        let mut used = identity.clone();
        let mut verdict = None;
        if op.order == ExpansionOrder::ByRuleDigest && expansion.len() > 1 {
            let mut keyed: Vec<(D, usize)> = expansion
                .iter()
                .enumerate()
                .map(|(k, r)| doc_digest(r).map(|d| (d, k)))
                .collect::<Result<_, _>>()
                .map_err(DpoRefusal::Input)?;
            keyed.sort();
            let candidate: Vec<usize> = keyed.into_iter().map(|(_, k)| k).collect();
            if candidate != identity {
                let proof = qualify_sequence(
                    op.template.catalogue().schema(),
                    &simulated,
                    &expansion,
                    &candidate,
                    &[],
                    Some(m),
                )
                .map_err(|_| DpoRefusal::Interrupted)?;
                if proof.reorder_permitted() {
                    used = candidate;
                }
                verdict = Some(proof.verdict);
            }
        }
        orders.push((i, used.clone(), verdict));
        for &k in &used {
            let rule = expansion[k].clone();
            let left_ids: BTreeSet<_> = rule.left.iter().map(|r| &r.id).collect();
            for row in &rule.right {
                if left_ids.contains(&row.id) {
                    continue;
                }
                if let Some((slot, _)) = slots.iter().find(|(_, rel)| *rel == row.id.relation) {
                    fresh.push(FreshUse {
                        op: i,
                        slot: slot.clone(),
                        relation: row.id.relation.clone(),
                        key: row.id.key.clone(),
                        base,
                    });
                }
            }
            simulated = apply_rule2(op.template.catalogue().schema(), &simulated, &rule)?;
            prereq.push(doc_digest(&rule).map_err(DpoRefusal::Input)?);
            rules.push(rule);
        }
    }
    if !blocked.is_empty() {
        return Ok(TemplatePlot::Blocked(blocked));
    }
    Ok(TemplatePlot::Ready(TemplatePlan {
        base,
        rules,
        fresh,
        orders,
    }))
}

/// Re-derive the plan at the expected parent and require equality. A plan
/// made for another parent pin (hence other Fresh keys) is refused.
pub fn verify_template_plan(
    at: &Scoped,
    rows: &Rows,
    ops: &[TemplateOp],
    plan: &TemplatePlan,
    m: &mut Meter,
) -> Result<Run<()>, DpoRefusal> {
    if plan.base != at.at.pin {
        return Err(DpoRefusal::MatchInvalid(
            "template plan is bound to another parent pin".into(),
        ));
    }
    match plot_templates(at, rows, ops, m)? {
        TemplatePlot::Ready(p) if &p == plan => Ok(Run::Finished(())),
        TemplatePlot::Unfinished(s) => Ok(Run::Unfinished(s)),
        _ => Err(DpoRefusal::MatchInvalid(
            "template plan differs from the independently derived plan".into(),
        )),
    }
}

/// The key a Fresh slot gets for `binding` at the actual parent `base`.
pub fn expected_fresh_key(
    base: Pin,
    binding: &Match,
    relation: &str,
    slot: &str,
    template: D,
) -> Result<String, super::super::transition_contract::InputError> {
    template_fresh_key(&FreshKeyPreimage {
        base,
        binding: binding.clone(),
        relation: relation.into(),
        slot: slot.into(),
        template,
    })
}
