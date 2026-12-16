//! Independent restricted chase for tiny, positive, well-typed TGDs.
//!
//! The fixtures supply complete heads and instances with unique row keys. The
//! model is schema-less: an arrow field is an ordinary constant of sort
//! `Key(target)`, so arrow-bearing schemas (the Studio catalogue) chase as is.
//! Identical rows are set-unioned; divergent same-key heads are a witnessed
//! [`Clash`] (never a panic); admission, EGDs, denials and pin
//! authentication are outside this model. This oracle uses Cartesian matching and re-enumerates
//! every active trigger after each event.

use crate::{
    json::{OErr, J},
    matcher::{self, Inst, Work},
    model::{
        cmp_match, cmp_rowkey, dec_match, dec_symrow, dec_value, digest, doc_digest, enc_match,
        enc_pattern, enc_sort, enc_symrow, enc_value, exact, hex, map_of, string, Digest32, Map,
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

/// Why a chase cannot return a [`Run`].
#[derive(Clone, Debug)]
pub enum Halt {
    /// Two head occurrences force one row to disagree (witnessed, both sides).
    Clash(Box<Clash>),
    /// The work allowance ran out.
    Work,
    /// The rules or instance are not well typed for this oracle.
    Invalid(OErr),
}

/// A key-FD clash: one row id, two incompatible rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clash {
    pub rule: Digest32,
    pub trigger: Match,
    /// Index the firing would have had in the log.
    pub event: usize,
    pub field: String,
    pub existing: SymRow,
    pub incoming: SymRow,
    /// Log index of the event that produced `existing`; `None` is the input.
    pub existing_origin: Option<usize>,
}

fn matches(
    inst: &Inst,
    pattern: &Pattern,
    seed: Map<Value>,
    work: &mut Work,
) -> Result<Vec<Match>, Halt> {
    let query = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed,
    };
    match matcher::all_matches_work(inst, pattern, &query, work) {
        Err(e) => Err(Halt::Invalid(e)),
        Ok(None) => Err(Halt::Work),
        Ok(Some((_, true))) => Err(Halt::Invalid(OErr::new(
            "$",
            "symbolic match outcome is undecided",
        ))),
        Ok(Some((found, false))) => Ok(found),
    }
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

fn next<'a>(
    inst: &Inst,
    rules: &'a [Rule],
    work: &mut Work,
) -> Result<Option<(&'a Rule, Match)>, Halt> {
    let mut active = Vec::new();
    for rule in rules {
        for trigger in matches(inst, &rule.body, Map::new(), work)? {
            if matches(inst, &rule.head, head_seed(rule, &trigger), work)?.is_empty() {
                active.push((rule, trigger));
            }
        }
    }
    Ok(active
        .into_iter()
        .min_by(|(left_rule, left_trigger), (right_rule, right_trigger)| {
            (!left_rule.existentials.is_empty(), left_rule.id)
                .cmp(&(!right_rule.existentials.is_empty(), right_rule.id))
                .then_with(|| cmp_match(left_trigger, right_trigger))
        }))
}

pub fn is_saturated(inst: &Inst, rules: &[Rule]) -> bool {
    next(inst, rules, &mut Work::unbounded())
        .expect("an unbounded meter cannot be exhausted")
        .is_none()
}

/// The first field on which two rows with one id disagree (a missing field
/// disagrees with a present one).
fn first_field_difference(a: &SymRow, b: &SymRow) -> Option<String> {
    let mut names: Vec<&String> = a.fields.keys().chain(b.fields.keys()).collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .find(|n| a.fields.get(*n) != b.fields.get(*n))
        .cloned()
}

/// Stage every head occurrence; two occurrences of one row id that disagree
/// are a witnessed clash naming both rows and where the first came from.
fn add_head(
    target: &mut Inst,
    event: &Fire,
    at: usize,
    prior: &[Fire],
    initial: &Inst,
) -> Result<(), Halt> {
    for (pos, row) in event.rows.iter().enumerate() {
        match target.rows.iter().find(|old| old.id == row.id) {
            Some(old) if old == row => {}
            Some(old) => {
                let field = first_field_difference(old, row).unwrap_or_default();
                let existing_origin = prior
                    .iter()
                    .position(|e| e.rows.iter().any(|r| r.id == row.id))
                    .or_else(|| {
                        event.rows[..pos]
                            .iter()
                            .any(|r| r.id == row.id)
                            .then_some(at)
                    });
                debug_assert!(
                    existing_origin.is_some() || initial.rows.iter().any(|r| r.id == row.id)
                );
                return Err(Halt::Clash(Box::new(Clash {
                    rule: event.rule,
                    trigger: event.trigger.clone(),
                    event: at,
                    field,
                    existing: old.clone(),
                    incoming: row.clone(),
                    existing_origin,
                })));
            }
            None => target.rows.push(row.clone()),
        }
    }
    Ok(())
}

/// Count active firings only; the work meter is unbounded and a divergent
/// head is a [`Halt`] (use [`chase_metered`] to receive it as a value).
pub fn chase(initial: &Inst, rules: &[Rule], firing_budget: usize) -> Run {
    chase_metered(initial, rules, firing_budget, &mut Work::unbounded())
        .expect("well-typed, non-clashing positive fixture")
}

