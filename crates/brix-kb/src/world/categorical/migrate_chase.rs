//! F3 source-to-target migration chase: s-t TGDs with existential heads.
//!
//! This is the writable half the read-only [`super::chase`] profile
//! deliberately is not. A source row of the origin pin triggers a head row in
//! the destination whose key is an existential null. One deterministic
//! restricted firing at a time (C-6), key-induced equalities before insertion
//! (C-5), goal-stable null births (F3, distinct from template Fresh keys),
//! and a log a verifier can re-derive event by event.
//!
//! Reference semantics followed:
//! * restricted ("standard") chase, `~/Projects/brixms-refimpl/vlog` and egglog
//!   rule firing: a trigger fires only when its head has no witness yet;
//! * CQL's Skolem/labelled-null key generation: a null's identity is a digest
//!   of (rule, slot, frontier), never of any pin or of the plan;
//! * the key-FD step of egglog's union-find rebuild: a key equates its rows
//!   before an insertion is staged (here: `Merge` / `Conflict` events).
//!
//! Semantics fixed here (see LANE-REPORT, CONTRACT-QUESTIONs 8-13):
//! * triggers are `(rule digest, source RowId)` in ascending order; one event
//!   per trigger;
//! * a trigger is resolved by (1) an adoption of its birth class, else (2) an
//!   operator binding of its birth class, else (3) a generic restricted
//!   check against the destination rows plus rows produced earlier;
//! * an adopted class demands its exact atom at every later pin whether or
//!   not a different witness satisfies the generic existential (AR-9);
//! * a bound class whose key is not occupied but whose head already has some
//!   other witness is refused (the binding would name a class that did not
//!   fire).

use super::execute::Bind;
use crate::world::transition_contract::{
    digest_hex, doc_digest, doc_ref, Const, InputError, Limit, Meter, Pin, Ref, Sort, Value,
    WireDoc, D,
};
use crate::world::transition_preview::{RowId, Rows};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const ADOPTION_FORMAT: &str = "brix.world.binding-adoption@1";

/// One value of a head field.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HeadVal {
    Const { value: String },
    SourceKey,
    SourceField { field: String },
}

/// How the existential key slot becomes a physical key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyPolicy {
    /// `format!("{prefix}{}", birth.to_hex())`: goal-stable and pin-free.
    Skolem { prefix: String },
    /// No key until the operator binds the class.
    Operator,
}

/// `source_relation(s) -> exists key. head_relation(key, fields(s))`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StTgd {
    pub name: String,
    pub source_relation: String,
    pub head_relation: String,
    pub slot: String,
    pub key: KeyPolicy,
    pub fields: BTreeMap<String, HeadVal>,
}

impl WireDoc for StTgd {
    const FORMAT: &'static str = "brix.world.migration-st@1";
}

impl StTgd {
    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
    }
    /// Ground head fields for one source row.
    pub fn head_fields(
        &self,
        source: &RowId,
        source_fields: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (f, v) in &self.fields {
            let value = match v {
                HeadVal::Const { value } => value.clone(),
                HeadVal::SourceKey => source.key.clone(),
                HeadVal::SourceField { field } => source_fields
                    .get(field)
                    .cloned()
                    .ok_or_else(|| format!("source row lacks field `{field}`"))?,
            };
            out.insert(f.clone(), value);
        }
        Ok(out)
    }
}

#[derive(Serialize, Deserialize)]
struct NullDoc {
    frontier: BTreeMap<String, Value>,
    #[serde(with = "digest_hex")]
    rule: D,
    slot: String,
}
impl WireDoc for NullDoc {
    const FORMAT: &'static str = "brix.world.chase-null@1";
}

