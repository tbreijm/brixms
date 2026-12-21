//! Target constraints of the F3 migration chase: declared target TGDs, EGDs
//! and denials over the destination rows (slice 5a).
//!
//! The pattern language is deliberately small and fully rigid: every value is
//! a string constant, a variable binds one string, and a join is equality of
//! variables. Existential variables of a TGD are *keys* (a head atom's key or
//! an arrow value that names one); they become goal-stable Skolem keys
//! `prefix + hex(birth)`, so a born null is never a bare counter.
//!
//! Two independent matchers implement the same semantics: [`match_indexed`]
//! (relation index, used by the production chase) and [`match_scan`] (plain
//! linear scan, used by the log verifier). They share only [`unify`], the
//! one-atom-one-row definition of a match.

use super::{pattern::attr_sort, Catalogue};
use crate::world::transition_contract::{
    doc_digest, Const, InputError, Limit, Meter, Sort, WireDoc, D,
};
use crate::world::transition_preview::{RowId, Schema};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Fields = BTreeMap<String, String>;
/// A variable assignment (a match witness), canonically ordered by name.
pub type Env = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PTerm {
    Var { name: String },
    Const { value: String },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PAtom {
    pub relation: String,
    pub key: PTerm,
    #[serde(default)]
    pub fields: BTreeMap<String, PTerm>,
}

pub(super) fn field_sort(schema: &Schema, relation: &str, field: &str) -> Sort {
    if let Some(relation) = schema.relations.get(relation) {
        if let Some(target) = relation.arrows.get(field) {
            return Sort::Key {
                relation: target.clone(),
            };
        }
        if let Some(ty) = relation.attributes.get(field) {
            return attr_sort(*ty);
        }
    }
    Sort::Attr {
        ty: crate::world::transition_contract::Attr::Str,
    }
}

impl PAtom {
    pub(super) fn positions<'a>(
        &'a self,
        schema: &'a Schema,
    ) -> impl Iterator<Item = (&'a PTerm, Sort)> + 'a {
        std::iter::once((
            &self.key,
            Sort::Key {
                relation: self.relation.clone(),
            },
        ))
        .chain(
            self.fields
                .iter()
                .map(|(field, term)| (term, field_sort(schema, &self.relation, field))),
        )
    }
}

/// `body -> exists exists. head`. Every `exists` variable maps to the key
/// prefix of its Skolem keys and may occur only in the head.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetTgd {
    pub name: String,
    pub body: Vec<PAtom>,
    pub head: Vec<PAtom>,
    #[serde(default)]
    pub exists: BTreeMap<String, String>,
}
impl WireDoc for TargetTgd {
    const FORMAT: &'static str = "brix.world.migration-target-tgd@1";
}

/// `body -> a = b`. Two distinct rigid values are a contradiction; an
/// unbound generated key (a null) is identified with the other side.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetEgd {
    pub name: String,
    pub body: Vec<PAtom>,
    pub a: PTerm,
    pub b: PTerm,
}
impl WireDoc for TargetEgd {
    const FORMAT: &'static str = "brix.world.migration-target-egd@1";
}

/// Ordering of the witnesses and representatives of declared EGDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgdOrder {
    /// An omitted coordinate preserves the historical physical-key order.
    #[default]
    #[serde(skip)]
    Legacy,
    /// F1 constant order and full logical birth identity.
    BirthV2,
}

impl EgdOrder {
    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy)
    }

    pub(super) fn sorts(
        self,
        schema: &Schema,
        egds: &[TargetEgd],
    ) -> Result<Vec<(Sort, Sort)>, String> {
        egds.iter()
            .map(|egd| match self {
                Self::Legacy => Ok(egd.legacy_sorts(schema)),
                Self::BirthV2 => {
                    let sort = egd.value_sort(schema)?;
                    Ok((sort.clone(), sort))
                }
            })
            .collect()
    }
}

/// Key variables in a trace rule belong to a single relation. Field guards
/// test rigid strings, which are never substituted during a key equality.
pub(super) struct TraceEgdSorts<'a> {
    #[cfg(feature = "lean-chase-refutation")]
    pub variables: BTreeMap<&'a str, &'a str>,
    #[cfg(feature = "lean-chase-refutation")]
    pub equality: &'a str,
    #[cfg(not(feature = "lean-chase-refutation"))]
    _equality: &'a str,
}

