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
use super::migrate_constraints::{
    atom_row, match_indexed, match_scan, resolve, Constraints, Env, Fields, PTerm,
};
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
    /// F3 `SuccessorKey::Source`: the key is the source row's key (`None`)
    /// or one of its fields. The head atom is fully ground (no existential),
    /// so the rule is existential-free and never owns a null class.
    Source { field: Option<String> },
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
    /// Typed admission against the catalogue: both relations exist, every head
    /// field is a declared value field of the head relation, every source field
    /// and source key expression is declared on the source relation, and sorts
    /// agree (keys and strings are opaque text and join freely).
    pub fn check_typed(&self, cat: &super::Catalogue) -> Result<(), String> {
        let name = &self.name;
        let Some(src) = cat.value_fields(&self.source_relation) else {
            return Err(format!(
                "rule `{name}`: source relation `{}` is not in the catalogue",
                self.source_relation
            ));
        };
        let Some(head) = cat.value_fields(&self.head_relation) else {
            return Err(format!(
                "rule `{name}`: head relation `{}` is not in the catalogue",
                self.head_relation
            ));
        };
        let class = |s: &Sort| match s {
            Sort::Attr { ty } if *ty != crate::world::transition_contract::Attr::Str => Some(*ty),
            _ => None,
        };
        for (f, v) in &self.fields {
            let Some(want) = head.get(f) else {
                return Err(format!(
                    "rule `{name}`: head relation `{}` has no field `{f}`",
                    self.head_relation
                ));
            };
            match v {
                HeadVal::Const { value } => {
                    Const::new(want.clone(), value.clone())
                        .map_err(|e| format!("rule `{name}`: constant `{value}` for `{f}`: {e}"))?;
                }
                HeadVal::SourceKey => {
                    if class(want).is_some() {
                        return Err(format!(
                            "rule `{name}`: the source key cannot fill non-text field `{f}`"
                        ));
                    }
                }
                HeadVal::SourceField { field } => {
                    let Some(have) = src.get(field) else {
                        return Err(format!(
                            "rule `{name}`: source relation `{}` has no field `{field}`",
                            self.source_relation
                        ));
                    };
                    if class(have) != class(want) {
                        return Err(format!(
                            "rule `{name}`: source field `{field}` and head field `{f}` have different sorts"
                        ));
                    }
                }
            }
        }
        if let KeyPolicy::Source { field: Some(f) } = &self.key {
            if !src.contains_key(f) {
                return Err(format!(
                    "rule `{name}`: source relation `{}` has no key field `{f}`",
                    self.source_relation
                ));
            }
        }
        Ok(())
    }

    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
    }
    /// Existential-free rules (a ground head key) fire before existential ones.
    pub fn is_existential(&self) -> bool {
        !matches!(self.key, KeyPolicy::Source { .. })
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
    /// The key is a ground term of the source row (`KeyPolicy::Source`).
    Source,
}

