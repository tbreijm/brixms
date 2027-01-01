//! Independent F3 migration chase and log verifier (`verify_log` over a
//! production `brix.world.chase-log@1`).
//!
//! Written from the contract's C-5/C-6 text and the F3 semantics, with
//! plain data structures (vectors and linear scans, no index): source-to-target
//! triggers in `(rule digest, source row)` order; per-trigger resolution by
//! adoption, then operator binding, then the restricted check; goal-stable
//! null births; key-FD clashes with both origins; declared target EGDs
//! (equate or clash), TGDs and denials; one event at a time with the strict
//! scheduler EGD < existential-free ST/TGD < existential ST/TGD, then denials.
//!
//! The verifier re-derives the unique next event after every prefix, encodes
//! it as canonical JSON and compares it with the claimed event. It reads the
//! production wire shapes (digests as lowercase hex, `{"kind":..}` tags) but
//! shares no code with production.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::dpo::{CatalogueEquation, GRows};
use crate::gate::GSchema;
use crate::json::{canon, J};
use crate::matcher::Work;
use crate::model::{
    doc_digest, enc_sort, hex, valid_const, Attr, Const, Digest32, Null, Sort, Value,
};

type D = Digest32;
type Fields = BTreeMap<String, String>;
type Env = BTreeMap<String, String>;
type RowId = (String, String);
/// A spelling only identifies a null at a position of the recorded sort.
#[derive(Default)]
struct Births(BTreeMap<String, Vec<(Sort, D)>>);

impl Births {
    fn get(&self, sort: &Sort, spelling: &str) -> Option<&D> {
        self.0
            .get(spelling)?
            .iter()
            .find_map(|(kind, birth)| (kind == sort).then_some(birth))
    }

    fn set(&mut self, sort: Sort, spelling: &str, birth: D) {
        let classes = self.0.entry(spelling.to_owned()).or_default();
        if let Some((_, stored)) = classes.iter_mut().find(|(kind, _)| kind == &sort) {
            *stored = birth;
        } else {
            classes.push((sort, birth));
        }
    }

    fn remove(&mut self, sort: &Sort, spelling: &str) {
        if let Some(classes) = self.0.get_mut(spelling) {
            classes.retain(|(kind, _)| kind != sort);
            if classes.is_empty() {
                self.0.remove(spelling);
            }
        }
    }
}

#[derive(Debug)]
pub enum Stop {
    Work,
    Firings,
    Unions,
    Invalid(String),
}

fn bad<T>(why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Invalid(why.into()))
}

// ---------------------------------------------------------------------------
// Decoding the goal's rules and constraints
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum HeadVal {
    Const(String),
    SourceKey,
    SourceField(String),
}

#[derive(Clone, Debug)]
enum KeyPolicy {
    Skolem(String),
    Operator,
    Source(Option<String>),
}

#[derive(Clone, Debug)]
struct St {
    id: D,
    name: String,
    source_relation: String,
    head_relation: String,
    slot: String,
    key: KeyPolicy,
    fields: BTreeMap<String, HeadVal>,
}

impl St {
    fn existential(&self) -> bool {
        !matches!(self.key, KeyPolicy::Source(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Term {
    Var(String),
    Const(String),
}

#[derive(Clone, Debug)]
struct Atom {
    relation: String,
    key: Term,
    fields: BTreeMap<String, Term>,
}

impl Atom {
    fn terms<'a>(&'a self, schema: &'a GSchema) -> impl Iterator<Item = (&'a Term, Sort)> + 'a {
        std::iter::once((&self.key, Sort::Key(self.relation.clone()))).chain(
            self.fields
                .iter()
                .map(|(field, term)| (term, schema.field_sort(&self.relation, field))),
        )
    }
}

struct Tgd {
    id: D,
    name: String,
    body: Vec<Atom>,
    head: Vec<Atom>,
    exists: BTreeMap<String, String>,
}
impl Tgd {
    fn typed_frontier(&self, schema: &GSchema) -> Result<BTreeMap<String, Sort>, Stop> {
        let mut sorts = BTreeMap::new();
        for atom in self.body.iter().chain(&self.head) {
            let Some(arrows) = schema.arrows(&atom.relation) else {
                return bad(format!("target tgd `{}`: unknown relation", self.name));
            };
            if atom.fields.keys().any(|name| {
                !arrows.contains_key(name) && !schema.has_attribute(&atom.relation, name)
            }) {
                return bad(format!("target tgd `{}`: unknown field", self.name));
            }
            for (term, sort) in atom.terms(schema) {
                match term {
                    Term::Var(name) => {
                        if sorts
                            .insert(name.clone(), sort.clone())
                            .is_some_and(|prior| prior != sort)
                        {
                            return bad(format!(
                                "target tgd `{}`: variable `{name}` has different sorts",
                                self.name
                            ));
                        }
                    }
                    Term::Const(text) => {
                        valid_const(&Const {
                            sort,
                            text: text.clone(),
                        })
                        .map_err(|why| {
                            Stop::Invalid(format!("target tgd `{}`: {why}", self.name))
                        })?;
                    }
                }
            }
        }
        let body = vars(&self.body);
        let head = vars(&self.head);
        sorts.retain(|name, _| body.contains(name) && head.contains(name));
        Ok(sorts)
    }
}
struct Egd {
    sorts: (Sort, Sort),
    id: D,
    name: String,
    body: Vec<Atom>,
    a: Term,
    b: Term,
}
struct Denial {
    id: D,
    name: String,
    body: Vec<Atom>,
}

fn s_of(j: Option<&J>, what: &str) -> Result<String, Stop> {
    match j {
        Some(J::Str(s)) => Ok(s.clone()),
        _ => bad(format!("{what}: expected a string")),
    }
}

fn term_of(j: &J) -> Result<Term, Stop> {
    match j.get("kind") {
        Some(J::Str(k)) if k == "var" => Ok(Term::Var(s_of(j.get("name"), "var name")?)),
        Some(J::Str(k)) if k == "const" => Ok(Term::Const(s_of(j.get("value"), "const value")?)),
        _ => bad("unknown term"),
    }
}

fn atoms_of(j: Option<&J>, what: &str) -> Result<Vec<Atom>, Stop> {
    let Some(J::Arr(items)) = j else {
        return bad(format!("{what}: expected an array"));
    };
    items
        .iter()
        .map(|a| {
            let mut fields = BTreeMap::new();
            if let Some(J::Obj(m)) = a.get("fields") {
                for (k, v) in m {
                    fields.insert(k.clone(), term_of(v)?);
                }
            }
            Ok(Atom {
                relation: s_of(a.get("relation"), "atom relation")?,
                key: term_of(a.get("key").unwrap_or(&J::Null))?,
                fields,
            })
        })
        .collect()
}

fn list<'a>(j: &'a J, key: &str) -> &'a [J] {
    match j.get(key) {
        Some(J::Arr(v)) => v,
        _ => &[],
    }
}

fn st_of(j: &J) -> Result<St, Stop> {
    let key = {
        let k = j.get("key").unwrap_or(&J::Null);
        match k.get("kind") {
            Some(J::Str(t)) if t == "skolem" => KeyPolicy::Skolem(s_of(k.get("prefix"), "prefix")?),
            Some(J::Str(t)) if t == "operator" => KeyPolicy::Operator,
            Some(J::Str(t)) if t == "source" => KeyPolicy::Source(match k.get("field") {
                Some(J::Str(f)) => Some(f.clone()),
                _ => None,
            }),
            _ => return bad("unknown key policy"),
        }
    };
    let mut fields = BTreeMap::new();
    if let Some(J::Obj(m)) = j.get("fields") {
        for (f, v) in m {
            let hv = match v.get("kind") {
                Some(J::Str(t)) if t == "const" => HeadVal::Const(s_of(v.get("value"), "value")?),
                Some(J::Str(t)) if t == "source_key" => HeadVal::SourceKey,
                Some(J::Str(t)) if t == "source_field" => {
                    HeadVal::SourceField(s_of(v.get("field"), "field")?)
                }
                _ => return bad("unknown head value"),
            };
            fields.insert(f.clone(), hv);
        }
    }
    Ok(St {
        id: doc_digest("brix.world.migration-st@1", j),
        name: s_of(j.get("name"), "name")?,
        source_relation: s_of(j.get("source_relation"), "source_relation")?,
        head_relation: s_of(j.get("head_relation"), "head_relation")?,
        slot: s_of(j.get("slot"), "slot")?,
        key,
        fields,
    })
}

// ---------------------------------------------------------------------------
// Matching: nested scan, canonical environment order
// ---------------------------------------------------------------------------

fn bind(t: &Term, value: &str, env: &mut Env) -> bool {
    match t {
        Term::Const(c) => c == value,
        Term::Var(v) => match env.get(v) {
            Some(x) => x == value,
            None => {
                env.insert(v.clone(), value.to_owned());
                true
            }
        },
    }
}