impl TargetEgd {
    pub(super) fn trace_sorts(&self, schema: &Schema) -> Result<TraceEgdSorts<'_>, String> {
        use crate::world::transition_preview::AttrType;

        let invalid = |why: &str| format!("target egd `{}`: {why}", self.name);
        let mut variables = BTreeMap::new();
        for atom in &self.body {
            let rel = schema
                .relations
                .get(&atom.relation)
                .ok_or_else(|| invalid("unknown body relation"))?;
            if atom.fields.iter().any(|(field, term)| {
                rel.attributes.get(field) != Some(&AttrType::Str)
                    || !matches!(term, PTerm::Const { .. })
            }) {
                return Err(invalid("Lean trace body fields require literal Str guards"));
            }
            if let PTerm::Var { name } = &atom.key {
                let relation = atom.relation.as_str();
                if variables
                    .insert(name.as_str(), relation)
                    .is_some_and(|old| old != relation)
                {
                    return Err(invalid("Lean trace key variable occurs at different sorts"));
                }
            }
        }
        let mut equality = None;
        for term in [&self.a, &self.b] {
            if let PTerm::Var { name } = term {
                let sort = variables
                    .get(name.as_str())
                    .copied()
                    .ok_or_else(|| invalid("Lean trace equality variable has no key position"))?;
                if equality.replace(sort).is_some_and(|old| old != sort) {
                    return Err(invalid("Lean trace equality terms have different sorts"));
                }
            }
        }
        let equality =
            equality.ok_or_else(|| invalid("Lean trace equality needs a key variable"))?;
        Ok(TraceEgdSorts {
            #[cfg(feature = "lean-chase-refutation")]
            variables,
            #[cfg(feature = "lean-chase-refutation")]
            equality,
            #[cfg(not(feature = "lean-chase-refutation"))]
            _equality: equality,
        })
    }

    /// Legacy rule bodies can join across opaque text positions. Use the
    /// first checked occurrence of each operand to recover the sort of the
    /// value used in this equality. Bare constants use the other side's sort.
    fn legacy_sorts(&self, schema: &Schema) -> (Sort, Sort) {
        let find = |term: &PTerm| {
            if matches!(term, PTerm::Const { .. }) {
                return None;
            }
            self.body
                .iter()
                .flat_map(|atom| atom.positions(schema))
                .find_map(|(occurrence, sort)| (term == occurrence).then_some(sort))
        };
        let left = find(&self.a);
        let right = find(&self.b);
        let fallback = left
            .as_ref()
            .or(right.as_ref())
            .cloned()
            .unwrap_or(Sort::Attr {
                ty: crate::world::transition_contract::Attr::Str,
            });
        (
            left.unwrap_or_else(|| fallback.clone()),
            right.unwrap_or(fallback),
        )
    }

    /// Both sides of an F1 equality must have a unique common sort. Variables
    /// derive it from their body occurrences. Bare literals take the other
    /// side's sort, with Str used when both sides are bare literals.
    fn value_sort(&self, schema: &Schema) -> Result<Sort, String> {
        let invalid = |why: &str| format!("target egd `{}`: {why}", self.name);
        let operand_sort = |term: &PTerm| -> Result<Option<Sort>, String> {
            let PTerm::Var { .. } = term else {
                return Ok(None);
            };
            let mut found = None;
            let mut visit = |sort: Sort| {
                if found.as_ref().is_some_and(|have| *have != sort) {
                    return Err(invalid("equated variable occurs at different sorts"));
                }
                found = Some(sort);
                Ok(())
            };
            for atom in &self.body {
                let relation = schema
                    .relations
                    .get(&atom.relation)
                    .ok_or_else(|| invalid("unknown relation in the body"))?;
                if &atom.key == term {
                    visit(Sort::Key {
                        relation: atom.relation.clone(),
                    })?;
                }
                for (field, value) in &atom.fields {
                    if value == term {
                        let sort = if let Some(target) = relation.arrows.get(field) {
                            Sort::Key {
                                relation: target.clone(),
                            }
                        } else {
                            relation
                                .attributes
                                .get(field)
                                .copied()
                                .map(attr_sort)
                                .ok_or_else(|| invalid("unknown field in the body"))?
                        };
                        visit(sort)?;
                    }
                }
            }
            found
                .map(Some)
                .ok_or_else(|| invalid("equated variable is unbound"))
        };
        let left = operand_sort(&self.a)?;
        let right = operand_sort(&self.b)?;
        if let (Some(a), Some(b)) = (&left, &right) {
            if a != b {
                return Err(invalid("the equated terms have different sorts"));
            }
        }
        let sort = left.or(right).unwrap_or(Sort::Attr {
            ty: crate::world::transition_contract::Attr::Str,
        });
        for term in [&self.a, &self.b] {
            if let PTerm::Const { value } = term {
                Const::new(sort.clone(), value.clone())
                    .map_err(|why| invalid(&format!("invalid equality constant: {why}")))?;
            }
        }
        Ok(sort)
    }
}

