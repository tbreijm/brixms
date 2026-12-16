//! Independent restricted chase for tiny, positive, well-typed TGDs.
//!
//! The fixtures supply complete heads and instances with unique row keys. The
//! model is schema-less: an arrow field is an ordinary constant of sort
//! `Key(target)`, so arrow-bearing schemas (the Studio catalogue) chase as is.
//! Identical rows are set-unioned; divergent same-key heads are outside this model, as are admission, EGDs, denials, and pin
//! authentication. This oracle uses Cartesian matching and re-enumerates
//! every active trigger after each event.

use crate::{
    json::J,
    matcher::{self, Inst},
    model::{
        cmp_match, cmp_rowkey, doc_digest, enc_pattern, enc_sort, enc_value, hex, Digest32, Map,
        Match, Mode, Null, Pattern, Query, Require, RowKey, Sort, SymRow, Term, Value,
    },
};

#[derive(Clone, Debug)]
pub struct Rule {
    pub id: Digest32,
    pub body: Pattern,
    pub head: Pattern,
    pub existentials: Map<Sort>,
}

impl Rule {
    pub fn new(body: Pattern, head: Pattern, existentials: Map<Sort>) -> Self {
        let id = doc_digest(
            "brix.world.constraint@1",
            &J::obj(vec![
                ("kind", J::s("tgd")),
                (
                    "body",
                    J::obj(vec![
                        ("body", enc_pattern(&body)),
                        ("head", enc_pattern(&head)),
                        (
                            "exists",
                            J::Obj(
                                existentials
                                    .iter()
                                    .map(|(name, sort)| (name.clone(), enc_sort(sort)))
                                    .collect(),
                            ),
                        ),
                    ]),
                ),
            ]),
        );
        Self {
            id,
            body,
            head,
            existentials,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Birth {
    pub null: Null,
    pub rule: Digest32,
    pub slot: String,
    pub frontier: Map<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fire {
    pub rule: Digest32,
    pub trigger: Match,
    pub rows: Vec<SymRow>,
    pub births: Vec<Birth>,
}

#[derive(Clone, Debug)]
pub struct Trace {
    pub target: Inst,
    pub events: Vec<Fire>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontier {
    pub next_rule: Digest32,
    pub next_trigger: Match,
}

#[derive(Clone, Debug)]
pub enum Run {
    Saturated(Trace),
    Unfinished {
        checkpoint: Inst,
        events: Vec<Fire>,
        frontier: Frontier,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    Truncated { at: usize },
    WrongNextEvent { at: usize },
}

fn matches(inst: &Inst, pattern: &Pattern, seed: Map<Value>) -> Vec<Match> {
    let query = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed,
    };
    matcher::all_matches(inst, pattern, &query).expect("well-typed positive fixture")
}

fn head_seed(rule: &Rule, trigger: &Match) -> Map<Value> {
    trigger
        .bindings
        .iter()
        .filter(|(name, _)| {
            rule.head.vars.contains_key(*name) && !rule.existentials.contains_key(*name)
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

fn birth(rule: Digest32, slot: &str, frontier: &Map<Value>) -> Digest32 {
    doc_digest(
        "brix.world.chase-null@1",
        &J::obj(vec![
            (
                "frontier",
                J::Obj(
                    frontier
                        .iter()
                        .map(|(name, value)| (name.clone(), enc_value(value)))
                        .collect(),
                ),
            ),
            ("rule", J::Str(hex(&rule))),
            ("slot", J::s(slot)),
        ]),
    )
}

/// Construct the payload of a selected witness without asserting its priority.
pub fn fire(rule: &Rule, trigger: Match) -> Fire {
    let frontier = head_seed(rule, &trigger);
    let mut env = frontier.clone();
    let mut births = Vec::new();
    for (slot, sort) in &rule.existentials {
        let null = Null {
            sort: sort.clone(),
            birth: birth(rule.id, slot, &frontier),
        };
        env.insert(slot.clone(), Value::Null(null.clone()));
        births.push(Birth {
            null,
            rule: rule.id,
            slot: slot.clone(),
            frontier: frontier.clone(),
        });
    }
    let value = |term: &Term| match term {
        Term::Var(v) => env[v].clone(),
        Term::Const(c) => Value::Const(c.clone()),
    };
    let mut rows: Vec<_> = rule
        .head
        .rows
        .values()
        .map(|atom| SymRow {
            id: RowKey {
                relation: atom.relation.clone(),
                key: value(&atom.key),
            },
            fields: atom
                .fields
                .iter()
                .map(|(name, term)| (name.clone(), value(term)))
                .collect(),
        })
        .collect();
    rows.sort_by(|a, b| cmp_rowkey(&a.id, &b.id));
    Fire {
        rule: rule.id,
        trigger,
        rows,
        births,
    }
}

fn next<'a>(inst: &Inst, rules: &'a [Rule]) -> Option<(&'a Rule, Match)> {
    let mut active = Vec::new();
    for rule in rules {
        for trigger in matches(inst, &rule.body, Map::new()) {
            if matches(inst, &rule.head, head_seed(rule, &trigger)).is_empty() {
                active.push((rule, trigger));
            }
        }
    }
    active
        .into_iter()
        .min_by(|(left_rule, left_trigger), (right_rule, right_trigger)| {
            (!left_rule.existentials.is_empty(), left_rule.id)
                .cmp(&(!right_rule.existentials.is_empty(), right_rule.id))
                .then_with(|| cmp_match(left_trigger, right_trigger))
        })
}

pub fn is_saturated(inst: &Inst, rules: &[Rule]) -> bool {
    next(inst, rules).is_none()
}

fn add_head(target: &mut Inst, head: &[SymRow]) {
    for row in head {
        match target.rows.iter().find(|old| old.id == row.id) {
            Some(old) => assert_eq!(old, row, "divergent same-key rows are outside the oracle"),
            None => target.rows.push(row.clone()),
        }
    }
}

/// Count active firings only. Full Cartesian scans are not metered; the
/// allowance does not attempt to model production's work or memory limits.
pub fn chase(initial: &Inst, rules: &[Rule], firing_budget: usize) -> Run {
    run(initial, rules, None, firing_budget).expect("no claimed log")
}

/// Independently replay the order, payloads, and terminal saturation claim.
pub fn verify_log(initial: &Inst, rules: &[Rule], claimed: &[Fire]) -> Result<Trace, ReplayError> {
    match verify_log_bounded(initial, rules, claimed, usize::MAX)? {
        Run::Saturated(trace) => Ok(trace),
        Run::Unfinished { .. } => unreachable!("a finite log cannot exhaust this allowance"),
    }
}

/// Replay with the same firing allowance as [`chase`].
pub fn verify_log_bounded(
    initial: &Inst,
    rules: &[Rule],
    claimed: &[Fire],
    firing_budget: usize,
) -> Result<Run, ReplayError> {
    run(initial, rules, Some(claimed), firing_budget)
}

fn run(
    initial: &Inst,
    rules: &[Rule],
    claim: Option<&[Fire]>,
    firing_budget: usize,
) -> Result<Run, ReplayError> {
    let mut target = initial.clone();
    let mut events = Vec::new();
    while let Some((rule, trigger)) = next(&target, rules) {
        let at = events.len();
        if at == firing_budget {
            return Ok(Run::Unfinished {
                checkpoint: target,
                events,
                frontier: Frontier {
                    next_rule: rule.id,
                    next_trigger: trigger,
                },
            });
        }
        let event = fire(rule, trigger);
        if let Some(claimed) = claim {
            match claimed.get(at) {
                None => return Err(ReplayError::Truncated { at }),
                Some(candidate) if candidate != &event => {
                    return Err(ReplayError::WrongNextEvent { at });
                }
                Some(_) => (),
            }
        }
        add_head(&mut target, &event.rows);
        events.push(event);
    }
    if claim.is_some_and(|claimed| claimed.len() > events.len()) {
        return Err(ReplayError::WrongNextEvent { at: events.len() });
    }
    Ok(Run::Saturated(Trace { target, events }))
}
