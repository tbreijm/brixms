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

use crate::world::transition_contract::{doc_digest, InputError, Limit, Meter, WireDoc, D};
use crate::world::transition_preview::RowId;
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

impl TargetTgd {
    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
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
        let atoms = self
            .tgds
            .iter()
            .flat_map(|t| t.body.iter().chain(t.head.iter()))
            .chain(self.egds.iter().flat_map(|e| e.body.iter()))
            .chain(self.denials.iter().flat_map(|d| d.body.iter()));
        for a in atoms {
            if !known(&a.relation) {
                return Err(format!(
                    "constraint names relation `{}` outside the catalogue",
                    a.relation
                ));
            }
        }
        Ok(())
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