/// A body that must have no match in the final target.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Denial {
    pub name: String,
    pub body: Vec<PAtom>,
}
impl WireDoc for Denial {
    const FORMAT: &'static str = "brix.world.migration-denial@1";
}

/// Wire identity used for the births of declared target TGDs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetBirthProfile {
    #[default]
    #[serde(skip)]
    Legacy,
    TypedV1,
}

impl TargetBirthProfile {
    pub fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy)
    }

    pub(super) fn frontiers(
        self,
        schema: &Schema,
        constraints: Constraints<'_>,
    ) -> Result<Vec<BTreeMap<String, Sort>>, String> {
        if self.is_legacy() {
            return Ok(Vec::new());
        }
        // A cross-sort equality could otherwise turn a live key into
        // apparently rigid text in the frontier of a later firing.
        for equality in constraints.egds {
            equality.value_sort(schema)?;
        }
        constraints
            .tgds
            .iter()
            .map(|rule| rule.frontier_sorts(schema))
            .collect()
    }
}

impl TargetTgd {
    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
    }

    fn frontier_sorts(&self, schema: &Schema) -> Result<BTreeMap<String, Sort>, String> {
        let body = vars(&self.body);
        let head = vars(&self.head);
        let mut sorts = BTreeMap::new();
        for (term, sort) in self
            .body
            .iter()
            .chain(&self.head)
            .flat_map(|atom| atom.positions(schema))
        {
            if let PTerm::Var { name } = term {
                if sorts
                    .insert(name.clone(), sort.clone())
                    .is_some_and(|prior| prior != sort)
                {
                    return Err(format!(
                        "target tgd `{}`: `typed_v1` variable `{name}` occurs at different sorts",
                        self.name
                    ));
                }
            }
        }
        sorts.retain(|name, _| body.contains(name) && head.contains(name));
        Ok(sorts)
    }
}
impl TargetEgd {
    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
    }
}
impl Denial {
    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
    }
}

/// The three constraint families of a goal (all empty for earlier goals).
#[derive(Clone, Copy, Debug)]
pub struct Constraints<'a> {
    pub tgds: &'a [TargetTgd],
    pub egds: &'a [TargetEgd],
    pub denials: &'a [Denial],
}

impl Constraints<'static> {
    pub const NONE: Constraints<'static> = Constraints {
        tgds: &[],
        egds: &[],
        denials: &[],
    };
}