/// Goal-stable birth: a digest of (rule, slot, frontier) only. Never a pin,
/// the destination rows or any plan identity.
pub fn birth_of(rule: D, slot: &str, source: &RowId) -> Result<D, InputError> {
    let key = Const::new(
        Sort::Key {
            relation: source.relation.clone(),
        },
        source.key.clone(),
    )
    .map_err(|e| InputError::new("$.st", e.to_string()))?;
    doc_digest(&NullDoc {
        frontier: BTreeMap::from([("source".to_owned(), Value::Const(key))]),
        rule,
        slot: slot.to_owned(),
    })
}

/// A born null class (a trigger of the goal).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NullClass {
    #[serde(with = "digest_hex")]
    pub birth: D,
    #[serde(with = "digest_hex")]
    pub rule: D,
    pub slot: String,
    pub source: RowId,
    pub relation: String,
}

/// An independently verified adoption: class `birth` is realized as `value`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub birth: D,
    pub value: String,
    pub adoption: Ref,
}

/// `brix.world.binding-adoption@1`. The document is retained next to the plan;
/// the intent carries only its [`Ref`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptionDoc {
    pub goal: Ref,
    pub base: Pin,
    pub prior_bindings: Vec<Bind>,
    pub prior_adoptions: Vec<Ref>,
    /// The canonical (unbound or prior-intent) log at `base`.
    pub log: Ref,
    #[serde(with = "digest_hex")]
    pub birth: D,
    pub requested_value: String,
}
impl WireDoc for AdoptionDoc {
    const FORMAT: &'static str = ADOPTION_FORMAT;
}
impl AdoptionDoc {
    pub fn adoption_ref(&self) -> Result<Ref, InputError> {
        doc_ref(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Generated,
    Bound,
}

/// One event per trigger, in trigger order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MEvent {
    /// No witness: a new row under a physical key.
    Fire {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
        #[serde(with = "digest_hex")]
        birth: D,
        row: RowId,
        mode: Mode,
    },
    /// Restricted check: an existing (possibly foreign) row already witnesses.
    Satisfied {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
        #[serde(with = "digest_hex")]
        birth: D,
        witness: RowId,
    },
    /// The class is realized by its adoption: this exact atom is demanded.
    Adopted {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
        #[serde(with = "digest_hex")]
        birth: D,
        row: RowId,
        adoption: Ref,
    },
    /// Key-induced equality (C-5): the bound key is an existing/produced row
    /// with compatible fields; the null is identified with it.
    Merge {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
        #[serde(with = "digest_hex")]
        birth: D,
        row: RowId,
    },
    /// An operator-key class with no binding.
    Open {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
        #[serde(with = "digest_hex")]
        birth: D,
    },
    /// The key's row exists with incompatible fields.
    Conflict {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
        #[serde(with = "digest_hex")]
        birth: D,
        row: RowId,
        existing: BTreeMap<String, String>,
        required: BTreeMap<String, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrateLog {
    pub goal: Ref,
    pub current: Pin,
    pub bindings: Vec<Bind>,
    pub adoptions: Vec<Ref>,
    pub events: Vec<MEvent>,
}
impl WireDoc for MigrateLog {
    const FORMAT: &'static str = "brix.world.chase-log@1";
}

/// A row the target must contain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Demanded {
    pub id: RowId,
    pub fields: BTreeMap<String, String>,
    /// Local event indices that produced or coalesced into it.
    pub producers: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MConflict {
    pub row: RowId,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct MigrateOut {
    pub log: MigrateLog,
    pub demanded: Vec<Demanded>,
    /// Operator-key classes that still need a binding.
    pub open: Vec<NullClass>,
    pub conflicts: Vec<MConflict>,
    /// Every class of the goal (goal-stable).
    pub classes: Vec<NullClass>,
    /// Adopted atoms that must be present at every pin.
    pub adopted: Vec<(RowId, BTreeMap<String, String>)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MigrateError {
    Input(String),
    Limit(Limit),
}
impl From<InputError> for MigrateError {
    fn from(e: InputError) -> Self {
        MigrateError::Input(e.to_string())
    }
}

pub struct Trigger {
    pub rule: D,
    pub tgd: usize,
    pub source: RowId,
    pub head: BTreeMap<String, String>,
    pub birth: D,
}

/// Triggers in canonical `(rule digest, source RowId)` order.
pub fn triggers(st: &[StTgd], origin_rows: &Rows) -> Result<Vec<Trigger>, MigrateError> {
    let mut out = Vec::new();
    for (i, tgd) in st.iter().enumerate() {
        let rule = tgd.id()?;
        for (id, fields) in origin_rows {
            if id.relation != tgd.source_relation {
                continue;
            }
            let head = tgd
                .head_fields(id, fields)
                .map_err(|e| MigrateError::Input(format!("rule `{}`: {e}", tgd.name)))?;
            out.push(Trigger {
                rule,
                tgd: i,
                source: id.clone(),
                head,
                birth: birth_of(rule, &tgd.slot, id)?,
            });
        }
    }
    out.sort_by(|a, b| (a.rule, &a.source).cmp(&(b.rule, &b.source)));
    Ok(out)
}

pub fn class_of(st: &[StTgd], t: &Trigger) -> NullClass {
    NullClass {
        birth: t.birth,
        rule: t.rule,
        slot: st[t.tgd].slot.clone(),
        source: t.source.clone(),
        relation: st[t.tgd].head_relation.clone(),
    }
}

fn contains(row: &BTreeMap<String, String>, head: &BTreeMap<String, String>) -> bool {
    head.iter().all(|(k, v)| row.get(k) == Some(v))
}

pub fn generated_key(prefix: &str, birth: &D) -> String {
    format!("{prefix}{}", birth.to_hex())
}

/// The chase inputs. `dest` is the destination at the pin being planned.
pub struct ChaseInput<'a> {
    pub st: &'a [StTgd],
    pub origin: &'a Rows,
    pub dest: &'a Rows,
    pub bindings: &'a [Bind],
    pub adoptions: &'a [Resolved],
    pub goal: Ref,
    pub current: Pin,
    pub adoption_refs: &'a [Ref],
}

fn bind_map(b: &[Bind]) -> BTreeMap<D, String> {
    b.iter()
        .map(|x| (x.null.birth, x.value.text.clone()))
        .collect()
}

/// Validate the intent against the goal's classes: every binding names a
/// class of the goal, bindings and adoptions agree, no duplicate class.
pub fn check_assignment(
    classes: &BTreeSet<D>,
    st_relations: &BTreeMap<D, String>,
    bindings: &[Bind],
    adoptions: &[Resolved],
) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for b in bindings {
        if !classes.contains(&b.null.birth) {
            return Err("binding names a null class this goal does not have".into());
        }
        if !seen.insert(b.null.birth) {
            return Err("two bindings for one null class".into());
        }
        if let Some(rel) = st_relations.get(&b.null.birth) {
            if b.null.sort
                != (Sort::Key {
                    relation: rel.clone(),
                })
                || b.value.sort
                    != (Sort::Key {
                        relation: rel.clone(),
                    })
            {
                return Err("binding sort is not the class's key sort".into());
            }
        }
    }
    let mut seen_a = BTreeSet::new();
    for a in adoptions {
        if !classes.contains(&a.birth) {
            return Err("adoption names a null class this goal does not have".into());
        }
        if !seen_a.insert(a.birth) {
            return Err("two adoptions for one null class".into());
        }
        if let Some(b) = bindings.iter().find(|b| b.null.birth == a.birth) {
            if b.value.text != a.value {
                return Err("binding and adoption disagree on a class".into());
            }
        }
    }
    Ok(())
}

pub fn class_tables(st: &[StTgd], trigs: &[Trigger]) -> (BTreeSet<D>, BTreeMap<D, String>) {
    (
        trigs.iter().map(|t| t.birth).collect(),
        trigs
            .iter()
            .map(|t| (t.birth, st[t.tgd].head_relation.clone()))
            .collect(),
    )
}

/// Production chase: one pass over the canonical trigger list with indexed
/// maps for produced rows. The verifier re-derives independently.
pub fn migrate_chase(inp: &ChaseInput, m: &mut Meter) -> Result<MigrateOut, MigrateError> {
    let trigs = triggers(inp.st, inp.origin)?;
    let (classes, rels) = class_tables(inp.st, &trigs);
    check_assignment(&classes, &rels, inp.bindings, inp.adoptions).map_err(MigrateError::Input)?;
    let bound = bind_map(inp.bindings);
    let adopted: BTreeMap<D, &Resolved> = inp.adoptions.iter().map(|a| (a.birth, a)).collect();
    let mut produced: BTreeMap<RowId, Demanded> = BTreeMap::new();
    let mut events: Vec<MEvent> = Vec::new();
    let mut open = Vec::new();
    let mut conflicts = BTreeSet::new();
    let mut adopted_atoms = Vec::new();
    for t in &trigs {
        m.charge(Limit::Work, 1 + inp.dest.len() as u64 / 8)
            .map_err(MigrateError::Limit)?;
        let tgd = &inp.st[t.tgd];
        let ev_idx = events.len() as u64;
        let (rule, source, birth) = (t.rule, t.source.clone(), t.birth);
        let rel = tgd.head_relation.clone();
        let lookup = |row: &RowId,
                      produced: &BTreeMap<RowId, Demanded>|
         -> Option<BTreeMap<String, String>> {
            produced
                .get(row)
                .map(|d| d.fields.clone())
                .or_else(|| inp.dest.get(row).cloned())
        };
        let witness = |produced: &BTreeMap<RowId, Demanded>| -> Option<RowId> {
            let a = produced
                .iter()
                .find(|(id, d)| id.relation == rel && contains(&d.fields, &t.head))
                .map(|(id, _)| id.clone());
            let b = inp
                .dest
                .iter()
                .find(|(id, f)| id.relation == rel && contains(f, &t.head))
                .map(|(id, _)| id.clone());
            match (a, b) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (x, y) => x.or(y),
            }
        };
        let produce = |produced: &mut BTreeMap<RowId, Demanded>, row: RowId| {
            produced
                .entry(row.clone())
                .and_modify(|d| {
                    d.producers.insert(ev_idx);
                })
                .or_insert(Demanded {
                    id: row,
                    fields: t.head.clone(),
                    producers: BTreeSet::from([ev_idx]),
                });
        };
        if let Some(a) = adopted.get(&birth) {
            m.charge(Limit::Nulls, 1).map_err(MigrateError::Limit)?;
            let row = RowId {
                relation: rel.clone(),
                key: a.value.clone(),
            };
            match lookup(&row, &produced) {
                Some(f) if !contains(&f, &t.head) => {
                    conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "adopted key is occupied by an incompatible row".into(),
                    });
                    events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: t.head.clone(),
                    });
                    continue;
                }
                Some(_) => {
                    if produced.contains_key(&row) {
                        produce(&mut produced, row.clone());
                    }
                }
                None => produce(&mut produced, row.clone()),
            }
            adopted_atoms.push((row.clone(), t.head.clone()));
            events.push(MEvent::Adopted {
                rule,
                source,
                birth,
                row,
                adoption: a.adoption.clone(),
            });
            continue;
        }
        if let Some(value) = bound.get(&birth) {
            m.charge(Limit::Nulls, 1).map_err(MigrateError::Limit)?;
            let row = RowId {
                relation: rel.clone(),
                key: value.clone(),
            };
            match lookup(&row, &produced) {
                Some(f) if contains(&f, &t.head) => {
                    if produced.contains_key(&row) {
                        produce(&mut produced, row.clone());
                    }
                    events.push(MEvent::Merge {
                        rule,
                        source,
                        birth,
                        row,
                    });
                }
                Some(f) => {
                    conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "bound key is occupied by an incompatible row".into(),
                    });
                    events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: t.head.clone(),
                    });
                }
                None => {
                    if witness(&produced).is_some() {
                        return Err(MigrateError::Input(
                            "binding names a null class that did not fire (its head has a witness)"
                                .into(),
                        ));
                    }
                    produce(&mut produced, row.clone());
                    events.push(MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Bound,
                    });
                }
            }
            continue;
        }
        if let Some(w) = witness(&produced) {
            if produced.contains_key(&w) {
                produce(&mut produced, w.clone());
            }
            events.push(MEvent::Satisfied {
                rule,
                source,
                birth,
                witness: w,
            });
            continue;
        }
        match &tgd.key {
            KeyPolicy::Operator => {
                open.push(class_of(inp.st, t));
                events.push(MEvent::Open {
                    rule,
                    source,
                    birth,
                });
            }
            KeyPolicy::Skolem { prefix } => {
                m.charge(Limit::Nulls, 1).map_err(MigrateError::Limit)?;
                let row = RowId {
                    relation: rel.clone(),
                    key: generated_key(prefix, &birth),
                };
                if let Some(f) = lookup(&row, &produced) {
                    conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "generated key is occupied by an incompatible row".into(),
                    });
                    events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: t.head.clone(),
                    });
                } else {
                    produce(&mut produced, row.clone());
                    events.push(MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Generated,
                    });
                }
            }
        }
    }
    Ok(MigrateOut {
        log: MigrateLog {
            goal: inp.goal.clone(),
            current: inp.current,
            bindings: inp.bindings.to_vec(),
            adoptions: inp.adoption_refs.to_vec(),
            events,
        },
        demanded: produced.into_values().collect(),
        open,
        conflicts: conflicts.into_iter().collect(),
        classes: trigs.iter().map(|t| class_of(inp.st, t)).collect(),
        adopted: adopted_atoms,
    })
}

