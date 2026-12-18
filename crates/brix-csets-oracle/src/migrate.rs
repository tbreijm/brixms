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

use std::collections::{BTreeMap, BTreeSet};

use crate::json::{canon, J};
use crate::matcher::Work;
use crate::model::{doc_digest, enc_sort, hex, Digest32, Sort};

type D = Digest32;
type Fields = BTreeMap<String, String>;
type Env = BTreeMap<String, String>;
type RowId = (String, String);

#[derive(Debug)]
pub enum Stop {
    Work,
    Firings,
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

struct Tgd {
    id: D,
    name: String,
    body: Vec<Atom>,
    head: Vec<Atom>,
    exists: BTreeMap<String, String>,
}
struct Egd {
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
    Egd {
        constraint: D,
        witness: Env,
    },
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

/// Every key-FD disagreement between `rows` and the rows already present:
/// the least pair of two rigid values (a clash) and the least pair with a live
/// null (a queued equality).
fn existing_diffs(
    rows: &[(RowId, Fields)],
    lookup: &dyn Fn(&RowId) -> Option<Fields>,
    nulls: &BTreeSet<String>,
) -> (Option<FdDiff>, Option<FdDiff>) {
    let (mut rigid, mut soft): (Option<FdDiff>, Option<FdDiff>) = (None, None);
    for (id, fields) in rows {
        let Some(have) = lookup(id) else { continue };
        for (f, v) in fields {
            let Some(e) = have.get(f).filter(|e| *e != v) else {
                continue;
            };
            let (a, b) = order_pair(e.clone(), v.clone());
            let d = FdDiff {
                relation: id.0.clone(),
                key: id.1.clone(),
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

fn order_pair(x: String, y: String) -> (String, String) {
    if x <= y {
        (x, y)
    } else {
        (y, x)
    }
}

/// The least field both rows define with different values.
fn first_difference(existing: &Fields, required: &Fields) -> Option<(String, String, String)> {
    required.iter().find_map(|(k, v)| {
        existing.get(k).filter(|e| *e != v).map(|e| {
            let (a, b) = order_pair(e.clone(), v.clone());
            (k.clone(), a, b)
        })
    })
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
    rows: Vec<Staged>,
    victim: &str,
    rep: &str,
    dest: &BTreeMap<RowId, Fields>,
    nulls: &BTreeSet<String>,
) -> (Vec<Staged>, Option<Collision>) {
    let mut out: BTreeMap<RowId, Staged> = BTreeMap::new();
    let mut renamed: BTreeSet<RowId> = BTreeSet::new();
    // The least queued (null-involving) disagreement found so far.
    let mut queued: Option<(FdDiff, Collision)> = None;
    let note = |c: Collision, queued: &mut Option<(FdDiff, Collision)>| {
        if let Cause::KeyFd {
            relation,
            key,
            field,
        } = &c.cause
        {
            let d = FdDiff {
                relation: relation.clone(),
                key: key.clone(),
                field: field.clone(),
                a: c.a.clone(),
                b: c.b.clone(),
            };
            if queued.as_ref().is_none_or(|(old, _)| d < *old) {
                *queued = Some((d, c));
            }
        }
    };
    for mut row in rows {
        if row.id.1 == victim {
            row.id.1 = rep.to_owned();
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
                        cause: Cause::KeyFd {
                            relation: row.id.0.clone(),
                            key: row.id.1.clone(),
                            field,
                        },
                        a,
                        b,
                        origins,
                    };
                    if !c.mergeable {
                        return (out.into_values().collect(), Some(c));
                    }
                    note(c, &mut queued);
                    // The queued equality identifies the two values; nothing
                    // is lost by keeping the first.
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
                cause: Cause::KeyFd {
                    relation: id.0.clone(),
                    key: id.1.clone(),
                    field,
                },
                a,
                b,
                origins,
            };
            if !c.mergeable {
                return (out.into_values().collect(), Some(c));
            }
            note(c, &mut queued);
        }
    }
    (out.into_values().collect(), queued.map(|(_, c)| c))
}

/// A same-firing disagreement: (relation, key, field, a, b, forcing atoms).
type Head = (String, String, String, String, String, [u64; 2]);

enum HeadClosure {
    Rows(Vec<(RowId, Fields)>, BTreeMap<String, String>),
    Clash(Head),
    Equate(FdDiff),
}

/// Close the head under the key dependency. Newly proposed nulls can alias a
/// value before any rows are added. Equalities between established values
/// have to go through the global chase.
fn close_head(
    occ: Vec<(u64, RowId, Fields)>,
    fresh: &BTreeSet<String>,
    live: &BTreeSet<String>,
    existing: &dyn Fn(&RowId) -> Option<Fields>,
) -> HeadClosure {
    let is_fresh = |value: &str| fresh.contains(value) && !live.contains(value);
    let is_null = |value: &str| live.contains(value) || fresh.contains(value);
    let mut subst: BTreeMap<String, String> = BTreeMap::new();
    let root = |subst: &BTreeMap<String, String>, v: &str| {
        let mut v = v.to_owned();
        while let Some(n) = subst.get(&v) {
            v = n.clone();
        }
        v
    };
    loop {
        let view: Vec<(u64, RowId, Fields)> = occ
            .iter()
            .map(|(n, id, f)| {
                (
                    *n,
                    (id.0.clone(), root(&subst, &id.1)),
                    f.iter()
                        .map(|(k, v)| (k.clone(), root(&subst, v)))
                        .collect(),
                )
            })
            .collect();
        // (relation, key, field) -> value -> least atom forcing it.
        let mut forced: BTreeMap<(String, String, String), BTreeMap<String, u64>> = BTreeMap::new();
        for (n, id, f) in &view {
            for (name, v) in f {
                let at = forced
                    .entry((id.0.clone(), id.1.clone(), name.clone()))
                    .or_default()
                    .entry(v.clone())
                    .or_insert(*n);
                *at = (*at).min(*n);
            }
        }
        let (mut rigid, mut soft): (Option<Head>, Option<Head>) = (None, None);
        let key_of = |h: &Head| {
            (
                h.0.clone(),
                h.1.clone(),
                h.2.clone(),
                h.3.clone(),
                h.4.clone(),
            )
        };
        let mut offer = |h: Head| {
            let slot = if is_null(&h.3) || is_null(&h.4) {
                &mut soft
            } else {
                &mut rigid
            };
            if slot.as_ref().is_none_or(|old| key_of(&h) < key_of(old)) {
                *slot = Some(h);
            }
        };
        for ((rel, key, field), values) in &forced {
            let vals: Vec<(&String, &u64)> = values.iter().collect();
            for (x, (va, aa)) in vals.iter().enumerate() {
                for (vb, ab) in vals.iter().skip(x + 1) {
                    let (lo, hi) = order_pair((*va).clone(), (*vb).clone());
                    let atoms = if **va == lo {
                        [**aa, **ab]
                    } else {
                        [**ab, **aa]
                    };
                    offer((rel.clone(), key.clone(), field.clone(), lo, hi, atoms));
                }
            }
            // A null meeting the value of a row already present.
            let id = (rel.clone(), key.clone());
            if let Some(have) = existing(&id).and_then(|r| r.get(field).cloned()) {
                for (v, atom) in values {
                    if *v != have && is_fresh(v) {
                        let (lo, hi) = order_pair(have.clone(), v.clone());
                        offer((
                            rel.clone(),
                            key.clone(),
                            field.clone(),
                            lo,
                            hi,
                            [*atom, *atom],
                        ));
                    }
                }
            }
        }
        if let Some(clash) = rigid {
            return HeadClosure::Clash(clash);
        }
        if let Some((relation, key, field, a, b, _)) = soft {
            if is_fresh(&b) {
                subst.insert(b, a);
            } else if is_fresh(&a) {
                subst.insert(a, b);
            } else {
                return HeadClosure::Equate(FdDiff {
                    relation,
                    key,
                    field,
                    a,
                    b,
                });
            }
            continue;
        }
        let mut out: BTreeMap<RowId, Fields> = BTreeMap::new();
        for (_, id, f) in view {
            out.entry(id).or_default().extend(f);
        }
        return HeadClosure::Rows(out.into_iter().collect(), subst);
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

fn generated_key(prefix: &str, birth: &D) -> String {
    format!("{prefix}{}", hex(birth))
}

/// An adopted class: its birth, physical key and adoption reference.
pub struct Adoption {
    pub birth: D,
    pub value: String,
    pub adoption: J,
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
    st: Vec<St>,
    tgds: Vec<Tgd>,
    egds: Vec<Egd>,
    denials: Vec<Denial>,
    trigs: Vec<Trigger>,
    done: Vec<bool>,
    staged: Vec<Staged>,
    dest: &'a BTreeMap<RowId, Fields>,
    bindings: BTreeMap<D, String>,
    adoptions: &'a [Adoption],
    nulls: BTreeSet<String>,
    next_idx: u64,
    denied_emitted: usize,
    denied: usize,
    pending: Option<Collision>,
    clash: Option<J>,
    blocked: BTreeSet<(usize, Env)>,
    work: &'a mut Work,
    firings: &'a mut Work,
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
        origin: &BTreeMap<RowId, Fields>,
        dest: &'a BTreeMap<RowId, Fields>,
        bindings: &[J],
        adoptions: &'a [Adoption],
        work: &'a mut Work,
        firings: &'a mut Work,
    ) -> Result<Chase<'a>, Stop> {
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
            egds.push(Egd {
                id: doc_digest("brix.world.migration-target-egd@1", e),
                name: s_of(e.get("name"), "name")?,
                body: atoms_of(e.get("body"), "body")?,
                a: term_of(e.get("a").unwrap_or(&J::Null))?,
                b: term_of(e.get("b").unwrap_or(&J::Null))?,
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
        for b in bindings {
            let null = b.get("null").unwrap_or(&J::Null);
            let birth = unhex(&s_of(null.get("birth"), "binding birth")?)?;
            let Some(rel) = classes.get(&birth) else {
                return bad("binding names a null class this goal does not have");
            };
            let want = canon(&enc_sort(&Sort::Key(rel.clone())));
            let value = b.get("value").unwrap_or(&J::Null);
            if canon(null.get("sort").unwrap_or(&J::Null)) != want
                || canon(value.get("sort").unwrap_or(&J::Null)) != want
            {
                return bad("binding sort is not the class's key sort");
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
        let n = trigs.len();
        Ok(Chase {
            st,
            tgds: tgds_sorted,
            egds: egds_sorted,
            denials,
            trigs,
            done: vec![false; n],
            staged: Vec::new(),
            dest,
            bindings: bmap,
            adoptions,
            nulls: BTreeSet::new(),
            next_idx: 0,
            denied_emitted: 0,
            denied: 0,
            pending: None,
            clash: None,
            blocked: BTreeSet::new(),
            work,
            firings,
        })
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
                return Ok(Some(self.fd_equate(d)));
            }
            let ev = self.clash_event(c.cause, c.a, c.b, c.origins);
            return Ok(Some(ev));
        }
        let constrained = !self.egds.is_empty() || !self.tgds.is_empty();
        let mut rows: Option<Vec<(RowId, Fields)>> = None;
        if constrained {
            let r = self.rows();
            if !self.work.charge(1 + r.len() as u64 / 8) {
                return Err(Stop::Work);
            }
            rows = Some(r);
        }
        // (3) violated declared EGDs, least constraint id first.
        if let Some(r) = &rows {
            for i in 0..self.egds.len() {
                let (a, b, body) = {
                    let e = &self.egds[i];
                    (e.a.clone(), e.b.clone(), e.body.clone())
                };
                for env in scan(&body, r, &Env::new(), self.work)? {
                    let (Some(va), Some(vb)) = (value_of(&a, &env), value_of(&b, &env)) else {
                        continue;
                    };
                    if va == vb {
                        continue;
                    }
                    self.next_idx += 1;
                    return Ok(Some(self.egd_event(i, env, va, vb)));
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
                    if self.blocked.contains(&(i, env.clone())) {
                        continue;
                    }
                    if scan(&head, r, &env, self.work)?.is_empty() {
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
                    for d in &self.denials {
                        for env in scan(&d.body, &r, &Env::new(), self.work)? {
                            all.push((d.id, d.name.clone(), env));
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

    fn egd_event(&mut self, i: usize, env: Env, a: String, b: String) -> J {
        let id = self.egds[i].id;
        let body = self.egds[i].body.clone();
        let (an, bn) = (self.nulls.contains(&a), self.nulls.contains(&b));
        let (x, y) = order_pair(a, b);
        if !an && !bn {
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
            self.dest,
            &self.nulls,
        );
        self.staged = rows;
        self.pending = collision;
        J::kind(
            "equate",
            vec![
                ("constraint", d_j(&id)),
                ("witness", map_j(&env)),
                ("a", J::s(&x)),
                ("b", J::s(&y)),
                ("representative", J::s(&rep)),
            ],
        )
    }

    /// One queued key-FD equality: a rigid value wins over a null, between
    /// two nulls the least; every use is substituted.
    fn fd_equate(&mut self, d: FdDiff) -> J {
        let (rep, victim) = if self.nulls.contains(&d.a) && !self.nulls.contains(&d.b) {
            (d.b.clone(), d.a.clone())
        } else {
            (d.a.clone(), d.b.clone())
        };
        self.nulls.remove(&victim);
        let (rows, collision) = substitute(
            std::mem::take(&mut self.staged),
            &victim,
            &rep,
            self.dest,
            &self.nulls,
        );
        self.staged = rows;
        self.pending = collision;
        J::kind(
            "fd_equate",
            vec![
                ("relation", J::s(&d.relation)),
                ("key", J::s(&d.key)),
                ("field", J::s(&d.field)),
                ("a", J::s(&d.a)),
                ("b", J::s(&d.b)),
                ("representative", J::s(&rep)),
            ],
        )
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
    ) -> Option<J> {
        if !self.is_staged(row) {
            return None;
        }
        let probe = [(row.clone(), head.clone())];
        let (rigid, soft) = existing_diffs(&probe, &|_| Some(existing.clone()), &self.nulls);
        if let Some(d) = rigid {
            let mut origins = self.origins_of(row);
            origins.extend(extra);
            return Some(self.clash_event(
                Cause::KeyFd {
                    relation: d.relation,
                    key: d.key,
                    field: d.field,
                },
                d.a,
                d.b,
                origins,
            ));
        }
        let d = soft?;
        self.done[ti] = false;
        Some(self.fd_equate(d))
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
        let mut full = env.clone();
        let mut births: Vec<(String, D, String)> = Vec::new();
        for (slot, prefix) in &exists {
            let birth = target_null(&id, slot, &frontier);
            let key = generated_key(prefix, &birth);
            full.insert(slot.clone(), key.clone());
            births.push((slot.clone(), birth, key));
        }
        // Head rows: every labelled occurrence is staged and the head is
        // closed under the key dependency: for each (relation, key, field)
        // every pair of distinct values is a candidate. The least pair of
        // rigid values is a clash; otherwise the least pair with a typed null
        // is identified by global substitution and the closure restarts.
        let mut occ: Vec<(u64, RowId, Fields)> = Vec::new();
        for (n, a) in head.iter().enumerate() {
            let Some(rid) = row_of(a, &full) else {
                return bad("unbound head term");
            };
            let mut f = Fields::new();
            for (name, t) in &a.fields {
                f.insert(
                    name.clone(),
                    value_of(t, &full).ok_or_else(|| Stop::Invalid("unbound head term".into()))?,
                );
            }
            occ.push((n as u64, rid, f));
        }
        let fresh = births.iter().map(|b| b.2.clone()).collect();
        let mut support: BTreeSet<Origin> = BTreeSet::from([Origin::Derived {
            constraint: id,
            event: k,
        }]);
        for a in &body {
            if let Some(r) = row_of(a, &env) {
                support.extend(self.origins_of(&r));
            }
        }
        let (rows, merged) = match close_head(occ, &fresh, &self.nulls, &|r| self.find_row(r)) {
            HeadClosure::Rows(rows, merged) => (rows, merged),
            HeadClosure::Equate(diff) => return Ok(self.fd_equate(diff)),
            HeadClosure::Clash((rel, key, field, a, b, atoms)) => {
                let mut origins = support.clone();
                for atom in atoms {
                    origins.insert(Origin::Head {
                        constraint: id,
                        event: k,
                        atom,
                    });
                }
                return Ok(self.clash_event(
                    Cause::KeyFd {
                        relation: rel,
                        key,
                        field,
                    },
                    a,
                    b,
                    origins,
                ));
            }
        };
        births.retain(|b| !merged.contains_key(&b.2));
        for (rid, f) in &rows {
            if !births.iter().any(|b| b.2 == rid.1) {
                continue;
            }
            if let Some(existing) = self.find_row(rid) {
                if first_difference(&existing, f).is_some() {
                    self.blocked.insert((i, env.clone()));
                    return Ok(J::kind(
                        "tgd_conflict",
                        vec![
                            ("constraint", d_j(&id)),
                            ("witness", map_j(&env)),
                            ("row", row_j(rid)),
                            ("existing", map_j(&existing)),
                            ("required", map_j(f)),
                        ],
                    ));
                }
            }
        }
        let (rigid, soft) = {
            let me = &*self;
            existing_diffs(&rows, &|r| me.find_row(r), &self.nulls)
        };
        if let Some(d) = rigid {
            let rid = (d.relation.clone(), d.key.clone());
            let mut origins = self.origins_of(&rid);
            origins.extend(support.iter().cloned());
            return Ok(self.clash_event(
                Cause::KeyFd {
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
            return Ok(self.fd_equate(d));
        }
        for b in &births {
            self.nulls.insert(b.2.clone());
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
                Some(f) => match self.st_fd(ti, &row, &f, &head, vec![src_origin]) {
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
                    match self.st_fd(ti, &row, &f, &head, vec![src_origin, bind_origin]) {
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
                Some(f) => match self.st_fd(ti, &row, &f, &head, vec![src_origin, bind_origin]) {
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
                let row = (rel, generated_key(&prefix, &birth));
                match self.find_row(&row) {
                    Some(f) => Ok(conflict(&row, &f, &head)),
                    None => {
                        self.credit()?;
                        self.nulls.insert(row.1.clone());
                        self.add(&row, &head, k, vec![src_origin]);
                        Ok(ev("fire", "row", &row, vec![("mode", J::s("generated"))]))
                    }
                }
            }
            KeyPolicy::Source(_) => bad("ground-keyed rules return above"),
        }
    }

    /// The replay's end state.
    pub fn finish(self) -> Replayed {
        let mut demanded: Vec<_> = self
            .staged
            .into_iter()
            .map(|s| (s.id, s.fields, s.producers))
            .collect();
        demanded.sort_by(|a, b| a.0.cmp(&b.0));
        Replayed {
            demanded,
            denied: self.denied,
            clash: self.clash,
        }
    }
}