impl Constraints<'_> {
    pub fn is_empty(&self) -> bool {
        self.tgds.is_empty() && self.egds.is_empty() && self.denials.is_empty()
    }

    /// Structural admission: names unique, variables safe, existential slots
    /// well formed. Relation names are checked against the catalogue by the
    /// caller (`check_relations`).
    pub fn admit(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        let bad = |what: &str, name: &str, why: &str| Err(format!("{what} `{name}`: {why}"));
        for t in self.tgds {
            if !names.insert(t.name.as_str()) {
                return bad("target tgd", &t.name, "name is not unique");
            }
            if t.body.is_empty() || t.head.is_empty() {
                return bad("target tgd", &t.name, "needs a body and a head");
            }
            let body = vars(&t.body);
            let head = vars(&t.head);
            for e in t.exists.keys() {
                if body.contains(e) {
                    return bad(
                        "target tgd",
                        &t.name,
                        "existential variable occurs in the body",
                    );
                }
                if !head.contains(e) {
                    return bad("target tgd", &t.name, "existential variable is unused");
                }
            }
            if let Some(v) = head
                .iter()
                .find(|v| !body.contains(*v) && !t.exists.contains_key(*v))
            {
                return bad(
                    "target tgd",
                    &t.name,
                    &format!("head variable `{v}` is unbound"),
                );
            }
        }
        for e in self.egds {
            if !names.insert(e.name.as_str()) {
                return bad("target egd", &e.name, "name is not unique");
            }
            if e.body.is_empty() {
                return bad("target egd", &e.name, "needs a body");
            }
            let body = vars(&e.body);
            for term in [&e.a, &e.b] {
                if let PTerm::Var { name } = term {
                    if !body.contains(name) {
                        return bad("target egd", &e.name, "equated variable is unbound");
                    }
                }
            }
        }
        for d in self.denials {
            if !names.insert(d.name.as_str()) {
                return bad("denial", &d.name, "name is not unique");
            }
            if d.body.is_empty() {
                return bad("denial", &d.name, "needs a body");
            }
        }
        Ok(())
    }

    /// Every relation named by a constraint must exist in the catalogue.
    pub fn check_relations(&self, known: &dyn Fn(&str) -> bool) -> Result<(), String> {
        for a in self.atoms() {
            if !known(&a.relation) {
                return Err(format!(
                    "constraint names relation `{}` outside the catalogue",
                    a.relation
                ));
            }
        }
        Ok(())
    }

    pub(super) fn atoms(&self) -> impl Iterator<Item = &PAtom> {
        self.tgds
            .iter()
            .flat_map(|t| t.body.iter().chain(t.head.iter()))
            .chain(self.egds.iter().flat_map(|e| e.body.iter()))
            .chain(self.denials.iter().flat_map(|d| d.body.iter()))
    }

    /// Typed admission against the catalogue (Astra r2 B07): every atom names
    /// a catalogue relation, every field is a declared value field of it, every
    /// constant is canonical for its sort, and every variable has one sort
    /// across all of its occurrences within its constraint. A misspelled field
    /// is an error, never an absent (unmatched) one.
    pub fn check_typed(&self, cat: &Catalogue) -> Result<(), String> {
        self.check_relations(&|r| cat.has_relation(r))?;
        let atom_sorts = |a: &PAtom, vars: &mut BTreeMap<String, Sort>, who: &str| {
            let sorts = cat.value_fields(&a.relation).unwrap_or_default();
            let mut term = |t: &PTerm, sort: Sort, what: &str| match t {
                PTerm::Const { value } => Const::new(sort, value.clone())
                    .map(|_| ())
                    .map_err(|e| format!("{who}: constant `{value}` for {what}: {e}")),
                PTerm::Var { name } => match vars.get(name) {
                    Some(have) if sort_class(have) != sort_class(&sort) => Err(format!(
                        "{who}: variable `{name}` is used at two sorts ({have:?} and {sort:?})"
                    )),
                    _ => {
                        vars.entry(name.clone()).or_insert(sort);
                        Ok(())
                    }
                },
            };
            term(&a.key, cat.key_sort(&a.relation), "the key")?;
            for (f, t) in &a.fields {
                let Some(sort) = sorts.get(f) else {
                    return Err(format!(
                        "{who}: relation `{}` has no field `{f}`",
                        a.relation
                    ));
                };
                term(t, sort.clone(), &format!("field `{f}`"))?;
            }
            Ok::<(), String>(())
        };
        let judge = |who: String, atoms: &[&PAtom], eq: Option<(&PTerm, &PTerm)>| {
            let mut vars = BTreeMap::new();
            for a in atoms {
                atom_sorts(a, &mut vars, &who)?;
            }
            if let Some((a, b)) = eq {
                let sort_of = |t: &PTerm| match t {
                    PTerm::Var { name } => vars.get(name).cloned(),
                    PTerm::Const { .. } => None,
                };
                if let (Some(x), Some(y)) = (sort_of(a), sort_of(b)) {
                    if sort_class(&x) != sort_class(&y) {
                        return Err(format!("{who}: equated terms have different sorts"));
                    }
                }
                for (t, other) in [(a, b), (b, a)] {
                    if let (PTerm::Const { value }, Some(sort)) = (t, sort_of(other)) {
                        Const::new(sort, value.clone())
                            .map_err(|e| format!("{who}: constant `{value}`: {e}"))?;
                    }
                }
            }
            Ok::<(), String>(())
        };
        for t in self.tgds {
            let atoms: Vec<&PAtom> = t.body.iter().chain(t.head.iter()).collect();
            judge(format!("target tgd `{}`", t.name), &atoms, None)?;
        }
        for e in self.egds {
            let atoms: Vec<&PAtom> = e.body.iter().collect();
            judge(
                format!("target egd `{}`", e.name),
                &atoms,
                Some((&e.a, &e.b)),
            )?;
        }
        for d in self.denials {
            let atoms: Vec<&PAtom> = d.body.iter().collect();
            judge(format!("denial `{}`", d.name), &atoms, None)?;
        }
        Ok(())
    }
}