/// Independent verification of a log: the next event is re-derived from the
/// prefix with linear scans (no index, no shared decision code), compared
/// with the log, and the log must end exactly when the triggers do. Returns
/// the demanded rows computed from the *derived* events.
pub fn verify_migrate_log(
    inp: &ChaseInput,
    log: &MigrateLog,
    m: &mut Meter,
) -> Result<Vec<Demanded>, MigrateError> {
    if log.goal != inp.goal
        || log.current != inp.current
        || log.bindings != inp.bindings
        || log.adoptions != inp.adoption_refs
    {
        return Err(MigrateError::Input("log is for another intent".into()));
    }
    let trigs = triggers(inp.st, inp.origin)?;
    let (classes, rels) = class_tables(inp.st, &trigs);
    check_assignment(&classes, &rels, inp.bindings, inp.adoptions).map_err(MigrateError::Input)?;
    // State rebuilt from derived events only.
    let mut rows: Vec<Demanded> = Vec::new();
    for (k, ev) in log.events.iter().enumerate() {
        m.charge(Limit::Work, 1 + inp.dest.len() as u64 / 8)
            .map_err(MigrateError::Limit)?;
        // The k-th trigger in canonical order is the unique next event's
        // subject: every earlier trigger already has its event.
        let Some(t) = trigs.get(k) else {
            return Err(MigrateError::Input("log has events past saturation".into()));
        };
        let tgd = &inp.st[t.tgd];
        let rel = &tgd.head_relation;
        let find_row = |rows: &[Demanded], id: &RowId| -> Option<BTreeMap<String, String>> {
            for d in rows {
                if d.id == *id {
                    return Some(d.fields.clone());
                }
            }
            inp.dest
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, f)| f.clone())
        };
        let find_witness = |rows: &[Demanded]| -> Option<RowId> {
            let mut best: Option<RowId> = None;
            for d in rows {
                if d.id.relation == *rel && contains(&d.fields, &t.head) {
                    best = Some(best.map_or(d.id.clone(), |b| b.min(d.id.clone())));
                }
            }
            for (i, f) in inp.dest.iter() {
                if i.relation == *rel && contains(f, &t.head) {
                    best = Some(best.map_or(i.clone(), |b| b.min(i.clone())));
                }
            }
            best
        };
        let add = |rows: &mut Vec<Demanded>, id: &RowId| {
            if let Some(d) = rows.iter_mut().find(|d| d.id == *id) {
                d.producers.insert(k as u64);
            } else {
                rows.push(Demanded {
                    id: id.clone(),
                    fields: t.head.clone(),
                    producers: BTreeSet::from([k as u64]),
                });
            }
        };
        let (rule, source, birth) = (t.rule, t.source.clone(), t.birth);
        let expected = if let Some(a) = inp.adoptions.iter().find(|a| a.birth == birth) {
            let row = RowId {
                relation: rel.clone(),
                key: a.value.clone(),
            };
            match find_row(&rows, &row) {
                Some(f) if !contains(&f, &t.head) => MEvent::Conflict {
                    rule,
                    source,
                    birth,
                    row,
                    existing: f,
                    required: t.head.clone(),
                },
                Some(_) => {
                    if rows.iter().any(|d| d.id == row) {
                        add(&mut rows, &row);
                    }
                    MEvent::Adopted {
                        rule,
                        source,
                        birth,
                        row,
                        adoption: a.adoption.clone(),
                    }
                }
                None => {
                    add(&mut rows, &row);
                    MEvent::Adopted {
                        rule,
                        source,
                        birth,
                        row,
                        adoption: a.adoption.clone(),
                    }
                }
            }
        } else if let Some(b) = inp.bindings.iter().find(|b| b.null.birth == birth) {
            let row = RowId {
                relation: rel.clone(),
                key: b.value.text.clone(),
            };
            match find_row(&rows, &row) {
                Some(f) if contains(&f, &t.head) => {
                    if rows.iter().any(|d| d.id == row) {
                        add(&mut rows, &row);
                    }
                    MEvent::Merge {
                        rule,
                        source,
                        birth,
                        row,
                    }
                }
                Some(f) => MEvent::Conflict {
                    rule,
                    source,
                    birth,
                    row,
                    existing: f,
                    required: t.head.clone(),
                },
                None => {
                    if find_witness(&rows).is_some() {
                        return Err(MigrateError::Input(
                            "binding names a null class that did not fire".into(),
                        ));
                    }
                    add(&mut rows, &row);
                    MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Bound,
                    }
                }
            }
        } else if let Some(w) = find_witness(&rows) {
            if rows.iter().any(|d| d.id == w) {
                add(&mut rows, &w);
            }
            MEvent::Satisfied {
                rule,
                source,
                birth,
                witness: w,
            }
        } else {
            match &tgd.key {
                KeyPolicy::Operator => MEvent::Open {
                    rule,
                    source,
                    birth,
                },
                KeyPolicy::Skolem { prefix } => {
                    let row = RowId {
                        relation: rel.clone(),
                        key: generated_key(prefix, &birth),
                    };
                    match find_row(&rows, &row) {
                        Some(f) => MEvent::Conflict {
                            rule,
                            source,
                            birth,
                            row,
                            existing: f,
                            required: t.head.clone(),
                        },
                        None => {
                            add(&mut rows, &row);
                            MEvent::Fire {
                                rule,
                                source,
                                birth,
                                row,
                                mode: Mode::Generated,
                            }
                        }
                    }
                }
            }
        };
        if &expected != ev {
            return Err(MigrateError::Input(format!(
                "log event {k} is not the canonical next event"
            )));
        }
    }
    if log.events.len() != trigs.len() {
        return Err(MigrateError::Input(
            "log stops before every trigger has fired or been satisfied".into(),
        ));
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(rows)
}

/// Canonical text of a null class for residual reports.
pub fn class_label(c: &NullClass) -> String {
    format!(
        "{}:{}:{}/{}",
        c.relation, c.slot, c.source.relation, c.source.key
    )
}
