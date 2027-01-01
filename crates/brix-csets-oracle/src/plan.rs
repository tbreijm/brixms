//! Independent planner: `plot` and `verify_plan` (F3 "Plot and finish",
//! AR-4/AR-5/AR-6, V-4/V-17; F8 oracle).
//!
//! Written from the contract's plan-step, diff and schedule rules with plain
//! maps and linear scans; it imports nothing from production. From the goal,
//! the source rows, the destination rows and the (already verified) migration
//! demands it derives the ground target, diffs it against the destination
//! into canonical steps and structural edges, hashes every step as a
//! `brix.world.plan-step@1` document, and searches ordered partitions of the
//! diff (fewest units, then lexicographic) with every candidate unit judged by
//! the oracle's own gate evaluator:
//!
//! * the unit's steps are applied one after the other with a checked
//!   application (left side matched exactly, key freshness, no dangling arrow);
//! * Authorization gates are evaluated at the unit's immutable parent, once per
//!   changed row; Integrity gates at the unit's result, and a `finish`
//!   Integrity gate at the result of the last unit only;
//! * the last unit must reach the ground target exactly.
//!
//! Gate simulation evaluates formulas and a bounded subset of finite decision
//! programs. It does not certify publication receipts or audit bundles.

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::{CanonWriter, Domain};

use crate::dpo::GRows;
use crate::gate::{evaluate, GSchema, GateOutcome};
use crate::json::{canon, sort_set_by_canon, OErr, J};
use crate::matcher::Work;
use crate::model::{dec_pin, doc_digest, hex, Digest32, Pin, Row, Rule2};
use crate::policy::UnitParent;

pub type Id = (String, String);
type Fields = BTreeMap<String, String>;

pub const STEP_FORMAT: &str = "brix.world.plan-step@1";
/// Largest diff the schedule search accepts (a profile constant).
pub const MAX_STEPS: usize = 64;

#[derive(Debug)]
pub enum Stop {
    Limit(&'static str),
    Invalid(String),
}

fn invalid<T>(why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Invalid(why.into()))
}

fn charge(w: &mut Work, n: u64) -> Result<(), Stop> {
    if w.charge(n) {
        Ok(())
    } else {
        Err(Stop::Limit("work"))
    }
}

// ---------------------------------------------------------------------------
// Wire helpers
// ---------------------------------------------------------------------------

fn id_j(id: &Id) -> J {
    J::obj(vec![("relation", J::s(&id.0)), ("key", J::s(&id.1))])
}

fn fields_j(f: &Fields) -> J {
    J::Obj(f.iter().map(|(k, v)| (k.clone(), J::s(v))).collect())
}

fn rows_j(rows: &GRows) -> J {
    J::Arr(
        rows.iter()
            .map(|(i, f)| J::obj(vec![("id", id_j(i)), ("fields", fields_j(f))]))
            .collect(),
    )
}

fn str_of(j: Option<&J>, what: &str) -> Result<String, Stop> {
    match j {
        Some(J::Str(s)) => Ok(s.clone()),
        _ => invalid(format!("{what}: expected a string")),
    }
}

fn row_id(j: Option<&J>, what: &str) -> Result<Id, Stop> {
    let j = j.ok_or_else(|| Stop::Invalid(format!("{what}: missing")))?;
    Ok((
        str_of(j.get("relation"), what)?,
        str_of(j.get("key"), what)?,
    ))
}

fn text_map(j: Option<&J>, what: &str) -> Result<Fields, Stop> {
    match j {
        Some(J::Obj(m)) => m
            .iter()
            .map(|(k, v)| Ok((k.clone(), str_of(Some(v), what)?)))
            .collect(),
        _ => invalid(format!("{what}: expected an object")),
    }
}

fn arr<'a>(j: &'a J, key: &str) -> &'a [J] {
    match j.get(key) {
        Some(J::Arr(v)) => v,
        _ => &[],
    }
}

fn unhex(s: &str) -> Option<Digest32> {
    if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Canonical digest of a logical row set (`brix.world.plan.rows@1`).
pub fn rows_digest(rows: &GRows) -> Digest32 {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.plan.rows@1");
    w.write_uint(rows.len() as u64);
    for ((rel, key), fields) in rows {
        w.write_str(rel);
        w.write_str(key);
        w.write_uint(fields.len() as u64);
        for (k, v) in fields {
            w.write_str(k);
            w.write_str(v);
        }
    }
    *w.digest(Domain::Value).as_bytes()
}

// ---------------------------------------------------------------------------
// Gates
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Add,
    Remove,
    Update,
}

impl Change {
    fn policy(self) -> crate::policy::Change {
        match self {
            Change::Add => crate::policy::Change::Add,
            Change::Remove => crate::policy::Change::Remove,
            Change::Update => crate::policy::Change::Update,
        }
    }
}

#[derive(Clone, Debug)]
pub enum On {
    Row(String, Change),
    EveryUnit,
    Finish,
}

#[derive(Clone, Debug)]
pub struct Gate {
    pub name: String,
    pub authorization: bool,
    pub on: On,
    /// A GatePropV1 formula or a tagged DecisionAllows requirement.
    pub formula: J,
}