/// Keys and strings are opaque text and join freely; other scalar sorts join
/// only their own kind.
fn sort_class(s: &Sort) -> Option<crate::world::transition_contract::Attr> {
    use crate::world::transition_contract::Attr;
    match s {
        Sort::Key { .. } | Sort::Attr { ty: Attr::Str } => None,
        Sort::Attr { ty } => Some(*ty),
    }
}

fn vars(atoms: &[PAtom]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for a in atoms {
        for t in std::iter::once(&a.key).chain(a.fields.values()) {
            if let PTerm::Var { name } = t {
                out.insert(name.clone());
            }
        }
    }
    out
}

/// The value of a term under `env` (`None` for an unbound variable).
pub fn resolve(term: &PTerm, env: &Env) -> Option<String> {
    match term {
        PTerm::Const { value } => Some(value.clone()),
        PTerm::Var { name } => env.get(name).cloned(),
    }
}

/// The row id an atom denotes under a complete `env`.
pub fn atom_row(atom: &PAtom, env: &Env) -> Option<RowId> {
    Some(RowId {
        relation: atom.relation.clone(),
        key: resolve(&atom.key, env)?,
    })
}

fn bind(term: &PTerm, value: &str, env: &mut Env) -> bool {
    match term {
        PTerm::Const { value: c } => c == value,
        PTerm::Var { name } => match env.get(name) {
            Some(v) => v == value,
            None => {
                env.insert(name.clone(), value.to_owned());
                true
            }
        },
    }
}

/// The definition of one match: `atom` against one row. Every field the atom
/// names must be present and agree; the key must agree.
pub fn unify(atom: &PAtom, id: &RowId, fields: &Fields, env: &mut Env) -> bool {
    if id.relation != atom.relation || !bind(&atom.key, &id.key, env) {
        return false;
    }
    atom.fields
        .iter()
        .all(|(f, term)| fields.get(f).is_some_and(|v| bind(term, v, env)))
}

/// Production matcher: a relation index, nested join in body order.
pub fn match_indexed(
    body: &[PAtom],
    rows: &BTreeMap<RowId, Fields>,
    seed: &Env,
    m: &mut Meter,
) -> Result<Vec<Env>, Limit> {
    let mut by_rel: BTreeMap<&str, Vec<(&RowId, &Fields)>> = BTreeMap::new();
    for (id, f) in rows {
        by_rel
            .entry(id.relation.as_str())
            .or_default()
            .push((id, f));
    }
    let mut out: BTreeSet<Env> = BTreeSet::new();
    fn go(
        body: &[PAtom],
        i: usize,
        by_rel: &BTreeMap<&str, Vec<(&RowId, &Fields)>>,
        env: &Env,
        out: &mut BTreeSet<Env>,
        m: &mut Meter,
    ) -> Result<(), Limit> {
        let Some(atom) = body.get(i) else {
            out.insert(env.clone());
            return Ok(());
        };
        for (id, f) in by_rel.get(atom.relation.as_str()).into_iter().flatten() {
            m.charge(Limit::Matches, 1)?;
            let mut next = env.clone();
            if unify(atom, id, f, &mut next) {
                go(body, i + 1, by_rel, &next, out, m)?;
            }
        }
        Ok(())
    }
    go(body, 0, &by_rel, seed, &mut out, m)?;
    Ok(out.into_iter().collect())
}

/// Verifier matcher: a plain scan of every row for every atom.
pub fn match_scan(
    body: &[PAtom],
    rows: &[(RowId, Fields)],
    seed: &Env,
    m: &mut Meter,
) -> Result<Vec<Env>, Limit> {
    let mut envs: Vec<Env> = vec![seed.clone()];
    for atom in body {
        let mut next: Vec<Env> = Vec::new();
        for env in &envs {
            for (id, f) in rows {
                m.charge(Limit::Matches, 1)?;
                let mut e = env.clone();
                if unify(atom, id, f, &mut e) {
                    next.push(e);
                }
            }
        }
        envs = next;
    }
    envs.sort();
    envs.dedup();
    Ok(envs)
}
