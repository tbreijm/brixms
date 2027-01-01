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

use super::chase::{encode_generated_doc, NullDoc};
use super::execute::Bind;
use super::migrate_constraints::{
    atom_row, field_sort, match_indexed, match_scan, resolve, Constraints, EgdOrder, Env, Fields,
    PAtom, PTerm, TargetBirthProfile, TargetTgd,
};
use super::plot::RefutationProfile;
use crate::world::transition_contract::{
    compare_const_text, digest_hex, doc_digest, doc_digest_of_bytes, doc_ref, Const, InputError,
    Limit, Meter, Null, Pin, Ref, Run, Sort, Value, WireDoc, D,
};
use crate::world::transition_preview::{PathEquation, RowId, Rows, Schema};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

mod equations;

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
#[serde(deny_unknown_fields)]
pub struct EquationWitness {
    #[serde(with = "digest_hex")]
    pub equation: D,
    pub source: RowId,
    pub left: Vec<RowId>,
    pub right: Vec<RowId>,
}

impl EquationWitness {
    fn origins(&self, mut origins_of: impl FnMut(&RowId) -> BTreeSet<Origin>) -> BTreeSet<Origin> {
        self.left
            .iter()
            .chain(&self.right)
            .flat_map(&mut origins_of)
            .collect()
    }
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
    /// A fully defined catalogue equation equates distinct rigid endpoints.
    Equation { witness: EquationWitness },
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
    /// A fully defined catalogue equation identifies its endpoints.
    PathEquate {
        witness: EquationWitness,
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
    pub refutation_profile: RefutationProfile,
    pub egd_order: EgdOrder,
    pub target_births: TargetBirthProfile,
    pub schema: &'a Schema,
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

pub(super) fn check_trace_fragment(
    schema: &Schema,
    st: &[StTgd],
    constraints: Constraints<'_>,
) -> Result<(), String> {
    check_trace_source_rules(schema, st, constraints)?;
    for egd in constraints.egds {
        egd.trace_sorts(schema)?;
    }
    Ok(())
}

fn check_trace_source_rules(
    schema: &Schema,
    st: &[StTgd],
    constraints: Constraints<'_>,
) -> Result<(), String> {
    use crate::world::transition_preview::AttrType;

    if !constraints.tgds.is_empty() || !constraints.denials.is_empty() {
        return Err("Lean trace requires source rules and key EGDs".into());
    }
    for rule in st {
        let relation = schema
            .relations
            .get(&rule.head_relation)
            .ok_or("Lean trace source rule has an unknown head relation")?;
        if matches!(rule.key, KeyPolicy::Operator)
            || rule
                .fields
                .keys()
                .any(|f| relation.attributes.get(f) != Some(&AttrType::Str))
        {
            return Err(format!(
                "source rule `{}`: Lean trace requires source or Skolem keys and Str head fields",
                rule.name
            ));
        }
    }
    Ok(())
}

/// A live null label must be disjoint from rigid values that a rule can
/// test, project or copy into a key position. Physical occupation of the
/// original generated key retains its existing conflict semantics.
struct ReservedLabels {
    rigid: BTreeMap<Sort, BTreeSet<String>>,
    mixed_sorts: bool,
    avoid_occupied: bool,
}

impl ReservedLabels {
    fn new(
        inp: &ChaseInput<'_>,
        trigs: &[Trigger],
        egd_sorts: &[(Sort, Sort)],
        meter: &mut Meter,
    ) -> Result<Self, MigrateError> {
        let avoid_occupied = inp.refutation_profile == RefutationProfile::LeanTraceV1;
        if avoid_occupied {
            if !inp.bindings.is_empty()
                || !inp.adoptions.is_empty()
                || !inp.adoption_refs.is_empty()
            {
                return Err(MigrateError::Input(
                    "Lean trace requires an unbound intent".into(),
                ));
            }
            check_trace_fragment(inp.schema, inp.st, inp.constraints)
                .map_err(MigrateError::Input)?;
        }
        let schema = inp.schema;
        let uses_mixed_sorts = |atoms: Vec<&PAtom>| {
            let mut sorts = BTreeMap::new();
            atoms
                .into_iter()
                .flat_map(|atom| atom.positions(schema))
                .any(|(term, sort)| {
                    matches!(term, PTerm::Var { name }
                    if sorts.insert(name, sort.clone()).is_some_and(|prior| prior != sort))
                })
        };
        let c = inp.constraints;
        let mixed_sorts = egd_sorts.iter().any(|(a, b)| a != b)
            || c.tgds
                .iter()
                .any(|r| uses_mixed_sorts(r.body.iter().chain(&r.head).collect()))
            || c.egds
                .iter()
                .any(|r| uses_mixed_sorts(r.body.iter().collect()))
            || c.denials
                .iter()
                .any(|r| uses_mixed_sorts(r.body.iter().collect()));
        let mut rigid: BTreeMap<Sort, BTreeSet<String>> = BTreeMap::new();
        if inp
            .st
            .iter()
            .any(|r| matches!(r.key, KeyPolicy::Skolem { .. }))
            || inp.constraints.tgds.iter().any(|r| !r.exists.is_empty())
        {
            let mut add = |sort, text: &String| {
                rigid.entry(sort).or_default().insert(text.clone());
            };
            for (id, fields) in inp.dest {
                meter
                    .charge(Limit::Work, 1 + fields.len() as u64)
                    .map_err(MigrateError::Limit)?;
                add(
                    Sort::Key {
                        relation: id.relation.clone(),
                    },
                    &id.key,
                );
                for (field, value) in fields {
                    add(field_sort(schema, &id.relation, field), value);
                }
            }
            let adoption_keys: BTreeMap<_, _> =
                inp.adoptions.iter().map(|a| (a.birth, &a.value)).collect();
            for trigger in trigs {
                let relation = &inp.st[trigger.tgd].head_relation;
                meter
                    .charge(Limit::Work, 1 + trigger.head.len() as u64)
                    .map_err(MigrateError::Limit)?;
                for value in trigger
                    .key
                    .iter()
                    .chain(adoption_keys.get(&trigger.birth).copied())
                {
                    add(
                        Sort::Key {
                            relation: relation.clone(),
                        },
                        value,
                    );
                }
                for (field, value) in &trigger.head {
                    add(field_sort(schema, relation, field), value);
                }
            }
            let terms = inp
                .constraints
                .atoms()
                .flat_map(|atom| atom.positions(schema))
                .chain(
                    inp.constraints
                        .egds
                        .iter()
                        .zip(egd_sorts)
                        .flat_map(|(egd, (a, b))| [(&egd.a, a.clone()), (&egd.b, b.clone())]),
                );
            for (term, sort) in terms {
                meter.charge(Limit::Work, 1).map_err(MigrateError::Limit)?;
                if let PTerm::Const { value } = term {
                    add(sort, value);
                }
            }
            for binding in inp.bindings {
                add(binding.value.sort.clone(), &binding.value.text);
            }
        }
        Ok(Self {
            rigid,
            mixed_sorts,
            avoid_occupied,
        })
    }

    fn is_rigid(&self, sorts: &[Sort], key: &str) -> bool {
        if self.mixed_sorts {
            // Legacy rules can copy rigid text across sort boundaries. Keep
            // those possible copies away from any fresh symbolic label.
            self.rigid.values().any(|values| values.contains(key))
        } else {
            sorts.iter().any(|sort| {
                self.rigid
                    .get(sort)
                    .is_some_and(|values| values.contains(key))
            })
        }
    }

    fn generate(
        &self,
        prefix: &str,
        birth: &D,
        sorts: &[Sort],
        occupied: impl Fn(&str) -> bool,
        meter: &mut Meter,
    ) -> Result<String, Limit> {
        let base = generated_key(prefix, birth);
        if !self.avoid_occupied && (!self.is_rigid(sorts, &base) || occupied(&base)) {
            return Ok(base);
        }
        let mut key = base.clone();
        let mut suffix = 0u64;
        loop {
            meter.charge(Limit::Work, 1)?;
            if !self.is_rigid(sorts, &key) && !occupied(&key) {
                return Ok(key);
            }
            suffix = suffix.checked_add(1).ok_or(Limit::Work)?;
            key = format!("{base}-{suffix}");
        }
    }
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
fn target_key(
    inp: &ChaseInput<'_>,
    tgd: &TargetTgd,
    (slot, prefix, birth): (&str, &str, &D),
    reserved: &ReservedLabels,
    occupied: impl Fn(&RowId) -> bool,
    meter: &mut Meter,
) -> Result<(String, bool), MigrateError> {
    let mut sorts: Vec<_> = tgd
        .head
        .iter()
        .flat_map(|atom| atom.positions(inp.schema))
        .filter_map(|(term, sort)| {
            matches!(term, PTerm::Var { name } if name == slot).then_some(sort)
        })
        .collect();
    sorts.sort();
    sorts.dedup();
    let keys: Vec<_> = sorts
        .iter()
        .filter_map(|sort| match sort {
            Sort::Key { relation } => Some(relation),
            Sort::Attr { .. } => None,
        })
        .collect();
    let Some(binding) = inp.bindings.iter().find(|b| b.null.birth == *birth) else {
        let key = reserved
            .generate(
                prefix,
                birth,
                &sorts,
                |key| {
                    keys.iter().any(|&relation| {
                        occupied(&RowId {
                            relation: relation.clone(),
                            key: key.into(),
                        })
                    })
                },
                meter,
            )
            .map_err(MigrateError::Limit)?;
        return Ok((key, false));
    };
    if let Sort::Key { relation } = &binding.null.sort {
        if binding.null.sort == binding.value.sort && keys.as_slice() == [relation] {
            return Ok((binding.value.text.clone(), true));
        }
    }
    Err(MigrateError::Input(format!(
        "target tgd `{}`: binding sort does not match the key sort of slot `{slot}`",
        tgd.name,
    )))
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

/// Historical string-frontier birth of a target-TGD existential.
pub fn target_birth(rule: D, slot: &str, frontier: &Env) -> Result<D, InputError> {
    doc_digest(&TargetNullDoc {
        frontier: frontier.clone(),
        rule,
        slot: slot.to_owned(),
    })
}

/// A declared equality operand retains its sort and its kind. A literal in
/// the rule is rigid even when it spells the name of a live null.
struct EgdValue {
    text: String,
    sort: Sort,
    birth: Option<D>,
}

/// The violated witness of one EGD with the least canonical Match bytes.
fn least_violation(
    id: D,
    egd: &super::migrate_constraints::TargetEgd,
    sorts: &(Sort, Sort),
    envs: Vec<Env>,
    live: &Births,
    schema: &Schema,
    meter: &mut Meter,
) -> Result<Option<(Env, EgdValue, EgdValue)>, MigrateError> {
    let value = |term: &PTerm, sort: &Sort, env: &Env| {
        let text = resolve(term, env)?;
        let birth = match term {
            PTerm::Var { .. } => live.get(sort, &text).copied(),
            PTerm::Const { .. } => None,
        };
        Some(EgdValue {
            text,
            sort: sort.clone(),
            birth,
        })
    };
    type Pick = ((D, Vec<u8>), (Env, EgdValue, EgdValue));
    let mut best: Option<Pick> = None;
    if !live
        .rigid_guards_match(schema, &egd.body, meter)
        .map_err(MigrateError::Limit)?
    {
        return Ok(None);
    }
    for env in envs {
        let (Some(a), Some(b)) = (value(&egd.a, &sorts.0, &env), value(&egd.b, &sorts.1, &env))
        else {
            continue;
        };
        if a.text == b.text && a.birth == b.birth {
            continue;
        }
        let key = super::chase::egd_order_key(id, &env)?;
        if best.as_ref().is_none_or(|(old, _)| key < *old) {
            best = Some((key, (env, a, b)));
        }
    }
    Ok(best.map(|(_, v)| v))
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

/// A physical spelling identifies a live null only within its position's
/// declared sort. In particular Key(R) and Str have separate namespaces.
#[derive(Default)]
struct Births(BTreeMap<Sort, BTreeMap<String, D>>);

impl Births {
    fn get(&self, sort: &Sort, text: &str) -> Option<&D> {
        self.0.get(sort)?.get(text)
    }

    fn insert(&mut self, sort: Sort, text: String, birth: D) {
        self.0.entry(sort).or_default().insert(text, birth);
    }

    fn remove(&mut self, sort: &Sort, text: &str) {
        if let Some(values) = self.0.get_mut(sort) {
            values.remove(text);
            if values.is_empty() {
                self.0.remove(sort);
            }
        }
    }

    /// A rigid pattern literal cannot match a live null. Variable joins over
    /// opaque text retain their existing semantics. Allocation reserves across
    /// sorts when rules compare or copy values between them.
    fn rigid_guards_match(
        &self,
        schema: &Schema,
        atoms: &[PAtom],
        meter: &mut Meter,
    ) -> Result<bool, Limit> {
        if self.0.is_empty() {
            return Ok(true);
        }
        for atom in atoms {
            meter.charge(Limit::Work, 1 + atom.fields.len() as u64)?;
            if atom.positions(schema).any(|(term, sort)| {
                matches!(term, PTerm::Const { value } if self.get(&sort, value).is_some())
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn register_target(
        &mut self,
        tgd: &TargetTgd,
        schema: &Schema,
        births: &[TargetBirth],
        fresh: &BTreeMap<String, D>,
    ) {
        let surviving: BTreeMap<_, _> = births
            .iter()
            .filter(|birth| fresh.contains_key(&birth.slot))
            .map(|birth| (&birth.slot, birth))
            .collect();
        for (term, sort) in tgd.head.iter().flat_map(|atom| atom.positions(schema)) {
            if let PTerm::Var { name } = term {
                if let Some(birth) = surviving.get(name) {
                    self.insert(sort, birth.key.clone(), birth.birth);
                }
            }
        }
    }
}

fn compare_values(
    sort: &Sort,
    a: &str,
    a_birth: Option<&D>,
    b: &str,
    b_birth: Option<&D>,
) -> Ordering {
    match (a_birth, b_birth) {
        (None, None) => compare_const_text(sort, a, b),
        _ => a_birth.cmp(&b_birth),
    }
}

/// In the typed order a rigid value sorts before a null. Two nulls
/// sort by birth, independent of the generated prefixes.
fn order_egd_pair(order: EgdOrder, a: EgdValue, b: EgdValue) -> (EgdValue, EgdValue) {
    let cmp = match order {
        EgdOrder::Legacy => a.text.cmp(&b.text),
        EgdOrder::BirthV2 => compare_values(
            &a.sort,
            &a.text,
            a.birth.as_ref(),
            &b.text,
            b.birth.as_ref(),
        ),
    };
    if cmp.is_gt() {
        (b, a)
    } else {
        (a, b)
    }
}

struct Substitution {
    sort: Sort,
    victim: String,
    representative: String,
}

impl Substitution {
    fn affects(&self, id: &RowId, fields: &Fields, schema: &Schema) -> bool {
        (id.key == self.victim
            && matches!(&self.sort, Sort::Key { relation } if relation == &id.relation))
            || fields.iter().any(|(field, value)| {
                *value == self.victim && field_sort(schema, &id.relation, field) == self.sort
            })
    }
}

fn egd_substitution(lesser: &EgdValue, greater: &EgdValue) -> Substitution {
    let (rep, victim) = if lesser.birth.is_some() && greater.birth.is_none() {
        (greater, lesser)
    } else {
        (lesser, greater)
    };
    Substitution {
        sort: victim.sort.clone(),
        victim: victim.text.clone(),
        representative: rep.text.clone(),
    }
}

/// A rigid value wins over a null, and the least birth wins between nulls.
fn fd_substitution(nulls: &Births, schema: &Schema, diff: &FdDiff) -> Substitution {
    let sort = field_sort(schema, &diff.relation, &diff.field);
    let (rep, victim) = if nulls.get(&sort, &diff.a) > nulls.get(&sort, &diff.b) {
        (&diff.b, &diff.a)
    } else {
        (&diff.a, &diff.b)
    };
    Substitution {
        sort,
        victim: victim.clone(),
        representative: rep.clone(),
    }
}

/// Every key-FD disagreement between the firing's head rows and the rows
/// already in the target: the least rigid pair (a clash) and the least pair
/// that involves a live null (a queued equality). Rigid pairs take priority.
fn existing_diffs(
    rows: &[ProducedRow],
    lookup: &dyn Fn(&RowId) -> Option<Fields>,
    nulls: &Births,
    schema: &Schema,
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
            let sort = field_sort(schema, &r.id.relation, f);
            let cmp = |a: &str, b: &str| {
                compare_values(&sort, a, nulls.get(&sort, a), b, nulls.get(&sort, b))
            };
            let (a, b) = if cmp(e, v).is_gt() {
                (v.clone(), e.clone())
            } else {
                (e.clone(), v.clone())
            };
            let d = FdDiff {
                relation: r.id.relation.clone(),
                key: r.id.key.clone(),
                field: f.clone(),
                a,
                b,
            };
            let slot = if nulls.get(&sort, &d.a).is_some() || nulls.get(&sort, &d.b).is_some() {
                &mut soft
            } else {
                &mut rigid
            };
            if slot.as_ref().is_none_or(|old| {
                (&d.relation, &d.key, &d.field)
                    .cmp(&(&old.relation, &old.key, &old.field))
                    .then_with(|| cmp(&d.a, &old.a))
                    .then_with(|| cmp(&d.b, &old.b))
                    .is_lt()
            }) {
                *slot = Some(d);
            }
        }
    }
    (rigid, soft)
}

/// Rewrite every occurrence and find the next key-FD equality before coalescing
/// rows. While a merge is pending, retain all occurrences for the next rewrite.
fn substitute(
    mut rows: Vec<Staged>,
    substitution: &Substitution,
    dest: &Rows,
    nulls: &Births,
    schema: &Schema,
) -> (Vec<Staged>, Option<Collision>) {
    for row in &mut rows {
        if row.id.key == substitution.victim
            && matches!(&substitution.sort, Sort::Key { relation } if relation == &row.id.relation)
        {
            row.id.key.clone_from(&substitution.representative);
        }
        for (field, value) in &mut row.fields {
            if *value == substitution.victim
                && field_sort(schema, &row.id.relation, field) == substitution.sort
            {
                value.clone_from(&substitution.representative);
            }
        }
    }

    let mut groups: BTreeMap<&RowId, Vec<&Staged>> = BTreeMap::new();
    for row in &rows {
        groups.entry(&row.id).or_default().push(row);
    }
    let mut collision = None;
    for (id, group) in groups {
        let retained = dest.get(id);
        if group.len() == 1 && retained.is_none() {
            continue;
        }
        let mut fields: BTreeMap<&str, BTreeMap<&str, BTreeSet<Origin>>> = BTreeMap::new();
        for row in group {
            for (field, value) in &row.fields {
                fields
                    .entry(field)
                    .or_default()
                    .entry(value)
                    .or_default()
                    .extend(row.origins.iter().cloned());
            }
        }
        if let Some(retained) = retained {
            for (field, value) in retained {
                fields
                    .entry(field)
                    .or_default()
                    .entry(value)
                    .or_default()
                    .insert(Origin::Destination { row: id.clone() });
            }
        }
        for (field, values) in fields {
            let sort = field_sort(schema, &id.relation, field);
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_by(|(a, _), (b, _)| {
                compare_values(&sort, a, nulls.get(&sort, a), b, nulls.get(&sort, b))
            });
            let mut values = values.into_iter();
            if let (Some((a, mut origins)), Some((b, other))) = (values.next(), values.next()) {
                origins.extend(other);
                collision = Some(Collision {
                    cause: ClashCause::KeyFd {
                        relation: id.relation.clone(),
                        key: id.key.clone(),
                        field: field.to_owned(),
                    },
                    a: a.to_owned(),
                    b: b.to_owned(),
                    origins,
                    mergeable: nulls.get(&sort, a).is_some() || nulls.get(&sort, b).is_some(),
                });
                break;
            }
        }
        if collision.is_some() {
            break;
        }
    }
    if collision.as_ref().is_some_and(|c| c.mergeable) {
        return (rows, collision);
    }

    // At saturation the occurrences agree. For a terminal clash retain the
    // same deterministic projection for the producer and replay diagnostics.
    let mut out: BTreeMap<RowId, Staged> = BTreeMap::new();
    for row in rows {
        match out.entry(row.id.clone()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(row);
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                let have = slot.get_mut();
                for (field, value) in row.fields {
                    have.fields.entry(field).or_insert(value);
                }
                have.producers.extend(row.producers);
                have.origins.extend(row.origins);
            }
        }
    }
    (out.into_values().collect(), collision)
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

enum TargetFrontier {
    Legacy(Env),
    Typed(BTreeMap<String, Value>),
}

impl TargetFrontier {
    fn from_witness(
        tgd: &TargetTgd,
        sorts: Option<&BTreeMap<String, Sort>>,
        witness: &Env,
        live: &Births,
        meter: &mut Meter,
    ) -> Result<Self, MigrateError> {
        let Some(sorts) = sorts else {
            return Ok(Self::Legacy(frontier_of(tgd, witness)));
        };
        meter
            .charge(Limit::Work, 1 + sorts.len() as u64)
            .map_err(MigrateError::Limit)?;
        let mut typed = BTreeMap::new();
        for (name, sort) in sorts {
            let text = witness.get(name).ok_or_else(|| {
                MigrateError::Input(format!(
                    "target tgd `{}`: missing frontier variable `{name}`",
                    tgd.name
                ))
            })?;
            let value = match live.get(sort, text) {
                Some(&birth) => Value::Null(Null {
                    sort: sort.clone(),
                    birth,
                }),
                None => Value::Const(Const::new(sort.clone(), text.as_str()).map_err(|why| {
                    MigrateError::Input(format!("target tgd `{}`: {why}", tgd.name))
                })?),
            };
            typed.insert(name.clone(), value);
        }
        Ok(Self::Typed(typed))
    }

    fn birth(&self, rule: D, slot: &str, meter: &Meter) -> Result<D, MigrateError> {
        let frontier = match self {
            Self::Legacy(frontier) => return Ok(target_birth(rule, slot, frontier)?),
            Self::Typed(frontier) => frontier,
        };
        let doc = NullDoc {
            frontier: frontier.clone(),
            rule,
            slot: slot.into(),
        };
        match encode_generated_doc(&doc, meter)? {
            Run::Finished(bytes) => Ok(doc_digest_of_bytes(NullDoc::FORMAT, &bytes)),
            Run::Unfinished(stop) => Err(MigrateError::Limit(stop.limit)),
        }
    }
}

/// Head terms keep a provisional existential distinct from a literal or live
/// value with the same spelling until the head is logically closed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct HeadValue {
    text: String,
    slot: Option<(String, D)>,
}

impl HeadValue {
    fn established(text: String) -> Self {
        Self { text, slot: None }
    }

    fn birth<'a>(&'a self, sort: &Sort, live: &'a Births) -> Option<&'a D> {
        self.slot
            .as_ref()
            .map(|(_, birth)| birth)
            .or_else(|| live.get(sort, &self.text))
    }

    fn compare(&self, other: &Self, sort: &Sort, live: &Births) -> Ordering {
        compare_values(
            sort,
            &self.text,
            self.birth(sort, live),
            &other.text,
            other.birth(sort, live),
        )
        .then_with(|| self.cmp(other))
    }
}

struct HeadClash {
    diff: FdDiff,
    // None marks the row already in the target.
    labels: [Option<u64>; 2],
}

enum HeadRows {
    Closed {
        rows: Vec<ProducedRow>,
        merged: BTreeSet<String>,
    },
    Clash(HeadClash),
    Equate(FdDiff),
    Occupied {
        row: RowId,
        existing: Fields,
        required: Fields,
    },
}

/// Close the labelled occurrences of one firing under the key dependency.
/// Only established keys take part in joins with the current instance.
fn head_rows(
    tgd: &TargetTgd,
    env: &Env,
    fresh: &BTreeMap<String, D>,
    live: &Births,
    schema: &Schema,
    existing: &dyn Fn(&RowId) -> Option<Fields>,
    meter: &mut Meter,
) -> Result<HeadRows, MigrateError> {
    let bad = || MigrateError::Input(format!("target tgd `{}`: unbound head term", tgd.name));
    let term = |t: &PTerm| {
        let text = resolve(t, env).ok_or_else(bad)?;
        let slot = match t {
            PTerm::Var { name } => fresh.get(name).map(|birth| (name.clone(), *birth)),
            _ => None,
        };
        Ok::<_, MigrateError>(HeadValue { text, slot })
    };
    let work = tgd
        .head
        .iter()
        .map(|atom| 1 + atom.fields.len() as u64)
        .sum();
    meter
        .charge(Limit::Work, work)
        .map_err(MigrateError::Limit)?;
    let mut occurrences = Vec::new();
    for (index, atom) in tgd.head.iter().enumerate() {
        let fields = atom
            .fields
            .iter()
            .map(|(field, t)| Ok((field.clone(), term(t)?)))
            .collect::<Result<BTreeMap<_, _>, MigrateError>>()?;
        occurrences.push((
            index as u64,
            atom.relation.clone(),
            term(&atom.key)?,
            fields,
        ));
    }
    let mut subst: BTreeMap<HeadValue, HeadValue> = BTreeMap::new();
    let root = |subst: &BTreeMap<HeadValue, HeadValue>, mut value: HeadValue| {
        while let Some(next) = subst.get(&value) {
            value = next.clone();
        }
        value
    };
    loop {
        meter
            .charge(Limit::Work, work)
            .map_err(MigrateError::Limit)?;
        // Group by the abstract key, then collect each field's labelled values.
        let mut groups = BTreeMap::new();
        for (label, relation, key, fields) in &occurrences {
            let group: &mut BTreeMap<&str, BTreeMap<HeadValue, Option<u64>>> = groups
                .entry((relation.as_str(), root(&subst, key.clone())))
                .or_default();
            for (field, value) in fields {
                group
                    .entry(field)
                    .or_default()
                    .entry(root(&subst, value.clone()))
                    .or_insert(Some(*label));
            }
        }

        let mut equality = None;
        let mut rows = Vec::new();
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by(|((ar, a), _), ((br, b), _)| {
            ar.cmp(br).then_with(|| {
                a.compare(
                    b,
                    &Sort::Key {
                        relation: (*ar).to_owned(),
                    },
                    live,
                )
            })
        });
        for ((relation, key), mut fields) in groups {
            let row = RowId {
                relation: relation.to_owned(),
                key: key.text.clone(),
            };
            if key.slot.is_none() {
                if let Some(have) = existing(&row) {
                    meter
                        .charge(Limit::Work, have.len() as u64)
                        .map_err(MigrateError::Limit)?;
                    for (field, values) in &mut fields {
                        if let Some(value) = have.get(*field) {
                            values.insert(HeadValue::established(value.clone()), None);
                        }
                    }
                }
            }
            let mut required = Fields::new();
            for (field, values) in fields {
                let sort = field_sort(schema, relation, field);
                let mut values: Vec<_> = values.into_iter().collect();
                values.sort_by(|(a, _), (b, _)| a.compare(b, &sort, live));
                let mut values = values.into_iter();
                let (a, a_label) = values.next().expect("each grouped field has an occurrence");
                if let Some((b, b_label)) = values.next() {
                    let diff = FdDiff {
                        relation: relation.to_owned(),
                        key: key.text.clone(),
                        field: field.to_owned(),
                        a: a.text.clone(),
                        b: b.text.clone(),
                    };
                    match (a.slot.is_some(), b.slot.is_some()) {
                        (_, true) => equality = Some((b, a)),
                        (true, false) => equality = Some((a, b)),
                        (false, false)
                            if live.get(&sort, &a.text).is_some()
                                || live.get(&sort, &b.text).is_some() =>
                        {
                            return Ok(HeadRows::Equate(diff));
                        }
                        (false, false) => {
                            return Ok(HeadRows::Clash(HeadClash {
                                diff,
                                labels: [a_label, b_label],
                            }))
                        }
                    }
                    break;
                }
                required.insert(field.to_owned(), a.text);
            }
            if equality.is_some() {
                break;
            }
            rows.push((row, key.slot.is_some(), required));
        }

        if let Some((victim, rep)) = equality {
            meter
                .charge(Limit::Unions, 1)
                .map_err(MigrateError::Limit)?;
            subst.insert(victim, rep);
            continue;
        }

        // Check physical names only after all logical equalities are closed.
        let mut materialized = BTreeMap::new();
        let mut occupied = None;
        for (row, provisional, required) in rows {
            if provisional {
                if let Some(have) = existing(&row) {
                    occupied = Some(HeadRows::Occupied {
                        row,
                        existing: have,
                        required,
                    });
                    break;
                }
            }
            if let Some(have) = materialized.insert(row.clone(), required.clone()) {
                occupied = Some(HeadRows::Occupied {
                    row,
                    existing: have,
                    required,
                });
                break;
            }
        }
        if let Some(conflict) = occupied {
            return Ok(conflict);
        }
        return Ok(HeadRows::Closed {
            rows: materialized
                .into_iter()
                .map(|(id, fields)| ProducedRow { id, fields })
                .collect(),
            merged: subst
                .into_keys()
                .filter_map(|value| value.slot.map(|(slot, _)| slot))
                .collect(),
        });
    }
}

/// Keep the head labels and any retained or staged row that forced the clash.
fn head_clash_origins(
    id: D,
    event: u64,
    mut support: BTreeSet<Origin>,
    c: &HeadClash,
    origins_of: impl FnOnce(&RowId) -> BTreeSet<Origin>,
) -> BTreeSet<Origin> {
    if c.labels.contains(&None) {
        support.extend(origins_of(&RowId {
            relation: c.diff.relation.clone(),
            key: c.diff.key.clone(),
        }));
    }
    for atom in c.labels.into_iter().flatten() {
        support.insert(Origin::Head {
            constraint: id,
            event,
            atom,
        });
    }
    support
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
    nulls: Births,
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
    egd_sorts: Vec<(Sort, Sort)>,
    reserved: ReservedLabels,
    frontiers: Vec<BTreeMap<String, Sort>>,
    equations: Vec<(D, &'a PathEquation)>,
    egd_ids: Vec<(D, usize)>,
    denial_ids: Vec<(D, usize)>,
    /// Target-TGD triggers parked on a generated-key collision.
    blocked: BTreeSet<(usize, Env)>,
}

impl<'a, 'b> Engine<'a, 'b> {
    fn new(inp: &'b ChaseInput<'a>, meter: &mut Meter) -> Result<Self, MigrateError> {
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
        let egd_sorts = inp
            .egd_order
            .sorts(inp.schema, c.egds)
            .map_err(MigrateError::Input)?;
        Ok(Self {
            reserved: ReservedLabels::new(inp, &trigs, &egd_sorts, meter)?,
            frontiers: inp
                .target_births
                .frontiers(inp.schema, c)
                .map_err(MigrateError::Input)?,
            equations: equations::catalogue_equations(inp.schema, meter)?,
            inp,
            done: vec![false; trigs.len()],
            trigs,
            produced: BTreeMap::new(),
            origins: BTreeMap::new(),
            nulls: Births::default(),
            events: Vec::new(),
            open: Vec::new(),
            conflicts: BTreeSet::new(),
            adopted_atoms: Vec::new(),
            denied: Vec::new(),
            contradiction: None,
            bound: bind_map(inp.bindings),
            adopted: inp.adoptions.iter().map(|a| (a.birth, a)).collect(),
            tgd_ids,
            egd_sorts,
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
                let key = self
                    .reserved
                    .generate(
                        prefix,
                        &birth,
                        &[Sort::Key {
                            relation: rel.clone(),
                        }],
                        |key| {
                            let id = RowId {
                                relation: rel.clone(),
                                key: key.into(),
                            };
                            self.produced.contains_key(&id) || self.inp.dest.contains_key(&id)
                        },
                        m,
                    )
                    .map_err(MigrateError::Limit)?;
                let row = RowId {
                    relation: rel.clone(),
                    key,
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
                    self.nulls.insert(
                        Sort::Key {
                            relation: row.relation.clone(),
                        },
                        row.key.clone(),
                        birth,
                    );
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
    ) -> Result<Option<(usize, Env, EgdValue, EgdValue)>, MigrateError> {
        use crate::world::transition_contract::Phase;
        for (id, i) in &self.egd_ids {
            let e = &self.inp.constraints.egds[*i];
            let envs = match_indexed(&e.body, view, &Env::new(), m)
                .map_err(|l| self.stopped(l, Phase::Equality, Some(*id)))?;
            if let Some(found) = least_violation(
                *id,
                e,
                &self.egd_sorts[*i],
                envs,
                &self.nulls,
                self.inp.schema,
                m,
            )? {
                return Ok(Some((*i, found.0, found.1, found.2)));
            }
        }
        Ok(None)
    }

    fn apply_equation(
        &mut self,
        found: equations::Violation,
        m: &mut Meter,
    ) -> Result<(), MigrateError> {
        use crate::world::transition_contract::Phase;
        let equations::Violation { witness, a, b } = found;
        let origins = witness.origins(|row| self.origins_of(row));
        let (x, y) = order_egd_pair(EgdOrder::BirthV2, a, b);
        if x.birth.is_none() && y.birth.is_none() {
            self.emit_clash(ClashCause::Equation { witness }, x.text, y.text, origins);
            return Ok(());
        }
        let substitution = egd_substitution(&x, &y);
        m.charge(Limit::Unions, 1)
            .map_err(|limit| self.stopped(limit, Phase::Equality, Some(witness.equation)))?;
        for (row, demanded) in &self.produced {
            if substitution.affects(row, &demanded.fields, self.inp.schema) {
                self.origins
                    .entry(row.clone())
                    .or_default()
                    .extend(origins.iter().cloned());
            }
        }
        self.events.push(MEvent::PathEquate {
            witness,
            a: x.text,
            b: y.text,
            representative: substitution.representative.clone(),
        });
        self.rebuild_after_union(substitution, m)
    }

    fn apply_egd(
        &mut self,
        i: usize,
        env: Env,
        a: EgdValue,
        b: EgdValue,
        m: &mut Meter,
    ) -> Result<(), MigrateError> {
        use crate::world::transition_contract::Phase;
        let inp = self.inp;
        let egd = &inp.constraints.egds[i];
        let id = egd.id()?;
        let (x, y) = order_egd_pair(self.inp.egd_order, a, b);
        if x.birth.is_none() && y.birth.is_none() {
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
                x.text,
                y.text,
                origins,
            );
            return Ok(());
        }
        let substitution = egd_substitution(&x, &y);
        m.charge(Limit::Unions, 1)
            .map_err(|l| self.stopped(l, Phase::Rebuild, Some(id)))?;
        self.events.push(MEvent::Equate {
            constraint: id,
            witness: env,
            a: x.text,
            b: y.text,
            representative: substitution.representative.clone(),
        });
        self.rebuild_after_union(substitution, m)
    }

    fn rebuild_after_union(
        &mut self,
        mut substitution: Substitution,
        m: &mut Meter,
    ) -> Result<(), MigrateError> {
        let mut staged = std::mem::take(&mut self.produced)
            .into_values()
            .map(|d| Staged {
                origins: self.origins.remove(&d.id).unwrap_or_default(),
                id: d.id,
                fields: d.fields,
                producers: d.producers,
            })
            .collect();
        loop {
            self.nulls.remove(&substitution.sort, &substitution.victim);
            let (rows, collision) = substitute(
                staged,
                &substitution,
                self.inp.dest,
                &self.nulls,
                self.inp.schema,
            );
            if let Some(d) = collision
                .as_ref()
                .filter(|c| c.mergeable)
                .and_then(Collision::diff)
            {
                substitution = self.record_fd(d, m)?;
                staged = rows;
                continue;
            }
            for row in rows {
                self.origins.insert(row.id.clone(), row.origins);
                self.produced.insert(
                    row.id.clone(),
                    Demanded {
                        id: row.id,
                        fields: row.fields,
                        producers: row.producers,
                    },
                );
            }
            if let Some(c) = collision {
                self.emit_clash(c.cause, c.a, c.b, c.origins);
            }
            return Ok(());
        }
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
        let (rigid, soft) = existing_diffs(
            &probe,
            &|_| Some(existing.clone()),
            &self.nulls,
            self.inp.schema,
        );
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
            let substitution = self.record_fd(d, m)?;
            self.rebuild_after_union(substitution, m)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Record one key-FD equality and return the substitution it induces.
    fn record_fd(&mut self, d: FdDiff, m: &mut Meter) -> Result<Substitution, MigrateError> {
        use crate::world::transition_contract::Phase;
        let substitution = fd_substitution(&self.nulls, self.inp.schema, &d);
        m.charge(Limit::Unions, 1)
            .map_err(|l| self.stopped(l, Phase::Rebuild, None))?;
        self.events.push(MEvent::FdEquate {
            relation: d.relation,
            key: d.key,
            field: d.field,
            a: d.a,
            b: d.b,
            representative: substitution.representative.clone(),
        });
        Ok(substitution)
    }

    /// One firing of the constraint/ST scheduler; false when saturated.
    fn step(&mut self, m: &mut Meter) -> Result<bool, MigrateError> {
        use crate::world::transition_contract::Phase;
        let cons = self.inp.constraints;
        let mut view: Option<BTreeMap<RowId, Fields>> = None;
        if !cons.egds.is_empty() || !cons.tgds.is_empty() || !self.equations.is_empty() {
            let v = self.view();
            m.charge(Limit::Work, 1 + v.len() as u64 / 8)
                .map_err(|l| self.stopped(l, Phase::Equality, None))?;
            view = Some(v);
        }
        if let Some(rows) = &view {
            if let Some(found) = equations::next(
                self.inp.schema,
                &self.equations,
                rows.keys(),
                |id| rows.get(id),
                &self.nulls,
                m,
            )
            .map_err(|limit| self.stopped(limit, Phase::Equality, None))?
            {
                self.apply_equation(found, m)?;
                return Ok(true);
            }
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
                    if self.blocked.contains(&(*i, env.clone()))
                        || !self
                            .nulls
                            .rigid_guards_match(self.inp.schema, &tgd.body, m)
                            .map_err(MigrateError::Limit)?
                    {
                        continue;
                    }
                    let ext = match_indexed(&tgd.head, v, &env, m)
                        .map_err(|l| self.stopped(l, Phase::HeadExtension, Some(*id)))?;
                    if ext.is_empty()
                        || !self
                            .nulls
                            .rigid_guards_match(self.inp.schema, &tgd.head, m)
                            .map_err(MigrateError::Limit)?
                    {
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
        let frontier =
            TargetFrontier::from_witness(tgd, self.frontiers.get(i), &env, &self.nulls, m)?;
        let mut full = env.clone();
        let mut births = Vec::new();
        let mut fresh = BTreeMap::new();
        let mut bound_births: Vec<D> = Vec::new();
        for (slot, prefix) in &tgd.exists {
            m.charge(Limit::Nulls, 1)
                .map_err(|l| self.stopped(l, Phase::TargetBody, Some(id)))?;
            let birth = match frontier.birth(id, slot, m) {
                Err(MigrateError::Limit(limit)) => {
                    return Err(self.stopped(limit, Phase::TargetBody, Some(id)))
                }
                result => result?,
            };
            let (key, is_bound) = target_key(
                inp,
                tgd,
                (slot, prefix, &birth),
                &self.reserved,
                |row| self.produced.contains_key(row) || self.inp.dest.contains_key(row),
                m,
            )?;
            if is_bound {
                bound_births.push(birth);
            } else {
                fresh.insert(slot.clone(), birth);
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
        let head = head_rows(
            tgd,
            &full,
            &fresh,
            &self.nulls,
            inp.schema,
            &|r| self.lookup(r),
            m,
        )
        .map_err(|e| match e {
            MigrateError::Limit(l) => self.stopped(l, Phase::HeadExtension, Some(id)),
            other => other,
        })?;
        let (rows, merged) = match head {
            HeadRows::Closed { rows, merged } => (rows, merged),
            HeadRows::Equate(d) => {
                let substitution = self.record_fd(d, m)?;
                return self.rebuild_after_union(substitution, m);
            }
            HeadRows::Clash(c) => {
                let origins = head_clash_origins(id, ev_idx, support, &c, |r| self.origins_of(r));
                let d = c.diff;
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
            HeadRows::Occupied {
                row,
                existing,
                required,
            } => {
                self.conflicts.insert(MConflict {
                    row: row.clone(),
                    reason: "generated key of a target tgd existential is occupied".into(),
                });
                self.blocked.insert((i, env.clone()));
                self.events.push(MEvent::TgdConflict {
                    constraint: id,
                    witness: env,
                    row,
                    existing,
                    required,
                });
                return Ok(());
            }
        };
        births.retain(|b| !merged.contains(&b.slot));
        self.nulls.register_target(tgd, inp.schema, &births, &fresh);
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
                if !self
                    .nulls
                    .rigid_guards_match(self.inp.schema, &d.body, m)
                    .map_err(MigrateError::Limit)?
                {
                    continue;
                }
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
    let mut eng = Engine::new(inp, m)?;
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
    egd_sorts: Vec<(Sort, Sort)>,
    reserved: ReservedLabels,
    frontiers: Vec<BTreeMap<String, Sort>>,
    equations: Vec<(D, &'a PathEquation)>,
    inp: &'b ChaseInput<'a>,
    trigs: Vec<Trigger>,
    done: Vec<bool>,
    staged: Vec<Staged>,
    nulls: Births,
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
        if !cons.egds.is_empty() || !cons.tgds.is_empty() || !self.equations.is_empty() {
            let mut r = self.rows();
            if !self.equations.is_empty() {
                r.sort_by(|(a, _), (b, _)| a.cmp(b));
            }
            m.charge(Limit::Work, 1 + r.len() as u64 / 8)
                .map_err(MigrateError::Limit)?;
            rows = Some(r);
        }
        if let Some(rows) = &rows {
            let lookup = |id: &RowId| {
                rows.binary_search_by(|(row, _)| row.cmp(id))
                    .ok()
                    .map(|i| &rows[i].1)
            };
            if let Some(found) = equations::next(
                self.inp.schema,
                &self.equations,
                rows.iter().map(|(id, _)| id),
                lookup,
                &self.nulls,
                m,
            )
            .map_err(MigrateError::Limit)?
            {
                let event = self.equation_event(found, m)?;
                self.next_idx += 1;
                return Ok(Some(event));
            }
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
                if let Some((env, a, b)) = least_violation(
                    *id,
                    e,
                    &self.egd_sorts[*i],
                    envs,
                    &self.nulls,
                    self.inp.schema,
                    m,
                )? {
                    if a.birth.is_some() || b.birth.is_some() {
                        m.charge(Limit::Unions, 1).map_err(MigrateError::Limit)?;
                    }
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
                    if self.blocked.contains(&(*i, env.clone()))
                        || !self
                            .nulls
                            .rigid_guards_match(self.inp.schema, &tgd.body, m)
                            .map_err(MigrateError::Limit)?
                    {
                        continue;
                    }
                    let extensions =
                        match_scan(&tgd.head, r, &env, m).map_err(MigrateError::Limit)?;
                    if extensions.is_empty()
                        || !self
                            .nulls
                            .rigid_guards_match(self.inp.schema, &tgd.head, m)
                            .map_err(MigrateError::Limit)?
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
                            if self
                                .nulls
                                .rigid_guards_match(self.inp.schema, &cons.denials[i].body, m)
                                .map_err(MigrateError::Limit)?
                            {
                                all.push((id, env));
                            }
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
        let (rigid, soft) = existing_diffs(
            &probe,
            &|_| Some(existing.clone()),
            &self.nulls,
            self.inp.schema,
        );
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
        let substitution = fd_substitution(&self.nulls, self.inp.schema, &d);
        m.charge(Limit::Unions, 1).map_err(MigrateError::Limit)?;
        self.nulls.remove(&substitution.sort, &substitution.victim);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &substitution,
            self.inp.dest,
            &self.nulls,
            self.inp.schema,
        );
        self.staged = rows;
        self.pending_clash = collision;
        Ok(MEvent::FdEquate {
            relation: d.relation,
            key: d.key,
            field: d.field,
            a: d.a,
            b: d.b,
            representative: substitution.representative,
        })
    }

    fn equation_event(
        &mut self,
        found: equations::Violation,
        m: &mut Meter,
    ) -> Result<MEvent, MigrateError> {
        let equations::Violation { witness, a, b } = found;
        let origins = witness.origins(|row| self.origins_of(row));
        let (x, y) = order_egd_pair(EgdOrder::BirthV2, a, b);
        if x.birth.is_none() && y.birth.is_none() {
            return Ok(self.clash_event(ClashCause::Equation { witness }, x.text, y.text, origins));
        }
        m.charge(Limit::Unions, 1).map_err(MigrateError::Limit)?;
        let subst = egd_substitution(&x, &y);
        self.nulls.remove(&subst.sort, &subst.victim);
        for row in &mut self.staged {
            if subst.affects(&row.id, &row.fields, self.inp.schema) {
                row.origins.extend(origins.iter().cloned());
            }
        }
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &subst,
            self.inp.dest,
            &self.nulls,
            self.inp.schema,
        );
        self.staged = rows;
        self.pending_clash = collision;
        Ok(MEvent::PathEquate {
            witness,
            a: x.text,
            b: y.text,
            representative: subst.representative,
        })
    }

    fn egd_event(&mut self, id: D, i: usize, env: Env, a: EgdValue, b: EgdValue) -> MEvent {
        let inp = self.inp;
        let egd = &inp.constraints.egds[i];
        let (x, y) = order_egd_pair(self.inp.egd_order, a, b);
        if x.birth.is_none() && y.birth.is_none() {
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
                x.text,
                y.text,
                origins,
            );
        }
        let substitution = egd_substitution(&x, &y);
        self.nulls.remove(&substitution.sort, &substitution.victim);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &substitution,
            self.inp.dest,
            &self.nulls,
            self.inp.schema,
        );
        self.staged = rows;
        self.pending_clash = collision;
        MEvent::Equate {
            constraint: id,
            witness: env,
            a: x.text,
            b: y.text,
            representative: substitution.representative,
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
        m.charge(Limit::Firings, 1).map_err(MigrateError::Limit)?;
        let frontier =
            TargetFrontier::from_witness(tgd, self.frontiers.get(i), &env, &self.nulls, m)?;
        let mut full = env.clone();
        let mut births = Vec::new();
        let mut fresh = BTreeMap::new();
        let mut bound_births: Vec<D> = Vec::new();
        for (slot, prefix) in &tgd.exists {
            m.charge(Limit::Nulls, 1).map_err(MigrateError::Limit)?;
            let birth = frontier.birth(id, slot, m)?;
            let (key, is_bound) = target_key(
                inp,
                tgd,
                (slot, prefix, &birth),
                &self.reserved,
                |id| self.staged.iter().any(|row| row.id == *id) || self.inp.dest.contains_key(id),
                m,
            )?;
            if is_bound {
                bound_births.push(birth);
            } else {
                fresh.insert(slot.clone(), birth);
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
        let (rows, merged) = match head_rows(
            tgd,
            &full,
            &fresh,
            &self.nulls,
            inp.schema,
            &|r| self.find_row(r),
            m,
        )? {
            HeadRows::Closed { rows, merged } => (rows, merged),
            HeadRows::Equate(d) => return self.fd_event(d, m),
            HeadRows::Clash(c) => {
                let origins = head_clash_origins(id, k, support, &c, |r| self.origins_of(r));
                let d = c.diff;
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
            HeadRows::Occupied {
                row,
                existing,
                required,
            } => {
                self.blocked.insert((i, env.clone()));
                return Ok(MEvent::TgdConflict {
                    constraint: id,
                    witness: env,
                    row,
                    existing,
                    required,
                });
            }
        };
        births.retain(|b| !merged.contains(&b.slot));
        self.nulls.register_target(tgd, inp.schema, &births, &fresh);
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
                        let key = self
                            .reserved
                            .generate(
                                prefix,
                                &birth,
                                &[Sort::Key {
                                    relation: rel.clone(),
                                }],
                                |key| {
                                    let id = RowId {
                                        relation: rel.clone(),
                                        key: key.into(),
                                    };
                                    self.staged.iter().any(|row| row.id == id)
                                        || self.inp.dest.contains_key(&id)
                                },
                                m,
                            )
                            .map_err(MigrateError::Limit)?;
                        let row = RowId { relation: rel, key };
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
                                self.nulls.insert(
                                    Sort::Key {
                                        relation: row.relation.clone(),
                                    },
                                    row.key.clone(),
                                    birth,
                                );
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
    let egd_sorts = inp
        .egd_order
        .sorts(inp.schema, inp.constraints.egds)
        .map_err(MigrateError::Input)?;
    let mut rep = Replay {
        reserved: ReservedLabels::new(inp, &trigs, &egd_sorts, m)?,
        frontiers: inp
            .target_births
            .frontiers(inp.schema, inp.constraints)
            .map_err(MigrateError::Input)?,
        equations: equations::catalogue_equations(inp.schema, m)?,
        egd_sorts,
        inp,
        done: vec![false; trigs.len()],
        trigs,
        staged: Vec::new(),
        nulls: Births::default(),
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