/// The chase under one work meter, reporting a clash or exhaustion as a value.
pub fn chase_metered(
    initial: &Inst,
    rules: &[Rule],
    firing_budget: usize,
    work: &mut Work,
) -> Result<Run, Halt> {
    match run(initial, rules, None, firing_budget, work)? {
        Ok(r) => Ok(r),
        Err(_) => unreachable!("no claimed log"),
    }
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
    verify_log_metered(
        initial,
        rules,
        claimed,
        firing_budget,
        &mut Work::unbounded(),
    )
    .expect("an unbounded meter cannot be exhausted or clash on a claimed log")
}

/// Replay under one work meter; a clash or exhaustion is a [`Halt`].
pub fn verify_log_metered(
    initial: &Inst,
    rules: &[Rule],
    claimed: &[Fire],
    firing_budget: usize,
    work: &mut Work,
) -> Result<Result<Run, ReplayError>, Halt> {
    run(initial, rules, Some(claimed), firing_budget, work)
}

fn run(
    initial: &Inst,
    rules: &[Rule],
    claim: Option<&[Fire]>,
    firing_budget: usize,
    work: &mut Work,
) -> Result<Result<Run, ReplayError>, Halt> {
    let mut target = initial.clone();
    let mut events: Vec<Fire> = Vec::new();
    while let Some((rule, trigger)) = next(&target, rules, work)? {
        let at = events.len();
        if at == firing_budget {
            return Ok(Ok(Run::Unfinished {
                checkpoint: target,
                events,
                frontier: Frontier {
                    next_rule: rule.id,
                    next_trigger: trigger,
                },
            }));
        }
        let event = fire(rule, trigger);
        if let Some(claimed) = claim {
            match claimed.get(at) {
                None => return Ok(Err(ReplayError::Truncated { at })),
                Some(candidate) if candidate != &event => {
                    return Ok(Err(ReplayError::WrongNextEvent { at }));
                }
                Some(_) => (),
            }
        }
        add_head(&mut target, &event, at, &events, initial)?;
        events.push(event);
    }
    if claim.is_some_and(|claimed| claimed.len() > events.len()) {
        return Ok(Err(ReplayError::WrongNextEvent { at: events.len() }));
    }
    Ok(Ok(Run::Saturated(Trace { target, events })))
}

/// Canonical encoding of a log event.
pub fn enc_fire(f: &Fire) -> J {
    J::obj(vec![
        ("rule", J::Str(hex(&f.rule))),
        ("trigger", enc_match(&f.trigger)),
        ("rows", J::Arr(f.rows.iter().map(enc_symrow).collect())),
        (
            "births",
            J::Arr(
                f.births
                    .iter()
                    .map(|b| {
                        J::obj(vec![
                            ("null", enc_value(&Value::Null(b.null.clone()))),
                            ("rule", J::Str(hex(&b.rule))),
                            ("slot", J::s(&b.slot)),
                            (
                                "frontier",
                                J::Obj(
                                    b.frontier
                                        .iter()
                                        .map(|(k, v)| (k.clone(), enc_value(v)))
                                        .collect(),
                                ),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

/// Decode a log event written by [`enc_fire`].
pub fn dec_fire(j: &J, path: &str) -> Result<Fire, OErr> {
    let v = exact(j, path, &["rule", "trigger", "rows", "births"])?;
    let J::Arr(rows) = v[2] else {
        return Err(OErr::new(format!("{path}.rows"), "expected an array"));
    };
    let J::Arr(births) = v[3] else {
        return Err(OErr::new(format!("{path}.births"), "expected an array"));
    };
    let births = births
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let p = format!("{path}.births[{i}]");
            let g = exact(b, &p, &["null", "rule", "slot", "frontier"])?;
            let Value::Null(null) = dec_value(g[0], &format!("{p}.null"))? else {
                return Err(OErr::new(format!("{p}.null"), "expected a null"));
            };
            Ok(Birth {
                null,
                rule: digest(g[1], &format!("{p}.rule"))?,
                slot: string(g[2], &format!("{p}.slot"))?,
                frontier: map_of(g[3], &format!("{p}.frontier"), dec_value)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Fire {
        rule: digest(v[0], &format!("{path}.rule"))?,
        trigger: dec_match(v[1], &format!("{path}.trigger"))?,
        rows: rows
            .iter()
            .enumerate()
            .map(|(i, r)| dec_symrow(r, &format!("{path}.rows[{i}]")))
            .collect::<Result<_, _>>()?,
        births,
    })
}

/// The witness of a clash: both rows, both origins and the firing.
pub fn enc_clash(c: &Clash) -> J {
    J::obj(vec![
        ("kind", J::s("key_fd")),
        ("rule", J::Str(hex(&c.rule))),
        ("event", J::Int(c.event as i128)),
        ("trigger", enc_match(&c.trigger)),
        ("relation", J::s(&c.incoming.id.relation)),
        ("key", enc_value(&c.incoming.id.key)),
        ("field", J::s(&c.field)),
        (
            "existing",
            J::obj(vec![
                ("row", enc_symrow(&c.existing)),
                (
                    "origin",
                    c.existing_origin
                        .map_or(J::s("input"), |i| J::Int(i as i128)),
                ),
            ]),
        ),
        (
            "incoming",
            J::obj(vec![
                ("row", enc_symrow(&c.incoming)),
                ("origin", J::Int(c.event as i128)),
            ]),
        ),
    ])
}