/// Where a staged row (or a clash side) comes from: the source directive, an
/// operator binding or adoption, a retained destination row, or a constraint
/// firing. A contradiction carries every origin of both clashing sides.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Origin {
    Source {
        #[serde(with = "digest_hex")]
        rule: D,
        source: RowId,
    },
    Binding {
        #[serde(with = "digest_hex")]
        birth: D,
    },
    Destination {
        row: RowId,
    },
    Derived {
        #[serde(with = "digest_hex")]
        constraint: D,
        event: u64,
    },
    /// One labelled head atom of a single TGD firing: both occurrences of a
    /// same-firing key clash stay individually attributable (C-5 l.148).
    Head {
        #[serde(with = "digest_hex")]
        constraint: D,
        event: u64,
        atom: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClashCause {
    /// Key-induced equality (C-5): one row, one field, two rigid values.
    KeyFd {
        relation: String,
        key: String,
        field: String,
    },
    /// A declared target EGD equates two distinct rigid values.
    Egd {
        #[serde(with = "digest_hex")]
        constraint: D,
        witness: Env,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProducedRow {
    pub id: RowId,
    pub fields: Fields,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetBirth {
    pub slot: String,
    #[serde(with = "digest_hex")]
    pub birth: D,
    pub key: String,
}

/// One event per ST trigger, plus the constraint events of slice 5a, in the
/// C-6 order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MEvent {
    /// A declared EGD identified a generated null key with another key (the
    /// least full key when both are nulls); every use is substituted.
    Equate {
        #[serde(with = "digest_hex")]
        constraint: D,
        witness: Env,
        a: String,
        b: String,
        representative: String,
    },
    /// A queued key-FD equality (F3 `Cause::KeyFd`, C-6 sub-priority 1): two
    /// values forced at one (relation, key, field) where at least one is a
    /// generated null. The least key is kept unless the other is rigid, and
    /// every use is substituted. Two unequal rigid values are a clash instead.
    FdEquate {
        relation: String,
        key: String,
        field: String,
        a: String,
        b: String,
        representative: String,
    },
    /// One restricted firing of a declared target TGD.
    TgdFire {
        #[serde(with = "digest_hex")]
        constraint: D,
        witness: Env,
        produced: Vec<ProducedRow>,
        births: Vec<TargetBirth>,
    },
    /// A TGD's generated existential key is physically occupied by an
    /// incompatible row. Not a contradiction (F3 l.461): the null class is
    /// retained, nothing is staged, and the occupied row and the required
    /// row are both named; the trigger stays blocked until rebinding.
    TgdConflict {
        #[serde(with = "digest_hex")]
        constraint: D,
        witness: Env,
        row: RowId,
        existing: Fields,
        required: Fields,
    },
    /// A declared denial has a match in the saturated target.
    Denied {
        #[serde(with = "digest_hex")]
        constraint: D,
        witness: Env,
    },
    /// Two distinct rigid values are forced equal. Terminal: the chase stops
    /// at the first clash; `origins` names both sides.
    Clash {
        cause: ClashCause,
        a: String,
        b: String,
        origins: Vec<Origin>,
        under_inputs: bool,
    },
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
    /// Declared denials with a match in the saturated target.
    pub denied: Vec<Denied>,
    /// A genuine contradiction (terminal clash), if the chase found one.
    pub contradiction: Option<Contradiction>,
}

/// A denial that matches the saturated target.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Denied {
    pub constraint: D,
    pub name: String,
    pub witness: Env,
}

/// A terminal clash with the honest remainder: the ST triggers never reached
/// and whether declared constraints were left unexamined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contradiction {
    /// Index of the `Clash` event in the log.
    pub event: u64,
    pub clash: MEvent,
    pub unexamined: Vec<RowId>,
    pub constraints_unexamined: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MigrateError {
    Input(String),
    Limit(Limit),
    /// A meter stop inside the constraint phase: the last consistent
    /// checkpoint (the log so far) and the constraint left unexamined.
    Stopped {
        limit: Limit,
        phase: crate::world::transition_contract::Phase,
        constraint: Option<D>,
        partial: Box<MigrateLog>,
    },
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
    /// The ground key of an existential-free rule (`KeyPolicy::Source`).
    pub key: Option<String>,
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
            let key = match &tgd.key {
                KeyPolicy::Source { field: None } => Some(id.key.clone()),
                KeyPolicy::Source { field: Some(f) } => {
                    Some(fields.get(f).cloned().ok_or_else(|| {
                        MigrateError::Input(format!(
                            "rule `{}`: source row lacks key field `{f}`",
                            tgd.name
                        ))
                    })?)
                }
                _ => None,
            };
            out.push(Trigger {
                rule,
                tgd: i,
                source: id.clone(),
                head,
                birth: birth_of(rule, &tgd.slot, id)?,
                key,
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
    /// Declared target constraints (slice 5a); `Constraints::NONE` for none.
    pub constraints: Constraints<'a>,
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
        if !seen.insert(b.null.birth) {
            return Err("two bindings for one null class".into());
        }
        // A class that is not a source-trigger class may be a target-TGD birth
        // (Astra r3 R23): it only exists once the chase fires, so it is
        // validated against the discovered births by `check_target_bindings`.
        if !classes.contains(&b.null.birth) {
            continue;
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

/// After the chase: every binding that is not a source-trigger class must name
/// a target-TGD birth the log actually fires (carrying the bound key). A
/// genuinely unused assignment is rejected here, once discovery is complete;
/// a log that ends in a clash never reached the later births and is exempt.
pub fn check_target_bindings(
    classes: &BTreeSet<D>,
    bindings: &[Bind],
    events: &[MEvent],
) -> Result<(), String> {
    if matches!(events.last(), Some(MEvent::Clash { .. })) {
        return Ok(());
    }
    for b in bindings.iter().filter(|b| !classes.contains(&b.null.birth)) {
        let same_key_sort = matches!(b.null.sort, Sort::Key { .. }) && b.null.sort == b.value.sort;
        let fired = events.iter().any(|e| {
            matches!(e, MEvent::TgdFire { births, .. }
                if births.iter().any(|t| t.birth == b.null.birth && t.key == b.value.text))
        });
        if !same_key_sort || !fired {
            return Err("binding names a null class this goal does not have".into());
        }
    }
    Ok(())
}

/// The key of a target-TGD existential: the operator's bound value when this
/// birth is bound, else the goal-stable generated key.
fn target_key(bindings: &[Bind], prefix: &str, birth: &D) -> (String, bool) {
    match bindings.iter().find(|b| b.null.birth == *birth) {
        Some(b) => (b.value.text.clone(), true),
        None => (generated_key(prefix, birth), false),
    }
}

pub fn class_tables(st: &[StTgd], trigs: &[Trigger]) -> (BTreeSet<D>, BTreeMap<D, String>) {
    // A ground-keyed rule owns no null class: nothing to bind or adopt.
    let classed = || trigs.iter().filter(|t| st[t.tgd].is_existential());
    (
        classed().map(|t| t.birth).collect(),
        classed()
            .map(|t| (t.birth, st[t.tgd].head_relation.clone()))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Shared pure helpers (data transforms; no selection or enumeration logic)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct TargetNullDoc {
    frontier: Env,
    #[serde(with = "digest_hex")]
    rule: D,
    slot: String,
}
impl WireDoc for TargetNullDoc {
    const FORMAT: &'static str = "brix.world.migrate-target-null@1";
}

/// Goal-stable birth of a target-TGD existential: rule, slot and the frontier
/// (the body variables that reach the head). Never a pin or a counter.
pub fn target_birth(rule: D, slot: &str, frontier: &Env) -> Result<D, InputError> {
    doc_digest(&TargetNullDoc {
        frontier: frontier.clone(),
        rule,
        slot: slot.to_owned(),
    })
}

fn order_pair(x: String, y: String) -> (String, String) {
    if x <= y {
        (x, y)
    } else {
        (y, x)
    }
}

/// The least field both rows define with different values: `(field, a, b)`
/// with `a <= b` (F1 value order). Absent fields are not a difference.
/// The violated witness of one EGD with the least canonical encoded Match
/// bytes (`chase::egd_order_key`), shared by the producer and the scan verifier.
fn least_violation(
    id: D,
    a: &PTerm,
    b: &PTerm,
    envs: Vec<Env>,
) -> Result<Option<(Env, String, String)>, MigrateError> {
    type Pick = ((D, Vec<u8>), (Env, String, String));
    let mut best: Option<Pick> = None;
    for env in envs {
        let (Some(x), Some(y)) = (resolve(a, &env), resolve(b, &env)) else {
            continue;
        };
        if x == y {
            continue;
        }
        let key = super::chase::egd_order_key(id, &env)?;
        if best.as_ref().is_none_or(|(old, _)| key < *old) {
            best = Some((key, (env, x, y)));
        }
    }
    Ok(best.map(|(_, v)| v))
}

fn first_difference(existing: &Fields, required: &Fields) -> Option<(String, String, String)> {
    required.iter().find_map(|(k, v)| {
        existing.get(k).filter(|e| *e != v).map(|e| {
            let (a, b) = order_pair(e.clone(), v.clone());
            (k.clone(), a, b)
        })
    })
}

fn under_inputs(origins: &BTreeSet<Origin>) -> bool {
    origins
        .iter()
        .any(|o| matches!(o, Origin::Destination { .. } | Origin::Binding { .. }))
}

/// A staged (demanded) row with its causal record.
#[derive(Clone, Debug)]
struct Staged {
    id: RowId,
    fields: Fields,
    producers: BTreeSet<u64>,
    origins: BTreeSet<Origin>,
}

struct Collision {
    cause: ClashCause,
    a: String,
    b: String,
    origins: BTreeSet<Origin>,
    /// At least one side is a live null: a queued key-FD equality, not a clash.
    mergeable: bool,
}

/// A key-FD disagreement between rows: the position and the ordered values.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FdDiff {
    relation: String,
    key: String,
    field: String,
    a: String,
    b: String,
}

impl Collision {
    fn diff(&self) -> Option<FdDiff> {
        match &self.cause {
            ClashCause::KeyFd {
                relation,
                key,
                field,
            } => Some(FdDiff {
                relation: relation.clone(),
                key: key.clone(),
                field: field.clone(),
                a: self.a.clone(),
                b: self.b.clone(),
            }),
            _ => None,
        }
    }
}

/// `(representative, victim)` of an equality: a rigid value wins, between two
/// nulls the least. `a <= b` in F1 value order.
fn fd_sides(nulls: &BTreeSet<String>, a: &str, b: &str) -> (String, String) {
    if nulls.contains(a) && !nulls.contains(b) {
        (b.to_owned(), a.to_owned())
    } else {
        (a.to_owned(), b.to_owned())
    }
}

/// Every key-FD disagreement between the firing's head rows and the rows
/// already in the target: the least rigid pair (a clash) and the least pair
/// that involves a live null (a queued equality). Rigid pairs take priority.
fn existing_diffs(
    rows: &[ProducedRow],
    lookup: &dyn Fn(&RowId) -> Option<Fields>,
    nulls: &BTreeSet<String>,
) -> (Option<FdDiff>, Option<FdDiff>) {
    let (mut rigid, mut soft): (Option<FdDiff>, Option<FdDiff>) = (None, None);
    for r in rows {
        let Some(existing) = lookup(&r.id) else {
            continue;
        };
        for (f, v) in &r.fields {
            let Some(e) = existing.get(f).filter(|e| *e != v) else {
                continue;
            };
            let (a, b) = order_pair(e.clone(), v.clone());
            let d = FdDiff {
                relation: r.id.relation.clone(),
                key: r.id.key.clone(),
                field: f.clone(),
                a,
                b,
            };
            let slot = if nulls.contains(&d.a) || nulls.contains(&d.b) {
                &mut soft
            } else {
                &mut rigid
            };
            if slot.as_ref().is_none_or(|old| d < *old) {
                *slot = Some(d);
            }
        }
    }
    (rigid, soft)
}

/// Substitute the null key `victim` by `rep` in every staged key and value,
/// merging rows that collide; a collision of rigid values (or with a retained
/// row) is a key-FD clash. The result is sorted by row id.
fn substitute(
    rows: Vec<Staged>,
    victim: &str,
    rep: &str,
    dest: &Rows,
    nulls: &BTreeSet<String>,
) -> (Vec<Staged>, Option<Collision>) {
    let mut out: BTreeMap<RowId, Staged> = BTreeMap::new();
    let mut renamed: BTreeSet<RowId> = BTreeSet::new();
    let mut pending: Option<(FdDiff, Collision)> = None;
    let note = |c: Collision, pending: &mut Option<(FdDiff, Collision)>| {
        if let Some(d) = c.diff() {
            if pending.as_ref().is_none_or(|(old, _)| d < *old) {
                *pending = Some((d, c));
            }
        }
    };
    for mut row in rows {
        let moved = row.id.key == victim;
        if moved {
            row.id.key = rep.to_owned();
            renamed.insert(row.id.clone());
        }
        for v in row.fields.values_mut() {
            if v == victim {
                *v = rep.to_owned();
            }
        }
        match out.get_mut(&row.id) {
            None => {
                out.insert(row.id.clone(), row);
            }
            Some(have) => {
                if let Some((field, a, b)) = first_difference(&have.fields, &row.fields) {
                    let mut origins = have.origins.clone();
                    origins.extend(row.origins.iter().cloned());
                    let c = Collision {
                        mergeable: nulls.contains(&a) || nulls.contains(&b),
                        cause: ClashCause::KeyFd {
                            relation: row.id.relation.clone(),
                            key: row.id.key.clone(),
                            field,
                        },
                        a,
                        b,
                        origins,
                    };
                    if !c.mergeable {
                        return (out.into_values().collect(), Some(c));
                    }
                    note(c, &mut pending);
                    // The disagreeing field keeps the first value; the queued
                    // equality identifies the two, so nothing is lost.
                    for (f, v) in row.fields {
                        have.fields.entry(f).or_insert(v);
                    }
                } else {
                    have.fields.extend(row.fields);
                }
                have.producers.extend(row.producers);
                have.origins.extend(row.origins);
            }
        }
    }
    for id in &renamed {
        let (Some(row), Some(d)) = (out.get(id), dest.get(id)) else {
            continue;
        };
        if let Some((field, a, b)) = first_difference(d, &row.fields) {
            let mut origins = row.origins.clone();
            origins.insert(Origin::Destination { row: id.clone() });
            let c = Collision {
                mergeable: nulls.contains(&a) || nulls.contains(&b),
                cause: ClashCause::KeyFd {
                    relation: id.relation.clone(),
                    key: id.key.clone(),
                    field,
                },
                a,
                b,
                origins,
            };
            if !c.mergeable {
                return (out.into_values().collect(), Some(c));
            }
            note(c, &mut pending);
        }
    }
    (out.into_values().collect(), pending.map(|(_, c)| c))
}

fn st_origin(t: &Trigger) -> Origin {
    Origin::Source {
        rule: t.rule,
        source: t.source.clone(),
    }
}

/// The body variables that reach the head: a TGD's frontier.
fn frontier_of(tgd: &super::migrate_constraints::TargetTgd, env: &Env) -> Env {
    let mut head_vars: BTreeSet<&str> = BTreeSet::new();
    for a in &tgd.head {
        for t in std::iter::once(&a.key).chain(a.fields.values()) {
            if let PTerm::Var { name } = t {
                head_vars.insert(name.as_str());
            }
        }
    }
    env.iter()
        .filter(|(k, _)| head_vars.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// A same-firing key clash: two head atoms force different rigid values on
/// one field of one row.
struct HeadClash {
    relation: String,
    key: String,
    field: String,
    a: String,
    b: String,
    atoms: [u64; 2],
}

/// One key-FD disagreement candidate of a firing's head: the row, the field
/// and the two ordered values, with the head atoms that force them.
type Disagreement = (String, String, String, String, String, [u64; 2]);

enum HeadRows {
    Closed {
        rows: Vec<ProducedRow>,
        merged: BTreeMap<String, String>,
    },
    Clash(HeadClash),
    Equate(FdDiff),
}

/// Close the labelled occurrences of one firing under the key dependency.
/// A provisional null can be identified locally before its birth is logged.
/// An equality between a live null and another established value must be
/// logged and applied to the entire target before looking for the next firing.
fn head_rows(
    tgd: &super::migrate_constraints::TargetTgd,
    env: &Env,
    fresh: &BTreeSet<String>,
    live: &BTreeSet<String>,
    existing: &dyn Fn(&RowId) -> Option<Fields>,
) -> Result<HeadRows, MigrateError> {
    let provisional = |v: &str| fresh.contains(v) && !live.contains(v);
    let is_null = |v: &str| fresh.contains(v) || live.contains(v);
    let bad = || MigrateError::Input(format!("target tgd `{}`: unbound head term", tgd.name));
    let mut occurrences: Vec<(u64, RowId, Fields)> = Vec::new();
    for (i, atom) in tgd.head.iter().enumerate() {
        let id = atom_row(atom, env).ok_or_else(bad)?;
        let mut fields = Fields::new();
        for (f, term) in &atom.fields {
            fields.insert(f.clone(), resolve(term, env).ok_or_else(bad)?);
        }
        occurrences.push((i as u64, id, fields));
    }
    let mut subst: BTreeMap<String, String> = BTreeMap::new();
    let root = |subst: &BTreeMap<String, String>, v: &str| {
        let mut v = v.to_owned();
        while let Some(next) = subst.get(&v) {
            v = next.clone();
        }
        v
    };
    loop {
        // The quotient so far, applied to every key and value.
        let view: Vec<(u64, RowId, Fields)> = occurrences
            .iter()
            .map(|(atom, id, fields)| {
                (
                    *atom,
                    RowId {
                        relation: id.relation.clone(),
                        key: root(&subst, &id.key),
                    },
                    fields
                        .iter()
                        .map(|(f, v)| (f.clone(), root(&subst, v)))
                        .collect::<Fields>(),
                )
            })
            .collect();
        // (relation, key, field) -> value -> least forcing atom.
        let mut forced: BTreeMap<(String, String, String), BTreeMap<String, u64>> = BTreeMap::new();
        for (atom, id, fields) in &view {
            for (f, v) in fields {
                let slot = forced
                    .entry((id.relation.clone(), id.key.clone(), f.clone()))
                    .or_default();
                let at = slot.entry(v.clone()).or_insert(*atom);
                *at = (*at).min(*atom);
            }
        }
        let mut rigid: Option<Disagreement> = None;
        let mut merge: Option<Disagreement> = None;
        for ((relation, key, field), values) in &forced {
            let list: Vec<(&String, &u64)> = values.iter().collect();
            for (x, (va, aa)) in list.iter().enumerate() {
                for (vb, ab) in list.iter().skip(x + 1) {
                    let (lo, hi) = order_pair((*va).clone(), (*vb).clone());
                    let atoms = if *va == &lo {
                        [**aa, **ab]
                    } else {
                        [**ab, **aa]
                    };
                    let cand = (
                        relation.clone(),
                        key.clone(),
                        field.clone(),
                        lo.clone(),
                        hi.clone(),
                        atoms,
                    );
                    let slot = if is_null(&lo) || is_null(&hi) {
                        &mut merge
                    } else {
                        &mut rigid
                    };
                    let order = |c: &Disagreement| {
                        (
                            c.0.clone(),
                            c.1.clone(),
                            c.2.clone(),
                            c.3.clone(),
                            c.4.clone(),
                        )
                    };
                    if slot.as_ref().is_none_or(|old| order(&cand) < order(old)) {
                        *slot = Some(cand);
                    }
                }
            }
            // A null meeting the value of a row already in the target.
            if let Some(have) = existing(&RowId {
                relation: relation.clone(),
                key: key.clone(),
            })
            .and_then(|row| row.get(field).cloned())
            {
                for (v, atom) in values {
                    if *v != have && provisional(v) {
                        let (lo, hi) = order_pair(have.clone(), v.clone());
                        let cand = (
                            relation.clone(),
                            key.clone(),
                            field.clone(),
                            lo,
                            hi,
                            [*atom, *atom],
                        );
                        let order = |c: &Disagreement| {
                            (
                                c.0.clone(),
                                c.1.clone(),
                                c.2.clone(),
                                c.3.clone(),
                                c.4.clone(),
                            )
                        };
                        if merge.as_ref().is_none_or(|old| order(&cand) < order(old)) {
                            merge = Some(cand);
                        }
                    }
                }
            }
        }
        if let Some((relation, key, field, a, b, atoms)) = rigid {
            return Ok(HeadRows::Clash(HeadClash {
                relation,
                key,
                field,
                a,
                b,
                atoms,
            }));
        }
        if let Some((relation, key, field, a, b, _)) = merge {
            let (victim, rep) = match (provisional(&a), provisional(&b)) {
                (true, false) => (a, b),
                (_, true) => (b, a),
                (false, false) => {
                    return Ok(HeadRows::Equate(FdDiff {
                        relation,
                        key,
                        field,
                        a,
                        b,
                    }))
                }
            };
            subst.insert(victim, rep);
            continue;
        }
        // Closed: stage the merged rows.
        let mut out: BTreeMap<RowId, Fields> = BTreeMap::new();
        for (_, id, fields) in view {
            out.entry(id).or_default().extend(fields);
        }
        return Ok(HeadRows::Closed {
            rows: out
                .into_iter()
                .map(|(id, fields)| ProducedRow { id, fields })
                .collect(),
            merged: subst,
        });
    }
}

/// The origins of a same-firing clash: the firing's support plus both head
/// occurrences.
fn head_clash_origins(
    id: D,
    event: u64,
    support: &BTreeSet<Origin>,
    c: &HeadClash,
) -> BTreeSet<Origin> {
    let mut origins = support.clone();
    for atom in c.atoms {
        origins.insert(Origin::Head {
            constraint: id,
            event,
            atom,
        });
    }
    origins
}

/// A pending constraint step (selection key: existential class, rule, tie).
enum Cand {
    St(usize),
    Tgd(usize, Env),
}

type CandKey = (bool, D, Vec<String>);

// ---------------------------------------------------------------------------
// Production chase
// ---------------------------------------------------------------------------

struct Engine<'a, 'b> {
    inp: &'b ChaseInput<'a>,
    trigs: Vec<Trigger>,
    done: Vec<bool>,
    produced: BTreeMap<RowId, Demanded>,
    origins: BTreeMap<RowId, BTreeSet<Origin>>,
    nulls: BTreeSet<String>,
    events: Vec<MEvent>,
    open: Vec<NullClass>,
    conflicts: BTreeSet<MConflict>,
    adopted_atoms: Vec<(RowId, Fields)>,
    denied: Vec<Denied>,
    contradiction: Option<Contradiction>,
    bound: BTreeMap<D, String>,
    adopted: BTreeMap<D, &'b Resolved>,
    /// Constraint ids, in canonical (id) order.
    tgd_ids: Vec<(D, usize)>,
    egd_ids: Vec<(D, usize)>,
    denial_ids: Vec<(D, usize)>,
    /// Target-TGD triggers parked on a generated-key collision.
    blocked: BTreeSet<(usize, Env)>,
}

impl<'a, 'b> Engine<'a, 'b> {
    fn new(inp: &'b ChaseInput<'a>) -> Result<Self, MigrateError> {
        inp.constraints.admit().map_err(MigrateError::Input)?;
        let trigs = triggers(inp.st, inp.origin)?;
        let (classes, rels) = class_tables(inp.st, &trigs);
        check_assignment(&classes, &rels, inp.bindings, inp.adoptions)
            .map_err(MigrateError::Input)?;
        let ids = |f: &mut dyn FnMut() -> Result<Vec<(D, usize)>, InputError>| {
            let mut v = f()?;
            v.sort();
            Ok::<_, InputError>(v)
        };
        let c = inp.constraints;
        let tgd_ids = ids(&mut || {
            c.tgds
                .iter()
                .enumerate()
                .map(|(i, t)| Ok((t.id()?, i)))
                .collect()
        })?;
        let egd_ids = ids(&mut || {
            c.egds
                .iter()
                .enumerate()
                .map(|(i, t)| Ok((t.id()?, i)))
                .collect()
        })?;
        let denial_ids = ids(&mut || {
            c.denials
                .iter()
                .enumerate()
                .map(|(i, t)| Ok((t.id()?, i)))
                .collect()
        })?;
        Ok(Self {
            inp,
            done: vec![false; trigs.len()],
            trigs,
            produced: BTreeMap::new(),
            origins: BTreeMap::new(),
            nulls: BTreeSet::new(),
            events: Vec::new(),
            open: Vec::new(),
            conflicts: BTreeSet::new(),
            adopted_atoms: Vec::new(),
            denied: Vec::new(),
            contradiction: None,
            bound: bind_map(inp.bindings),
            adopted: inp.adoptions.iter().map(|a| (a.birth, a)).collect(),
            tgd_ids,
            egd_ids,
            denial_ids,
            blocked: BTreeSet::new(),
        })
    }

    fn log(&self) -> MigrateLog {
        MigrateLog {
            goal: self.inp.goal.clone(),
            current: self.inp.current,
            bindings: self.inp.bindings.to_vec(),
            adoptions: self.inp.adoption_refs.to_vec(),
            events: self.events.clone(),
        }
    }

    fn stopped(
        &self,
        limit: Limit,
        phase: crate::world::transition_contract::Phase,
        constraint: Option<D>,
    ) -> MigrateError {
        MigrateError::Stopped {
            limit,
            phase,
            constraint,
            partial: Box::new(self.log()),
        }
    }

    fn lookup(&self, row: &RowId) -> Option<Fields> {
        self.produced
            .get(row)
            .map(|d| d.fields.clone())
            .or_else(|| self.inp.dest.get(row).cloned())
    }

    fn origins_of(&self, row: &RowId) -> BTreeSet<Origin> {
        let mut o = self.origins.get(row).cloned().unwrap_or_default();
        if self.inp.dest.contains_key(row) {
            o.insert(Origin::Destination { row: row.clone() });
        }
        o
    }

    fn view(&self) -> BTreeMap<RowId, Fields> {
        let mut v: BTreeMap<RowId, Fields> = self.inp.dest.clone();
        for (id, d) in &self.produced {
            v.entry(id.clone()).or_insert_with(|| d.fields.clone());
        }
        v
    }

    fn stage(
        &mut self,
        row: RowId,
        fields: &Fields,
        ev: u64,
        org: impl IntoIterator<Item = Origin>,
    ) {
        self.produced
            .entry(row.clone())
            .and_modify(|d| {
                d.producers.insert(ev);
                for (k, v) in fields {
                    d.fields.entry(k.clone()).or_insert_with(|| v.clone());
                }
            })
            .or_insert(Demanded {
                id: row.clone(),
                fields: fields.clone(),
                producers: BTreeSet::from([ev]),
            });
        self.origins.entry(row).or_default().extend(org);
    }

    fn witness(&self, rel: &str, head: &Fields) -> Option<RowId> {
        let a = self
            .produced
            .iter()
            .find(|(id, d)| id.relation == rel && contains(&d.fields, head))
            .map(|(id, _)| id.clone());
        let b = self
            .inp
            .dest
            .iter()
            .find(|(id, f)| id.relation == rel && contains(f, head))
            .map(|(id, _)| id.clone());
        match (a, b) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        }
    }

    fn emit_clash(&mut self, cause: ClashCause, a: String, b: String, origins: BTreeSet<Origin>) {
        let event = MEvent::Clash {
            cause,
            a,
            b,
            under_inputs: under_inputs(&origins),
            origins: origins.into_iter().collect(),
        };
        let idx = self.events.len() as u64;
        self.events.push(event.clone());
        let unexamined = self
            .trigs
            .iter()
            .zip(&self.done)
            .filter(|(_, d)| !**d)
            .map(|(t, _)| t.source.clone())
            .collect();
        self.contradiction = Some(Contradiction {
            event: idx,
            clash: event,
            unexamined,
            constraints_unexamined: !self.inp.constraints.is_empty(),
        });
    }

    /// C-8 l.172 / F0 l.253: an active ST firing is charged one firing before
    /// it happens. On exhaustion the chase stops at the prior consistent
    /// checkpoint (the log so far) with the unexamined rule named.
    fn credit(&self, ti: usize, m: &mut Meter) -> Result<(), MigrateError> {
        m.charge(Limit::Firings, 1).map_err(|l| {
            self.stopped(
                l,
                crate::world::transition_contract::Phase::SourceBody,
                Some(self.trigs[ti].rule),
            )
        })
    }

    /// The ST-trigger event (the slice-4 semantics, one trigger at a time).
    fn st_event(&mut self, ti: usize, m: &mut Meter) -> Result<(), MigrateError> {
        m.charge(Limit::Work, 1 + self.inp.dest.len() as u64 / 8)
            .map_err(MigrateError::Limit)?;
        self.done[ti] = true;
        let (rule, source, birth, head, key_term, tgd_i) = {
            let t = &self.trigs[ti];
            (
                t.rule,
                t.source.clone(),
                t.birth,
                t.head.clone(),
                t.key.clone(),
                t.tgd,
            )
        };
        let inp = self.inp;
        let tgd = &inp.st[tgd_i];
        let ev_idx = self.events.len() as u64;
        let rel = tgd.head_relation.clone();
        let src_origin = Origin::Source {
            rule,
            source: source.clone(),
        };
        if let Some(key) = key_term {
            // Existential-free: the head row is fully ground.
            let row = RowId {
                relation: rel.clone(),
                key,
            };
            match self.lookup(&row) {
                None => {
                    self.credit(ti, m)?;
                    self.stage(row.clone(), &head, ev_idx, [src_origin]);
                    self.events.push(MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Source,
                    });
                }
                Some(f) if contains(&f, &head) => {
                    if self.produced.contains_key(&row) {
                        self.stage(row.clone(), &head, ev_idx, [src_origin]);
                    }
                    self.events.push(MEvent::Satisfied {
                        rule,
                        source,
                        birth,
                        witness: row,
                    });
                }
                Some(f) => {
                    if self.st_fd(ti, &row, &f, &head, [src_origin], m)? {
                        return Ok(());
                    }
                    self.conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "ground key is occupied by an incompatible row".into(),
                    });
                    self.events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: head,
                    });
                }
            }
            return Ok(());
        }
        if let Some(a) = self.adopted.get(&birth).copied() {
            m.charge(Limit::Nulls, 1).map_err(MigrateError::Limit)?;
            let row = RowId {
                relation: rel.clone(),
                key: a.value.clone(),
            };
            match self.lookup(&row) {
                Some(f) if !contains(&f, &head) => {
                    if self.st_fd(
                        ti,
                        &row,
                        &f,
                        &head,
                        [src_origin.clone(), Origin::Binding { birth }],
                        m,
                    )? {
                        return Ok(());
                    }
                    self.conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "adopted key is occupied by an incompatible row".into(),
                    });
                    self.events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: head,
                    });
                    return Ok(());
                }
                Some(_) => {
                    if self.produced.contains_key(&row) {
                        self.stage(
                            row.clone(),
                            &head,
                            ev_idx,
                            [src_origin, Origin::Binding { birth }],
                        );
                    }
                }
                None => {
                    self.credit(ti, m)?;
                    self.stage(
                        row.clone(),
                        &head,
                        ev_idx,
                        [src_origin, Origin::Binding { birth }],
                    )
                }
            }
            self.adopted_atoms.push((row.clone(), head));
            self.events.push(MEvent::Adopted {
                rule,
                source,
                birth,
                row,
                adoption: a.adoption.clone(),
            });
            return Ok(());
        }
        if let Some(value) = self.bound.get(&birth).cloned() {
            m.charge(Limit::Nulls, 1).map_err(MigrateError::Limit)?;
            let row = RowId {
                relation: rel.clone(),
                key: value,
            };
            match self.lookup(&row) {
                Some(f) if contains(&f, &head) => {
                    if self.produced.contains_key(&row) {
                        self.stage(
                            row.clone(),
                            &head,
                            ev_idx,
                            [src_origin, Origin::Binding { birth }],
                        );
                    }
                    self.events.push(MEvent::Merge {
                        rule,
                        source,
                        birth,
                        row,
                    });
                }
                Some(f) => {
                    if self.st_fd(
                        ti,
                        &row,
                        &f,
                        &head,
                        [src_origin.clone(), Origin::Binding { birth }],
                        m,
                    )? {
                        return Ok(());
                    }
                    self.conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "bound key is occupied by an incompatible row".into(),
                    });
                    self.events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: head,
                    });
                }
                None => {
                    if self.witness(&rel, &head).is_some() {
                        return Err(MigrateError::Input(
                            "binding names a null class that did not fire (its head has a witness)"
                                .into(),
                        ));
                    }
                    self.credit(ti, m)?;
                    self.stage(
                        row.clone(),
                        &head,
                        ev_idx,
                        [src_origin, Origin::Binding { birth }],
                    );
                    self.events.push(MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Bound,
                    });
                }
            }
            return Ok(());
        }
        if let Some(w) = self.witness(&rel, &head) {
            if self.produced.contains_key(&w) {
                self.stage(w.clone(), &head, ev_idx, [src_origin]);
            }
            self.events.push(MEvent::Satisfied {
                rule,
                source,
                birth,
                witness: w,
            });
            return Ok(());
        }
        match &tgd.key {
            KeyPolicy::Operator => {
                self.open.push(class_of(self.inp.st, &self.trigs[ti]));
                self.events.push(MEvent::Open {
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
                if let Some(f) = self.lookup(&row) {
                    self.conflicts.insert(MConflict {
                        row: row.clone(),
                        reason: "generated key is occupied by an incompatible row".into(),
                    });
                    self.events.push(MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: head,
                    });
                } else {
                    self.credit(ti, m)?;
                    self.nulls.insert(row.key.clone());
                    self.stage(row.clone(), &head, ev_idx, [src_origin]);
                    self.events.push(MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Generated,
                    });
                }
            }
            KeyPolicy::Source { .. } => unreachable!("ground-keyed rules return above"),
        }
        Ok(())
    }

    /// Declared EGDs: the least violated one (constraint id, witness bytes).
    fn next_egd(
        &self,
        view: &BTreeMap<RowId, Fields>,
        m: &mut Meter,
    ) -> Result<Option<(usize, Env, String, String)>, MigrateError> {
        use crate::world::transition_contract::Phase;
        for (id, i) in &self.egd_ids {
            let e = &self.inp.constraints.egds[*i];
            let envs = match_indexed(&e.body, view, &Env::new(), m)
                .map_err(|l| self.stopped(l, Phase::Equality, Some(*id)))?;
            if let Some(found) = least_violation(*id, &e.a, &e.b, envs)? {
                return Ok(Some((*i, found.0, found.1, found.2)));
            }
        }
        Ok(None)
    }

    fn apply_egd(
        &mut self,
        i: usize,
        env: Env,
        a: String,
        b: String,
        m: &mut Meter,
    ) -> Result<(), MigrateError> {
        use crate::world::transition_contract::Phase;
        let inp = self.inp;
        let egd = &inp.constraints.egds[i];
        let id = egd.id()?;
        let (an, bn) = (self.nulls.contains(&a), self.nulls.contains(&b));
        let (x, y) = order_pair(a, b);
        if !an && !bn {
            let mut origins = BTreeSet::new();
            for atom in &egd.body {
                if let Some(r) = atom_row(atom, &env) {
                    origins.extend(self.origins_of(&r));
                }
            }
            self.emit_clash(
                ClashCause::Egd {
                    constraint: id,
                    witness: env,
                },
                x,
                y,
                origins,
            );
            return Ok(());
        }
        // Prefer a rigid representative; between two nulls, the least key.
        let rep = match (self.nulls.contains(&x), self.nulls.contains(&y)) {
            (true, false) => y.clone(),
            _ => x.clone(),
        };
        let victim = if rep == x { y.clone() } else { x.clone() };
        m.charge(Limit::Unions, 1)
            .map_err(|l| self.stopped(l, Phase::Rebuild, Some(id)))?;
        self.events.push(MEvent::Equate {
            constraint: id,
            witness: env,
            a: x,
            b: y,
            representative: rep.clone(),
        });
        self.nulls.remove(&victim);
        let staged: Vec<Staged> = std::mem::take(&mut self.produced)
            .into_values()
            .map(|d| Staged {
                origins: self.origins.get(&d.id).cloned().unwrap_or_default(),
                id: d.id,
                fields: d.fields,
                producers: d.producers,
            })
            .collect();
        self.origins.clear();
        let (rows, collision) = substitute(staged, &victim, &rep, self.inp.dest, &self.nulls);
        for r in rows {
            self.origins.insert(r.id.clone(), r.origins);
            self.produced.insert(
                r.id.clone(),
                Demanded {
                    id: r.id,
                    fields: r.fields,
                    producers: r.producers,
                },
            );
        }
        self.settle(collision, m)
    }

    /// A collision after a substitution: a null-involving one is a queued
    /// key-FD equality and is drained now; only unequal rigid values clash.
    fn settle(
        &mut self,
        mut collision: Option<Collision>,
        m: &mut Meter,
    ) -> Result<(), MigrateError> {
        while let Some(c) = collision.take() {
            match c.diff().filter(|_| c.mergeable) {
                Some(d) => collision = self.fd_merge(d, m)?,
                None => {
                    self.emit_clash(c.cause, c.a, c.b, c.origins);
                }
            }
        }
        Ok(())
    }

    /// An ST head meeting a row already staged by this run (producer): unequal
    /// rigid values are a clash; a live null is a queued key-FD equality, drained
    /// through the same `fd_merge`, after which the trigger fires again.
    /// Returns whether the disagreement was handled.
    fn st_fd<const N: usize>(
        &mut self,
        ti: usize,
        row: &RowId,
        existing: &Fields,
        head: &Fields,
        extra: [Origin; N],
        m: &mut Meter,
    ) -> Result<bool, MigrateError> {
        if !self.produced.contains_key(row) {
            return Ok(false);
        }
        let probe = [ProducedRow {
            id: row.clone(),
            fields: head.clone(),
        }];
        let (rigid, soft) = existing_diffs(&probe, &|_| Some(existing.clone()), &self.nulls);
        if let Some(d) = rigid {
            let mut origins = self.origins_of(row);
            origins.extend(extra);
            self.emit_clash(
                ClashCause::KeyFd {
                    relation: d.relation,
                    key: d.key,
                    field: d.field,
                },
                d.a,
                d.b,
                origins,
            );
            return Ok(true);
        }
        if let Some(d) = soft {
            self.done[ti] = false;
            let collision = self.fd_merge(d, m)?;
            self.settle(collision, m)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// One queued key-FD equality (producer): log it, substitute, and return
    /// the next collision it uncovers.
    fn fd_merge(&mut self, d: FdDiff, m: &mut Meter) -> Result<Option<Collision>, MigrateError> {
        use crate::world::transition_contract::Phase;
        let (rep, victim) = fd_sides(&self.nulls, &d.a, &d.b);
        m.charge(Limit::Unions, 1)
            .map_err(|l| self.stopped(l, Phase::Rebuild, None))?;
        self.events.push(MEvent::FdEquate {
            relation: d.relation,
            key: d.key,
            field: d.field,
            a: d.a,
            b: d.b,
            representative: rep.clone(),
        });
        self.nulls.remove(&victim);
        let staged: Vec<Staged> = std::mem::take(&mut self.produced)
            .into_values()
            .map(|d| Staged {
                origins: self.origins.get(&d.id).cloned().unwrap_or_default(),
                id: d.id,
                fields: d.fields,
                producers: d.producers,
            })
            .collect();
        self.origins.clear();
        let (rows, collision) = substitute(staged, &victim, &rep, self.inp.dest, &self.nulls);
        for r in rows {
            self.origins.insert(r.id.clone(), r.origins);
            self.produced.insert(
                r.id.clone(),
                Demanded {
                    id: r.id,
                    fields: r.fields,
                    producers: r.producers,
                },
            );
        }
        Ok(collision)
    }

    /// One firing of the constraint/ST scheduler; false when saturated.
    fn step(&mut self, m: &mut Meter) -> Result<bool, MigrateError> {
        use crate::world::transition_contract::Phase;
        let cons = self.inp.constraints;
        let mut view: Option<BTreeMap<RowId, Fields>> = None;
        if !cons.egds.is_empty() || !cons.tgds.is_empty() {
            let v = self.view();
            m.charge(Limit::Work, 1 + v.len() as u64 / 8)
                .map_err(|l| self.stopped(l, Phase::Equality, None))?;
            view = Some(v);
        }
        if !cons.egds.is_empty() {
            let v = view.as_ref().expect("view built");
            if let Some((i, env, a, b)) = self.next_egd(v, m)? {
                self.apply_egd(i, env, a, b, m)?;
                return Ok(true);
            }
        }
        // Least active existential-free TGD, else least active existential.
        let mut best: Option<(CandKey, Cand)> = None;
        let mut consider = |key: CandKey, cand: Cand| {
            if best.as_ref().is_none_or(|(k, _)| key < *k) {
                best = Some((key, cand));
            }
        };
        for existential in [false, true] {
            if let Some(ti) = (0..self.trigs.len()).find(|ti| {
                !self.done[*ti] && self.inp.st[self.trigs[*ti].tgd].is_existential() == existential
            }) {
                let t = &self.trigs[ti];
                consider(
                    (
                        existential,
                        t.rule,
                        vec![t.source.relation.clone(), t.source.key.clone()],
                    ),
                    Cand::St(ti),
                );
            }
        }
        if let Some(v) = &view {
            for (id, i) in &self.tgd_ids {
                let tgd = &cons.tgds[*i];
                let envs = match_indexed(&tgd.body, v, &Env::new(), m)
                    .map_err(|l| self.stopped(l, Phase::TargetBody, Some(*id)))?;
                for env in envs {
                    if self.blocked.contains(&(*i, env.clone())) {
                        continue;
                    }
                    let ext = match_indexed(&tgd.head, v, &env, m)
                        .map_err(|l| self.stopped(l, Phase::HeadExtension, Some(*id)))?;
                    if ext.is_empty() {
                        consider(
                            (!tgd.exists.is_empty(), *id, env.values().cloned().collect()),
                            Cand::Tgd(*i, env),
                        );
                        break;
                    }
                }
            }
        }
        match best {
            None => Ok(false),
            Some((_, Cand::St(ti))) => {
                self.st_event(ti, m)?;
                Ok(true)
            }
            Some((_, Cand::Tgd(i, env))) => {
                self.fire_tgd(i, env, m)?;
                Ok(true)
            }
        }
    }

    fn fire_tgd(&mut self, i: usize, env: Env, m: &mut Meter) -> Result<(), MigrateError> {
        use crate::world::transition_contract::Phase;
        let inp = self.inp;
        let tgd = &inp.constraints.tgds[i];
        let id = tgd.id()?;
        m.charge(Limit::Firings, 1)
            .map_err(|l| self.stopped(l, Phase::TargetBody, Some(id)))?;
        let frontier = frontier_of(tgd, &env);
        let mut full = env.clone();
        let mut births = Vec::new();
        let mut fresh: BTreeSet<String> = BTreeSet::new();
        let mut bound_births: Vec<D> = Vec::new();
        for (slot, prefix) in &tgd.exists {
            m.charge(Limit::Nulls, 1)
                .map_err(|l| self.stopped(l, Phase::TargetBody, Some(id)))?;
            let birth = target_birth(id, slot, &frontier)?;
            let (key, is_bound) = target_key(inp.bindings, prefix, &birth);
            if is_bound {
                bound_births.push(birth);
            } else {
                fresh.insert(key.clone());
            }
            full.insert(slot.clone(), key.clone());
            births.push(TargetBirth {
                slot: slot.clone(),
                birth,
                key,
            });
        }
        let ev_idx = self.events.len() as u64;
        let mut support: BTreeSet<Origin> = BTreeSet::from([Origin::Derived {
            constraint: id,
            event: ev_idx,
        }]);
        support.extend(
            bound_births
                .iter()
                .map(|birth| Origin::Binding { birth: *birth }),
        );
        for atom in &tgd.body {
            if let Some(r) = atom_row(atom, &env) {
                support.extend(self.origins_of(&r));
            }
        }
        let (rows, merged) = match head_rows(tgd, &full, &fresh, &self.nulls, &|r| self.lookup(r))?
        {
            HeadRows::Closed { rows, merged } => (rows, merged),
            HeadRows::Equate(d) => {
                let collision = self.fd_merge(d, m)?;
                return self.settle(collision, m);
            }
            HeadRows::Clash(c) => {
                let origins = head_clash_origins(id, ev_idx, &support, &c);
                self.emit_clash(
                    ClashCause::KeyFd {
                        relation: c.relation,
                        key: c.key,
                        field: c.field,
                    },
                    c.a,
                    c.b,
                    origins,
                );
                return Ok(());
            }
        };
        births.retain(|b| !merged.contains_key(&b.key));
        // A generated key that is physically occupied is a binding conflict,
        // not a contradiction: the null class is retained (F3 l.461).
        for r in &rows {
            if !births
                .iter()
                .any(|b| fresh.contains(&b.key) && b.key == r.id.key)
            {
                continue;
            }
            if let Some(existing) = self.lookup(&r.id) {
                if first_difference(&existing, &r.fields).is_some() {
                    self.conflicts.insert(MConflict {
                        row: r.id.clone(),
                        reason: "generated key of a target tgd existential is occupied by an incompatible row".into(),
                    });
                    self.blocked.insert((i, env.clone()));
                    self.events.push(MEvent::TgdConflict {
                        constraint: id,
                        witness: env,
                        row: r.id.clone(),
                        existing,
                        required: r.fields.clone(),
                    });
                    return Ok(());
                }
            }
        }
        let (rigid, soft) = existing_diffs(&rows, &|r| self.lookup(r), &self.nulls);
        if let Some(d) = rigid {
            let row = RowId {
                relation: d.relation.clone(),
                key: d.key.clone(),
            };
            let mut origins = self.origins_of(&row);
            origins.extend(support.iter().cloned());
            self.emit_clash(
                ClashCause::KeyFd {
                    relation: d.relation,
                    key: d.key,
                    field: d.field,
                },
                d.a,
                d.b,
                origins,
            );
            return Ok(());
        }
        if let Some(d) = soft {
            let collision = self.fd_merge(d, m)?;
            return self.settle(collision, m);
        }
        for b in births.iter().filter(|b| fresh.contains(&b.key)) {
            self.nulls.insert(b.key.clone());
        }
        for r in &rows {
            self.stage(r.id.clone(), &r.fields, ev_idx, support.iter().cloned());
        }
        self.events.push(MEvent::TgdFire {
            constraint: id,
            witness: env,
            produced: rows,
            births,
        });
        Ok(())
    }

    /// Denials, once the target is saturated: every match, in canonical order.
    fn deny(&mut self, m: &mut Meter) -> Result<(), MigrateError> {
        use crate::world::transition_contract::Phase;
        if self.inp.constraints.denials.is_empty() {
            return Ok(());
        }
        let v = self.view();
        for (id, i) in self.denial_ids.clone() {
            let d = &self.inp.constraints.denials[i];
            let envs = match_indexed(&d.body, &v, &Env::new(), m)
                .map_err(|l| self.stopped(l, Phase::TargetBody, Some(id)))?;
            for env in envs {
                self.denied.push(Denied {
                    constraint: id,
                    name: d.name.clone(),
                    witness: env.clone(),
                });
                self.events.push(MEvent::Denied {
                    constraint: id,
                    witness: env,
                });
            }
        }
        Ok(())
    }
}

/// Production chase: C-6 scheduling, one event at a time, indexed matching.
/// The verifier re-derives every event independently.
pub fn migrate_chase(inp: &ChaseInput, m: &mut Meter) -> Result<MigrateOut, MigrateError> {
    let mut eng = Engine::new(inp)?;
    while eng.contradiction.is_none() && eng.step(m)? {}
    if eng.contradiction.is_none() {
        eng.deny(m)?;
    }
    let log = eng.log();
    if eng.contradiction.is_none() {
        let (ids, _) = class_tables(inp.st, &eng.trigs);
        check_target_bindings(&ids, inp.bindings, &log.events).map_err(MigrateError::Input)?;
    }
    let classes = eng
        .trigs
        .iter()
        .filter(|t| inp.st[t.tgd].is_existential())
        .map(|t| class_of(inp.st, t))
        .collect();
    Ok(MigrateOut {
        log,
        demanded: eng.produced.into_values().collect(),
        open: eng.open,
        conflicts: eng.conflicts.into_iter().collect(),
        classes,
        adopted: eng.adopted_atoms,
        denied: eng.denied,
        contradiction: eng.contradiction,
    })
}

// ---------------------------------------------------------------------------
// Independent verifier
// ---------------------------------------------------------------------------

/// The state a replay derives from a log, and what it concluded.
#[derive(Clone, Debug)]
pub struct Replayed {
    pub demanded: Vec<Demanded>,
    pub denied: Vec<Denied>,
    /// The terminal clash, if the log ends in one.
    pub clash: Option<MEvent>,
}

struct Replay<'a, 'b> {
    inp: &'b ChaseInput<'a>,
    trigs: Vec<Trigger>,
    done: Vec<bool>,
    staged: Vec<Staged>,
    nulls: BTreeSet<String>,
    next_idx: u64,
    denied_emitted: usize,
    pending_clash: Option<Collision>,
    clash: Option<MEvent>,
    blocked: BTreeSet<(usize, Env)>,
}

impl<'a, 'b> Replay<'a, 'b> {
    fn find_row(&self, id: &RowId) -> Option<Fields> {
        for d in &self.staged {
            if d.id == *id {
                return Some(d.fields.clone());
            }
        }
        self.inp
            .dest
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, f)| f.clone())
    }

    fn find_witness(&self, rel: &str, head: &Fields) -> Option<RowId> {
        let mut best: Option<RowId> = None;
        for d in &self.staged {
            if d.id.relation == rel && contains(&d.fields, head) {
                best = Some(best.map_or(d.id.clone(), |b| b.min(d.id.clone())));
            }
        }
        for (i, f) in self.inp.dest.iter() {
            if i.relation == rel && contains(f, head) {
                best = Some(best.map_or(i.clone(), |b| b.min(i.clone())));
            }
        }
        best
    }

    fn origins_of(&self, row: &RowId) -> BTreeSet<Origin> {
        let mut o: BTreeSet<Origin> = self
            .staged
            .iter()
            .filter(|s| s.id == *row)
            .flat_map(|s| s.origins.iter().cloned())
            .collect();
        if self.inp.dest.iter().any(|(i, _)| i == row) {
            o.insert(Origin::Destination { row: row.clone() });
        }
        o
    }

    fn rows(&self) -> Vec<(RowId, Fields)> {
        let mut out: Vec<(RowId, Fields)> = self
            .inp
            .dest
            .iter()
            .map(|(i, f)| (i.clone(), f.clone()))
            .collect();
        for s in &self.staged {
            if !out.iter().any(|(i, _)| *i == s.id) {
                out.push((s.id.clone(), s.fields.clone()));
            }
        }
        out
    }

    fn add(&mut self, id: &RowId, fields: &Fields, ev: u64, org: Vec<Origin>) {
        if let Some(d) = self.staged.iter_mut().find(|d| d.id == *id) {
            d.producers.insert(ev);
            for (k, v) in fields {
                d.fields.entry(k.clone()).or_insert_with(|| v.clone());
            }
            d.origins.extend(org);
        } else {
            self.staged.push(Staged {
                id: id.clone(),
                fields: fields.clone(),
                producers: BTreeSet::from([ev]),
                origins: org.into_iter().collect(),
            });
        }
    }

    fn clash_event(
        &mut self,
        cause: ClashCause,
        a: String,
        b: String,
        origins: BTreeSet<Origin>,
    ) -> MEvent {
        let ev = MEvent::Clash {
            cause,
            a,
            b,
            under_inputs: under_inputs(&origins),
            origins: origins.into_iter().collect(),
        };
        self.clash = Some(ev.clone());
        ev
    }

    /// Derive (and apply) the unique next event, or `None` at saturation.
    fn next(&mut self, m: &mut Meter) -> Result<Option<MEvent>, MigrateError> {
        if self.clash.is_some() {
            return Ok(None);
        }
        let k = self.next_idx;
        if let Some(c) = self.pending_clash.take() {
            let ev = match c.diff().filter(|_| c.mergeable) {
                Some(d) => self.fd_event(d, m)?,
                None => self.clash_event(c.cause, c.a, c.b, c.origins),
            };
            self.next_idx += 1;
            return Ok(Some(ev));
        }
        let cons = self.inp.constraints;
        let mut rows: Option<Vec<(RowId, Fields)>> = None;
        if !cons.egds.is_empty() || !cons.tgds.is_empty() {
            let r = self.rows();
            m.charge(Limit::Work, 1 + r.len() as u64 / 8)
                .map_err(MigrateError::Limit)?;
            rows = Some(r);
        }
        // Constraint ids in canonical order (recomputed, not shared state).
        let sorted = |ids: Vec<D>| {
            let mut v: Vec<(D, usize)> = ids.into_iter().enumerate().map(|(i, d)| (d, i)).collect();
            v.sort();
            v
        };
        let egd_ids = sorted(cons.egds.iter().map(|e| e.id()).collect::<Result<_, _>>()?);
        let tgd_ids = sorted(cons.tgds.iter().map(|e| e.id()).collect::<Result<_, _>>()?);
        // (3) violated declared EGDs.
        if let Some(r) = &rows {
            for (id, i) in &egd_ids {
                let e = &cons.egds[*i];
                let envs = match_scan(&e.body, r, &Env::new(), m).map_err(MigrateError::Limit)?;
                if let Some((env, a, b)) = least_violation(*id, &e.a, &e.b, envs)? {
                    self.next_idx += 1;
                    return Ok(Some(self.egd_event(*id, *i, env, a, b)));
                }
            }
        }
        // Least active existential-free TGD, then least active existential.
        let mut cands: Vec<(CandKey, Cand)> = Vec::new();
        for existential in [false, true] {
            for ti in 0..self.trigs.len() {
                let t = &self.trigs[ti];
                if !self.done[ti] && self.inp.st[t.tgd].is_existential() == existential {
                    cands.push((
                        (
                            existential,
                            t.rule,
                            vec![t.source.relation.clone(), t.source.key.clone()],
                        ),
                        Cand::St(ti),
                    ));
                    break;
                }
            }
        }
        if let Some(r) = &rows {
            for (id, i) in &tgd_ids {
                let tgd = &cons.tgds[*i];
                for env in match_scan(&tgd.body, r, &Env::new(), m).map_err(MigrateError::Limit)? {
                    if self.blocked.contains(&(*i, env.clone())) {
                        continue;
                    }
                    if match_scan(&tgd.head, r, &env, m)
                        .map_err(MigrateError::Limit)?
                        .is_empty()
                    {
                        cands.push((
                            (!tgd.exists.is_empty(), *id, env.values().cloned().collect()),
                            Cand::Tgd(*i, env),
                        ));
                        break;
                    }
                }
            }
        }
        cands.sort_by(|a, b| a.0.cmp(&b.0));
        match cands.into_iter().next() {
            Some((_, Cand::St(ti))) => {
                let ev = self.st_derive(ti, k, m)?;
                self.next_idx += 1;
                Ok(Some(ev))
            }
            Some((_, Cand::Tgd(i, env))) => {
                let ev = self.tgd_derive(i, env, k, m)?;
                self.next_idx += 1;
                Ok(Some(ev))
            }
            None => {
                // Saturated: denials, in (constraint id, witness) order.
                let mut all: Vec<(D, Env)> = Vec::new();
                if !cons.denials.is_empty() {
                    let r = self.rows();
                    for (id, i) in sorted(
                        cons.denials
                            .iter()
                            .map(|d| d.id())
                            .collect::<Result<_, _>>()?,
                    ) {
                        for env in match_scan(&cons.denials[i].body, &r, &Env::new(), m)
                            .map_err(MigrateError::Limit)?
                        {
                            all.push((id, env));
                        }
                    }
                }
                if let Some((id, env)) = all.get(self.denied_emitted) {
                    self.denied_emitted += 1;
                    self.next_idx += 1;
                    return Ok(Some(MEvent::Denied {
                        constraint: *id,
                        witness: env.clone(),
                    }));
                }
                Ok(None)
            }
        }
    }

    /// Replay of `Engine::st_fd`: a clash event, or the queued FdEquate (the
    /// trigger stays active), or `None` when the row is not staged by this run.
    fn st_fd<const N: usize>(
        &mut self,
        ti: usize,
        row: &RowId,
        existing: &Fields,
        head: &Fields,
        extra: [Origin; N],
        m: &mut Meter,
    ) -> Result<Option<MEvent>, MigrateError> {
        if !self.staged.iter().any(|d| d.id == *row) {
            return Ok(None);
        }
        let probe = [ProducedRow {
            id: row.clone(),
            fields: head.clone(),
        }];
        let (rigid, soft) = existing_diffs(&probe, &|_| Some(existing.clone()), &self.nulls);
        if let Some(d) = rigid {
            let mut origins = self.origins_of(row);
            origins.extend(extra);
            return Ok(Some(self.clash_event(
                ClashCause::KeyFd {
                    relation: d.relation,
                    key: d.key,
                    field: d.field,
                },
                d.a,
                d.b,
                origins,
            )));
        }
        if let Some(d) = soft {
            self.done[ti] = false;
            return Ok(Some(self.fd_event(d, m)?));
        }
        Ok(None)
    }

    /// One queued key-FD equality (replay): the same step as `fd_merge`.
    fn fd_event(&mut self, d: FdDiff, m: &mut Meter) -> Result<MEvent, MigrateError> {
        let (rep, victim) = fd_sides(&self.nulls, &d.a, &d.b);
        m.charge(Limit::Unions, 1).map_err(MigrateError::Limit)?;
        self.nulls.remove(&victim);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &victim,
            &rep,
            self.inp.dest,
            &self.nulls,
        );
        self.staged = rows;
        self.pending_clash = collision;
        Ok(MEvent::FdEquate {
            relation: d.relation,
            key: d.key,
            field: d.field,
            a: d.a,
            b: d.b,
            representative: rep,
        })
    }

    fn egd_event(&mut self, id: D, i: usize, env: Env, a: String, b: String) -> MEvent {
        let inp = self.inp;
        let egd = &inp.constraints.egds[i];
        let (an, bn) = (self.nulls.contains(&a), self.nulls.contains(&b));
        let (x, y) = order_pair(a, b);
        if !an && !bn {
            let mut origins = BTreeSet::new();
            for atom in &egd.body {
                if let Some(r) = atom_row(atom, &env) {
                    origins.extend(self.origins_of(&r));
                }
            }
            return self.clash_event(
                ClashCause::Egd {
                    constraint: id,
                    witness: env,
                },
                x,
                y,
                origins,
            );
        }
        let rep = if self.nulls.contains(&x) && !self.nulls.contains(&y) {
            y.clone()
        } else {
            x.clone()
        };
        let victim = if rep == x { y.clone() } else { x.clone() };
        self.nulls.remove(&victim);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &victim,
            &rep,
            self.inp.dest,
            &self.nulls,
        );
        self.staged = rows;
        self.pending_clash = collision;
        MEvent::Equate {
            constraint: id,
            witness: env,
            a: x,
            b: y,
            representative: rep,
        }
    }

    fn tgd_derive(
        &mut self,
        i: usize,
        env: Env,
        k: u64,
        m: &mut Meter,
    ) -> Result<MEvent, MigrateError> {
        let inp = self.inp;
        let tgd = &inp.constraints.tgds[i];
        let id = tgd.id()?;
        let frontier = frontier_of(tgd, &env);
        let mut full = env.clone();
        let mut births = Vec::new();
        let mut fresh: BTreeSet<String> = BTreeSet::new();
        let mut bound_births: Vec<D> = Vec::new();
        for (slot, prefix) in &tgd.exists {
            let birth = target_birth(id, slot, &frontier)?;
            let (key, is_bound) = target_key(inp.bindings, prefix, &birth);
            if is_bound {
                bound_births.push(birth);
            } else {
                fresh.insert(key.clone());
            }
            full.insert(slot.clone(), key.clone());
            births.push(TargetBirth {
                slot: slot.clone(),
                birth,
                key,
            });
        }
        let mut support: BTreeSet<Origin> = BTreeSet::from([Origin::Derived {
            constraint: id,
            event: k,
        }]);
        support.extend(
            bound_births
                .iter()
                .map(|birth| Origin::Binding { birth: *birth }),
        );
        for atom in &tgd.body {
            if let Some(r) = atom_row(atom, &env) {
                support.extend(self.origins_of(&r));
            }
        }
        let (rows, merged) =
            match head_rows(tgd, &full, &fresh, &self.nulls, &|r| self.find_row(r))? {
                HeadRows::Closed { rows, merged } => (rows, merged),
                HeadRows::Equate(d) => {
                    return self.fd_event(d, m);
                }
                HeadRows::Clash(c) => {
                    let origins = head_clash_origins(id, k, &support, &c);
                    return Ok(self.clash_event(
                        ClashCause::KeyFd {
                            relation: c.relation,
                            key: c.key,
                            field: c.field,
                        },
                        c.a,
                        c.b,
                        origins,
                    ));
                }
            };
        births.retain(|b| !merged.contains_key(&b.key));
        for r in &rows {
            if !births
                .iter()
                .any(|b| fresh.contains(&b.key) && b.key == r.id.key)
            {
                continue;
            }
            if let Some(existing) = self.find_row(&r.id) {
                if first_difference(&existing, &r.fields).is_some() {
                    self.blocked.insert((i, env.clone()));
                    return Ok(MEvent::TgdConflict {
                        constraint: id,
                        witness: env,
                        row: r.id.clone(),
                        existing,
                        required: r.fields.clone(),
                    });
                }
            }
        }
        let (rigid, soft) = existing_diffs(&rows, &|r| self.find_row(r), &self.nulls);
        if let Some(d) = rigid {
            let row = RowId {
                relation: d.relation.clone(),
                key: d.key.clone(),
            };
            let mut origins = self.origins_of(&row);
            origins.extend(support.iter().cloned());
            return Ok(self.clash_event(
                ClashCause::KeyFd {
                    relation: d.relation,
                    key: d.key,
                    field: d.field,
                },
                d.a,
                d.b,
                origins,
            ));
        }
        if let Some(d) = soft {
            return self.fd_event(d, m);
        }
        for b in births.iter().filter(|b| fresh.contains(&b.key)) {
            self.nulls.insert(b.key.clone());
        }
        for r in &rows {
            self.add(&r.id, &r.fields, k, support.iter().cloned().collect());
        }
        Ok(MEvent::TgdFire {
            constraint: id,
            witness: env,
            produced: rows,
            births,
        })
    }

    fn st_derive(&mut self, ti: usize, k: u64, m: &mut Meter) -> Result<MEvent, MigrateError> {
        m.charge(Limit::Work, 1 + self.inp.dest.len() as u64 / 8)
            .map_err(MigrateError::Limit)?;
        self.done[ti] = true;
        let inp = self.inp;
        let t = &self.trigs[ti];
        let tgd = &inp.st[t.tgd];
        let rel = tgd.head_relation.clone();
        let head = t.head.clone();
        let (rule, source, birth) = (t.rule, t.source.clone(), t.birth);
        let src_origin = st_origin(t);
        let bind_origin = Origin::Binding { birth };
        let t_key = t.key.clone();
        if let Some(key) = t_key {
            let row = RowId { relation: rel, key };
            return Ok(match self.find_row(&row) {
                None => {
                    m.charge(Limit::Firings, 1).map_err(MigrateError::Limit)?;
                    self.add(&row, &head, k, vec![src_origin]);
                    MEvent::Fire {
                        rule,
                        source,
                        birth,
                        row,
                        mode: Mode::Source,
                    }
                }
                Some(f) if contains(&f, &head) => {
                    if self.staged.iter().any(|d| d.id == row) {
                        self.add(&row, &head, k, vec![src_origin]);
                    }
                    MEvent::Satisfied {
                        rule,
                        source,
                        birth,
                        witness: row,
                    }
                }
                Some(f) => match self.st_fd(ti, &row, &f, &head, [src_origin.clone()], m)? {
                    Some(ev) => ev,
                    None => MEvent::Conflict {
                        rule,
                        source,
                        birth,
                        row,
                        existing: f,
                        required: head,
                    },
                },
            });
        }
        Ok(
            if let Some(a) = self.inp.adoptions.iter().find(|a| a.birth == birth) {
                let row = RowId {
                    relation: rel,
                    key: a.value.clone(),
                };
                match self.find_row(&row) {
                    Some(f) if !contains(&f, &head) => {
                        match self.st_fd(
                            ti,
                            &row,
                            &f,
                            &head,
                            [src_origin.clone(), bind_origin.clone()],
                            m,
                        )? {
                            Some(ev) => ev,
                            None => MEvent::Conflict {
                                rule,
                                source,
                                birth,
                                row,
                                existing: f,
                                required: head,
                            },
                        }
                    }
                    Some(_) => {
                        if self.staged.iter().any(|d| d.id == row) {
                            self.add(&row, &head, k, vec![src_origin, bind_origin]);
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
                        m.charge(Limit::Firings, 1).map_err(MigrateError::Limit)?;
                        self.add(&row, &head, k, vec![src_origin, bind_origin]);
                        MEvent::Adopted {
                            rule,
                            source,
                            birth,
                            row,
                            adoption: a.adoption.clone(),
                        }
                    }
                }
            } else if let Some(b) = self.inp.bindings.iter().find(|b| b.null.birth == birth) {
                let row = RowId {
                    relation: rel.clone(),
                    key: b.value.text.clone(),
                };
                match self.find_row(&row) {
                    Some(f) if contains(&f, &head) => {
                        if self.staged.iter().any(|d| d.id == row) {
                            self.add(&row, &head, k, vec![src_origin, bind_origin]);
                        }
                        MEvent::Merge {
                            rule,
                            source,
                            birth,
                            row,
                        }
                    }
                    Some(f) => {
                        match self.st_fd(
                            ti,
                            &row,
                            &f,
                            &head,
                            [src_origin.clone(), bind_origin.clone()],
                            m,
                        )? {
                            Some(ev) => ev,
                            None => MEvent::Conflict {
                                rule,
                                source,
                                birth,
                                row,
                                existing: f,
                                required: head,
                            },
                        }
                    }
                    None => {
                        if self.find_witness(&rel, &head).is_some() {
                            return Err(MigrateError::Input(
                                "binding names a null class that did not fire".into(),
                            ));
                        }
                        m.charge(Limit::Firings, 1).map_err(MigrateError::Limit)?;
                        self.add(&row, &head, k, vec![src_origin, bind_origin]);
                        MEvent::Fire {
                            rule,
                            source,
                            birth,
                            row,
                            mode: Mode::Bound,
                        }
                    }
                }
            } else if let Some(w) = self.find_witness(&rel, &head) {
                if self.staged.iter().any(|d| d.id == w) {
                    self.add(&w, &head, k, vec![src_origin]);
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
                            relation: rel,
                            key: generated_key(prefix, &birth),
                        };
                        match self.find_row(&row) {
                            Some(f) => MEvent::Conflict {
                                rule,
                                source,
                                birth,
                                row,
                                existing: f,
                                required: head,
                            },
                            None => {
                                m.charge(Limit::Firings, 1).map_err(MigrateError::Limit)?;
                                self.nulls.insert(row.key.clone());
                                self.add(&row, &head, k, vec![src_origin]);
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
                    KeyPolicy::Source { .. } => unreachable!("ground-keyed rules return above"),
                }
            },
        )
    }
}

/// Independent verification of a log: the unique next event is re-derived
/// from the replayed prefix with linear scans (no index, no shared selection
/// or enumeration code), compared with the log, and the log must end exactly
/// at saturation (or at its terminal clash). Returns what the replay derived.
pub fn verify_migrate_run(
    inp: &ChaseInput,
    log: &MigrateLog,
    m: &mut Meter,
) -> Result<Replayed, MigrateError> {
    if log.goal != inp.goal
        || log.current != inp.current
        || log.bindings != inp.bindings
        || log.adoptions != inp.adoption_refs
    {
        return Err(MigrateError::Input("log is for another intent".into()));
    }
    inp.constraints.admit().map_err(MigrateError::Input)?;
    let trigs = triggers(inp.st, inp.origin)?;
    let (classes, rels) = class_tables(inp.st, &trigs);
    check_assignment(&classes, &rels, inp.bindings, inp.adoptions).map_err(MigrateError::Input)?;
    let mut rep = Replay {
        inp,
        done: vec![false; trigs.len()],
        trigs,
        staged: Vec::new(),
        nulls: BTreeSet::new(),
        next_idx: 0,
        denied_emitted: 0,
        pending_clash: None,
        clash: None,
        blocked: BTreeSet::new(),
    };
    let mut denied = Vec::new();
    for (k, ev) in log.events.iter().enumerate() {
        let Some(expected) = rep.next(m)? else {
            return Err(MigrateError::Input("log has events past saturation".into()));
        };
        if &expected != ev {
            return Err(MigrateError::Input(format!(
                "log event {k} is not the canonical next event"
            )));
        }
        if let MEvent::Denied {
            constraint,
            witness,
        } = &expected
        {
            let name = inp
                .constraints
                .denials
                .iter()
                .find(|d| d.id().ok() == Some(*constraint))
                .map(|d| d.name.clone())
                .unwrap_or_default();
            denied.push(Denied {
                constraint: *constraint,
                name,
                witness: witness.clone(),
            });
        }
    }
    if rep.next(m)?.is_some() {
        return Err(MigrateError::Input(
            "log stops before every trigger has fired or been satisfied".into(),
        ));
    }
    if rep.clash.is_none() {
        check_target_bindings(&classes, inp.bindings, &log.events).map_err(MigrateError::Input)?;
    }
    let mut demanded: Vec<Demanded> = rep
        .staged
        .into_iter()
        .map(|s| Demanded {
            id: s.id,
            fields: s.fields,
            producers: s.producers,
        })
        .collect();
    demanded.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Replayed {
        demanded,
        denied,
        clash: rep.clash,
    })
}

/// [`verify_migrate_run`], returning only the demanded rows.
pub fn verify_migrate_log(
    inp: &ChaseInput,
    log: &MigrateLog,
    m: &mut Meter,
) -> Result<Vec<Demanded>, MigrateError> {
    verify_migrate_run(inp, log, m).map(|r| r.demanded)
}

/// Canonical text of a null class for residual reports.
pub fn class_label(c: &NullClass) -> String {
    format!(
        "{}:{}:{}/{}",
        c.relation, c.slot, c.source.relation, c.source.key
    )
}