fn unify(a: &Atom, id: &RowId, f: &Fields, env: &mut Env) -> bool {
    id.0 == a.relation
        && bind(&a.key, &id.1, env)
        && a.fields
            .iter()
            .all(|(k, t)| f.get(k).is_some_and(|v| bind(t, v, env)))
}

fn scan(
    body: &[Atom],
    rows: &[(RowId, Fields)],
    seed: &Env,
    work: &mut Work,
) -> Result<Vec<Env>, Stop> {
    let mut envs = vec![seed.clone()];
    for a in body {
        let mut next = Vec::new();
        for env in &envs {
            for (id, f) in rows {
                if !work.charge(1) {
                    return Err(Stop::Work);
                }
                let mut e = env.clone();
                if unify(a, id, f, &mut e) {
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

fn value_of(t: &Term, env: &Env) -> Option<String> {
    match t {
        Term::Const(c) => Some(c.clone()),
        Term::Var(v) => env.get(v).cloned(),
    }
}

fn row_of(a: &Atom, env: &Env) -> Option<RowId> {
    Some((a.relation.clone(), value_of(&a.key, env)?))
}

// ---------------------------------------------------------------------------
// Origins, staged rows
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    Source {
        rule: D,
        source: RowId,
    },
    Binding {
        birth: D,
    },
    Destination {
        row: RowId,
    },
    Derived {
        constraint: D,
        event: u64,
    },
    Head {
        constraint: D,
        event: u64,
        atom: u64,
    },
}

fn row_j(r: &RowId) -> J {
    J::obj(vec![("relation", J::s(&r.0)), ("key", J::s(&r.1))])
}
fn map_j(m: &BTreeMap<String, String>) -> J {
    J::Obj(m.iter().map(|(k, v)| (k.clone(), J::s(v))).collect())
}
fn d_j(d: &D) -> J {
    J::Str(hex(d))
}

fn origin_j(o: &Origin) -> J {
    match o {
        Origin::Source { rule, source } => J::kind(
            "source",
            vec![("rule", d_j(rule)), ("source", row_j(source))],
        ),
        Origin::Binding { birth } => J::kind("binding", vec![("birth", d_j(birth))]),
        Origin::Destination { row } => J::kind("destination", vec![("row", row_j(row))]),
        Origin::Derived { constraint, event } => J::kind(
            "derived",
            vec![
                ("constraint", d_j(constraint)),
                ("event", J::Int(i128::from(*event))),
            ],
        ),
        Origin::Head {
            constraint,
            event,
            atom,
        } => J::kind(
            "head",
            vec![
                ("constraint", d_j(constraint)),
                ("event", J::Int(i128::from(*event))),
                ("atom", J::Int(i128::from(*atom))),
            ],
        ),
    }
}

#[derive(Clone, Debug)]
struct Staged {
    id: RowId,
    fields: Fields,
    producers: BTreeSet<u64>,
    origins: BTreeSet<Origin>,
}

enum Cause {
    KeyFd {
        relation: String,
        key: String,
        field: String,
    },
    Equation {
        witness: EquationWitness,
    },
    Egd {
        constraint: D,
        witness: Env,
    },
}

struct EquationWitness {
    equation: D,
    source: RowId,
    left: Vec<RowId>,
    right: Vec<RowId>,
}

impl EquationWitness {
    fn json(&self) -> J {
        J::obj(vec![
            ("equation", d_j(&self.equation)),
            ("source", row_j(&self.source)),
            ("left", J::Arr(self.left.iter().map(row_j).collect())),
            ("right", J::Arr(self.right.iter().map(row_j).collect())),
        ])
    }
}

struct Collision {
    cause: Cause,
    a: String,
    b: String,
    origins: BTreeSet<Origin>,
    /// At least one side is a live null: a queued key-FD equality (an
    /// `fd_equate` event), not a clash.
    mergeable: bool,
}

/// A key-FD disagreement: the position and the two ordered values.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FdDiff {
    relation: String,
    key: String,
    field: String,
    a: String,
    b: String,
}

fn compare_field(sort: &Sort, a: &str, ab: Option<&D>, b: &str, bb: Option<&D>) -> Ordering {
    if ab.is_some() || bb.is_some() {
        return ab.cmp(&bb);
    }
    if *sort == Sort::Attr(Attr::Int) {
        return a
            .parse::<i64>()
            .ok()
            .cmp(&b.parse::<i64>().ok())
            .then(a.cmp(b));
    }
    a.cmp(b)
}

/// Every key-FD disagreement between `rows` and the rows already present:
/// the least pair of two rigid values (a clash) and the least pair with a live
/// null (a queued equality).
fn existing_diffs(
    rows: &[(RowId, Fields)],
    lookup: &dyn Fn(&RowId) -> Option<Fields>,
    nulls: &Births,
    schema: &GSchema,
) -> (Option<FdDiff>, Option<FdDiff>) {
    let (mut rigid, mut soft): (Option<FdDiff>, Option<FdDiff>) = (None, None);
    for (id, fields) in rows {
        let Some(have) = lookup(id) else { continue };
        for (f, v) in fields {
            let Some(e) = have.get(f).filter(|e| *e != v) else {
                continue;
            };
            let sort = schema.field_sort(&id.0, f);
            let cmp = |a: &str, b: &str| {
                compare_field(&sort, a, nulls.get(&sort, a), b, nulls.get(&sort, b))
            };
            let (a, b) = if cmp(e, v).is_gt() {
                (v.clone(), e.clone())
            } else {
                (e.clone(), v.clone())
            };
            let d = FdDiff {
                relation: id.0.clone(),
                key: id.1.clone(),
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

fn under_inputs(o: &BTreeSet<Origin>) -> bool {
    o.iter()
        .any(|x| matches!(x, Origin::Destination { .. } | Origin::Binding { .. }))
}

fn contains(row: &Fields, head: &Fields) -> bool {
    head.iter().all(|(k, v)| row.get(k) == Some(v))
}

fn cause_j(c: &Cause) -> J {
    match c {
        Cause::KeyFd {
            relation,
            key,
            field,
        } => J::kind(
            "key_fd",
            vec![
                ("relation", J::s(relation)),
                ("key", J::s(key)),
                ("field", J::s(field)),
            ],
        ),
        Cause::Equation { witness } => J::kind("equation", vec![("witness", witness.json())]),
        Cause::Egd {
            constraint,
            witness,
        } => J::kind(
            "egd",
            vec![("constraint", d_j(constraint)), ("witness", map_j(witness))],
        ),
    }
}

fn substitute(
    mut rows: Vec<Staged>,
    victim: &str,
    rep: &str,
    victim_sort: &Sort,
    dest: &BTreeMap<RowId, Fields>,
    nulls: &Births,
    schema: &GSchema,
) -> (Vec<Staged>, Option<Collision>) {
    for row in &mut rows {
        if row.id.1 == victim && matches!(victim_sort, Sort::Key(relation) if relation == &row.id.0)
        {
            row.id.1 = rep.to_owned();
        }
        for (field, value) in &mut row.fields {
            if value == victim && &schema.field_sort(&row.id.0, field) == victim_sort {
                *value = rep.to_owned();
            }
        }
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    let collision = rows.chunk_by(|a, b| a.id == b.id).find_map(|same| {
        let id = &same[0].id;
        let retained = dest.get(id);
        if same.len() == 1 && retained.is_none() {
            return None;
        }
        let fields: BTreeSet<_> = same
            .iter()
            .flat_map(|r| r.fields.keys())
            .chain(retained.into_iter().flat_map(Fields::keys))
            .collect();
        fields.into_iter().find_map(|field| {
            let from_rows = same.iter().filter_map(|r| r.fields.get(field));
            let have = retained.and_then(|r| r.get(field));
            let values: BTreeSet<_> = from_rows.chain(have).collect();
            let sort = schema.field_sort(&id.0, field);
            let mut values: Vec<_> = values.into_iter().collect();
            values.sort_by(|a, b| {
                compare_field(&sort, a, nulls.get(&sort, a), b, nulls.get(&sort, b))
            });
            let mut values = values.into_iter();
            let (a, b) = (values.next()?, values.next()?);
            let mut origins = BTreeSet::new();
            for occurrence in same {
                if occurrence
                    .fields
                    .get(field)
                    .is_some_and(|v| v == a || v == b)
                {
                    origins.extend(occurrence.origins.iter().cloned());
                }
            }
            if have.is_some_and(|v| v == a || v == b) {
                origins.insert(Origin::Destination { row: id.clone() });
            }
            Some(Collision {
                cause: Cause::KeyFd {
                    relation: id.0.clone(),
                    key: id.1.clone(),
                    field: field.clone(),
                },
                a: a.clone(),
                b: b.clone(),
                origins,
                mergeable: nulls.get(&sort, a).is_some() || nulls.get(&sort, b).is_some(),
            })
        })
    });
    if collision.as_ref().is_some_and(|c| c.mergeable) {
        return (rows, collision);
    }
    let mut folded: Vec<Staged> = Vec::new();
    for row in rows {
        if let Some(prior) = folded.last_mut().filter(|r| r.id == row.id) {
            for (name, value) in row.fields {
                prior.fields.entry(name).or_insert(value);
            }
            prior.producers.extend(row.producers);
            prior.origins.extend(row.origins);
        } else {
            folded.push(row);
        }
    }
    (folded, collision)
}

// The second component identifies a provisional existential independently
// of the physical name in the first component.
type HeadTerm = (String, Option<(String, D)>);

fn compare_terms(a: &HeadTerm, b: &HeadTerm, sort: &Sort, live: &Births) -> Ordering {
    fn birth<'a>(term: &'a HeadTerm, sort: &Sort, live: &'a Births) -> Option<&'a D> {
        term.1
            .as_ref()
            .map(|(_, birth)| birth)
            .or_else(|| live.get(sort, &term.0))
    }
    compare_field(sort, &a.0, birth(a, sort, live), &b.0, birth(b, sort, live)).then(a.cmp(b))
}
type HeadRow = (u64, String, HeadTerm, BTreeMap<String, HeadTerm>);

enum HeadClosure {
    Rows(GRows, BTreeSet<String>),
    Clash(FdDiff, [Option<u64>; 2]),
    Equate(FdDiff),
    Occupied(RowId, Fields, Fields),
}

fn close_head(
    mut occurrences: Vec<HeadRow>,
    live: &Births,
    schema: &GSchema,
    existing: &dyn Fn(&RowId) -> Option<Fields>,
    work: &mut Work,
    unions: &mut Work,
) -> Result<HeadClosure, Stop> {
    let cost = occurrences
        .iter()
        .map(|(_, _, _, f)| 1 + f.len() as u64)
        .sum();
    let mut eliminated = BTreeSet::new();
    loop {
        if !work.charge(cost) {
            return Err(Stop::Work);
        }
        occurrences.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| compare_terms(&a.2, &b.2, &Sort::Key(a.1.clone()), live))
                .then(a.0.cmp(&b.0))
        });
        let mut equality = None;
        let mut rows = Vec::new();
        for group in occurrences.chunk_by(|a, b| a.1 == b.1 && a.2 == b.2) {
            let (_, relation, key, _) = &group[0];
            let row = (relation.clone(), key.0.clone());
            let retained = key.1.is_none().then(|| existing(&row)).flatten();
            if !work.charge(retained.as_ref().map_or(0, |f| f.len() as u64)) {
                return Err(Stop::Work);
            }
            let fields: BTreeSet<_> = group.iter().flat_map(|(_, _, _, f)| f.keys()).collect();
            let mut required = Fields::new();
            for field in fields {
                let mut values = Vec::new();
                for (atom, _, _, fields) in group {
                    if let Some(value) = fields.get(field) {
                        values.push((value.clone(), Some(*atom)));
                    }
                }
                if let Some(value) = retained.as_ref().and_then(|r| r.get(field)) {
                    values.push(((value.clone(), None), None));
                }
                let sort = schema.field_sort(relation, field);
                values
                    .sort_by(|(a, ai), (b, bi)| compare_terms(a, b, &sort, live).then(ai.cmp(bi)));
                values.dedup_by(|a, b| a.0 == b.0);
                let (a, a_label) = &values[0];
                if let Some((b, b_label)) = values.get(1) {
                    let d = FdDiff {
                        relation: relation.clone(),
                        key: row.1.clone(),
                        field: field.clone(),
                        a: a.0.clone(),
                        b: b.0.clone(),
                    };
                    if b.1.is_some() {
                        equality = Some((b.clone(), a.clone()));
                    } else if a.1.is_some() {
                        equality = Some((a.clone(), b.clone()));
                    } else if live.get(&sort, &a.0).is_some() || live.get(&sort, &b.0).is_some() {
                        return Ok(HeadClosure::Equate(d));
                    } else {
                        return Ok(HeadClosure::Clash(d, [*a_label, *b_label]));
                    }
                    break;
                }
                required.insert(field.clone(), a.0.clone());
            }
            if equality.is_some() {
                break;
            }
            rows.push((row, key.1.is_some(), required));
        }
        if let Some((victim, rep)) = equality {
            if !unions.charge(1) {
                return Err(Stop::Unions);
            }
            eliminated.extend(victim.1.iter().map(|(slot, _)| slot.clone()));
            for (_, _, key, fields) in &mut occurrences {
                if *key == victim {
                    *key = rep.clone();
                }
                for value in fields.values_mut() {
                    if *value == victim {
                        *value = rep.clone();
                    }
                }
            }
            continue;
        }

        let mut materialized = GRows::new();
        for (row, provisional, required) in rows {
            if provisional {
                if let Some(have) = existing(&row) {
                    return Ok(HeadClosure::Occupied(row, have, required));
                }
            }
            if let Some(have) = materialized.insert(row.clone(), required.clone()) {
                return Ok(HeadClosure::Occupied(row, have, required));
            }
        }
        return Ok(HeadClosure::Rows(materialized, eliminated));
    }
}

// ---------------------------------------------------------------------------
// The chase
// ---------------------------------------------------------------------------

struct Trigger {
    rule: D,
    tgd: usize,
    source: RowId,
    head: Fields,
    birth: D,
    key: Option<String>,
}

fn null_birth(rule: &D, slot: &str, relation: &str, key: &str) -> D {
    let frontier = J::obj(vec![(
        "source",
        J::kind(
            "const",
            vec![(
                "value",
                J::obj(vec![
                    ("sort", enc_sort(&Sort::Key(relation.to_owned()))),
                    ("text", J::s(key)),
                ]),
            )],
        ),
    )]);
    doc_digest(
        "brix.world.chase-null@1",
        &J::obj(vec![
            ("frontier", frontier),
            ("rule", d_j(rule)),
            ("slot", J::s(slot)),
        ]),
    )
}

fn target_null(rule: &D, slot: &str, frontier: &Env) -> D {
    doc_digest(
        "brix.world.migrate-target-null@1",
        &J::obj(vec![
            ("frontier", map_j(frontier)),
            ("rule", d_j(rule)),
            ("slot", J::s(slot)),
        ]),
    )
}

fn equation_id((source, left, right): &CatalogueEquation) -> D {
    let path = |arrows: &[String]| J::Arr(arrows.iter().map(|name| J::s(name)).collect());
    doc_digest(
        "brix.world.path-equation@1",
        &J::obj(vec![
            ("source", J::s(source)),
            ("left", path(left)),
            ("right", path(right)),
        ]),
    )
}

fn generated_key(prefix: &str, birth: &D) -> String {
    format!("{prefix}{}", hex(birth))
}

/// An adopted class: its birth, physical key and adoption reference.
#[derive(PartialEq)]
pub struct Adoption {
    pub birth: D,
    pub value: String,
    pub adoption: J,
}

/// One source trigger of the goal, whatever became of it in the chase.
pub(crate) struct StTrigger {
    pub(crate) name: String,
    pub(crate) relation: String,
    pub(crate) source: RowId,
    pub(crate) head: Fields,
    pub(crate) birth: D,
    pub(crate) key: Option<String>,
}

/// A verified claim about one run.
pub struct Replayed {
    pub demanded: Vec<(RowId, Fields, BTreeSet<u64>)>,
    pub denied: usize,
    pub clash: Option<J>,
}

enum Cand {
    St(usize),
    Tgd(usize, Env),
}

pub struct Chase<'a> {
    typed_egd_order: bool,
    frontiers: BTreeMap<D, BTreeMap<String, Sort>>,
    rigid_labels: BTreeMap<Sort, BTreeSet<String>>,
    mixed_sorts: bool,
    equations: Vec<(D, &'a CatalogueEquation)>,
    schema: &'a GSchema,
    st: Vec<St>,
    tgds: Vec<Tgd>,
    egds: Vec<Egd>,
    denials: Vec<Denial>,
    trigs: Vec<Trigger>,
    done: Vec<bool>,
    staged: Vec<Staged>,
    dest: &'a BTreeMap<RowId, Fields>,
    bindings: BTreeMap<D, String>,
    target_binding_sorts: BTreeMap<D, String>,
    unused_target_bindings: BTreeSet<D>,
    adoptions: &'a [Adoption],
    nulls: Births,
    next_idx: u64,
    denied_emitted: usize,
    denied: usize,
    pending: Option<Collision>,
    clash: Option<J>,
    blocked: BTreeSet<(usize, Env)>,
    work: &'a mut Work,
    firings: &'a mut Work,
    unions: &'a mut Work,
}

fn unhex(s: &str) -> Result<D, Stop> {
    if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return bad("expected a lowercase digest");
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
            .map_err(|_| Stop::Invalid("hex".into()))?;
    }
    Ok(out)
}

/// The expected spec, rather than the claimed log, selects the order.
pub(crate) fn typed_egd_order(spec: &J) -> Result<bool, &'static str> {
    match spec.get("egd_order") {
        None => Ok(false),
        Some(J::Str(tag)) if tag == "birth_v2" => Ok(true),
        _ => Err("unknown declared-EGD order"),
    }
}

pub(crate) fn typed_target_births(spec: &J) -> Result<bool, &'static str> {
    match spec.get("target_births") {
        None => Ok(false),
        Some(J::Str(tag)) if tag == "typed_v1" => Ok(true),
        _ => Err("unknown target birth profile"),
    }
}

fn equality_sort(schema: &GSchema, body: &[Atom], left: &Term, right: &Term) -> Result<Sort, Stop> {
    let get = |term: &Term| -> Result<Option<Sort>, Stop> {
        let Term::Var(_) = term else {
            return Ok(None);
        };
        let mut sorts = Vec::new();
        for atom in body {
            if schema.arrows(&atom.relation).is_none() {
                return bad("unknown relation in the declared EGD");
            }
            if &atom.key == term {
                sorts.push(Sort::Key(atom.relation.clone()));
            }
            for (f, t) in &atom.fields {
                if t == term {
                    let is_arrow = schema
                        .arrows(&atom.relation)
                        .is_some_and(|a| a.contains_key(f));
                    if !is_arrow && !schema.has_attribute(&atom.relation, f) {
                        return bad("unknown field in the declared EGD");
                    }
                    sorts.push(schema.field_sort(&atom.relation, f));
                }
            }
        }
        sorts.sort_by(crate::model::cmp_sort);
        sorts.dedup();
        if sorts.len() != 1 {
            return bad("equated variable needs one declared sort");
        }
        Ok(sorts.pop())
    };
    let a = get(left)?;
    let b = get(right)?;
    if a.is_some() && b.is_some() && a != b {
        return bad("the equated terms have different sorts");
    }
    let sort = a.or(b).unwrap_or(Sort::Attr(Attr::Str));
    for term in [left, right] {
        let Term::Const(text) = term else { continue };
        let valid = match sort {
            Sort::Attr(Attr::Int) => crate::model::canonical_i64(text).is_ok(),
            Sort::Attr(Attr::Bool) => matches!(text.as_str(), "true" | "false"),
            Sort::Attr(Attr::Date) => crate::model::valid_date(text),
            Sort::Attr(Attr::Str) | Sort::Key(_) => true,
        };
        if !valid {
            return bad("invalid constant in the declared EGD");
        }
    }
    Ok(sort)
}

fn legacy_egd_sorts(schema: &GSchema, body: &[Atom], a: &Term, b: &Term) -> (Sort, Sort) {
    let positions: Vec<_> = body.iter().flat_map(|atom| atom.terms(schema)).collect();
    let sort_of = |term: &Term| {
        positions.iter().find_map(|(t, sort)| {
            (matches!(term, Term::Var(_)) && *t == term).then(|| sort.clone())
        })
    };
    let a = sort_of(a);
    let b = sort_of(b);
    let shared = a
        .as_ref()
        .or(b.as_ref())
        .cloned()
        .unwrap_or(Sort::Attr(Attr::Str));
    (a.unwrap_or_else(|| shared.clone()), b.unwrap_or(shared))
}

struct EgdOperand {
    text: String,
    sort: Sort,
    birth: Option<D>,
}

fn read_operand(term: &Term, sort: &Sort, env: &Env, live: &Births) -> Option<EgdOperand> {
    let text = value_of(term, env)?;
    let birth = match term {
        Term::Var(_) => live.get(sort, &text).copied(),
        Term::Const(_) => None,
    };
    Some(EgdOperand {
        text,
        sort: sort.clone(),
        birth,
    })
}

fn vars(atoms: &[Atom]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for a in atoms {
        for t in std::iter::once(&a.key).chain(a.fields.values()) {
            if let Term::Var(v) = t {
                out.insert(v.clone());
            }
        }
    }
    out
}

impl<'a> Chase<'a> {
    /// Decode the goal spec, derive the triggers and validate the intent.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        spec: &J,
        schema: &'a GSchema,
        origin: &BTreeMap<RowId, Fields>,
        dest: &'a BTreeMap<RowId, Fields>,
        bindings: &[J],
        adoptions: &'a [Adoption],
        work: &'a mut Work,
        firings: &'a mut Work,
        unions: &'a mut Work,
    ) -> Result<Chase<'a>, Stop> {
        let typed_egd_order = typed_egd_order(spec).map_err(|why| Stop::Invalid(why.into()))?;
        let typed_births = typed_target_births(spec).map_err(|why| Stop::Invalid(why.into()))?;
        let st: Vec<St> = list(spec, "st")
            .iter()
            .map(st_of)
            .collect::<Result<_, _>>()?;
        let mut tgds = Vec::new();
        for t in list(spec, "target_tgds") {
            let mut exists = BTreeMap::new();
            if let Some(J::Obj(m)) = t.get("exists") {
                for (k, v) in m {
                    exists.insert(k.clone(), s_of(Some(v), "exists prefix")?);
                }
            }
            tgds.push(Tgd {
                id: doc_digest("brix.world.migration-target-tgd@1", t),
                name: s_of(t.get("name"), "name")?,
                body: atoms_of(t.get("body"), "body")?,
                head: atoms_of(t.get("head"), "head")?,
                exists,
            });
        }
        let mut egds = Vec::new();
        for e in list(spec, "egds") {
            let body = atoms_of(e.get("body"), "body")?;
            let a = term_of(e.get("a").unwrap_or(&J::Null))?;
            let b = term_of(e.get("b").unwrap_or(&J::Null))?;
            let sorts = if typed_births || typed_egd_order {
                let sort = equality_sort(schema, &body, &a, &b)?;
                (sort.clone(), sort)
            } else {
                legacy_egd_sorts(schema, &body, &a, &b)
            };
            egds.push(Egd {
                sorts,
                id: doc_digest("brix.world.migration-target-egd@1", e),
                name: s_of(e.get("name"), "name")?,
                body,
                a,
                b,
            });
        }
        let mut denials = Vec::new();
        for d in list(spec, "denials") {
            denials.push(Denial {
                id: doc_digest("brix.world.migration-denial@1", d),
                name: s_of(d.get("name"), "name")?,
                body: atoms_of(d.get("body"), "body")?,
            });
        }
        // Structural admission of the constraints.
        let mut names = BTreeSet::new();
        for t in &tgds {
            if !names.insert(t.name.clone()) {
                return bad(format!("target tgd `{}`: name is not unique", t.name));
            }
            if t.body.is_empty() || t.head.is_empty() {
                return bad(format!("target tgd `{}`: needs a body and a head", t.name));
            }
            let (body, head) = (vars(&t.body), vars(&t.head));
            if t.exists
                .keys()
                .any(|e| body.contains(e) || !head.contains(e))
            {
                return bad(format!("target tgd `{}`: malformed existential", t.name));
            }
            if head
                .iter()
                .any(|v| !body.contains(v) && !t.exists.contains_key(v))
            {
                return bad(format!("target tgd `{}`: head variable is unbound", t.name));
            }
        }
        for e in &egds {
            if !names.insert(e.name.clone()) {
                return bad(format!("target egd `{}`: name is not unique", e.name));
            }
            let body = vars(&e.body);
            if e.body.is_empty()
                || [&e.a, &e.b]
                    .iter()
                    .any(|t| matches!(t, Term::Var(v) if !body.contains(v)))
            {
                return bad(format!("target egd `{}`: malformed", e.name));
            }
        }
        for d in &denials {
            if !names.insert(d.name.clone()) || d.body.is_empty() {
                return bad(format!("denial `{}`: malformed", d.name));
            }
        }
        let mut frontiers = BTreeMap::new();
        if typed_births {
            for rule in &tgds {
                frontiers.insert(rule.id, rule.typed_frontier(schema)?);
            }
        }
        // Triggers.
        let mut trigs = Vec::new();
        for (i, rule) in st.iter().enumerate() {
            for (id, fields) in origin {
                if id.0 != rule.source_relation {
                    continue;
                }
                let mut head = Fields::new();
                for (f, v) in &rule.fields {
                    let value = match v {
                        HeadVal::Const(c) => c.clone(),
                        HeadVal::SourceKey => id.1.clone(),
                        HeadVal::SourceField(s) => match fields.get(s) {
                            Some(x) => x.clone(),
                            None => {
                                return bad(format!("rule `{}`: source lacks `{s}`", rule.name))
                            }
                        },
                    };
                    head.insert(f.clone(), value);
                }
                let key = match &rule.key {
                    KeyPolicy::Source(None) => Some(id.1.clone()),
                    KeyPolicy::Source(Some(f)) => {
                        Some(fields.get(f).cloned().ok_or_else(|| {
                            Stop::Invalid(format!("rule `{}`: no key field", rule.name))
                        })?)
                    }
                    _ => None,
                };
                trigs.push(Trigger {
                    rule: rule.id,
                    tgd: i,
                    source: id.clone(),
                    head,
                    birth: null_birth(&rule.id, &rule.slot, &id.0, &id.1),
                    key,
                });
            }
        }
        trigs.sort_by(|a, b| (a.rule, &a.source).cmp(&(b.rule, &b.source)));
        // The intent against the goal's classes.
        let classes: BTreeMap<D, String> = trigs
            .iter()
            .filter(|t| st[t.tgd].existential())
            .map(|t| (t.birth, st[t.tgd].head_relation.clone()))
            .collect();
        let mut bmap = BTreeMap::new();
        let mut target_binding_sorts = BTreeMap::new();
        for b in bindings {
            let null = b.get("null").unwrap_or(&J::Null);
            let birth = unhex(&s_of(null.get("birth"), "binding birth")?)?;
            let value = b.get("value").unwrap_or(&J::Null);
            let sort = null.get("sort").unwrap_or(&J::Null);
            let same_sort = canon(sort) == canon(value.get("sort").unwrap_or(&J::Null));
            if let Some(rel) = classes.get(&birth) {
                if !same_sort || canon(sort) != canon(&enc_sort(&Sort::Key(rel.clone()))) {
                    return bad("binding sort is not the class's key sort");
                }
            } else {
                let Ok(Sort::Key(relation)) = crate::model::dec_sort(sort, "$.binding.null.sort")
                else {
                    return bad("target binding sort is not a key sort");
                };
                if !same_sort {
                    return bad("target binding value and null have different sorts");
                }
                target_binding_sorts.insert(birth, relation);
            }
            if bmap
                .insert(birth, s_of(value.get("text"), "binding text")?)
                .is_some()
            {
                return bad("two bindings for one null class");
            }
        }
        let mut seen = BTreeSet::new();
        for a in adoptions {
            if !classes.contains_key(&a.birth) {
                return bad("adoption names a null class this goal does not have");
            }
            if !seen.insert(a.birth) {
                return bad("two adoptions for one null class");
            }
            if bmap.get(&a.birth).is_some_and(|v| *v != a.value) {
                return bad("binding and adoption disagree on a class");
            }
        }
        let uses_mixed_sorts = |atoms: Vec<&Atom>| {
            let mut seen = BTreeMap::new();
            for (term, sort) in atoms.into_iter().flat_map(|a| a.terms(schema)) {
                if let Term::Var(name) = term {
                    if seen
                        .insert(name, sort.clone())
                        .is_some_and(|old| old != sort)
                    {
                        return true;
                    }
                }
            }
            false
        };
        let mixed_sorts = egds.iter().any(|e| e.sorts.0 != e.sorts.1)
            || tgds
                .iter()
                .any(|r| uses_mixed_sorts(r.body.iter().chain(&r.head).collect()))
            || egds
                .iter()
                .any(|r| uses_mixed_sorts(r.body.iter().collect()))
            || denials
                .iter()
                .any(|r| uses_mixed_sorts(r.body.iter().collect()));
        let mut rigid_labels: BTreeMap<Sort, BTreeSet<String>> = BTreeMap::new();
        if st
            .iter()
            .any(|rule| matches!(rule.key, KeyPolicy::Skolem(_)))
            || tgds.iter().any(|rule| !rule.exists.is_empty())
        {
            let mut record = |sort, text: &String| {
                rigid_labels.entry(sort).or_default().insert(text.clone());
            };
            for ((rel, key), fields) in dest {
                if !work.charge(1 + fields.len() as u64) {
                    return Err(Stop::Work);
                }
                record(Sort::Key(rel.clone()), key);
                for (field, value) in fields {
                    record(schema.field_sort(rel, field), value);
                }
            }
            for t in &trigs {
                let rel = &st[t.tgd].head_relation;
                if !work.charge(1 + t.head.len() as u64) {
                    return Err(Stop::Work);
                }
                if let Some(key) = &t.key {
                    record(Sort::Key(rel.clone()), key);
                }
                for (field, value) in &t.head {
                    record(schema.field_sort(rel, field), value);
                }
            }
            let atoms = tgds
                .iter()
                .flat_map(|r| r.body.iter().chain(&r.head))
                .chain(egds.iter().flat_map(|r| &r.body))
                .chain(denials.iter().flat_map(|r| &r.body));
            let terms = atoms.flat_map(|a| a.terms(schema)).chain(
                egds.iter()
                    .flat_map(|r| [(&r.a, r.sorts.0.clone()), (&r.b, r.sorts.1.clone())]),
            );
            for (term, sort) in terms {
                if !work.charge(1) {
                    return Err(Stop::Work);
                }
                if let Term::Const(text) = term {
                    record(sort, text);
                }
            }
            for (birth, value) in &bmap {
                if let Some(relation) = classes
                    .get(birth)
                    .or_else(|| target_binding_sorts.get(birth))
                {
                    record(Sort::Key(relation.clone()), value);
                }
            }
            for a in adoptions {
                record(Sort::Key(classes[&a.birth].clone()), &a.value);
            }
        }
        let mut egd_order: Vec<usize> = (0..egds.len()).collect();
        egd_order.sort_by_key(|i| egds[*i].id);
        let mut egds_sorted = Vec::new();
        let mut taken: Vec<Option<Egd>> = egds.into_iter().map(Some).collect();
        for i in egd_order {
            egds_sorted.push(taken[i].take().unwrap());
        }
        let mut tgd_order: Vec<usize> = (0..tgds.len()).collect();
        tgd_order.sort_by_key(|i| tgds[*i].id);
        let mut tgds_sorted = Vec::new();
        let mut taken: Vec<Option<Tgd>> = tgds.into_iter().map(Some).collect();
        for i in tgd_order {
            tgds_sorted.push(taken[i].take().unwrap());
        }
        denials.sort_by_key(|d| d.id);
        let mut equations = Vec::new();
        for equation in &schema.equations {
            if !work.charge((1 + equation.1.len() + equation.2.len()) as u64) {
                return Err(Stop::Work);
            }
            equations.push((equation_id(equation), equation));
        }
        equations.sort_by_key(|(id, _)| *id);
        equations.dedup_by_key(|(id, _)| *id);
        let n = trigs.len();
        Ok(Chase {
            typed_egd_order,
            frontiers,
            rigid_labels,
            mixed_sorts,
            equations,
            schema,
            st,
            tgds: tgds_sorted,
            egds: egds_sorted,
            denials,
            trigs,
            done: vec![false; n],
            staged: Vec::new(),
            dest,
            bindings: bmap,
            unused_target_bindings: target_binding_sorts.keys().copied().collect(),
            target_binding_sorts,
            adoptions,
            nulls: Births::default(),
            next_idx: 0,
            denied_emitted: 0,
            denied: 0,
            pending: None,
            clash: None,
            blocked: BTreeSet::new(),
            work,
            firings,
            unions,
        })
    }

    fn allocate_label(&mut self, base: String, sorts: &BTreeSet<Sort>) -> Result<String, Stop> {
        let occupied = |chase: &Self, key: &str| {
            sorts.iter().any(|s| match s {
                Sort::Key(relation) => chase
                    .find_row(&(relation.clone(), key.to_owned()))
                    .is_some(),
                Sort::Attr(_) => false,
            })
        };
        let rigid = |text: &str| {
            if self.mixed_sorts {
                self.rigid_labels
                    .values()
                    .any(|values| values.contains(text))
            } else {
                sorts.iter().any(|s| {
                    self.rigid_labels
                        .get(s)
                        .is_some_and(|values| values.contains(text))
                })
            }
        };
        if !rigid(&base) || occupied(self, &base) {
            return Ok(base);
        }
        if !self.work.charge(1) {
            return Err(Stop::Work);
        }
        for suffix in 1u64..=u64::MAX {
            if !self.work.charge(1) {
                return Err(Stop::Work);
            }
            let candidate = format!("{base}-{suffix}");
            if !rigid(&candidate) && !occupied(self, &candidate) {
                return Ok(candidate);
            }
        }
        Err(Stop::Work)
    }

    fn rigid_guards_match(&mut self, body: &[Atom]) -> Result<bool, Stop> {
        if self.nulls.0.is_empty() {
            return Ok(true);
        }
        for atom in body {
            if !self.work.charge(1 + atom.fields.len() as u64) {
                return Err(Stop::Work);
            }
            if atom.terms(self.schema).any(|(term, sort)| {
                matches!(term, Term::Const(text) if self.nulls.get(&sort, text).is_some())
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn find_row(&self, id: &RowId) -> Option<Fields> {
        self.staged
            .iter()
            .find(|s| s.id == *id)
            .map(|s| s.fields.clone())
            .or_else(|| self.dest.get(id).cloned())
    }

    fn is_staged(&self, id: &RowId) -> bool {
        self.staged.iter().any(|s| s.id == *id)
    }

    fn find_witness(&self, rel: &str, head: &Fields) -> Option<RowId> {
        let mut best: Option<RowId> = None;
        let staged = self.staged.iter().map(|s| (&s.id, &s.fields));
        let dest = self.dest.iter();
        for (id, f) in staged.chain(dest) {
            if id.0 == rel && contains(f, head) {
                best = Some(best.map_or(id.clone(), |b| b.min(id.clone())));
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
        if self.dest.contains_key(row) {
            o.insert(Origin::Destination { row: row.clone() });
        }
        o
    }

    fn rows(&self) -> Vec<(RowId, Fields)> {
        let mut out: Vec<(RowId, Fields)> = self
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

    fn clash_event(&mut self, cause: Cause, a: String, b: String, origins: BTreeSet<Origin>) -> J {
        let ev = J::kind(
            "clash",
            vec![
                ("cause", cause_j(&cause)),
                ("a", J::s(&a)),
                ("b", J::s(&b)),
                ("origins", J::Arr(origins.iter().map(origin_j).collect())),
                ("under_inputs", J::Bool(under_inputs(&origins))),
            ],
        );
        self.clash = Some(ev.clone());
        ev
    }

    fn credit(&mut self) -> Result<(), Stop> {
        if self.firings.charge(1) {
            Ok(())
        } else {
            Err(Stop::Firings)
        }
    }

    fn walk(
        &mut self,
        rows: &[(RowId, Fields)],
        source: &RowId,
        path: &[String],
    ) -> Result<Option<Vec<RowId>>, Stop> {
        let mut at = source.clone();
        let mut visited = vec![at.clone()];
        for step in path {
            if !self.work.charge(1) {
                return Err(Stop::Work);
            }
            let get = |id: &RowId| {
                rows.binary_search_by(|(row, _)| row.cmp(id))
                    .ok()
                    .map(|i| &rows[i].1)
            };
            let Some(relation) = self.schema.arrows(&at.0).and_then(|a| a.get(step)) else {
                return bad("ill-typed catalogue equation");
            };
            let Some(key) = get(&at).and_then(|fields| fields.get(step)) else {
                return Ok(None);
            };
            at = (relation.clone(), key.clone());
            if get(&at).is_none() {
                return Ok(None);
            }
            visited.push(at.clone());
        }
        Ok(Some(visited))
    }

    fn next_equation(&mut self, rows: &[(RowId, Fields)]) -> Result<Option<EquationWitness>, Stop> {
        for index in 0..self.equations.len() {
            if !self.work.charge(1) {
                return Err(Stop::Work);
            }
            let (equation, (source, left, right)) = self.equations[index];
            for (row, _) in rows {
                if !self.work.charge(1) {
                    return Err(Stop::Work);
                }
                if &row.0 != source {
                    continue;
                }
                if let (Some(left), Some(right)) =
                    (self.walk(rows, row, left)?, self.walk(rows, row, right)?)
                {
                    if left.last() != right.last() {
                        return Ok(Some(EquationWitness {
                            equation,
                            source: row.clone(),
                            left,
                            right,
                        }));
                    }
                }
            }
        }
        Ok(None)
    }

    fn equation_event(&mut self, witness: EquationWitness) -> Result<J, Stop> {
        let left = witness.left.last().unwrap();
        let right = witness.right.last().unwrap();
        if left.0 != right.0 {
            return bad("nonparallel catalogue equation");
        }
        let sort = Sort::Key(left.0.clone());
        let birth = |key| self.nulls.get(&sort, key);
        let (a, b) =
            if compare_field(&sort, &left.1, birth(&left.1), &right.1, birth(&right.1)).is_gt() {
                (right.1.clone(), left.1.clone())
            } else {
                (left.1.clone(), right.1.clone())
            };
        let origins: BTreeSet<_> = witness
            .left
            .iter()
            .chain(&witness.right)
            .flat_map(|row| self.origins_of(row))
            .collect();
        if birth(&a).is_none() && birth(&b).is_none() {
            return Ok(self.clash_event(Cause::Equation { witness }, a, b, origins));
        }
        if !self.unions.charge(1) {
            return Err(Stop::Unions);
        }
        // The ordering puts a rigid endpoint first, then compares live births.
        self.nulls.remove(&sort, &b);
        for row in &mut self.staged {
            if (row.id.0 == left.0 && row.id.1 == b)
                || row
                    .fields
                    .iter()
                    .any(|(f, text)| text == &b && self.schema.field_sort(&row.id.0, f) == sort)
            {
                row.origins.extend(origins.iter().cloned());
            }
        }
        let (rows, pending) = substitute(
            std::mem::take(&mut self.staged),
            &b,
            &a,
            &sort,
            self.dest,
            &self.nulls,
            self.schema,
        );
        self.staged = rows;
        self.pending = pending;
        Ok(J::kind(
            "path_equate",
            vec![
                ("witness", witness.json()),
                ("a", J::s(&a)),
                ("b", J::s(&b)),
                ("representative", J::s(&a)),
            ],
        ))
    }

    /// Derive (and apply) the unique next event, or `None` at saturation.
    pub fn step(&mut self) -> Result<Option<J>, Stop> {
        if self.clash.is_some() {
            return Ok(None);
        }
        let k = self.next_idx;
        if let Some(c) = self.pending.take() {
            self.next_idx += 1;
            if c.mergeable {
                let Cause::KeyFd {
                    relation,
                    key,
                    field,
                } = c.cause
                else {
                    return bad("a queued equality is a key-FD disagreement");
                };
                let d = FdDiff {
                    relation,
                    key,
                    field,
                    a: c.a,
                    b: c.b,
                };
                return self.fd_equate(d).map(Some);
            }
            let ev = self.clash_event(c.cause, c.a, c.b, c.origins);
            return Ok(Some(ev));
        }
        let constrained =
            !self.egds.is_empty() || !self.tgds.is_empty() || !self.equations.is_empty();
        let mut rows: Option<Vec<(RowId, Fields)>> = None;
        if constrained {
            let mut r = self.rows();
            if !self.equations.is_empty() {
                r.sort_by(|(a, _), (b, _)| a.cmp(b));
            }
            if !self.work.charge(1 + r.len() as u64 / 8) {
                return Err(Stop::Work);
            }
            rows = Some(r);
        }
        if let Some(r) = &rows {
            if let Some(witness) = self.next_equation(r)? {
                self.next_idx += 1;
                return self.equation_event(witness).map(Some);
            }
        }
        // (3) violated declared EGDs, least constraint id first.
        if let Some(r) = &rows {
            for i in 0..self.egds.len() {
                let body = self.egds[i].body.clone();
                for env in scan(&body, r, &Env::new(), self.work)? {
                    if !self.rigid_guards_match(&body)? {
                        continue;
                    }
                    let e = &self.egds[i];
                    let (Some(a), Some(b)) = (
                        read_operand(&e.a, &e.sorts.0, &env, &self.nulls),
                        read_operand(&e.b, &e.sorts.1, &env, &self.nulls),
                    ) else {
                        continue;
                    };
                    if a.text == b.text && a.birth == b.birth {
                        continue;
                    }
                    if (a.birth.is_some() || b.birth.is_some()) && !self.unions.charge(1) {
                        return Err(Stop::Unions);
                    }
                    self.next_idx += 1;
                    return Ok(Some(self.egd_event(i, env, a, b)));
                }
            }
        }
        // Candidates: first pending ST trigger of each existential class, and
        // the first active witness of every target TGD.
        type Key = (bool, D, Vec<String>);
        let mut cands: Vec<(Key, Cand)> = Vec::new();
        for existential in [false, true] {
            if let Some(ti) = (0..self.trigs.len()).find(|ti| {
                !self.done[*ti] && self.st[self.trigs[*ti].tgd].existential() == existential
            }) {
                let t = &self.trigs[ti];
                cands.push((
                    (
                        existential,
                        t.rule,
                        vec![t.source.0.clone(), t.source.1.clone()],
                    ),
                    Cand::St(ti),
                ));
            }
        }
        if let Some(r) = &rows {
            for i in 0..self.tgds.len() {
                let (body, head, id, ex) = {
                    let t = &self.tgds[i];
                    (t.body.clone(), t.head.clone(), t.id, !t.exists.is_empty())
                };
                for env in scan(&body, r, &Env::new(), self.work)? {
                    if self.blocked.contains(&(i, env.clone()))
                        || !self.rigid_guards_match(&body)?
                    {
                        continue;
                    }
                    if scan(&head, r, &env, self.work)?.is_empty()
                        || !self.rigid_guards_match(&head)?
                    {
                        cands.push(((ex, id, env.values().cloned().collect()), Cand::Tgd(i, env)));
                        break;
                    }
                }
            }
        }
        cands.sort_by(|a, b| a.0.cmp(&b.0));
        match cands.into_iter().next() {
            Some((_, Cand::St(ti))) => {
                let ev = self.st_derive(ti, k)?;
                self.next_idx += 1;
                Ok(Some(ev))
            }
            Some((_, Cand::Tgd(i, env))) => {
                let ev = self.tgd_derive(i, env, k)?;
                self.next_idx += 1;
                Ok(Some(ev))
            }
            None => {
                let mut all: Vec<(D, String, Env)> = Vec::new();
                if !self.denials.is_empty() {
                    let r = self.rows();
                    for index in 0..self.denials.len() {
                        let body = self.denials[index].body.clone();
                        for env in scan(&body, &r, &Env::new(), self.work)? {
                            if self.rigid_guards_match(&body)? {
                                let d = &self.denials[index];
                                all.push((d.id, d.name.clone(), env));
                            }
                        }
                    }
                }
                if let Some((id, _, env)) = all.get(self.denied_emitted) {
                    let ev = J::kind(
                        "denied",
                        vec![("constraint", d_j(id)), ("witness", map_j(env))],
                    );
                    self.denied_emitted += 1;
                    self.denied += 1;
                    self.next_idx += 1;
                    return Ok(Some(ev));
                }
                Ok(None)
            }
        }
    }

    fn egd_event(&mut self, i: usize, env: Env, mut a: EgdOperand, mut b: EgdOperand) -> J {
        let id = self.egds[i].id;
        let body = self.egds[i].body.clone();
        let ordering = if self.typed_egd_order {
            compare_field(
                &a.sort,
                &a.text,
                a.birth.as_ref(),
                &b.text,
                b.birth.as_ref(),
            )
        } else {
            a.text.cmp(&b.text)
        };
        if ordering.is_gt() {
            std::mem::swap(&mut a, &mut b);
        }
        if a.birth.is_none() && b.birth.is_none() {
            let mut origins = BTreeSet::new();
            for atom in &body {
                if let Some(r) = row_of(atom, &env) {
                    origins.extend(self.origins_of(&r));
                }
            }
            return self.clash_event(
                Cause::Egd {
                    constraint: id,
                    witness: env,
                },
                a.text,
                b.text,
                origins,
            );
        }
        let (rep, victim) = if a.birth.is_some() && b.birth.is_none() {
            (&b, &a)
        } else {
            (&a, &b)
        };
        self.nulls.remove(&victim.sort, &victim.text);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &victim.text,
            &rep.text,
            &victim.sort,
            self.dest,
            &self.nulls,
            self.schema,
        );
        self.staged = rows;
        self.pending = collision;
        J::kind(
            "equate",
            vec![
                ("constraint", d_j(&id)),
                ("witness", map_j(&env)),
                ("a", J::s(&a.text)),
                ("b", J::s(&b.text)),
                ("representative", J::s(&rep.text)),
            ],
        )
    }

    /// One queued key-FD equality: a rigid value wins over a null, between
    /// two nulls the least; every use is substituted.
    fn fd_equate(&mut self, d: FdDiff) -> Result<J, Stop> {
        if !self.unions.charge(1) {
            return Err(Stop::Unions);
        }
        let sort = self.schema.field_sort(&d.relation, &d.field);
        let (rep, victim) = if self.nulls.get(&sort, &d.a) > self.nulls.get(&sort, &d.b) {
            (&d.b, &d.a)
        } else {
            (&d.a, &d.b)
        };
        self.nulls.remove(&sort, victim);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            victim,
            rep,
            &sort,
            self.dest,
            &self.nulls,
            self.schema,
        );
        self.staged = rows;
        self.pending = collision;
        Ok(J::kind(
            "fd_equate",
            vec![
                ("relation", J::s(&d.relation)),
                ("key", J::s(&d.key)),
                ("field", J::s(&d.field)),
                ("a", J::s(&d.a)),
                ("b", J::s(&d.b)),
                ("representative", J::s(rep)),
            ],
        ))
    }

    /// An ST head meeting a row this run already staged: unequal rigid values
    /// clash, a live null is a queued equality (the trigger fires again).
    /// `None` when the disagreement is not between staged values.
    fn st_fd(
        &mut self,
        ti: usize,
        row: &RowId,
        existing: &Fields,
        head: &Fields,
        extra: Vec<Origin>,
    ) -> Result<Option<J>, Stop> {
        if !self.is_staged(row) {
            return Ok(None);
        }
        let probe = [(row.clone(), head.clone())];
        let (rigid, soft) = existing_diffs(
            &probe,
            &|_| Some(existing.clone()),
            &self.nulls,
            self.schema,
        );
        if let Some(d) = rigid {
            let mut origins = self.origins_of(row);
            origins.extend(extra);
            return Ok(Some(self.clash_event(
                Cause::KeyFd {
                    relation: d.relation,
                    key: d.key,
                    field: d.field,
                },
                d.a,
                d.b,
                origins,
            )));
        }
        let Some(d) = soft else { return Ok(None) };
        self.done[ti] = false;
        self.fd_equate(d).map(Some)
    }

    fn tgd_derive(&mut self, i: usize, env: Env, k: u64) -> Result<J, Stop> {
        let (id, body, head, exists) = {
            let t = &self.tgds[i];
            (t.id, t.body.clone(), t.head.clone(), t.exists.clone())
        };
        self.credit()?;
        // The frontier: body variables that reach the head.
        let mut head_vars = BTreeSet::new();
        for a in &head {
            for t in std::iter::once(&a.key).chain(a.fields.values()) {
                if let Term::Var(v) = t {
                    head_vars.insert(v.clone());
                }
            }
        }
        let frontier: Env = env
            .iter()
            .filter(|(n, _)| head_vars.contains(*n))
            .map(|(n, v)| (n.clone(), v.clone()))
            .collect();
        let typed = if let Some(signature) = self.frontiers.get(&id) {
            if !self.work.charge(1 + signature.len() as u64) {
                return Err(Stop::Work);
            }
            let mut values = BTreeMap::new();
            for (name, sort) in signature {
                let text = env
                    .get(name)
                    .ok_or_else(|| Stop::Invalid("missing frontier value".into()))?;
                let value = match self.nulls.get(sort, text) {
                    Some(&birth) => Value::Null(Null {
                        sort: sort.clone(),
                        birth,
                    }),
                    None => Value::Const(Const {
                        sort: sort.clone(),
                        text: text.clone(),
                    }),
                };
                values.insert(name.clone(), value);
            }
            Some(values)
        } else {
            None
        };
        let mut full = env.clone();
        let mut births: Vec<(String, D, String)> = Vec::new();
        let mut fresh = BTreeMap::new();
        let mut support = BTreeSet::from([Origin::Derived {
            constraint: id,
            event: k,
        }]);
        for (slot, prefix) in &exists {
            let birth = match &typed {
                Some(values) => crate::chase::birth(id, slot, values),
                None => target_null(&id, slot, &frontier),
            };
            let key = if let Some(bound) = self.bindings.get(&birth) {
                let relation = self
                    .target_binding_sorts
                    .get(&birth)
                    .ok_or_else(|| Stop::Invalid("expected a target binding".into()))?;
                let mut inferred = BTreeSet::new();
                for a in &head {
                    if matches!(&a.key, Term::Var(v) if v == slot) {
                        inferred.insert(a.relation.clone());
                    }
                    for (field, term) in &a.fields {
                        if matches!(term, Term::Var(v) if v == slot) {
                            if let Sort::Key(to) = self.schema.field_sort(&a.relation, field) {
                                inferred.insert(to);
                            }
                        }
                    }
                }
                if inferred.len() != 1 || !inferred.contains(relation) {
                    return bad("binding sort does not match the target slot key sort");
                }
                support.insert(Origin::Binding { birth });
                bound.clone()
            } else {
                fresh.insert(slot.clone(), birth);
                let sorts = head
                    .iter()
                    .flat_map(|atom| atom.terms(self.schema))
                    .filter_map(|(term, sort)| {
                        matches!(term, Term::Var(v) if v == slot).then_some(sort)
                    })
                    .collect();
                self.allocate_label(generated_key(prefix, &birth), &sorts)?
            };
            full.insert(slot.clone(), key.clone());
            births.push((slot.clone(), birth, key));
        }
        let term = |t: &Term| -> Result<HeadTerm, Stop> {
            let value =
                value_of(t, &full).ok_or_else(|| Stop::Invalid("unbound head term".into()))?;
            let slot = match t {
                Term::Var(v) => fresh.get(v).map(|birth| (v.clone(), *birth)),
                _ => None,
            };
            Ok((value, slot))
        };
        let mut occ = Vec::new();
        for (label, a) in head.iter().enumerate() {
            let fields = a
                .fields
                .iter()
                .map(|(name, t)| Ok((name.clone(), term(t)?)))
                .collect::<Result<_, Stop>>()?;
            occ.push((label as u64, a.relation.clone(), term(&a.key)?, fields));
        }
        for a in &body {
            if let Some(r) = row_of(a, &env) {
                support.extend(self.origins_of(&r));
            }
        }
        let find_row = |r: &RowId| {
            self.staged
                .iter()
                .find(|row| row.id == *r)
                .map(|row| &row.fields)
                .or_else(|| self.dest.get(r))
                .cloned()
        };
        let (rows, merged) = match close_head(
            occ,
            &self.nulls,
            self.schema,
            &find_row,
            self.work,
            self.unions,
        )? {
            HeadClosure::Rows(rows, merged) => (rows, merged),
            HeadClosure::Equate(diff) => return self.fd_equate(diff),
            HeadClosure::Clash(d, labels) => {
                if labels.contains(&None) {
                    support.extend(self.origins_of(&(d.relation.clone(), d.key.clone())));
                }
                for atom in labels.into_iter().flatten() {
                    support.insert(Origin::Head {
                        constraint: id,
                        event: k,
                        atom,
                    });
                }
                return Ok(self.clash_event(
                    Cause::KeyFd {
                        relation: d.relation,
                        key: d.key,
                        field: d.field,
                    },
                    d.a,
                    d.b,
                    support,
                ));
            }
            HeadClosure::Occupied(row, existing, required) => {
                self.blocked.insert((i, env.clone()));
                return Ok(J::kind(
                    "tgd_conflict",
                    vec![
                        ("constraint", d_j(&id)),
                        ("witness", map_j(&env)),
                        ("row", row_j(&row)),
                        ("existing", map_j(&existing)),
                        ("required", map_j(&required)),
                    ],
                ));
            }
        };
        births.retain(|(slot, _, _)| !merged.contains(slot));
        let active: BTreeMap<_, _> = births
            .iter()
            .filter(|(slot, _, _)| fresh.contains_key(slot))
            .map(|(slot, birth, key)| (slot, (birth, key)))
            .collect();
        for (term, sort) in head.iter().flat_map(|atom| atom.terms(self.schema)) {
            if let Term::Var(slot) = term {
                if let Some((birth, key)) = active.get(slot) {
                    self.nulls.set(sort, key, **birth);
                }
            }
        }
        for (_, birth, _) in &births {
            self.unused_target_bindings.remove(birth);
        }
        for (rid, f) in &rows {
            self.add(rid, f, k, support.iter().cloned().collect());
        }
        Ok(J::kind(
            "tgd_fire",
            vec![
                ("constraint", d_j(&id)),
                ("witness", map_j(&env)),
                (
                    "produced",
                    J::Arr(
                        rows.iter()
                            .map(|(r, f)| J::obj(vec![("id", row_j(r)), ("fields", map_j(f))]))
                            .collect(),
                    ),
                ),
                (
                    "births",
                    J::Arr(
                        births
                            .iter()
                            .map(|(slot, birth, key)| {
                                J::obj(vec![
                                    ("slot", J::s(slot)),
                                    ("birth", d_j(birth)),
                                    ("key", J::s(key)),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ],
        ))
    }

    #[allow(clippy::too_many_lines)]
    fn st_derive(&mut self, ti: usize, k: u64) -> Result<J, Stop> {
        if !self.work.charge(1 + self.dest.len() as u64 / 8) {
            return Err(Stop::Work);
        }
        self.done[ti] = true;
        let (rule, source, birth, head, t_key, tgd_i) = {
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
        let rel = self.st[tgd_i].head_relation.clone();
        let policy = self.st[tgd_i].key.clone();
        let src_origin = Origin::Source {
            rule,
            source: source.clone(),
        };
        let bind_origin = Origin::Binding { birth };
        let ev = |kind: &str, row_field: &str, row: &RowId, extra: Vec<(&str, J)>| {
            let mut v = vec![
                ("rule", d_j(&rule)),
                ("source", row_j(&source)),
                ("birth", d_j(&birth)),
                (row_field, row_j(row)),
            ];
            v.extend(extra);
            J::kind(kind, v)
        };
        let conflict = |row: &RowId, existing: &Fields, head: &Fields| {
            ev(
                "conflict",
                "row",
                row,
                vec![("existing", map_j(existing)), ("required", map_j(head))],
            )
        };
        if let Some(key) = t_key {
            let row = (rel, key);
            return Ok(match self.find_row(&row) {
                None => {
                    self.credit()?;
                    self.add(&row, &head, k, vec![src_origin]);
                    ev("fire", "row", &row, vec![("mode", J::s("source"))])
                }
                Some(f) if contains(&f, &head) => {
                    if self.is_staged(&row) {
                        self.add(&row, &head, k, vec![src_origin]);
                    }
                    ev("satisfied", "witness", &row, vec![])
                }
                Some(f) => match self.st_fd(ti, &row, &f, &head, vec![src_origin])? {
                    Some(e) => e,
                    None => conflict(&row, &f, &head),
                },
            });
        }
        if let Some(ad) = self.adoptions.iter().find(|a| a.birth == birth) {
            let row = (rel, ad.value.clone());
            let adoption = ad.adoption.clone();
            let adopted =
                |row: &RowId| ev("adopted", "row", row, vec![("adoption", adoption.clone())]);
            return Ok(match self.find_row(&row) {
                Some(f) if !contains(&f, &head) => {
                    match self.st_fd(ti, &row, &f, &head, vec![src_origin, bind_origin])? {
                        Some(e) => e,
                        None => conflict(&row, &f, &head),
                    }
                }
                Some(_) => {
                    if self.is_staged(&row) {
                        self.add(&row, &head, k, vec![src_origin, bind_origin]);
                    }
                    adopted(&row)
                }
                None => {
                    self.credit()?;
                    self.add(&row, &head, k, vec![src_origin, bind_origin]);
                    adopted(&row)
                }
            });
        }
        if let Some(value) = self.bindings.get(&birth).cloned() {
            let row = (rel.clone(), value);
            return Ok(match self.find_row(&row) {
                Some(f) if contains(&f, &head) => {
                    if self.is_staged(&row) {
                        self.add(&row, &head, k, vec![src_origin, bind_origin]);
                    }
                    ev("merge", "row", &row, vec![])
                }
                Some(f) => match self.st_fd(ti, &row, &f, &head, vec![src_origin, bind_origin])? {
                    Some(e) => e,
                    None => conflict(&row, &f, &head),
                },
                None => {
                    if self.find_witness(&rel, &head).is_some() {
                        return bad("binding names a null class that did not fire");
                    }
                    self.credit()?;
                    self.add(&row, &head, k, vec![src_origin, bind_origin]);
                    ev("fire", "row", &row, vec![("mode", J::s("bound"))])
                }
            });
        }
        if let Some(w) = self.find_witness(&rel, &head) {
            if self.is_staged(&w) {
                self.add(&w, &head, k, vec![src_origin]);
            }
            return Ok(ev("satisfied", "witness", &w, vec![]));
        }
        match policy {
            KeyPolicy::Operator => Ok(J::kind(
                "open",
                vec![
                    ("rule", d_j(&rule)),
                    ("source", row_j(&source)),
                    ("birth", d_j(&birth)),
                ],
            )),
            KeyPolicy::Skolem(prefix) => {
                let key = self.allocate_label(
                    generated_key(&prefix, &birth),
                    &BTreeSet::from([Sort::Key(rel.clone())]),
                )?;
                let row = (rel, key);
                match self.find_row(&row) {
                    Some(f) => Ok(conflict(&row, &f, &head)),
                    None => {
                        self.credit()?;
                        self.nulls.set(Sort::Key(row.0.clone()), &row.1, birth);
                        self.add(&row, &head, k, vec![src_origin]);
                        Ok(ev("fire", "row", &row, vec![("mode", J::s("generated"))]))
                    }
                }
            }
            KeyPolicy::Source(_) => bad("ground-keyed rules return above"),
        }
    }

    /// Every source trigger in canonical rule and source order.
    pub(crate) fn st_triggers(&self) -> Vec<StTrigger> {
        self.trigs
            .iter()
            .map(|t| StTrigger {
                name: self.st[t.tgd].name.clone(),
                relation: self.st[t.tgd].head_relation.clone(),
                source: t.source.clone(),
                head: t.head.clone(),
                birth: t.birth,
                key: t.key.clone(),
            })
            .collect()
    }

    /// The replay's end state.
    pub fn finish(self) -> Result<Replayed, Stop> {
        if self.clash.is_none() && !self.unused_target_bindings.is_empty() {
            return bad("binding names a null class this goal does not have");
        }
        let mut demanded: Vec<_> = self
            .staged
            .into_iter()
            .map(|s| (s.id, s.fields, s.producers))
            .collect();
        demanded.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(Replayed {
            demanded,
            denied: self.denied,
            clash: self.clash,
        })
    }
}