/// `[{name, role: authorization|integrity, on: {relation, change}|"finish",
/// formula}]`. Use `decision` instead of `formula` for DecisionAllows.
pub fn decode_gates(j: &J) -> Result<Vec<Gate>, OErr> {
    let J::Arr(items) = j else {
        return Err(OErr::new("$.gates", "expected an array"));
    };
    let mut out = Vec::new();
    for (i, g) in items.iter().enumerate() {
        let p = format!("$.gates[{i}]");
        let field = if g.get("decision").is_some() {
            "decision"
        } else {
            "formula"
        };
        crate::model::exact(g, &p, &["name", "role", "on", field])?;
        let text = |k: &str| match g.get(k) {
            Some(J::Str(s)) => Ok(s.clone()),
            _ => Err(OErr::new(format!("{p}.{k}"), "expected a string")),
        };
        let authorization = match text("role")?.as_str() {
            "authorization" => true,
            "integrity" => false,
            _ => return Err(OErr::new(format!("{p}.role"), "unknown role")),
        };
        let on = match g.get("on") {
            Some(J::Str(s)) if s == "finish" => On::Finish,
            Some(J::Str(s)) if s == "every_unit" => On::EveryUnit,
            Some(o) => {
                let relation = match o.get("relation") {
                    Some(J::Str(s)) => s.clone(),
                    _ => return Err(OErr::new(format!("{p}.on.relation"), "expected a string")),
                };
                let change = match o.get("change") {
                    Some(J::Str(s)) if s == "add" => Change::Add,
                    Some(J::Str(s)) if s == "remove" => Change::Remove,
                    Some(J::Str(s)) if s == "update" => Change::Update,
                    _ => return Err(OErr::new(format!("{p}.on.change"), "unknown change")),
                };
                On::Row(relation, change)
            }
            None => return Err(OErr::new(format!("{p}.on"), "missing field")),
        };
        out.push(Gate {
            name: text("name")?,
            authorization,
            on,
            formula: match (g.get("formula"), g.get("decision")) {
                (Some(f), None) if f.get("kind") != Some(&J::s("decision_allows")) => f.clone(),
                (None, Some(d)) if d.get("kind") == Some(&J::s("decision_allows")) => d.clone(),
                _ => return Err(OErr::new(&p, "expected exactly one formula or decision")),
            },
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// The goal's rewire structure
// ---------------------------------------------------------------------------

pub(crate) struct Spec {
    manifest: Digest32,
    /// (victim, into)
    pub(crate) rewires: Vec<(Id, Id)>,
    pub(crate) revise: Vec<(Id, Fields)>,
    /// (relation, arrow, victim)
    pub(crate) retire: Vec<(String, String, Id)>,
}

pub(crate) fn decode_spec(goal: &J) -> Result<Spec, Stop> {
    let origin = goal
        .get("origin")
        .ok_or_else(|| Stop::Invalid("goal.origin: missing".into()))?;
    let pin = dec_pin(origin, "$.goal.origin").map_err(|e| Stop::Invalid(e.reason))?;
    let spec = goal
        .get("spec")
        .ok_or_else(|| Stop::Invalid("goal.spec: missing".into()))?;
    let mut rewires = Vec::new();
    for r in arr(spec, "rewires") {
        rewires.push((
            row_id(r.get("victim"), "rewire victim")?,
            row_id(r.get("into"), "rewire into")?,
        ));
    }
    let mut revise = Vec::new();
    for r in arr(spec, "revise") {
        revise.push((
            row_id(r.get("row"), "revision row")?,
            text_map(r.get("set"), "revision set")?,
        ));
    }
    let mut retire = Vec::new();
    for r in arr(spec, "retire") {
        retire.push((
            str_of(r.get("relation"), "retire relation")?,
            str_of(r.get("arrow"), "retire arrow")?,
            row_id(r.get("victim"), "retire victim")?,
        ));
    }
    Ok(Spec {
        manifest: pin.manifest_digest,
        rewires,
        revise,
        retire,
    })
}

pub(crate) struct Obligation {
    pub(crate) source: Id,
    source_fields: Fields,
    pub(crate) successor: Id,
    pub(crate) successor_fields: Fields,
    /// The replacement row of each rewired arrow, in arrow order.
    pub(crate) intos: Vec<Id>,
}

fn successor_id(manifest: &Digest32, source: &Id, replaced: &[(String, Id, Id)]) -> Id {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.migration.rewire-key@1");
    w.write_bytes(manifest);
    w.write_str(&source.0);
    w.write_str(&source.1);
    for (arrow, victim, into) in replaced {
        w.write_str(arrow);
        w.write_str(&victim.0);
        w.write_str(&victim.1);
        w.write_str(&into.0);
        w.write_str(&into.1);
    }
    (
        source.0.clone(),
        format!("rewire/{}", hex(w.digest(Domain::Value).as_bytes())),
    )
}

pub(crate) fn retires(spec: &Spec, schema: &GSchema, id: &Id, fields: &Fields) -> bool {
    spec.retire.iter().any(|(rel, arrow, victim)| {
        id.0 == *rel
            && fields.get(arrow) == Some(&victim.1)
            && schema.arrows(rel).and_then(|a| a.get(arrow)) == Some(&victim.0)
    })
}

pub(crate) fn obligations(
    spec: &Spec,
    schema: &GSchema,
    sources: &[(u64, GRows)],
    work: &mut Work,
) -> Result<Vec<Obligation>, Stop> {
    Ok(obligations_at(spec, schema, sources, work)?
        .into_iter()
        .map(|(_, o)| o)
        .collect())
}

/// Every obligation with the pin (revision sequence) that first enrolled it.
fn obligations_at(
    spec: &Spec,
    schema: &GSchema,
    sources: &[(u64, GRows)],
    work: &mut Work,
) -> Result<Vec<(u64, Obligation)>, Stop> {
    for (rel, arrow, victim) in &spec.retire {
        if schema.arrows(rel).and_then(|a| a.get(arrow)) != Some(&victim.0) {
            return invalid("a retirement names an undeclared relation or arrow");
        }
    }
    let victims: BTreeMap<&Id, &Id> = spec.rewires.iter().map(|(v, i)| (v, i)).collect();
    // The source pins are a set: enumerate them in canonical pin order (one
    // world, so by revision), whatever order they were supplied in.
    let mut ordered: Vec<&(u64, GRows)> = sources.iter().collect();
    ordered.sort_by_key(|(seq, _)| *seq);
    if ordered.windows(2).any(|w| w[0].0 == w[1].0) {
        return invalid("two source pins name one revision");
    }
    let mut out: Vec<(u64, Obligation)> = Vec::new();
    for (seq, rows) in ordered {
        for (id, fields) in rows {
            charge(work, 1)?;
            let Some(arrows) = schema.arrows(&id.0) else {
                continue;
            };
            if retires(spec, schema, id, fields) {
                continue;
            }
            let mut replaced: Vec<(String, Id, Id)> = Vec::new();
            for (arrow, target_rel) in arrows {
                let Some(key) = fields.get(arrow) else {
                    continue;
                };
                let target = (target_rel.clone(), key.clone());
                if let Some(into) = victims.get(&target) {
                    replaced.push((arrow.clone(), target, (*into).clone()));
                }
            }
            if replaced.is_empty() {
                continue;
            }
            if victims.contains_key(id) {
                return invalid("a victim row is itself a source of the rewire");
            }
            if let Some((_, existing)) = out.iter().find(|(_, o)| o.source == *id) {
                if existing.source_fields != *fields {
                    return invalid("a source row differs across enrolled pins");
                }
                continue;
            }
            let successor = successor_id(&spec.manifest, id, &replaced);
            let mut successor_fields = fields.clone();
            for (arrow, _, into) in &replaced {
                successor_fields.insert(arrow.clone(), into.1.clone());
            }
            out.push((
                *seq,
                Obligation {
                    source: id.clone(),
                    source_fields: fields.clone(),
                    successor,
                    successor_fields,
                    intos: replaced.into_iter().map(|(_, _, into)| into).collect(),
                },
            ));
        }
    }
    out.sort_by(|a, b| (a.0, &a.1.source).cmp(&(b.0, &b.1.source)));
    Ok(out)
}

// ---------------------------------------------------------------------------
// The ground target
// ---------------------------------------------------------------------------

/// What the migration chase demands (supplied by the caller from the
/// oracle's own chase, with the chase-local producer events).
pub struct MigOut {
    pub demanded: Vec<(Id, Fields, BTreeSet<u64>)>,
    pub denied: usize,
    pub clash: Option<J>,
    pub open: usize,
    /// `(row, reason)` of a generated-key conflict.
    pub conflicts: Vec<(Id, String)>,
}

struct Target {
    rows: GRows,
    producers: BTreeMap<Id, BTreeSet<u64>>,
}

fn blocker(kind: &str, rest: Vec<(&str, J)>) -> J {
    J::kind(kind, rest)
}

enum Derived {
    Target(Target),
    Blocked(Vec<J>),
}

fn derive_target(
    spec: &Spec,
    schema: &GSchema,
    obs: &[Obligation],
    demanded: &[(Id, Fields, BTreeSet<u64>)],
    frame: &GRows,
    now: &GRows,
    work: &mut Work,
) -> Result<Derived, Stop> {
    let victims: BTreeSet<&Id> = spec.rewires.iter().map(|(v, _)| v).collect();
    let sources: BTreeSet<&Id> = obs.iter().map(|o| &o.source).collect();
    let revised: BTreeSet<&Id> = spec.revise.iter().map(|(r, _)| r).collect();
    let retiring: BTreeSet<Id> = frame
        .iter()
        .filter(|(id, f)| retires(spec, schema, id, f))
        .map(|(id, _)| id.clone())
        .collect();
    let mut blockers: Vec<J> = Vec::new();
    let mut target = now.clone();
    let mut producers: BTreeMap<Id, BTreeSet<u64>> = BTreeMap::new();

    for (id, fields) in frame {
        charge(work, 1)?;
        if sources.contains(id)
            || victims.contains(id)
            || revised.contains(id)
            || retiring.contains(id)
        {
            continue;
        }
        if now.get(id) != Some(fields) {
            blockers.push(blocker("foreign_edit", vec![("row", id_j(id))]));
        }
    }
    let mut released: BTreeSet<Id> = BTreeSet::new();
    for (event, ob) in obs.iter().enumerate() {
        charge(work, 1 + ob.successor_fields.len() as u64)?;
        match (now.get(&ob.source), now.get(&ob.successor)) {
            (Some(actual), _) if *actual != ob.source_fields => {
                blockers.push(blocker("source_changed", vec![("row", id_j(&ob.source))]));
            }
            (Some(_), Some(actual)) if *actual == ob.successor_fields => {
                released.insert(ob.source.clone());
                target.remove(&ob.source);
            }
            (Some(_), Some(_)) => blockers.push(blocker(
                "successor_occupied",
                vec![
                    ("source", id_j(&ob.source)),
                    ("successor", id_j(&ob.successor)),
                ],
            )),
            (Some(_), None) => {
                released.insert(ob.source.clone());
                target.remove(&ob.source);
                target.insert(ob.successor.clone(), ob.successor_fields.clone());
                producers
                    .entry(ob.successor.clone())
                    .or_default()
                    .insert(event as u64);
            }
            (None, Some(actual)) if *actual != ob.successor_fields => blockers.push(blocker(
                "successor_occupied",
                vec![
                    ("source", id_j(&ob.source)),
                    ("successor", id_j(&ob.successor)),
                ],
            )),
            (None, Some(_)) => {}
            (None, None) => {
                target.insert(ob.successor.clone(), ob.successor_fields.clone());
                producers
                    .entry(ob.successor.clone())
                    .or_default()
                    .insert(event as u64);
            }
        }
    }
    let offset = obs.len() as u64;
    for (id, fields, prod) in demanded {
        charge(work, 1 + fields.len() as u64)?;
        match now.get(id) {
            None => {
                target.insert(id.clone(), fields.clone());
                producers
                    .entry(id.clone())
                    .or_default()
                    .extend(prod.iter().map(|e| offset + e));
            }
            Some(f) if fields.iter().all(|(k, v)| f.get(k) == Some(v)) => {}
            Some(_) => blockers.push(blocker(
                "null_conflict",
                vec![
                    ("row", id_j(id)),
                    (
                        "reason",
                        J::s("demanded row key is occupied by an incompatible row"),
                    ),
                ],
            )),
        }
    }
    for row in &retiring {
        charge(work, 1)?;
        if let Some(fields) = now.get(row) {
            if frame.get(row) != Some(fields) {
                blockers.push(blocker("foreign_edit", vec![("row", id_j(row))]));
            }
            target.remove(row);
        }
    }
    for victim in &victims {
        charge(work, 1)?;
        if let Some(fields) = now.get(*victim) {
            if frame.get(*victim) != Some(fields) {
                blockers.push(blocker("foreign_edit", vec![("row", id_j(victim))]));
            }
            target.remove(*victim);
        }
    }
    for (row, set) in &spec.revise {
        charge(work, 1 + set.len() as u64)?;
        if schema.arrows(&row.0).is_none() {
            blockers.push(blocker("target_missing", vec![("row", id_j(row))]));
            continue;
        }
        let mut bad = false;
        for field in set.keys() {
            if !schema.has_attribute(&row.0, field) {
                blockers.push(blocker(
                    "bad_revision",
                    vec![("row", id_j(row)), ("field", J::s(field))],
                ));
                bad = true;
            }
        }
        let (Some(original), Some(current)) = (frame.get(row), now.get(row)) else {
            blockers.push(blocker("target_missing", vec![("row", id_j(row))]));
            continue;
        };
        if bad {
            continue;
        }
        let mut revised_fields = original.clone();
        revised_fields.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
        if *current == revised_fields {
        } else if current == original {
            target.insert(row.clone(), revised_fields);
        } else {
            blockers.push(blocker("foreign_edit", vec![("row", id_j(row))]));
        }
    }
    for (_, into) in &spec.rewires {
        if !now.contains_key(into) {
            blockers.push(blocker("target_missing", vec![("row", id_j(into))]));
        }
    }
    for (id, fields) in now {
        charge(work, 1)?;
        if released.contains(id) || retiring.contains(id) {
            continue;
        }
        let Some(arrows) = schema.arrows(&id.0) else {
            continue;
        };
        for (arrow, target_rel) in arrows {
            let Some(key) = fields.get(arrow) else {
                continue;
            };
            let t = (target_rel.clone(), key.clone());
            if (victims.contains(&t) && !victims.contains(id))
                || released.contains(&t)
                || retiring.contains(&t)
            {
                blockers.push(blocker(
                    "foreign_reference",
                    vec![
                        ("source", id_j(id)),
                        ("arrow", J::s(arrow)),
                        ("target", id_j(&t)),
                    ],
                ));
            }
        }
    }
    if blockers.is_empty() {
        Ok(Derived::Target(Target {
            rows: target,
            producers,
        }))
    } else {
        Ok(Derived::Blocked(sort_set_by_canon(blockers)))
    }
}

// ---------------------------------------------------------------------------
// The diff
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Add,
    Update,
    Delete,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Add => "add",
            Kind::Update => "update",
            Kind::Delete => "delete",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Owner {
    Event(u64),
    Row(Id),
}

#[derive(Clone, Debug)]
pub struct Rule {
    left: GRows,
    interface: GRows,
    right: GRows,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub id: Digest32,
    kind: Kind,
    origins: BTreeSet<u64>,
    owner: Owner,
    rule: Rule,
    members: Vec<Id>,
    context: BTreeSet<Id>,
    reads_new: bool,
}

/// The diff stores only the closure in an update's interface. Publication
/// also preserves the updated row with exactly its unchanged fields.
fn publication_rule(step: &Step, work: &mut Work) -> Result<Rule2, Stop> {
    let rule = &step.rule;
    let side = |rows: &GRows| {
        rows.iter()
            .map(|((relation, key), fields)| Row {
                relation: relation.clone(),
                key: key.clone(),
                fields: fields.clone(),
            })
            .collect()
    };
    for rows in [&rule.left, &rule.interface, &rule.right] {
        charge(work, rows.len() as u64)?;
        for fields in rows.values() {
            charge(work, fields.len() as u64)?;
        }
    }
    let interface = if step.kind == Kind::Update {
        let mut kept = rule.left.clone();
        for (id, fields) in &mut kept {
            let Some(new) = rule.right.get(id) else {
                return invalid("update missing its result row");
            };
            fields.retain(|field, v| new.get(field) == Some(v));
        }
        side(&kept)
    } else {
        side(&rule.interface)
    };
    Ok(Rule2 {
        left: side(&rule.left),
        interface,
        right: side(&rule.right),
    })
}

fn owner_j(o: &Owner) -> J {
    match o {
        Owner::Event(e) => J::obj(vec![("kind", J::s("event")), ("value", J::Int(*e as i128))]),
        Owner::Row(id) => J::obj(vec![("kind", J::s("row")), ("value", id_j(id))]),
    }
}

fn body_j(s: &Step) -> J {
    J::obj(vec![
        ("kind", J::s(s.kind.name())),
        (
            "origins",
            J::Arr(sort_set_by_canon(
                s.origins.iter().map(|e| J::Int(i128::from(*e))).collect(),
            )),
        ),
        ("owner", owner_j(&s.owner)),
        (
            "rule",
            J::obj(vec![
                ("left", rows_j(&s.rule.left)),
                ("interface", rows_j(&s.rule.interface)),
                ("right", rows_j(&s.rule.right)),
            ]),
        ),
    ])
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub from: Digest32,
    pub to: Digest32,
    /// Declaration order: arrow, delete_order, key_reuse, gate_barrier, because.
    pub kind: u8,
}

const EDGE_NAMES: [&str; 5] = [
    "arrow",
    "delete_order",
    "key_reuse",
    "gate_barrier",
    "because",
];

fn heights(schema: &GSchema) -> Result<BTreeMap<String, u32>, Stop> {
    fn go(
        schema: &GSchema,
        rel: &str,
        done: &mut BTreeMap<String, u32>,
        open: &mut Vec<String>,
    ) -> Result<u32, Stop> {
        if let Some(h) = done.get(rel) {
            return Ok(*h);
        }
        if open.iter().any(|r| r == rel) {
            return invalid("catalogue arrows are cyclic");
        }
        let Some(arrows) = schema.arrows(rel) else {
            return invalid(format!("unknown relation {rel}"));
        };
        open.push(rel.to_owned());
        let mut h = 0;
        for t in arrows.values() {
            h = h.max(1 + go(schema, t, done, open)?);
        }
        open.pop();
        done.insert(rel.to_owned(), h);
        Ok(h)
    }
    let mut done = BTreeMap::new();
    for r in schema.relation_names() {
        go(schema, &r, &mut done, &mut Vec::new())?;
    }
    Ok(done)
}

fn arrow_targets(schema: &GSchema, id: &Id, f: &Fields) -> Vec<Id> {
    schema
        .arrows(&id.0)
        .map(|a| {
            a.iter()
                .filter_map(|(arrow, t)| f.get(arrow).map(|k| (t.clone(), k.clone())))
                .collect()
        })
        .unwrap_or_default()
}

fn arrow_signature(schema: &GSchema, id: &Id, f: &Fields) -> Vec<(String, String)> {
    schema
        .arrows(&id.0)
        .map(|a| {
            a.keys()
                .filter_map(|k| f.get(k).map(|v| (k.clone(), v.clone())))
                .collect()
        })
        .unwrap_or_default()
}

/// Transitive arrow targets of `seeds` outside `exclude`, read at `rows`.
fn closure(
    schema: &GSchema,
    rows: &GRows,
    seeds: &[Id],
    exclude: &BTreeSet<Id>,
    work: &mut Work,
) -> Result<Result<GRows, Id>, Stop> {
    let mut queue: Vec<Id> = Vec::new();
    for s in seeds {
        if let Some(f) = rows.get(s) {
            queue.extend(arrow_targets(schema, s, f));
        }
    }
    let mut seen: BTreeSet<Id> = BTreeSet::new();
    let mut out = GRows::new();
    while !queue.is_empty() {
        queue.sort();
        queue.dedup();
        let id = queue.remove(0);
        charge(work, 1)?;
        if exclude.contains(&id) || !seen.insert(id.clone()) {
            continue;
        }
        let Some(f) = rows.get(&id) else {
            return Ok(Err(id));
        };
        queue.extend(arrow_targets(schema, &id, f));
        out.insert(id, f.clone());
    }
    Ok(Ok(out))
}

fn finish_step(s: &mut Step) {
    s.id = doc_digest(STEP_FORMAT, &body_j(s));
}

struct Graph {
    steps: Vec<Step>,
    edges: Vec<Edge>,
}

fn diff(schema: &GSchema, now: &GRows, target: &Target, work: &mut Work) -> Result<Graph, Stop> {
    let h = heights(schema)?;
    let t = &target.rows;
    let mut adds: Vec<Id> = Vec::new();
    let mut deletes: Vec<Id> = Vec::new();
    let mut updates: Vec<Id> = Vec::new();
    let mut reuse: BTreeSet<Id> = BTreeSet::new();
    let keys: BTreeSet<&Id> = now.keys().chain(t.keys()).collect();
    for id in keys {
        charge(work, 1)?;
        match (now.get(id), t.get(id)) {
            (None, Some(_)) => adds.push(id.clone()),
            (Some(_), None) => deletes.push(id.clone()),
            (Some(old), Some(new)) if old != new => {
                if arrow_signature(schema, id, old) == arrow_signature(schema, id, new) {
                    updates.push(id.clone());
                } else {
                    deletes.push(id.clone());
                    adds.push(id.clone());
                    reuse.insert(id.clone());
                }
            }
            _ => {}
        }
    }
    let owner_of = |id: &Id| match target.producers.get(id).and_then(|s| s.iter().next()) {
        Some(e) => Owner::Event(*e),
        None => Owner::Row(id.clone()),
    };
    let support = |ids: &[Id]| -> BTreeSet<u64> {
        ids.iter()
            .filter_map(|i| target.producers.get(i))
            .flatten()
            .copied()
            .collect()
    };
    let blank = |kind, owner, origins, rule, members: Vec<Id>, context, reads_new| Step {
        id: [0; 32],
        kind,
        origins,
        owner,
        rule,
        members,
        context,
        reads_new,
    };
    let mut steps: Vec<Step> = Vec::new();
    let mut groups: BTreeMap<(Owner, u32), Vec<Id>> = BTreeMap::new();
    for id in &adds {
        groups
            .entry((owner_of(id), h[&id.0]))
            .or_default()
            .push(id.clone());
    }
    for ((owner, _), members) in groups {
        let exclude: BTreeSet<Id> = members.iter().cloned().collect();
        let ctx = match closure(schema, t, &members, &exclude, work)? {
            Ok(c) => c,
            Err(m) => {
                return invalid(format!(
                    "target row {}/{} is dangling in the ground target",
                    m.0, m.1
                ))
            }
        };
        let mut right = ctx.clone();
        for m in &members {
            right.insert(m.clone(), t[m].clone());
        }
        let rule = Rule {
            left: ctx.clone(),
            interface: ctx.clone(),
            right,
        };
        let origins = support(&members);
        steps.push(blank(
            Kind::Add,
            owner,
            origins,
            rule,
            members,
            ctx.keys().cloned().collect(),
            true,
        ));
    }
    for id in &updates {
        let exclude = BTreeSet::from([id.clone()]);
        let ctx = match closure(schema, t, std::slice::from_ref(id), &exclude, work)? {
            Ok(c) => c,
            Err(m) => return invalid(format!("target row {}/{} is dangling", m.0, m.1)),
        };
        let mut left = ctx.clone();
        left.insert(id.clone(), now[id].clone());
        let mut right = ctx.clone();
        right.insert(id.clone(), t[id].clone());
        let rule = Rule {
            left,
            interface: ctx.clone(),
            right,
        };
        steps.push(blank(
            Kind::Update,
            owner_of(id),
            support(std::slice::from_ref(id)),
            rule,
            vec![id.clone()],
            ctx.keys().cloned().collect(),
            true,
        ));
    }
    for id in &deletes {
        let exclude = BTreeSet::from([id.clone()]);
        let ctx = match closure(schema, now, std::slice::from_ref(id), &exclude, work)? {
            Ok(c) => c,
            Err(m) => return invalid(format!("current row {}/{} is dangling", m.0, m.1)),
        };
        let mut left = ctx.clone();
        left.insert(id.clone(), now[id].clone());
        let rule = Rule {
            left,
            interface: ctx.clone(),
            right: ctx.clone(),
        };
        steps.push(blank(
            Kind::Delete,
            Owner::Row(id.clone()),
            BTreeSet::new(),
            rule,
            vec![id.clone()],
            ctx.keys().cloned().collect(),
            false,
        ));
    }
    for s in &mut steps {
        finish_step(s);
    }
    steps.sort_by_key(|s| (s.kind, s.id));
    if steps.windows(2).any(|w| w[0].id == w[1].id) {
        return invalid("duplicate step id");
    }
    // Edges.
    let mut produced_by: BTreeMap<Id, Digest32> = BTreeMap::new();
    let mut destroyed_by: BTreeMap<Id, Digest32> = BTreeMap::new();
    for s in &steps {
        for m in &s.members {
            if s.kind != Kind::Delete {
                produced_by.insert(m.clone(), s.id);
            }
            if s.kind != Kind::Add {
                destroyed_by.insert(m.clone(), s.id);
            }
        }
    }
    let mut edges: BTreeSet<Edge> = BTreeSet::new();
    for s in &steps {
        for c in &s.context {
            charge(work, 1)?;
            if s.reads_new {
                if let Some(p) = produced_by.get(c).filter(|p| **p != s.id) {
                    edges.insert(Edge {
                        from: *p,
                        to: s.id,
                        kind: 0,
                    });
                }
            } else if let Some(d) = destroyed_by.get(c).filter(|d| **d != s.id) {
                edges.insert(Edge {
                    from: s.id,
                    to: *d,
                    kind: 1,
                });
            }
        }
    }
    for id in &reuse {
        if let (Some(d), Some(a)) = (destroyed_by.get(id), produced_by.get(id)) {
            edges.insert(Edge {
                from: *d,
                to: *a,
                kind: 2,
            });
        }
    }
    let owner_step: BTreeMap<u64, Digest32> = steps
        .iter()
        .filter_map(|s| match s.owner {
            Owner::Event(e) => Some((e, s.id)),
            Owner::Row(_) => None,
        })
        .collect();
    for s in &steps {
        for o in &s.origins {
            if let Some(owner) = owner_step.get(o).filter(|w| **w != s.id) {
                edges.insert(Edge {
                    from: *owner,
                    to: s.id,
                    kind: 4,
                });
            }
        }
    }
    Ok(Graph {
        steps,
        edges: edges.into_iter().collect(),
    })
}

// ---------------------------------------------------------------------------
// Checked application and gate simulation
// ---------------------------------------------------------------------------

/// Apply one step with the checked DPO discipline; `Err` is the refusal.
fn apply_checked(rows: &mut GRows, schema: &GSchema, rule: &Rule) -> Result<(), String> {
    for (id, f) in &rule.left {
        if rows.get(id) != Some(f) {
            return Err(format!(
                "left row {}/{} does not match at the parent",
                id.0, id.1
            ));
        }
    }
    let removed: Vec<Id> = rule
        .left
        .keys()
        .filter(|k| !rule.interface.contains_key(*k))
        .cloned()
        .collect();
    for id in &removed {
        rows.remove(id);
    }
    let added: Vec<(&Id, &Fields)> = rule
        .right
        .iter()
        .filter(|(k, _)| !rule.interface.contains_key(*k))
        .collect();
    for (id, f) in &added {
        if rows.contains_key(*id) {
            return Err(format!("key {}/{} is occupied", id.0, id.1));
        }
        rows.insert((*id).clone(), (*f).clone());
    }
    // Result validity: no arrow of any row points at an absent row.
    for (id, f) in rows.iter() {
        for t in arrow_targets(schema, id, f) {
            if !rows.contains_key(&t) {
                return Err(format!(
                    "{}/{} would reference the absent {}/{}",
                    id.0, id.1, t.0, t.1
                ));
            }
        }
    }
    Ok(())
}

/// The row-level changes a step makes: `(id, change)`.
fn changes_for_step(rule: &Rule) -> Vec<(Id, Change)> {
    let mut out = Vec::new();
    let gone: BTreeSet<&Id> = rule
        .left
        .keys()
        .filter(|k| !rule.interface.contains_key(*k))
        .collect();
    let made: BTreeSet<&Id> = rule
        .right
        .keys()
        .filter(|k| !rule.interface.contains_key(*k))
        .collect();
    for id in gone.union(&made) {
        let c = match (gone.contains(*id), made.contains(*id)) {
            (true, true) => Change::Update,
            (true, false) => Change::Remove,
            _ => Change::Add,
        };
        out.push(((*id).clone(), c));
    }
    out
}

fn row_changes(before: &GRows, after: &GRows) -> Vec<(Id, Change)> {
    let mut out = Vec::new();
    for (id, fields) in before {
        match after.get(id) {
            None => out.push((id.clone(), Change::Remove)),
            Some(next) if next != fields => out.push((id.clone(), Change::Update)),
            Some(_) => {}
        }
    }
    for id in after.keys().filter(|id| !before.contains_key(*id)) {
        out.push((id.clone(), Change::Add));
    }
    out
}

enum Trial {
    Accept(GRows),
    /// Nothing refuses the unit, but a gate on it could not be decided.
    Undecided(GRows),
    Reject(String),
}

struct Sim<'a> {
    base: Option<&'a Pin>,
    schema: &'a GSchema,
    gates: &'a [Gate],
    decisions: BTreeMap<String, crate::gate::decision::Decision>,
    policy: Option<&'a crate::policy::Admitted>,
    target: &'a GRows,
    work: &'a mut Work,
}

/// What one gate says about the rows it is asked about.
enum Say {
    Holds,
    Refuses(String),
    /// Neither the gate nor its negation is established within its limits.
    Undecided,
}

impl Sim<'_> {
    fn gate(&mut self, g: &Gate, rows: &GRows, subject: Option<&Id>) -> Result<Say, Stop> {
        use crate::policy::Requirement;
        use crate::record::ground::{judge, Verdict};
        let violated = || Say::Refuses(format!("gate `{}` is violated", g.name));
        // An admitted formula is judged within the limits its policy gives it.
        let admitted = self.policy.map(|p| &p.schema);
        let requirement =
            admitted.and_then(|s| Some((s, &s.policy.gates.get(&g.name)?.requirement)));
        if let Some((schema, Requirement::KernelHolds { prop, limits })) = requirement {
            return match judge(prop, limits, schema, rows, subject, self.work) {
                Some(Verdict::Holds(_)) => Ok(Say::Holds),
                Some(Verdict::Fails) => Ok(violated()),
                Some(Verdict::Undecided(_)) => Ok(Say::Undecided),
                None => Err(Stop::Limit("work")),
            };
        }
        let verdict = if let Some(program) = self.decisions.get(&g.name) {
            program.evaluate(self.schema, rows, subject.cloned(), self.work)
        } else {
            let present = subject.filter(|s| rows.contains_key(*s)).cloned();
            evaluate(
                self.schema,
                rows,
                present,
                &g.formula,
                self.work,
                u64::MAX,
                64,
            )
        };
        match verdict {
            GateOutcome::Judged { holds: true, .. } => Ok(Say::Holds),
            GateOutcome::Judged { holds: false, .. } => Ok(violated()),
            GateOutcome::Unresolved(_) => Ok(Say::Undecided),
            GateOutcome::Stopped(l) => Err(Stop::Limit(l)),
        }
    }

    /// Simulate one unit (an ordered list of steps) at `parent`.
    fn trial(
        &mut self,
        parent: &GRows,
        steps: &[&Step],
        first: bool,
        last: bool,
    ) -> Result<Trial, Stop> {
        let mut rows = parent.clone();
        let gates = self.gates;
        // A refusal anywhere outweighs a gate that cannot be decided.
        let mut undecided = false;
        let mut results = Vec::new();
        for s in steps {
            let before = rows.clone();
            if let Err(why) = apply_checked(&mut rows, self.schema, &s.rule) {
                return Ok(Trial::Reject(why));
            }
            results.push(rows.clone());
            for (id, change) in row_changes(&before, &rows) {
                for g in gates {
                    if matches!(&g.on, On::Row(rel, on) if *rel == id.0 && *on == change) {
                        let at = if g.authorization { parent } else { &rows };
                        match self.gate(g, at, Some(&id))? {
                            Say::Holds => {}
                            Say::Undecided => undecided = true,
                            Say::Refuses(why) => return Ok(Trial::Reject(why)),
                        }
                    }
                }
            }
        }
        if let Some(policy) = self.policy {
            let checked = if policy.has_guards() {
                let rules = steps
                    .iter()
                    .map(|s| publication_rule(s, self.work))
                    .collect::<Result<Vec<_>, _>>()?;
                policy.check_ordered_unit(
                    (parent, &results, &rules),
                    match self.base {
                        _ if !first => UnitParent::Simulated,
                        Some(pin) => UnitParent::Pinned(pin),
                        None => UnitParent::Unnamed,
                    },
                    false,
                    self.work,
                )
            } else {
                policy.check_unit(parent, &results, false, self.work)
            };
            match checked {
                Ok(true) => {}
                Ok(false) => return Ok(Trial::Reject("policy denies the unit".into())),
                Err(e) if e.reason == "work" => return Err(Stop::Limit("work")),
                Err(e) => return Err(Stop::Invalid(e.reason)),
            }
        }
        for (id, change) in row_changes(parent, &rows) {
            for g in gates {
                if matches!(&g.on, On::Row(rel, on) if *rel == id.0 && *on == change) {
                    let at = if g.authorization { parent } else { &rows };
                    match self.gate(g, at, Some(&id))? {
                        Say::Holds => {}
                        Say::Undecided => undecided = true,
                        Say::Refuses(why) => return Ok(Trial::Reject(why)),
                    }
                }
            }
        }
        for g in gates {
            if matches!(g.on, On::EveryUnit) {
                let at = if g.authorization { parent } else { &rows };
                match self.gate(g, at, None)? {
                    Say::Holds => {}
                    Say::Undecided => undecided = true,
                    Say::Refuses(why) => return Ok(Trial::Reject(why)),
                }
            }
        }
        if last {
            if rows != *self.target {
                return Ok(Trial::Reject(
                    "the last unit does not reach the ground target".into(),
                ));
            }
            for g in gates {
                if matches!(g.on, On::Finish) {
                    match self.gate(g, &rows, None)? {
                        Say::Holds => {}
                        Say::Undecided => undecided = true,
                        Say::Refuses(why) => return Ok(Trial::Reject(why)),
                    }
                }
            }
        }
        Ok(if undecided {
            Trial::Undecided(rows)
        } else {
            Trial::Accept(rows)
        })
    }
}

enum Found {
    Units(Vec<Vec<usize>>),
    Exhausted(Vec<String>),
    Unsupported(String),
}

/// Finds the first ordered partition of the steps that no check refuses:
/// fewest units first, then by step order, a shorter equal prefix first. When a
/// gate on one of its units cannot be decided, there is no answer: that
/// partition may be the plan, so a later one is not known to be.
///
/// A unit grows one step at a time and each step is judged as it is added, so
/// nothing that begins with a refused step is ever formed. Every step changes
/// its own rows from fixed values to fixed values, so a set of steps, held as a
/// bit mask, names the rows it leads to.
struct Search<'a, 'b> {
    sim: Sim<'a>,
    graph: &'b Graph,
    prereq: Vec<u64>,
    full: u64,
    /// `(done, units left)` with no completion.
    failed: BTreeSet<(u64, usize)>,
    /// The steps whose authorization fails on the rows of a unit's parent.
    barred: BTreeMap<u64, u64>,
    /// `(done, units left, steps so far)` with no completion in any order.
    /// Left empty when the policy judges the order of a unit's steps.
    explored: BTreeSet<(u64, usize, u64)>,
    order_judged: bool,
    /// Undecided units among those chosen so far.
    undecided: usize,
    witnesses: Vec<String>,
}

/// A unit under construction: its parent, and the rows its steps lead to.
#[derive(Clone, Copy)]
struct Partial<'r> {
    parent: &'r GRows,
    done: u64,
    units_left: usize,
    rows: &'r GRows,
    after: u64,
}

impl Search<'_, '_> {
    fn witness(&mut self, why: String) {
        if self.witnesses.len() < 16 && !self.witnesses.contains(&why) {
            self.witnesses.push(why);
        }
    }

    /// Authorization reads the unit's parent alone, so it is settled for every
    /// remaining step before any unit is formed there.
    fn barred(&mut self, parent: &GRows, done: u64) -> Result<u64, Stop> {
        if let Some(known) = self.barred.get(&done) {
            return Ok(*known);
        }
        let (graph, gates) = (self.graph, self.sim.gates);
        let mut barred = 0u64;
        for (i, step) in graph.steps.iter().enumerate() {
            if done & (1 << i) != 0 {
                continue;
            }
            for (id, change) in changes_for_step(&step.rule) {
                for g in gates.iter().filter(|g| g.authorization) {
                    if matches!(&g.on, On::Row(rel, on) if *rel == id.0 && *on == change) {
                        if let Say::Refuses(why) = self.sim.gate(g, parent, Some(&id))? {
                            self.witness(why);
                            barred |= 1 << i;
                        }
                    }
                }
            }
        }
        self.barred.insert(done, barred);
        Ok(barred)
    }

    fn solve(
        &mut self,
        rows: &GRows,
        done: u64,
        units_left: usize,
        acc: &mut Vec<Vec<usize>>,
    ) -> Result<bool, Stop> {
        if units_left == 0 || self.failed.contains(&(done, units_left)) {
            return Ok(false);
        }
        // The last unit takes every remaining step.
        let found = (units_left > 1 || self.barred(rows, done)? == 0) && {
            let empty = Partial {
                parent: rows,
                done,
                units_left,
                rows,
                after: done,
            };
            self.extend(empty, &mut Vec::new(), acc)?
        };
        if !found {
            self.failed.insert((done, units_left));
        }
        Ok(found)
    }

    fn extend(
        &mut self,
        unit: Partial<'_>,
        chosen: &mut Vec<usize>,
        acc: &mut Vec<Vec<usize>>,
    ) -> Result<bool, Stop> {
        charge(self.sim.work, 1)?;
        let key = (unit.done, unit.units_left, unit.after);
        if self.explored.contains(&key) {
            return Ok(false);
        }
        // A shorter equal prefix comes first: try the unit as it stands.
        if !chosen.is_empty()
            && (unit.units_left == 1) == (unit.after == self.full)
            && self.try_unit(unit, chosen, acc)?
        {
            return Ok(true);
        }
        let barred = self.barred(unit.parent, unit.done)?;
        for i in 0..self.graph.steps.len() {
            let bit = 1u64 << i;
            if (unit.after | barred) & bit != 0 || self.prereq[i] & !unit.after != 0 {
                continue;
            }
            let Some(rows) = self.add_step(unit.rows, i)? else {
                continue;
            };
            let longer = Partial {
                rows: &rows,
                after: unit.after | bit,
                ..unit
            };
            chosen.push(i);
            let found = self.extend(longer, chosen, acc)?;
            chosen.pop();
            if found {
                return Ok(true);
            }
        }
        if !self.order_judged {
            self.explored.insert(key);
        }
        Ok(false)
    }

    /// The rows after step `i`, or nothing when the step is refused there.
    fn add_step(&mut self, before: &GRows, i: usize) -> Result<Option<GRows>, Stop> {
        let mut rows = before.clone();
        if let Err(why) = apply_checked(&mut rows, self.sim.schema, &self.graph.steps[i].rule) {
            self.witness(why);
            return Ok(None);
        }
        let changes = row_changes(before, &rows);
        if let Some(policy) = self.sim.policy {
            let named: Vec<_> = changes
                .iter()
                .map(|(id, change)| (id.clone(), change.policy()))
                .collect();
            match policy.check_step(&named, &rows, self.sim.work) {
                Ok(true) => {}
                Ok(false) => {
                    self.witness("policy denies the unit".into());
                    return Ok(None);
                }
                Err(e) if e.reason == "work" => return Err(Stop::Limit("work")),
                Err(e) => return Err(Stop::Invalid(e.reason)),
            }
        }
        let gates = self.sim.gates;
        for (id, change) in &changes {
            for g in gates.iter().filter(|g| !g.authorization) {
                if matches!(&g.on, On::Row(rel, on) if *rel == id.0 && on == change) {
                    if let Say::Refuses(why) = self.sim.gate(g, &rows, Some(id))? {
                        self.witness(why);
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some(rows))
    }

    /// Judge a complete unit in full, then place the remaining steps after it.
    fn try_unit(
        &mut self,
        unit: Partial<'_>,
        chosen: &[usize],
        acc: &mut Vec<Vec<usize>>,
    ) -> Result<bool, Stop> {
        charge(self.sim.work, 1 + chosen.len() as u64)?;
        let graph = self.graph;
        let steps: Vec<&Step> = chosen.iter().map(|i| &graph.steps[*i]).collect();
        let last = unit.units_left == 1;
        let (child, undecided) = match self.sim.trial(unit.parent, &steps, acc.is_empty(), last)? {
            Trial::Reject(why) => {
                self.witness(why);
                return Ok(false);
            }
            Trial::Accept(child) => (child, 0),
            Trial::Undecided(child) => (child, 1),
        };
        acc.push(chosen.to_vec());
        self.undecided += undecided;
        if last || self.solve(&child, unit.after, unit.units_left - 1, acc)? {
            return Ok(true);
        }
        self.undecided -= undecided;
        acc.pop();
        Ok(false)
    }
}

fn schedule(graph: &Graph, now: &GRows, sim: Sim<'_>) -> Result<Found, Stop> {
    let n = graph.steps.len();
    if n == 0 {
        return Ok(Found::Units(Vec::new()));
    }
    if n > MAX_STEPS {
        return Ok(Found::Unsupported(format!(
            "diff has {n} steps; the search profile allows {MAX_STEPS}"
        )));
    }
    let index: BTreeMap<Digest32, usize> = graph
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let mut prereq = vec![0u64; n];
    for e in graph.edges.iter().filter(|e| e.kind != 4) {
        let (Some(&a), Some(&b)) = (index.get(&e.from), index.get(&e.to)) else {
            return Ok(Found::Unsupported("edge names an unknown step".into()));
        };
        prereq[b] |= 1 << a;
    }
    let full = u64::MAX >> (64 - n);
    let mut done = 0u64;
    while let Some(i) = (0..n).find(|i| done & (1 << i) == 0 && prereq[*i] & !done == 0) {
        done |= 1 << i;
    }
    if done != full {
        return Ok(Found::Unsupported(
            "structural prerequisites are cyclic".into(),
        ));
    }
    let order_judged = sim.policy.is_some_and(|p| p.judges_order());
    let mut search = Search {
        sim,
        graph,
        prereq,
        full,
        failed: BTreeSet::new(),
        barred: BTreeMap::new(),
        explored: BTreeSet::new(),
        order_judged,
        undecided: 0,
        witnesses: Vec::new(),
    };
    for k in 1..=n {
        let mut acc = Vec::new();
        if search.solve(now, 0, k, &mut acc)? {
            return if search.undecided == 0 {
                Ok(Found::Units(acc))
            } else {
                Err(Stop::Limit("profile"))
            };
        }
    }
    Ok(Found::Exhausted(search.witnesses))
}

// ---------------------------------------------------------------------------
// plot
// ---------------------------------------------------------------------------

pub struct PlanIn<'a> {
    pub schema: &'a GSchema,
    pub goal: &'a J,
    /// Source pins' rows in canonical order: `(revision_seq, rows)`.
    pub sources: Vec<(u64, GRows)>,
    pub frame: GRows,
    pub now: GRows,
    pub gates: Vec<Gate>,
    pub policy: Option<&'a crate::policy::Admitted>,
    /// A `brix.oracle.goal@1` document judged at the ground target.
    pub final_check: Option<&'a J>,
    pub mig: Option<MigOut>,
}

pub struct Unit {
    pub steps: Vec<usize>,
    pub before: Digest32,
    pub after: Digest32,
    /// F3 `Unit.gates`: gate obligations (canonical-byte order).
    pub gates: Vec<J>,
}

/// The gate obligations a unit owes, derived independently from the declared
/// gates and the unit's net row change.
fn unit_gates(
    gates: &[Gate],
    before: &GRows,
    after: &GRows,
    steps: &[&Step],
    last: bool,
) -> Vec<J> {
    let mut changes: Vec<(Id, Change)> = Vec::new();
    for (id, f) in before {
        match after.get(id) {
            None => changes.push((id.clone(), Change::Remove)),
            Some(o) if o != f => changes.push((id.clone(), Change::Update)),
            Some(_) => {}
        }
    }
    for id in after.keys().filter(|id| !before.contains_key(*id)) {
        changes.push((id.clone(), Change::Add));
    }
    for step in steps {
        changes.extend(changes_for_step(&step.rule));
    }
    let obligation = |g: &Gate, subject: Option<&Id>| {
        J::obj(vec![
            ("kind", J::s("gate")),
            ("name", J::s(&g.name)),
            ("subject", subject.map_or(J::Null, id_j)),
            (
                "role",
                J::s(if g.authorization {
                    "authorization"
                } else {
                    "integrity"
                }),
            ),
        ])
    };
    let mut out = Vec::new();
    for g in gates {
        match &g.on {
            On::Row(rel, change) => {
                for (id, c) in &changes {
                    if id.0 == *rel && c == change {
                        out.push(obligation(g, Some(id)));
                    }
                }
            }
            On::EveryUnit => out.push(obligation(g, None)),
            On::Finish if last => out.push(obligation(g, None)),
            On::Finish => {}
        }
    }
    out.sort_by_key(canon);
    out.dedup_by(|a, b| canon(a) == canon(b));
    out
}

pub struct Plan {
    graph: Graph,
    pub units: Vec<Unit>,
    pub target: GRows,
}

impl Plan {
    pub fn steps_j(&self) -> J {
        J::Arr(
            self.graph
                .steps
                .iter()
                .map(|s| J::obj(vec![("id", J::Str(hex(&s.id))), ("body", body_j(s))]))
                .collect(),
        )
    }
    pub fn edges_j(&self) -> J {
        J::Arr(
            self.graph
                .edges
                .iter()
                .map(|e| {
                    J::obj(vec![
                        ("from", J::Str(hex(&e.from))),
                        ("to", J::Str(hex(&e.to))),
                        ("kind", J::s(EDGE_NAMES[usize::from(e.kind)])),
                    ])
                })
                .collect(),
        )
    }
    pub fn units_j(&self) -> J {
        J::Arr(
            self.units
                .iter()
                .map(|u| {
                    let mut fields = vec![
                        (
                            "steps",
                            J::Arr(
                                u.steps
                                    .iter()
                                    .map(|i| J::Str(hex(&self.graph.steps[*i].id)))
                                    .collect(),
                            ),
                        ),
                        ("before", J::Str(hex(&u.before))),
                        ("after", J::Str(hex(&u.after))),
                    ];
                    if !u.gates.is_empty() {
                        fields.push(("gates", J::Arr(u.gates.clone())));
                    }
                    J::obj(fields)
                })
                .collect(),
        )
    }
    pub fn step_ids(&self) -> Vec<Digest32> {
        self.graph.steps.iter().map(|s| s.id).collect()
    }
}

pub enum PlotOut {
    Ready(Box<Plan>),
    Satisfied { checked: bool },
    Blocked(Vec<J>),
    NeedsBindings(usize),
    Contradicted(J),
}

const STRUCTURAL: [&str; 6] = [
    "frame",
    "retired:",
    "retired-directive:",
    "successor:",
    "source-released:",
    "no-reference-to-victim",
];

/// Unsatisfied constraint items of the final check at `rows`.
fn violated(check: &J, rows: &GRows, work: &mut Work) -> Result<Vec<String>, Stop> {
    match crate::goal::check(check, rows, work).map_err(|e| Stop::Invalid(e.reason))? {
        crate::goal::GoalOutcome::Stopped(l) => Err(Stop::Limit(l)),
        crate::goal::GoalOutcome::Checked(items) => Ok(items
            .into_iter()
            .filter(|i| !i.satisfied && !STRUCTURAL.iter().any(|p| i.name.starts_with(p)))
            .map(|i| i.name)
            .collect()),
    }
}

pub fn plot(inp: &PlanIn, work: &mut Work) -> Result<PlotOut, Stop> {
    plot_at(inp, None, work)
}

pub(crate) fn plot_at(inp: &PlanIn, base: Option<&Pin>, work: &mut Work) -> Result<PlotOut, Stop> {
    let decisions = crate::gate::decision::programs(inp.schema, &inp.gates, work)?;
    let spec = decode_spec(inp.goal)?;
    if let Some(m) = &inp.mig {
        if let Some(c) = &m.clash {
            return Ok(PlotOut::Contradicted(c.clone()));
        }
        if m.denied > 0 {
            return Ok(PlotOut::Blocked(vec![blocker(
                "denied",
                vec![("count", J::Int(m.denied as i128))],
            )]));
        }
        if m.open > 0 {
            return Ok(PlotOut::NeedsBindings(m.open));
        }
        if !m.conflicts.is_empty() {
            return Ok(PlotOut::Blocked(
                m.conflicts
                    .iter()
                    .map(|(row, why)| {
                        blocker(
                            "null_conflict",
                            vec![("row", id_j(row)), ("reason", J::s(why))],
                        )
                    })
                    .collect(),
            ));
        }
    }
    let obs = obligations(&spec, inp.schema, &inp.sources, work)?;
    let empty = Vec::new();
    let demanded = inp.mig.as_ref().map_or(&empty, |m| &m.demanded);
    let target = match derive_target(
        &spec, inp.schema, &obs, demanded, &inp.frame, &inp.now, work,
    )? {
        Derived::Blocked(b) => return Ok(PlotOut::Blocked(b)),
        Derived::Target(t) => t,
    };
    if let Some(check) = inp.final_check {
        let bad = violated(check, &target.rows, work)?;
        if !bad.is_empty() {
            return Ok(PlotOut::Blocked(
                bad.into_iter()
                    .map(|n| {
                        blocker(
                            "unit",
                            vec![("reason", J::Str(format!("final rows violate {n}")))],
                        )
                    })
                    .collect(),
            ));
        }
    }
    let graph = diff(inp.schema, &inp.now, &target, work)?;
    if graph.steps.is_empty() {
        // No unit will run, so the finish gates are judged here instead.
        let mut open = Vec::new();
        if let Some(check) = inp.final_check {
            match crate::goal::check(check, &inp.now, work).map_err(|e| Stop::Invalid(e.reason))? {
                crate::goal::GoalOutcome::Stopped(l) => return Err(Stop::Limit(l)),
                crate::goal::GoalOutcome::Checked(items) => {
                    open.extend(items.into_iter().filter(|i| !i.satisfied).map(|i| i.name))
                }
            }
        }
        let mut sim = Sim {
            base,
            schema: inp.schema,
            gates: &inp.gates,
            decisions,
            policy: inp.policy,
            target: &target.rows,
            work,
        };
        let mut undecided = false;
        for g in inp.gates.iter().filter(|g| matches!(g.on, On::Finish)) {
            match sim.gate(g, &inp.now, None)? {
                Say::Holds => {}
                Say::Undecided => undecided = true,
                Say::Refuses(_) => {
                    open.push(format!("finish-gate:{}", g.name));
                    break;
                }
            }
        }
        return if !open.is_empty() {
            Ok(PlotOut::Blocked(
                open.into_iter()
                    .map(|name| blocker("unit", vec![("reason", J::Str(name))]))
                    .collect(),
            ))
        } else if undecided {
            Err(Stop::Limit("profile"))
        } else {
            Ok(PlotOut::Satisfied {
                checked: inp.final_check.is_some(),
            })
        };
    }
    match schedule(
        &graph,
        &inp.now,
        Sim {
            base,
            schema: inp.schema,
            gates: &inp.gates,
            decisions,
            policy: inp.policy,
            target: &target.rows,
            work,
        },
    )? {
        Found::Exhausted(w) => Ok(PlotOut::Blocked(
            w.into_iter()
                .map(|r| blocker("unit", vec![("reason", J::Str(r))]))
                .collect(),
        )),
        Found::Unsupported(r) => Ok(PlotOut::Blocked(vec![blocker(
            "unit",
            vec![("reason", J::Str(r))],
        )])),
        Found::Units(order) => {
            let mut rows = inp.now.clone();
            let mut units = Vec::new();
            let unit_count = order.len();
            for (n, unit) in order.into_iter().enumerate() {
                let before = rows_digest(&rows);
                let rows_before = rows.clone();
                for i in &unit {
                    let r = &graph.steps[*i].rule;
                    for id in r.left.keys().filter(|k| !r.interface.contains_key(*k)) {
                        rows.remove(id);
                    }
                    for (id, f) in r
                        .right
                        .iter()
                        .filter(|(k, _)| !r.interface.contains_key(*k))
                    {
                        rows.insert(id.clone(), f.clone());
                    }
                }
                units.push(Unit {
                    steps: unit.clone(),
                    before,
                    after: rows_digest(&rows),
                    gates: unit_gates(
                        &inp.gates,
                        &rows_before,
                        &rows,
                        &unit.iter().map(|i| &graph.steps[*i]).collect::<Vec<_>>(),
                        n + 1 == unit_count,
                    ),
                });
            }
            Ok(PlotOut::Ready(Box::new(Plan {
                graph,
                units,
                target: target.rows,
            })))
        }
    }
}

// ---------------------------------------------------------------------------
// verify_plan
// ---------------------------------------------------------------------------

/// The refusal name and detail for a supplied plan that is not the derived
/// one, or `None` when it is the canonical plan.
pub fn diagnose(
    derived: &Plan,
    supplied: &J,
    inp: &PlanIn,
    work: &mut Work,
) -> Result<Option<(&'static str, J)>, Stop> {
    diagnose_at(derived, supplied, inp, None, work)
}

pub(crate) fn diagnose_at(
    derived: &Plan,
    supplied: &J,
    inp: &PlanIn,
    base: Option<&Pin>,
    work: &mut Work,
) -> Result<Option<(&'static str, J)>, Stop> {
    let refuse = |why, detail| Ok(Some((why, detail)));
    // Steps: every supplied id must be the digest of its own body.
    let mut got: Vec<(Digest32, &J)> = Vec::new();
    for s in arr(supplied, "steps") {
        let (Some(J::Str(id)), Some(body)) = (s.get("id"), s.get("body")) else {
            return refuse("step_is_malformed", J::Null);
        };
        let Some(id) = unhex(id) else {
            return refuse("step_is_malformed", J::Null);
        };
        if doc_digest(STEP_FORMAT, body) != id {
            return refuse("step_id_is_not_its_body_digest", J::Str(hex(&id)));
        }
        got.push((id, s));
    }
    let want: Vec<Digest32> = derived.step_ids();
    let have: BTreeSet<Digest32> = got.iter().map(|(i, _)| *i).collect();
    let need: BTreeSet<Digest32> = want.iter().copied().collect();
    if have.len() != got.len() {
        return refuse("steps_extra", J::s("duplicate step"));
    }
    let list = |s: Vec<&Digest32>| J::Arr(s.into_iter().map(|d| J::Str(hex(d))).collect());
    let missing: Vec<&Digest32> = need.difference(&have).collect();
    if !missing.is_empty() {
        return refuse("steps_missing", list(missing));
    }
    let extra: Vec<&Digest32> = have.difference(&need).collect();
    if !extra.is_empty() {
        return refuse("steps_extra", list(extra));
    }
    if got.iter().map(|(i, _)| *i).collect::<Vec<_>>() != want {
        return refuse("steps_misordered", J::Null);
    }
    // Edges.
    let derived_edges = derived.edges_j();
    let (J::Arr(want_e), got_e) = (&derived_edges, arr(supplied, "edges")) else {
        unreachable!()
    };
    let key = |j: &J| canon(j);
    let wset: BTreeSet<Vec<u8>> = want_e.iter().map(key).collect();
    let gset: BTreeSet<Vec<u8>> = got_e.iter().map(key).collect();
    if wset.difference(&gset).next().is_some() {
        return refuse("edges_missing", J::Null);
    }
    if gset.difference(&wset).next().is_some() || gset.len() != got_e.len() {
        return refuse("edges_extra", J::Null);
    }
    if want_e.iter().map(key).collect::<Vec<_>>() != got_e.iter().map(key).collect::<Vec<_>>() {
        return refuse("edges_misordered", J::Null);
    }
    // Units: replay the supplied schedule independently.
    let index: BTreeMap<Digest32, usize> = want.iter().enumerate().map(|(i, d)| (*d, i)).collect();
    let mut prereq = vec![BTreeSet::new(); want.len()];
    for e in derived.graph.edges.iter().filter(|e| e.kind != 4) {
        prereq[index[&e.to]].insert(index[&e.from]);
    }
    let units = arr(supplied, "units");
    let mut done = BTreeSet::new();
    let mut rows = inp.now.clone();
    let mut sim = Sim {
        base,
        schema: inp.schema,
        gates: &inp.gates,
        decisions: crate::gate::decision::programs(inp.schema, &inp.gates, work)?,
        policy: inp.policy,
        target: &derived.target,
        work,
    };
    for (n, u) in units.iter().enumerate() {
        let mut chosen = Vec::new();
        for s in arr(u, "steps") {
            let Some(i) = (match s {
                J::Str(h) => unhex(h).and_then(|d| index.get(&d).copied()),
                _ => None,
            }) else {
                return refuse("unit_names_an_unknown_step", J::Int(n as i128));
            };
            if done.contains(&i) {
                return refuse("unit_repeats_a_step", J::Int(n as i128));
            }
            if !prereq[i].is_subset(&done) {
                return refuse("unit_order_violates_an_edge", J::Int(n as i128));
            }
            done.insert(i);
            chosen.push(i);
        }
        if chosen.is_empty() {
            return refuse("unit_is_empty", J::Int(n as i128));
        }
        let last = n + 1 == units.len();
        let steps: Vec<&Step> = chosen.iter().map(|i| &derived.graph.steps[*i]).collect();
        let before = rows_digest(&rows);
        if u.get("before").map(canon) != Some(canon(&J::Str(hex(&before)))) {
            return refuse("unit_digest_mismatch", J::Int(n as i128));
        }
        match sim.trial(&rows, &steps, n == 0, last)? {
            Trial::Reject(why) => {
                return refuse(
                    "unit_gate_or_application_fails",
                    J::obj(vec![("unit", J::Int(n as i128)), ("reason", J::Str(why))]),
                )
            }
            Trial::Undecided(_) => return Err(Stop::Limit("profile")),
            Trial::Accept(child) => rows = child,
        }
        if u.get("after").map(canon) != Some(canon(&J::Str(hex(&rows_digest(&rows))))) {
            return refuse("unit_digest_mismatch", J::Int(n as i128));
        }
    }
    if done.len() != want.len() {
        return refuse("plan_does_not_cover_the_diff", J::Null);
    }
    // A valid schedule that is not the winner is still refused.
    let derived_units = derived.units_j();
    if canon(&derived_units) != canon(&J::Arr(units.to_vec())) {
        return refuse("not_the_canonical_schedule", J::Null);
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// The chase destination and the origin chase (independent derivations)
// ---------------------------------------------------------------------------

/// The destination the migration chase runs over (F3): the current rows with
/// the goal's own required replacements applied. Rows of the frame that a
/// retirement names, rewired victims and released sources are gone, the exact
/// successors stand and revisions hold. The actual current rows stay the
/// diff's starting point; only the chase sees this repaired view.
pub fn chase_dest(
    goal: &J,
    schema: &GSchema,
    sources: &[(u64, GRows)],
    frame: &GRows,
    now: &GRows,
    work: &mut Work,
) -> Result<GRows, Stop> {
    let spec = decode_spec(goal)?;
    let obs = obligations(&spec, schema, sources, work)?;
    let mut rows = now.clone();
    for (id, fields) in frame {
        if retires(&spec, schema, id, fields) {
            rows.remove(id);
        }
    }
    for (victim, _) in &spec.rewires {
        rows.remove(victim);
    }
    for ob in &obs {
        if now.get(&ob.source) == Some(&ob.source_fields) {
            rows.remove(&ob.source);
        }
        rows.entry(ob.successor.clone())
            .or_insert_with(|| ob.successor_fields.clone());
    }
    for (row, set) in &spec.revise {
        if let Some(fields) = rows.get_mut(row) {
            fields.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    Ok(rows)
}

fn const_of(sort: crate::model::Sort, text: &str) -> crate::model::Const {
    crate::model::Const {
        sort,
        text: text.to_owned(),
    }
}

pub(crate) fn const_atom(schema: &GSchema, id: &Id, fields: &Fields) -> crate::model::Atom {
    use crate::model::{Atom, Sort, Term};
    Atom {
        relation: id.0.clone(),
        key: Term::Const(const_of(Sort::Key(id.0.clone()), &id.1)),
        fields: fields
            .iter()
            .map(|(f, v)| {
                (
                    f.clone(),
                    Term::Const(const_of(schema.field_sort(&id.0, f), v)),
                )
            })
            .collect(),
    }
}

pub(crate) fn one_row(label: &str, atom: crate::model::Atom) -> crate::model::Pattern {
    crate::model::Pattern {
        vars: Default::default(),
        rows: BTreeMap::from([(label.to_owned(), atom)]),
        tests: Vec::new(),
    }
}

fn digest_ref(format: &str, body: &J) -> J {
    J::obj(vec![
        ("format", J::s(format)),
        ("digest", J::Str(hex(&doc_digest(format, body)))),
    ])
}

pub const RO_SPEC: &str = "brix.world.read-only-constraints@2";
pub const RO_LOG: &str = "brix.world.read-only-log@2";
pub const RO_GOAL: &str = "brix.world.read-only-goal@2";

/// The saturated origin chase (`Plan.chase`): the source-to-successor TGDs of
/// every obligation first enrolled at the origin pin, chased over the origin
/// pin's rows. `Ok(Err(why))` is a chase that does not saturate cleanly.
pub fn origin_chase(
    goal: &J,
    schema: &GSchema,
    sources: &[(u64, GRows)],
    ids: &J,
    work: &mut Work,
) -> Result<Result<(J, J), String>, Stop> {
    let origin = goal
        .get("origin")
        .ok_or_else(|| Stop::Invalid("goal.origin: missing".into()))?;
    pin_chase(goal, schema, sources, ids, origin, work)
}

/// The same chase for any enrolled pin `chase_pin`: only that pin's source
/// obligations, over that pin's rows (F3 source-obligation log events).
pub fn pin_chase(
    goal: &J,
    schema: &GSchema,
    sources: &[(u64, GRows)],
    ids: &J,
    chase_pin: &J,
    work: &mut Work,
) -> Result<Result<(J, J), String>, Stop> {
    use crate::chase::{chase_metered, Halt, Rule, Run};
    use crate::matcher::Inst;
    use crate::model::{enc_match, enc_pattern, enc_symrow, RowKey, SymRow, Value};
    let spec = decode_spec(goal)?;
    let origin_pin = chase_pin;
    let origin_seq = dec_pin(origin_pin, "$.chase.pin")
        .map_err(|e| Stop::Invalid(e.reason))?
        .revision_seq;
    let Some((_, origin_rows)) = sources.iter().find(|(seq, _)| *seq == origin_seq) else {
        return invalid("the origin pin's rows are not supplied");
    };
    let obs = obligations_at(&spec, schema, sources, work)?;
    let mut target = Vec::new();
    let mut rules = Vec::new();
    for (seq, ob) in obs.iter().filter(|(seq, _)| *seq == origin_seq) {
        let _ = seq;
        let body = one_row("source", const_atom(schema, &ob.source, &ob.source_fields));
        let head = one_row(
            "successor",
            const_atom(schema, &ob.successor, &ob.successor_fields),
        );
        target.push(J::obj(vec![
            ("body", crate::model::enc_pattern(&body)),
            ("head", enc_pattern(&head)),
            ("exists", J::Obj(vec![])),
        ]));
        rules.push(Rule::new(body, head, Default::default()));
    }
    let spec_j = J::obj(vec![
        ("target", J::Arr(target)),
        ("denials", J::Arr(vec![])),
        ("equalities", J::Arr(vec![])),
    ]);
    let ids_ok = matches!(ids, J::Obj(p) if p.len() == 4)
        && ["schema", "policy", "program", "profile"]
            .iter()
            .all(|k| matches!(ids.get(k), Some(J::Str(h)) if unhex(h).is_some()));
    if !ids_ok {
        return invalid("plan_inputs.ids: expected schema, policy, program and profile digests");
    }
    let goal_body = J::obj(vec![
        ("pin", origin_pin.clone()),
        ("ids", ids.clone()),
        ("spec", digest_ref(RO_SPEC, &spec_j)),
    ]);
    let mut events: Vec<J> = origin_rows
        .keys()
        .map(|id| {
            J::obj(vec![
                ("kind", J::s("keep")),
                ("pin", origin_pin.clone()),
                ("row", id_j(id)),
            ])
        })
        .collect();
    let key_value =
        |rel: &str, key: &str| Value::Const(const_of(crate::model::Sort::Key(rel.to_owned()), key));
    let inst = Inst {
        rows: origin_rows
            .iter()
            .map(|(id, f)| SymRow {
                id: RowKey {
                    relation: id.0.clone(),
                    key: key_value(&id.0, &id.1),
                },
                fields: f
                    .iter()
                    .map(|(name, v)| {
                        (
                            name.clone(),
                            Value::Const(const_of(schema.field_sort(&id.0, name), v)),
                        )
                    })
                    .collect(),
            })
            .collect(),
    };
    match chase_metered(&inst, &rules, usize::MAX, work) {
        Ok(Run::Saturated(t)) => {
            for e in &t.events {
                events.push(J::obj(vec![
                    ("kind", J::s("fire")),
                    ("rule", J::Str(hex(&e.rule))),
                    ("witness", enc_match(&e.trigger)),
                    ("produced", J::Arr(e.rows.iter().map(enc_symrow).collect())),
                    ("births", J::Arr(vec![])),
                ]));
            }
        }
        Ok(Run::Unfinished { .. }) => return invalid("origin chase did not saturate"),
        Err(Halt::Work) => return Err(Stop::Limit("work")),
        Err(Halt::Invalid(e)) => return Err(Stop::Invalid(e.reason)),
        Err(Halt::Clash(_)) => return Ok(Err("origin chase is not saturated".into())),
    }
    let log = J::obj(vec![
        ("goal", digest_ref(RO_GOAL, &goal_body)),
        ("events", J::Arr(events)),
    ]);
    Ok(Ok((spec_j, log)))
}

/// Every identity-bearing field of a supplied plan that the structural
/// comparison (`diagnose`) does not reach: the origin chase with its header,
/// the dependency list, the migration record and the field set itself.
/// `Some((refusal, detail))` is a plan that is not the derived one, including
/// a plan whose required inputs cannot be checked (never accepted). The caller
/// has already resolved the retained adoption documents, which need the
/// world's history.
pub(crate) fn identity_refusal(
    supplied: &J,
    inp: &PlanIn,
    ids: Option<&J>,
    work: &mut Work,
) -> Result<Option<(&'static str, J)>, Stop> {
    const FIELDS: [&str; 12] = [
        "goal",
        "current",
        "bindings",
        "adoptions",
        "steps",
        "edges",
        "units",
        "chase",
        "enrolled_chases",
        "deps",
        "migration",
        "spec",
    ];
    let J::Obj(pairs) = supplied else {
        return Ok(Some(("plan_is_not_an_object", J::Null)));
    };
    if let Some((k, _)) = pairs.iter().find(|(k, _)| !FIELDS.contains(&k.as_str())) {
        return Ok(Some(("plan_has_an_unchecked_field", J::s(k))));
    }
    for k in [
        "goal",
        "current",
        "bindings",
        "adoptions",
        "steps",
        "edges",
        "units",
        "chase",
        "deps",
    ] {
        if supplied.get(k).is_none() {
            return Ok(Some(("plan_is_missing_a_field", J::s(k))));
        }
    }
    let Some(ids) = ids else {
        return Ok(Some((
            "origin_chase_cannot_be_checked",
            J::s("plan_inputs.ids (the world identities) were not supplied"),
        )));
    };
    let (spec_j, log_j) = match origin_chase(inp.goal, inp.schema, &inp.sources, ids, work)? {
        Ok(x) => x,
        Err(why) => return Ok(Some(("origin_chase_is_not_saturated", J::s(&why)))),
    };
    let chase = J::obj(vec![("spec", spec_j.clone()), ("log", log_j.clone())]);
    if supplied.get("chase").map(canon) != Some(canon(&chase)) {
        return Ok(Some(("origin_chase_differs", J::Null)));
    }
    let mut deps = vec![digest_ref(RO_SPEC, &spec_j), digest_ref(RO_LOG, &log_j)];
    let migration = supplied.get("migration");
    if let Some(m) = migration {
        let J::Obj(m_pairs) = m else {
            return Ok(Some(("migration_record_is_malformed", J::Null)));
        };
        if m_pairs.len() != 2 {
            return Ok(Some(("migration_record_has_an_unchecked_field", J::Null)));
        }
        let (Some(log), Some(J::Arr(_))) = (m.get("log"), m.get("adoption_docs")) else {
            return Ok(Some(("migration_record_is_malformed", J::Null)));
        };
        deps.push(digest_ref("brix.world.chase-log@1", log));
    }
    // Every further enrolled pin with source obligations carries its own
    // chase; the supplied set must be exactly the derived one.
    let spec_g = decode_spec(inp.goal)?;
    let origin_seq = dec_pin(
        inp.goal
            .get("origin")
            .ok_or_else(|| Stop::Invalid("goal.origin: missing".into()))?,
        "$.goal.origin",
    )
    .map_err(|e| Stop::Invalid(e.reason))?
    .revision_seq;
    let mut want_seqs: Vec<u64> = obligations_at(&spec_g, inp.schema, &inp.sources, work)?
        .into_iter()
        .map(|(s, _)| s)
        .filter(|s| *s != origin_seq)
        .collect();
    want_seqs.sort_unstable();
    want_seqs.dedup();
    let supplied_enrolled: &[J] = match supplied.get("enrolled_chases") {
        Some(J::Arr(a)) => a,
        None => &[],
        Some(_) => return Ok(Some(("enrolled_chases_malformed", J::Null))),
    };
    let mut got_seqs = Vec::new();
    for e in supplied_enrolled {
        let Some(pin) = e.get("pin") else {
            return Ok(Some(("enrolled_chases_malformed", J::Null)));
        };
        let seq = dec_pin(pin, "$.enrolled_chases.pin")
            .map_err(|er| Stop::Invalid(er.reason))?
            .revision_seq;
        if !arr(inp.goal, "enrolled")
            .iter()
            .any(|p| canon(p) == canon(pin))
        {
            return Ok(Some((
                "enrolled_chase_pin_differs",
                J::Int(i128::from(seq)),
            )));
        }
        got_seqs.push(seq);
        let (s_j, l_j) = match pin_chase(inp.goal, inp.schema, &inp.sources, ids, pin, work)? {
            Ok(x) => x,
            Err(why) => return Ok(Some(("enrolled_chase_is_not_saturated", J::s(&why)))),
        };
        let want = J::obj(vec![("spec", s_j.clone()), ("log", l_j.clone())]);
        if e.get("chase").map(canon) != Some(canon(&want)) {
            return Ok(Some(("enrolled_chase_differs", J::Int(i128::from(seq)))));
        }
        deps.push(digest_ref(RO_LOG, &l_j));
    }
    if got_seqs != want_seqs {
        return Ok(Some(("enrolled_chases_differ", J::Null)));
    }
    if supplied.get("deps").map(canon) != Some(canon(&J::Arr(deps))) {
        return Ok(Some(("dependencies_differ", J::Null)));
    }
    Ok(None)
}

#[cfg(test)]
mod policy_site_tests {
    use super::*;

    fn step(id: Id, add: bool) -> Step {
        let row = BTreeMap::from([(id.clone(), BTreeMap::new())]);
        Step {
            id: [0; 32],
            kind: if add { Kind::Add } else { Kind::Delete },
            origins: BTreeSet::new(),
            owner: Owner::Row(id),
            rule: Rule {
                left: if add { GRows::new() } else { row.clone() },
                interface: GRows::new(),
                right: if add { row } else { GRows::new() },
            },
            members: Vec::new(),
            context: BTreeSet::new(),
            reads_new: false,
        }
    }

    #[test]
    fn guarded_update_preserves_unchanged_fields_and_reference_context() {
        let item = ("item".into(), "one".into());
        let owner = ("group".into(), "g".into());
        let mut update = step(item.clone(), true);
        update.kind = Kind::Update;
        let shared = Fields::from([("owner".into(), "g".into()), ("flag".into(), "true".into())]);
        let context = GRows::from([(owner, Fields::from([("name".into(), "Group".into())]))]);
        let with_value = |v: &str| {
            let mut fields = shared.clone();
            fields.insert("value".into(), v.into());
            let mut rows = context.clone();
            rows.insert(item.clone(), fields);
            rows
        };
        update.rule = Rule {
            left: with_value("1"),
            right: with_value("2"),
            interface: context.clone(),
        };
        let rule = publication_rule(&update, &mut Work::unbounded()).unwrap();
        assert_eq!(rule.interface.len(), 2);
        assert_eq!(rule.interface[0], rule.left[0]);
        assert_eq!(rule.interface[1].fields, shared);
        assert_eq!(rule.left[1].fields["value"], "1");
        assert_eq!(rule.right[1].fields["value"], "2");
        assert!(matches!(
            publication_rule(&update, &mut Work::new(1)),
            Err(Stop::Limit("work"))
        ));
    }

    #[test]
    fn intermediate_gate_obligation_survives_empty_net() {
        let id = ("item".to_owned(), "one".to_owned());
        let add = step(id.clone(), true);
        let remove = step(id, false);
        let gates = vec![Gate {
            name: "review".into(),
            authorization: false,
            on: On::Row("item".into(), Change::Add),
            formula: J::kind("false", vec![]),
        }];
        let empty = GRows::new();
        let obligations = unit_gates(&gates, &empty, &empty, &[&add, &remove], false);
        assert_eq!(obligations.len(), 1);
        assert_eq!(obligations[0].get("name"), Some(&J::s("review")));
    }
    #[test]
    fn every_unit_gate_is_checked() {
        let schema = GSchema::decode(&J::obj(vec![("relations", J::Obj(vec![]))])).unwrap();
        let gate = Gate {
            name: "invariant".into(),
            authorization: false,
            on: On::EveryUnit,
            formula: J::kind("false", vec![]),
        };
        let empty = GRows::new();
        let mut work = Work::new(100);
        let mut sim = Sim {
            base: None,
            decisions: BTreeMap::new(),
            schema: &schema,
            gates: &[gate],
            policy: None,
            target: &empty,
            work: &mut work,
        };
        assert!(matches!(
            sim.trial(&empty, &[], true, false).unwrap(),
            Trial::Reject(_)
        ));
    }
    #[test]
    fn intermediate_row_gate_is_checked_even_if_net_is_empty() {
        let schema = GSchema::decode(&J::obj(vec![("relations", J::Obj(vec![]))])).unwrap();
        let id = ("item".to_owned(), "one".to_owned());
        let add = step(id.clone(), true);
        let remove = step(id, false);
        let gate = Gate {
            name: "review".into(),
            authorization: false,
            on: On::Row("item".into(), Change::Add),
            formula: J::kind("false", vec![]),
        };
        let empty = GRows::new();
        let mut work = Work::new(100);
        let mut sim = Sim {
            base: None,
            decisions: BTreeMap::new(),
            schema: &schema,
            gates: &[gate],
            policy: None,
            target: &empty,
            work: &mut work,
        };
        assert!(matches!(
            sim.trial(&empty, &[&add, &remove], true, false).unwrap(),
            Trial::Reject(_)
        ));
    }
    #[test]
    fn altered_unit_gate_obligations_are_refused() {
        let schema = GSchema::decode(&J::obj(vec![("relations", J::Obj(vec![]))])).unwrap();
        let mut add = step(("item".into(), "one".into()), true);
        add.id = doc_digest(STEP_FORMAT, &body_j(&add));
        let before = GRows::new();
        let after = add.rule.right.clone();
        let gate = Gate {
            name: "review".into(),
            authorization: false,
            on: On::Row("item".into(), Change::Add),
            formula: J::kind("true", vec![]),
        };
        let obligations = unit_gates(std::slice::from_ref(&gate), &before, &after, &[&add], true);
        let plan = Plan {
            graph: Graph {
                steps: vec![add],
                edges: vec![],
            },
            units: vec![Unit {
                steps: vec![0],
                before: rows_digest(&before),
                after: rows_digest(&after),
                gates: obligations,
            }],
            target: after,
        };
        let mut units = plan.units_j();
        if let J::Arr(ref mut list) = units {
            if let J::Obj(ref mut fields) = list[0] {
                fields.iter_mut().find(|(k, _)| k == "gates").unwrap().1 = J::Arr(vec![]);
            }
        }
        let supplied = J::obj(vec![
            ("steps", plan.steps_j()),
            ("edges", plan.edges_j()),
            ("units", units),
        ]);
        let goal = J::Null;
        let inp = PlanIn {
            schema: &schema,
            goal: &goal,
            sources: vec![],
            frame: before.clone(),
            now: before,
            gates: vec![gate],
            policy: None,
            final_check: None,
            mig: None,
        };
        let mut work = Work::new(1000);
        assert!(matches!(
            diagnose(&plan, &supplied, &inp, &mut work).unwrap(),
            Some(("not_the_canonical_schedule", _))
        ));
    }
    #[test]
    fn the_largest_plan_is_verified_whole() {
        let schema = GSchema::decode(&J::obj(vec![("relations", J::Obj(vec![]))])).unwrap();
        let mut steps: Vec<Step> = (0..MAX_STEPS)
            .map(|i| {
                let mut add = step(("item".into(), format!("n{i}")), true);
                add.id = doc_digest(STEP_FORMAT, &body_j(&add));
                add
            })
            .collect();
        steps.sort_by_key(|s| s.id);
        let after: GRows = steps.iter().flat_map(|s| s.rule.right.clone()).collect();
        let unit = Unit {
            steps: (0..MAX_STEPS).collect(),
            before: rows_digest(&GRows::new()),
            after: rows_digest(&after),
            gates: vec![],
        };
        let plan = Plan {
            graph: Graph {
                steps,
                edges: vec![],
            },
            units: vec![unit],
            target: after,
        };
        let supplied = |units: J| {
            J::obj(vec![
                ("steps", plan.steps_j()),
                ("edges", plan.edges_j()),
                ("units", units),
            ])
        };
        let goal = J::Null;
        let inp = PlanIn {
            schema: &schema,
            goal: &goal,
            sources: vec![],
            frame: GRows::new(),
            now: GRows::new(),
            gates: vec![],
            policy: None,
            final_check: None,
            mig: None,
        };
        let judge = |units: J| {
            diagnose(&plan, &supplied(units), &inp, &mut Work::unbounded())
                .unwrap()
                .map(|(why, _)| why)
        };
        assert_eq!(judge(plan.units_j()), None);
        // Leaving out or repeating any one step is noticed, whatever its place.
        for place in [0, 31, 32, 63] {
            for repeat in [false, true] {
                let mut units = plan.units_j();
                let J::Arr(list) = &mut units else { panic!() };
                let J::Obj(fields) = &mut list[0] else {
                    panic!()
                };
                let J::Arr(ids) = &mut fields.iter_mut().find(|(k, _)| k == "steps").unwrap().1
                else {
                    panic!()
                };
                if repeat {
                    ids[(place + 1) % 64] = ids[place].clone();
                    assert_eq!(judge(units), Some("unit_repeats_a_step"));
                } else {
                    ids.remove(place);
                    assert_eq!(judge(units), Some("unit_gate_or_application_fails"));
                }
            }
        }
    }
    #[test]
    fn admitted_denied_action_blocks_scheduling() {
        use crate::policy::{
            ActionPolicy, Admitted, Catalogue, Change as PC, Grant, Policy, Relation, Schema2,
            Trigger,
        };
        let format = "brix.world.replay-profile@1";
        let body = J::obj(vec![
            ("relations", J::Int(64)),
            ("fields", J::Int(32)),
            ("path", J::Int(16)),
            ("rows", J::Int(10_000)),
            ("scan_bytes", J::Int(8_388_608)),
            ("record_bytes", J::Int(1_048_576)),
            ("document_bytes", J::Int(8_388_608)),
            ("json_depth", J::Int(64)),
            ("json_nodes", J::Int(262_144)),
            ("json_fan_out", J::Int(65_536)),
            ("pattern_rows", J::Int(32)),
            ("pattern_vars", J::Int(128)),
            ("tests", J::Int(64)),
            ("path_classes", J::Int(4096)),
        ]);
        let actions = [PC::Add, PC::Remove, PC::Update]
            .into_iter()
            .map(|change| ActionPolicy {
                on: Trigger {
                    relation: "item".into(),
                    change,
                },
                grant: Grant::Deny,
                authorization: vec![],
                integrity: vec![],
                successors: vec![],
                selection_guard: None,
            })
            .collect();
        let schema2 = Schema2 {
            catalogue: Catalogue {
                relations: BTreeMap::from([(
                    "item".into(),
                    Relation {
                        key_field: "id".into(),
                        attributes: BTreeMap::new(),
                        arrows: BTreeMap::new(),
                    },
                )]),
                equations: vec![],
            },
            policy: Policy {
                actions,
                immutable_fields: vec![],
                gates: BTreeMap::new(),
                denials: vec![],
            },
            profile: crate::model::Ref {
                format: format.into(),
                digest: doc_digest(format, &body),
            },
        };
        let schema = GSchema::decode(
            crate::policy::enc_schema(&schema2)
                .get("catalogue")
                .unwrap(),
        )
        .unwrap();
        let admitted = Admitted::new(schema2, |_| None).unwrap();
        let add = step(("item".into(), "one".into()), true);
        let parent = GRows::new();
        let target = add.rule.right.clone();
        let mut work = Work::new(100);
        let mut sim = Sim {
            base: None,
            decisions: BTreeMap::new(),
            schema: &schema,
            gates: &[],
            policy: Some(&admitted),
            target: &target,
            work: &mut work,
        };
        assert!(matches!(
            sim.trial(&parent, &[&add], true, true).unwrap(),
            Trial::Reject(_)
        ));
    }
}

/// The search against the definition it must implement.
#[cfg(test)]
mod search_tests {
    use super::*;

    const STEPS: usize = 5;

    fn rel(i: usize) -> String {
        format!("r{i}")
    }

    fn row(i: usize) -> (Id, Fields) {
        ((rel(i), "k".into()), Fields::new())
    }

    /// A repeatable value below `bound`.
    fn draw(state: &mut u64, bound: u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (*state >> 33) % bound
    }

    /// Holds exactly while relation `i` has its row (or lacks it).
    fn holds(i: usize, present: bool) -> J {
        let (quantifier, op) = if present {
            ("exists", "eq")
        } else {
            ("for_all", "ne")
        };
        let id = J::kind("bound", vec![("name", J::s("x"))]);
        let field = J::kind(
            "field",
            vec![
                ("var", id),
                ("arrows", J::Arr(vec![])),
                ("field", J::s("id")),
            ],
        );
        let key = J::kind(
            "lit",
            vec![("value", J::kind("str", vec![("value", J::s("k"))]))],
        );
        J::kind(
            quantifier,
            vec![
                ("var", J::s("x")),
                ("scope", J::kind("all", vec![("relation", J::s(&rel(i)))])),
                (
                    "body",
                    J::kind("cmp", vec![("op", J::s(op)), ("lhs", field), ("rhs", key)]),
                ),
            ],
        )
    }

    /// Reads a row that never exists, so it is neither true nor false.
    fn unreadable() -> J {
        let row = J::obj(vec![("relation", J::s(&rel(0))), ("key", J::s("never"))]);
        let field = J::kind("fixed", vec![("row", row), ("field", J::s("id"))]);
        let sides = [("op", J::s("eq")), ("lhs", field.clone()), ("rhs", field)];
        J::kind("cmp", sides.to_vec())
    }

    struct Case {
        schema: GSchema,
        graph: Graph,
        now: GRows,
        target: GRows,
        gates: Vec<Gate>,
    }

    /// One step per relation, each adding or deleting its row, under a few
    /// gates over which rows exist.
    fn case(seed: u64) -> Case {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let relation = || {
            J::obj(vec![
                ("key_field", J::s("id")),
                ("attributes", J::Obj(vec![])),
                ("arrows", J::Obj(vec![])),
            ])
        };
        let relations = (0..STEPS).map(|i| (rel(i), relation())).collect();
        let schema = GSchema::decode(&J::obj(vec![("relations", J::Obj(relations))])).unwrap();
        let (mut now, mut target, mut steps) = (GRows::new(), GRows::new(), Vec::new());
        for i in 0..STEPS {
            let add = draw(&mut state, 2) == 0;
            let one = GRows::from([row(i)]);
            if add { &mut target } else { &mut now }.extend(one.clone());
            let (left, right) = if add {
                (GRows::new(), one)
            } else {
                (one, GRows::new())
            };
            steps.push(Step {
                id: [i as u8; 32],
                kind: if add { Kind::Add } else { Kind::Delete },
                origins: BTreeSet::new(),
                owner: Owner::Row(row(i).0),
                rule: Rule {
                    left,
                    interface: GRows::new(),
                    right,
                },
                members: Vec::new(),
                context: BTreeSet::new(),
                reads_new: false,
            });
        }
        let gates = (0..1 + draw(&mut state, 5))
            .map(|n| {
                let at = draw(&mut state, STEPS as u64) as usize;
                let kind = draw(&mut state, 5);
                let change = if steps[at].kind == Kind::Add {
                    Change::Add
                } else {
                    Change::Remove
                };
                let unread = draw(&mut state, 8) == 0;
                let mut atom = || {
                    holds(
                        draw(&mut state, STEPS as u64) as usize,
                        draw(&mut state, 2) == 0,
                    )
                };
                let formula = if unread {
                    unreadable()
                } else if kind < 3 {
                    atom()
                } else {
                    J::kind("or", vec![("a", atom()), ("b", atom())])
                };
                Gate {
                    name: format!("g{n}"),
                    authorization: kind < 2,
                    on: match kind {
                        0..=3 => On::Row(rel(at), change),
                        _ => On::EveryUnit,
                    },
                    formula,
                }
            })
            .collect();
        let graph = Graph {
            steps,
            edges: Vec::new(),
        };
        Case {
            schema,
            graph,
            now,
            target,
            gates,
        }
    }

    impl Case {
        fn sim<'a>(&'a self, work: &'a mut Work) -> Sim<'a> {
            Sim {
                base: None,
                schema: &self.schema,
                gates: &self.gates,
                decisions: BTreeMap::new(),
                policy: None,
                target: &self.target,
                work,
            }
        }

        /// The first ordered partition with no refused unit, each unit judged
        /// only as a whole, and whether every gate on it was decided.
        fn enumerate(
            &self,
            rows: &GRows,
            done: u64,
            left: usize,
            unit: &mut Vec<usize>,
        ) -> Option<(Vec<Vec<usize>>, bool)> {
            let after = unit.iter().fold(done, |m, i| m | 1 << i);
            if !unit.is_empty() && (left == 1) == (after == (1 << STEPS) - 1) {
                let steps: Vec<&Step> = unit.iter().map(|i| &self.graph.steps[*i]).collect();
                let mut work = Work::unbounded();
                let trial = self
                    .sim(&mut work)
                    .trial(rows, &steps, done == 0, left == 1);
                let next = match trial.unwrap() {
                    Trial::Accept(next) => Some((next, true)),
                    Trial::Undecided(next) => Some((next, false)),
                    Trial::Reject(_) => None,
                };
                if let Some((next, decided)) = next {
                    if left == 1 {
                        return Some((vec![unit.clone()], decided));
                    }
                    if let Some((mut rest, all)) =
                        self.enumerate(&next, after, left - 1, &mut Vec::new())
                    {
                        rest.insert(0, unit.clone());
                        return Some((rest, all && decided));
                    }
                }
            }
            for i in (0..STEPS).filter(|i| after & (1 << i) == 0) {
                unit.push(i);
                let found = self.enumerate(rows, done, left, unit);
                unit.pop();
                if found.is_some() {
                    return found;
                }
            }
            None
        }
    }

    #[test]
    fn judging_steps_early_never_changes_the_schedule() {
        let (mut found, mut blocked, mut several, mut open, mut past) = (0, 0, 0, 0, 0);
        for seed in 0..800 {
            let case = case(seed);
            let expected =
                (1..=STEPS).find_map(|k| case.enumerate(&case.now, 0, k, &mut Vec::new()));
            for gate in &case.gates {
                // A malformed formula would refuse everything and compare nothing.
                let subject = Some(row(0).0).filter(|id| case.now.contains_key(id));
                let judged = evaluate(
                    &case.schema,
                    &case.now,
                    subject,
                    &gate.formula,
                    &mut Work::unbounded(),
                    u64::MAX,
                    64,
                );
                match judged {
                    GateOutcome::Judged { .. } => {}
                    GateOutcome::Unresolved(_) => {
                        assert_eq!(canon(&gate.formula), canon(&unreadable()), "seed {seed}")
                    }
                    GateOutcome::Stopped(limit) => panic!("seed {seed}: {limit}"),
                }
            }
            let mut work = Work::unbounded();
            let unread = |g: &Gate| canon(&g.formula) == canon(&unreadable());
            let unread = u32::from(case.gates.iter().any(unread));
            match (
                schedule(&case.graph, &case.now, case.sim(&mut work)),
                expected,
            ) {
                (Ok(Found::Units(got)), Some((want, true))) => {
                    assert_eq!(got, want, "seed {seed}");
                    found += 1;
                    several += u32::from(got.len() > 1);
                    past += unread;
                }
                (Ok(Found::Exhausted(why)), None) => {
                    assert!(!why.is_empty(), "seed {seed}: a block must say why");
                    blocked += 1;
                    past += unread;
                }
                (Err(Stop::Limit("profile")), Some((_, false))) => open += 1,
                (_, want) => panic!("seed {seed}: expected {want:?}"),
            }
        }
        // The comparison means little unless it covers every kind of answer.
        assert!(
            found > 80 && blocked > 80 && several > 40 && open > 80 && past > 20,
            "{found} {blocked} {several} {open} {past}"
        );
    }
}
