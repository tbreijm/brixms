//! Independent, restart-based equality closure for tiny typed staged heads.
//!
//! It keeps every labelled row occurrence until its key-to-one-row FDs have
//! been closed. It deliberately uses repeated whole-instance rewriting (no
//! production union-find, indexes, or candidate queue).
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::{
    json::{canon, J},
    matcher::{self, Inst},
    model::{
        cmp_rowkey, cmp_value, enc_match, Const, Digest32, Map, Match, Mode, Pattern, Query,
        Require, RowKey, SymRow, Term, Value,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Frame {
        event: u64,
        pin: Digest32,
        row: RowKey,
    },
    Head {
        event: u64,
        label: String,
        row: RowKey,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Occurrence {
    /// Full causal support, including prior substitutions that changed this
    /// occurrence's key or fields.
    pub support: Vec<Origin>,
    pub row: SymRow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Egd {
    pub id: Digest32,
    pub body: Pattern,
    pub a: Term,
    pub b: Term,
}

impl Egd {
    pub fn new(body: Pattern, a: Term, b: Term) -> Self {
        let id = crate::model::doc_digest(
            "brix.world.constraint@1",
            &J::obj(vec![
                ("kind", J::s("egd")),
                (
                    "body",
                    J::obj(vec![
                        ("body", crate::model::enc_pattern(&body)),
                        ("a", crate::model::enc_term(&a)),
                        ("b", crate::model::enc_term(&b)),
                    ]),
                ),
            ]),
        );
        Self { id, body, a, b }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    KeyFd {
        relation: String,
        key: Value,
        field: String,
        support: Vec<Origin>,
    },
    Egd {
        constraint: Digest32,
        witness: Match,
        support: Vec<Origin>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Merge {
        cause: Cause,
        a: Value,
        b: Value,
        representative: Value,
    },
    Conflict {
        cause: Cause,
        a: Const,
        b: Const,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontier {
    pub phase: &'static str,
    pub candidate_scope: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Saturated {
        rows: Vec<SymRow>,
        events: Vec<Event>,
    },
    Contradicted {
        rows: Vec<SymRow>,
        events: Vec<Event>,
        conflict: Box<Event>,
    },
    Unfinished {
        rows: Vec<SymRow>,
        events: Vec<Event>,
        frontier: Frontier,
    },
}

#[derive(Clone)]
struct Candidate {
    cause: Cause,
    a: Value,
    b: Value,
    fd_order: Option<(String, Value, String, Vec<u8>)>,
    egd_order: Option<(Digest32, Match)>,
}

fn origin_json(origin: &Origin) -> J {
    match origin {
        Origin::Frame { event, .. } => J::obj(vec![
            ("event", J::Int(*event as i128)),
            ("label", J::s("~frame")),
        ]),
        Origin::Head { event, label, .. } => J::obj(vec![
            ("event", J::Int(*event as i128)),
            ("label", J::s(label)),
        ]),
    }
}
fn origin_bytes(origins: &[Origin]) -> Vec<u8> {
    crate::json::canon(&J::Arr(origins.iter().map(origin_json).collect()))
}
fn origin_order(a: &Origin, b: &Origin) -> Ordering {
    let event = |o: &Origin| match o {
        Origin::Frame { event, .. } | Origin::Head { event, .. } => *event,
    };
    fn label(o: &Origin) -> &str {
        match o {
            Origin::Frame { .. } => "~frame",
            Origin::Head { label, .. } => label.as_str(),
        }
    }
    event(a)
        .cmp(&event(b))
        .then_with(|| label(a).as_bytes().cmp(label(b).as_bytes()))
}
fn normalize_support(support: &mut Vec<Origin>) {
    support.sort_by(origin_order);
    support.dedup_by(|a, b| origin_order(a, b) == Ordering::Equal);
}
fn value_pair(a: &Value, b: &Value) -> (Value, Value) {
    if cmp_value(a, b) == Ordering::Greater {
        (b.clone(), a.clone())
    } else {
        (a.clone(), b.clone())
    }
}
fn candidate_cmp(a: &Candidate, b: &Candidate) -> Ordering {
    match (&a.cause, &b.cause) {
        (Cause::KeyFd { .. }, Cause::Egd { .. }) => Ordering::Less,
        (Cause::Egd { .. }, Cause::KeyFd { .. }) => Ordering::Greater,
        (Cause::KeyFd { .. }, Cause::KeyFd { .. }) => {
            let (ar, ak, af, asup) = a.fd_order.as_ref().unwrap();
            let (br, bk, bf, bsup) = b.fd_order.as_ref().unwrap();
            ar.as_bytes()
                .cmp(br.as_bytes())
                .then_with(|| cmp_value(ak, bk))
                .then_with(|| af.as_bytes().cmp(bf.as_bytes()))
                .then_with(|| cmp_value(&a.a, &b.a))
                .then_with(|| cmp_value(&a.b, &b.b))
                .then_with(|| asup.cmp(bsup))
        }
        (Cause::Egd { .. }, Cause::Egd { .. }) => {
            let (aid, am) = a.egd_order.as_ref().unwrap();
            let (bid, bm) = b.egd_order.as_ref().unwrap();
            aid.cmp(bid)
                .then_with(|| canon(&enc_match(am)).cmp(&canon(&enc_match(bm))))
                .then_with(|| cmp_value(&a.a, &b.a))
                .then_with(|| cmp_value(&a.b, &b.b))
        }
    }
}
fn normalize(value: &Value, reps: &BTreeMap<Digest32, Value>) -> Value {
    let mut at = value.clone();
    let mut seen = BTreeSet::new();
    while let Value::Null(n) = &at {
        if !seen.insert(n.birth) {
            break;
        }
        match reps.get(&n.birth) {
            Some(next) => at = next.clone(),
            None => break,
        }
    }
    at
}
fn normalize_row(row: &SymRow, reps: &BTreeMap<Digest32, Value>) -> SymRow {
    SymRow {
        id: RowKey {
            relation: row.id.relation.clone(),
            key: normalize(&row.id.key, reps),
        },
        fields: row
            .fields
            .iter()
            .map(|(f, v)| (f.clone(), normalize(v, reps)))
            .collect(),
    }
}
fn quotient(occurrences: &[Occurrence], reps: &BTreeMap<Digest32, Value>) -> Vec<SymRow> {
    let mut rows: Vec<_> = occurrences
        .iter()
        .map(|o| normalize_row(&o.row, reps))
        .collect();
    rows.sort_by(|a, b| cmp_rowkey(&a.id, &b.id));
    rows.dedup();
    rows
}

fn fd_candidates(occurrences: &[Occurrence], reps: &BTreeMap<Digest32, Value>) -> Vec<Candidate> {
    let normalized: Vec<_> = occurrences
        .iter()
        .map(|o| (o, normalize_row(&o.row, reps)))
        .collect();
    let mut out = Vec::new();
    for i in 0..normalized.len() {
        for j in i + 1..normalized.len() {
            let (left_origin, left) = (&normalized[i].0, &normalized[i].1);
            let (right_origin, right) = (&normalized[j].0, &normalized[j].1);
            if left.id.relation != right.id.relation || left.id.key != right.id.key {
                continue;
            }
            for (field, av) in &left.fields {
                let Some(bv) = right.fields.get(field) else {
                    continue;
                };
                if av == bv {
                    continue;
                }
                let (a, b) = value_pair(av, bv);
                let mut support = left_origin
                    .support
                    .iter()
                    .chain(&right_origin.support)
                    .cloned()
                    .collect::<Vec<_>>();
                normalize_support(&mut support);
                let support_bytes = origin_bytes(&support);
                out.push(Candidate {
                    cause: Cause::KeyFd {
                        relation: left.id.relation.clone(),
                        key: left.id.key.clone(),
                        field: field.clone(),
                        support,
                    },
                    a: a.clone(),
                    b: b.clone(),
                    fd_order: Some((
                        left.id.relation.clone(),
                        left.id.key.clone(),
                        field.clone(),
                        support_bytes,
                    )),
                    egd_order: None,
                });
            }
        }
    }
    out.sort_by(candidate_cmp);
    out.dedup_by(|a, b| candidate_cmp(a, b) == Ordering::Equal);
    out
}
fn term(t: &Term, bindings: &Map<Value>) -> Option<Value> {
    match t {
        Term::Var(v) => bindings.get(v).cloned(),
        Term::Const(c) => Some(Value::Const(c.clone())),
    }
}
fn egd_candidates(
    occurrences: &[Occurrence],
    reps: &BTreeMap<Digest32, Value>,
    egds: &[Egd],
) -> Vec<Candidate> {
    let rows = quotient(occurrences, reps);
    let inst = Inst { rows };
    let mut out = Vec::new();
    for egd in egds {
        let query = Query {
            mode: Mode::Arbitrary,
            require: Require::All,
            seed: Map::new(),
        };
        let matches = matcher::all_matches(&inst, &egd.body, &query).expect("admitted EGD");
        for witness in matches {
            let (Some(a), Some(b)) = (
                term(&egd.a, &witness.bindings),
                term(&egd.b, &witness.bindings),
            ) else {
                continue;
            };
            if a == b {
                continue;
            }
            let (a, b) = value_pair(&a, &b);
            let mut support = Vec::new();
            for matched in witness.rows.values() {
                for occurrence in occurrences {
                    if normalize_row(&occurrence.row, reps).id == *matched {
                        support.extend(occurrence.support.iter().cloned());
                    }
                }
            }
            normalize_support(&mut support);
            out.push(Candidate {
                cause: Cause::Egd {
                    constraint: egd.id,
                    witness: witness.clone(),
                    support,
                },
                a,
                b,
                fd_order: None,
                egd_order: Some((egd.id, witness)),
            });
        }
    }
    out.sort_by(candidate_cmp);
    out
}
fn choose_rep(a: &Value, b: &Value) -> Result<Value, (Const, Const)> {
    match (a, b) {
        (Value::Const(x), Value::Const(y)) => Err((x.clone(), y.clone())),
        (Value::Const(_), _) => Ok(a.clone()),
        (_, Value::Const(_)) => Ok(b.clone()),
        (Value::Null(x), Value::Null(y)) => Ok(if x.birth <= y.birth {
            a.clone()
        } else {
            b.clone()
        }),
    }
}
fn add_merge(reps: &mut BTreeMap<Digest32, Value>, from: &Value, to: &Value) {
    if let Value::Null(n) = from {
        reps.insert(n.birth, to.clone());
    }
}
fn canonical_rows(occurrences: &[Occurrence], reps: &BTreeMap<Digest32, Value>) -> Vec<SymRow> {
    let mut rows = quotient(occurrences, reps);
    rows.sort_by(|a, b| cmp_rowkey(&a.id, &b.id));
    rows
}

/// Close staged occurrences under equality. `event_budget` is intentionally a
/// tiny finite-oracle budget and counts closure rounds, not production work.
pub fn close(occurrences: Vec<Occurrence>, egds: &[Egd], event_budget: usize) -> Outcome {
    close_at(occurrences, egds, event_budget, 0)
}

/// As [`close`], but equality event numbering starts at the caller's known
/// frame/fire prefix length. This lets a differential fixture compare support
/// identities with a complete production log that includes Keep events.
pub fn close_at(
    mut occurrences: Vec<Occurrence>,
    egds: &[Egd],
    event_budget: usize,
    event_offset: u64,
) -> Outcome {
    let mut reps = BTreeMap::new();
    let mut events = Vec::new();
    for _ in 0..event_budget {
        let candidate = fd_candidates(&occurrences, &reps)
            .into_iter()
            .next()
            .or_else(|| egd_candidates(&occurrences, &reps, egds).into_iter().next());
        let Some(c) = candidate else {
            return Outcome::Saturated {
                rows: canonical_rows(&occurrences, &reps),
                events,
            };
        };
        match choose_rep(&c.a, &c.b) {
            Err((a, b)) => {
                let conflict = Event::Conflict {
                    cause: c.cause,
                    a,
                    b,
                };
                events.push(conflict.clone());
                return Outcome::Contradicted {
                    rows: canonical_rows(&occurrences, &reps),
                    events,
                    conflict: Box::new(conflict),
                };
            }
            Ok(representative) => {
                let event = Event::Merge {
                    cause: c.cause,
                    a: c.a.clone(),
                    b: c.b.clone(),
                    representative: representative.clone(),
                };
                add_merge(&mut reps, &c.a, &representative);
                add_merge(&mut reps, &c.b, &representative);
                let merge_event = event_offset + events.len() as u64;
                for occurrence in &mut occurrences {
                    let before = occurrence.row.clone();
                    occurrence.row = normalize_row(&occurrence.row, &reps);
                    if occurrence.row != before {
                        occurrence.support.push(Origin::Head {
                            event: merge_event,
                            label: "~merge".into(),
                            row: occurrence.row.id.clone(),
                        });
                        normalize_support(&mut occurrence.support);
                    }
                }
                events.push(event);
            }
        }
    }
    let candidate = fd_candidates(&occurrences, &reps)
        .into_iter()
        .next()
        .or_else(|| egd_candidates(&occurrences, &reps, egds).into_iter().next());
    if candidate.is_none() {
        return Outcome::Saturated {
            rows: canonical_rows(&occurrences, &reps),
            events,
        };
    }
    Outcome::Unfinished {
        rows: canonical_rows(&occurrences, &reps),
        events,
        frontier: Frontier {
            phase: "equality_closure",
            candidate_scope: "all_key_fds_then_all_egds",
        },
    }
}

/// Canonical origin preimage used by mutation fixtures.
pub fn support_bytes(support: &[Origin]) -> Vec<u8> {
    origin_bytes(support)
}
