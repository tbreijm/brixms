//! Plot: from a verified ground target to canonical steps, structural edges and
//! the winning ordered units (F3 "Plot and finish", AR-4/AR-5, V-4/V-17).
//!
//! The pure half (heights, diff, closure, step identity, edges, schedule search)
//! takes the ground target as data. The goal half derives that target for the
//! reference-rewire spec (`Goal`/`MigrationSpec`). The only world access is the
//! [`Simulator`] a caller supplies for unit trials.

use super::super::transition_contract::{
    doc_digest, InputError, Limit, Meter, Pin, Ref, WireDoc, D,
};
use super::super::transition_contract::{Row, Rule2};
pub use super::super::transition_preview::proof_publication::v2::Reach;
use super::super::transition_preview::proof_publication::v2::StepDto;
use super::super::transition_preview::{RowId, Rows, Rule, Schema};
use brix_canon::{CanonWriter, Domain};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const STEP_FORMAT: &str = "brix.world.plan-step@1";

/// Largest step count the schedule search accepts, which is also the most steps
/// one unit may hold. A semantic profile constant: a bigger diff yields a named
/// residual, never a guess.
pub const MAX_SEARCH_STEPS: usize = 64;
/// Up to this many steps the search always runs to its answer (or the meter's).
pub const EXHAUSTIVE_STEPS: usize = 10;
/// A larger diff that needs more simulated units than this stops unfinished.
pub const MAX_LARGE_TRIALS: u64 = 5_000;

// ---------------------------------------------------------------------------
// Wire: steps and edges
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Add,
    Update,
    Delete,
}

impl StepKind {
    pub fn rank(self) -> u8 {
        match self {
            Self::Add => 0,
            Self::Update => 1,
            Self::Delete => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum StepOwner {
    Event(u64),
    Row(RowId),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepBody {
    pub kind: StepKind,
    #[serde(with = "super::super::transition_contract::wire_set_json")]
    pub origins: BTreeSet<u64>,
    pub owner: StepOwner,
    pub rule: Rule,
}

impl WireDoc for StepBody {
    const FORMAT: &'static str = STEP_FORMAT;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(with = "super::super::transition_contract::digest_hex")]
    pub id: D,
    pub body: StepBody,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    Arrow,
    DeleteOrder,
    KeyReuse,
    GateBarrier,
    Because,
}

impl EdgeKind {
    /// A `requires` edge is one of the first four kinds; `Because` never schedules.
    pub fn requires(self) -> bool {
        !matches!(self, Self::Because)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepEdge {
    #[serde(with = "super::super::transition_contract::digest_hex")]
    pub from: D,
    #[serde(with = "super::super::transition_contract::digest_hex")]
    pub to: D,
    pub kind: EdgeKind,
}

// ---------------------------------------------------------------------------
// Pure diff
// ---------------------------------------------------------------------------

/// The verified ground target `T*` plus, per row, the canonical log events
/// that produce or support it (empty for a plain retained row).
#[derive(Clone, Debug, Default)]
pub struct GroundTarget {
    pub rows: Rows,
    pub producers: BTreeMap<RowId, BTreeSet<u64>>,
}

#[derive(Clone, Debug)]
pub struct StepGraph {
    pub steps: Vec<Step>,
    pub edges: Vec<StepEdge>,
}

#[derive(Debug)]
pub enum PlotError {
    Input(InputError),
    CyclicCatalogue,
    Invalid(String),
}

impl From<InputError> for PlotError {
    fn from(e: InputError) -> Self {
        Self::Input(e)
    }
}

impl std::fmt::Display for PlotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(e) => e.fmt(f),
            Self::CyclicCatalogue => f.write_str("catalogue arrows are cyclic"),
            Self::Invalid(r) => f.write_str(r),
        }
    }
}

impl std::error::Error for PlotError {}

/// h(R) = 0 with no outgoing arrows, else 1 + max h(target). Cyclic
/// catalogues are rejected before ranking.
pub fn heights(schema: &Schema) -> Result<BTreeMap<String, u32>, PlotError> {
    fn go(
        schema: &Schema,
        relation: &str,
        done: &mut BTreeMap<String, u32>,
        open: &mut BTreeSet<String>,
    ) -> Result<u32, PlotError> {
        if let Some(h) = done.get(relation) {
            return Ok(*h);
        }
        if !open.insert(relation.to_owned()) {
            return Err(PlotError::CyclicCatalogue);
        }
        let rel = schema
            .relations
            .get(relation)
            .ok_or_else(|| PlotError::Invalid(format!("unknown relation {relation}")))?;
        let mut h = 0;
        for target in rel.arrows.values() {
            h = h.max(1 + go(schema, target, done, open)?);
        }
        open.remove(relation);
        done.insert(relation.to_owned(), h);
        Ok(h)
    }
    let mut done = BTreeMap::new();
    for name in schema.relations.keys() {
        go(schema, name, &mut done, &mut BTreeSet::new())?;
    }
    Ok(done)
}

fn arrow_targets(schema: &Schema, id: &RowId, fields: &BTreeMap<String, String>) -> Vec<RowId> {
    schema
        .relations
        .get(&id.relation)
        .map(|rel| {
            rel.arrows
                .iter()
                .filter_map(|(arrow, target)| {
                    fields.get(arrow).map(|key| RowId {
                        relation: target.clone(),
                        key: key.clone(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn arrow_signature(
    schema: &Schema,
    id: &RowId,
    fields: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    schema
        .relations
        .get(&id.relation)
        .map(|rel| {
            rel.arrows
                .keys()
                .filter_map(|a| fields.get(a).map(|v| (a.clone(), v.clone())))
                .collect()
        })
        .unwrap_or_default()
}

/// Transitive arrow targets of `seeds` that are not in `exclude`, at `rows`.
fn closure(
    schema: &Schema,
    rows: &Rows,
    seeds: &[RowId],
    exclude: &BTreeSet<RowId>,
    meter: &mut Meter,
) -> Result<Result<Rows, RowId>, Limit> {
    let mut queue: BTreeSet<RowId> = BTreeSet::new();
    for seed in seeds {
        if let Some(fields) = rows.get(seed) {
            queue.extend(arrow_targets(schema, seed, fields));
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Rows::new();
    while let Some(id) = queue.pop_first() {
        meter.charge(Limit::Work, 1)?;
        if exclude.contains(&id) || !seen.insert(id.clone()) {
            continue;
        }
        let Some(fields) = rows.get(&id) else {
            return Ok(Err(id));
        };
        queue.extend(arrow_targets(schema, &id, fields));
        out.insert(id, fields.clone());
    }
    Ok(Ok(out))
}

/// Diff `now` against the verified ground target into canonical steps and
/// edges. `Err(Limit)` is an exhausted meter (no partial graph is returned).
pub fn diff_steps(
    schema: &Schema,
    now: &Rows,
    target: &GroundTarget,
    meter: &mut Meter,
) -> Result<Result<StepGraph, PlotError>, Limit> {
    let h = match heights(schema) {
        Ok(h) => h,
        Err(e) => return Ok(Err(e)),
    };
    let t = &target.rows;
    // Index the two ground maps by RowId; iterate the key union once.
    let mut adds: Vec<RowId> = Vec::new();
    let mut deletes: Vec<RowId> = Vec::new();
    let mut updates: Vec<RowId> = Vec::new();
    let mut reuse: BTreeSet<RowId> = BTreeSet::new();
    let keys: BTreeSet<&RowId> = now.keys().chain(t.keys()).collect();
    for id in keys {
        meter.charge(Limit::Work, 1)?;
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
    let owner_of = |id: &RowId| -> StepOwner {
        match target.producers.get(id).and_then(|s| s.iter().next()) {
            Some(e) => StepOwner::Event(*e),
            None => StepOwner::Row(id.clone()),
        }
    };
    let support = |ids: &[RowId]| -> BTreeSet<u64> {
        ids.iter()
            .filter_map(|i| target.producers.get(i))
            .flat_map(|s| s.iter().copied())
            .collect()
    };

    #[derive(Clone)]
    struct Pending {
        kind: StepKind,
        owner: StepOwner,
        origins: BTreeSet<u64>,
        rule: Rule,
        // (context row, needs the version the step reads is the new one)
        context: BTreeSet<RowId>,
        new_version_context: bool,
        members: Vec<RowId>,
    }
    let mut pending: Vec<Pending> = Vec::new();

    // Adds: group by (owner, height); closure is final (T versions).
    let mut groups: BTreeMap<(StepOwner, u32), Vec<RowId>> = BTreeMap::new();
    for id in &adds {
        groups
            .entry((owner_of(id), h[&id.relation]))
            .or_default()
            .push(id.clone());
    }
    for ((owner, _), members) in groups {
        let exclude: BTreeSet<RowId> = members.iter().cloned().collect();
        let ctx = match closure(schema, t, &members, &exclude, meter)? {
            Ok(c) => c,
            Err(missing) => {
                return Ok(Err(PlotError::Invalid(format!(
                    "target row {}/{} is dangling in the ground target",
                    missing.relation, missing.key
                ))))
            }
        };
        let mut right = ctx.clone();
        for m in &members {
            right.insert(m.clone(), t[m].clone());
        }
        pending.push(Pending {
            kind: StepKind::Add,
            owner,
            origins: support(&members),
            rule: Rule {
                left: ctx.clone(),
                interface: ctx.clone(),
                right,
            },
            context: ctx.keys().cloned().collect(),
            new_version_context: true,
            members,
        });
    }
    // Updates: singleton, final closure for both sides.
    for id in &updates {
        let exclude = BTreeSet::from([id.clone()]);
        let ctx = match closure(schema, t, std::slice::from_ref(id), &exclude, meter)? {
            Ok(c) => c,
            Err(m) => {
                return Ok(Err(PlotError::Invalid(format!(
                    "target row {}/{} is dangling",
                    m.relation, m.key
                ))))
            }
        };
        let mut left = ctx.clone();
        left.insert(id.clone(), now[id].clone());
        let mut right = ctx.clone();
        right.insert(id.clone(), t[id].clone());
        pending.push(Pending {
            kind: StepKind::Update,
            owner: owner_of(id),
            origins: support(std::slice::from_ref(id)),
            rule: Rule {
                left,
                interface: ctx.clone(),
                right,
            },
            context: ctx.keys().cloned().collect(),
            new_version_context: true,
            members: vec![id.clone()],
        });
    }
    // Deletes: singleton, G closure.
    for id in &deletes {
        let exclude = BTreeSet::from([id.clone()]);
        let ctx = match closure(schema, now, std::slice::from_ref(id), &exclude, meter)? {
            Ok(c) => c,
            Err(m) => {
                return Ok(Err(PlotError::Invalid(format!(
                    "current row {}/{} is dangling",
                    m.relation, m.key
                ))))
            }
        };
        let mut left = ctx.clone();
        left.insert(id.clone(), now[id].clone());
        pending.push(Pending {
            kind: StepKind::Delete,
            owner: StepOwner::Row(id.clone()),
            origins: BTreeSet::new(),
            rule: Rule {
                left,
                interface: ctx.clone(),
                right: ctx.clone(),
            },
            context: ctx.keys().cloned().collect(),
            new_version_context: false,
            members: vec![id.clone()],
        });
    }

    // Identity: hash exactly Doc<StepBody>. Sort by (kind rank, id).
    let mut steps: Vec<(Step, Pending)> = Vec::new();
    for p in pending {
        let body = StepBody {
            kind: p.kind,
            origins: p.origins.clone(),
            owner: p.owner.clone(),
            rule: p.rule.clone(),
        };
        let id = match doc_digest(&body) {
            Ok(id) => id,
            Err(e) => return Ok(Err(e.into())),
        };
        steps.push((Step { id, body }, p));
    }
    steps.sort_by_key(|a| (a.0.body.kind.rank(), a.0.id));
    for pair in steps.windows(2) {
        if pair[0].0.id == pair[1].0.id {
            return Ok(Err(PlotError::Invalid("duplicate step id".into())));
        }
    }

    // Edges.
    let mut produced_by: BTreeMap<RowId, D> = BTreeMap::new(); // Add/Update producer of the T version
    let mut destroyed_by: BTreeMap<RowId, D> = BTreeMap::new(); // Delete/Update destroyer of the G version
    for (step, p) in &steps {
        for m in &p.members {
            match p.kind {
                StepKind::Add => {
                    produced_by.insert(m.clone(), step.id);
                }
                StepKind::Update => {
                    produced_by.insert(m.clone(), step.id);
                    destroyed_by.insert(m.clone(), step.id);
                }
                StepKind::Delete => {
                    destroyed_by.insert(m.clone(), step.id);
                }
            }
        }
    }
    let mut edges: BTreeSet<StepEdge> = BTreeSet::new();
    for (step, p) in &steps {
        for c in &p.context {
            meter.charge(Limit::Work, 1)?;
            if p.new_version_context {
                if let Some(prod) = produced_by.get(c) {
                    if *prod != step.id {
                        edges.insert(StepEdge {
                            from: *prod,
                            to: step.id,
                            kind: EdgeKind::Arrow,
                        });
                    }
                }
            } else if let Some(dest) = destroyed_by.get(c) {
                if *dest != step.id {
                    edges.insert(StepEdge {
                        from: step.id,
                        to: *dest,
                        kind: EdgeKind::DeleteOrder,
                    });
                }
            }
        }
        // Updates and Adds also read the *old* version of nothing but their
        // own rows; but an Update whose context row is destroyed later keeps
        // the new-version rule above. A Delete's G-version context that is
        // *updated* is covered by `destroyed_by`.
    }
    for id in &reuse {
        let (Some(d), Some(a)) = (destroyed_by.get(id), produced_by.get(id)) else {
            continue;
        };
        edges.insert(StepEdge {
            from: *d,
            to: *a,
            kind: EdgeKind::KeyReuse,
        });
    }
    // Because: explanatory only, from the owner of a used producer event.
    let owner_step: BTreeMap<u64, D> = steps
        .iter()
        .filter_map(|(s, _)| match s.body.owner {
            StepOwner::Event(e) => Some((e, s.id)),
            StepOwner::Row(_) => None,
        })
        .collect();
    for (step, _) in &steps {
        for origin in &step.body.origins {
            if let Some(owner) = owner_step.get(origin) {
                if *owner != step.id {
                    edges.insert(StepEdge {
                        from: *owner,
                        to: step.id,
                        kind: EdgeKind::Because,
                    });
                }
            }
        }
    }
    Ok(Ok(StepGraph {
        steps: steps.into_iter().map(|(s, _)| s).collect(),
        edges: edges.into_iter().collect(),
    }))
}

/// Lower one step to concrete checked-publication rules. A same-key `Update`
/// has no single legacy-rule form: it is the adjacent delete/add pair of the
/// same key (the context rows carry the arrow closure).
pub fn lower(step: &Step) -> Vec<Rule> {
    let rule = &step.body.rule;
    if step.body.kind != StepKind::Update {
        return vec![rule.clone()];
    }
    let ctx = &rule.interface;
    let old: Rows = rule
        .left
        .iter()
        .filter(|(id, _)| !ctx.contains_key(*id))
        .map(|(i, f)| (i.clone(), f.clone()))
        .collect();
    let new: Rows = rule
        .right
        .iter()
        .filter(|(id, _)| !ctx.contains_key(*id))
        .map(|(i, f)| (i.clone(), f.clone()))
        .collect();
    let mut left_old = ctx.clone();
    left_old.extend(old);
    let mut right_new = ctx.clone();
    right_new.extend(new);
    vec![
        Rule {
            left: left_old,
            interface: ctx.clone(),
            right: ctx.clone(),
        },
        Rule {
            left: ctx.clone(),
            interface: ctx.clone(),
            right: right_new,
        },
    ]
}

/// Lower one step to the concrete policy-@2 step forms. Add and Delete are the
/// legacy rule form (unchanged wire bytes). A same-key `Update` is ONE real
/// in-place `Rule2` (F3): `L` = old row + closure, `K` = the row with exactly
/// its changed attributes removed (every arrow stays, so incoming references
/// survive), `R` = new row + the same closure. It is judged as an Update.
pub fn lower2(step: &Step) -> Vec<StepDto> {
    if step.body.kind != StepKind::Update {
        return vec![StepDto::Rule(step.body.rule.clone())];
    }
    let rule = &step.body.rule;
    let ctx = &rule.interface;
    let to_row = |id: &RowId, f: &BTreeMap<String, String>| Row {
        id: id.clone(),
        fields: f.clone(),
    };
    let mut left = Vec::new();
    let mut interface = Vec::new();
    let mut right = Vec::new();
    for (id, f) in &rule.left {
        left.push(to_row(id, f));
        match (ctx.contains_key(id), rule.right.get(id)) {
            (true, _) => interface.push(to_row(id, f)),
            (false, Some(new)) => {
                let kept: BTreeMap<String, String> = f
                    .iter()
                    .filter(|(k, v)| new.get(*k) == Some(*v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                interface.push(Row {
                    id: id.clone(),
                    fields: kept,
                });
            }
            (false, None) => {}
        }
    }
    for (id, f) in &rule.right {
        right.push(to_row(id, f));
    }
    vec![StepDto::Rule2(Rule2 {
        left,
        interface,
        right,
    })]
}

/// Canonical digest of a logical row set.
pub fn rows_digest(rows: &Rows) -> D {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.plan.rows@1");
    w.write_uint(rows.len() as u64);
    for (id, fields) in rows {
        w.write_str(&id.relation);
        w.write_str(&id.key);
        w.write_uint(fields.len() as u64);
        for (k, v) in fields {
            w.write_str(k);
            w.write_str(v);
        }
    }
    w.digest(Domain::Value)
}

// ---------------------------------------------------------------------------
// Schedule search
// ---------------------------------------------------------------------------

pub enum Trial<N> {
    /// The unit passed every check; the node is the simulated child (`None`
    /// for the final unit, which has no successor to explore).
    Accept(Option<N>),
    /// Nothing refuses the unit, but a gate on it could not be decided. The
    /// node only serves to see whether the units after it can succeed.
    Undecided(Option<N>),
    /// The unit is refused. `reach` says which other units the same refusal
    /// rules out; positions index the simulated unit.
    Reject {
        reason: String,
        reach: Option<Reach>,
    },
}

pub enum SimError {
    Limit(Limit),
    /// A unit that no order of the steps can make right.
    Fatal(String),
    /// The simulation itself broke down, which says nothing about the unit.
    Failed(String),
}

pub trait Simulator {
    type Node: Clone;
    fn root(&mut self) -> Self::Node;
    /// Simulate one unit at `parent`. Never publishes at the real world.
    fn trial(
        &mut self,
        parent: &Self::Node,
        unit: &[StepDto],
        last: bool,
    ) -> Result<Trial<Self::Node>, SimError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// Winning units as indices into the canonical step list.
    Found(Vec<Vec<usize>>),
    /// Every ordered partition was tried to completion and refused.
    Exhausted { witnesses: Vec<String> },
    /// A structural problem (cycle or oversized diff): no search possible.
    Unsupported(String),
    /// Interrupted: the finite frontier at the stop.
    Interrupted { limit: Limit, k: usize, nodes: u64 },
    /// The simulation broke down, so there is no answer.
    Failed(String),
}

/// Search ordered partitions of the fixed finite diff: fewest units first,
/// then lexicographically by the (kind rank, step id) sequence of each unit,
/// a shorter equal prefix first. No empty unit; every trial is charged.
///
/// The result is the first partition in that order that nothing refuses. If a
/// gate on it could not be decided, that partition may or may not be the plan,
/// so the search stops there as interrupted by the policy's own limits.
/// A partition is skipped without a trial only when an earlier refusal already decides it:
/// each step changes its own rows from fixed values to fixed values, so the
/// rows at any point depend on which steps ran and not on their order.
pub fn schedule<S: Simulator>(graph: &StepGraph, sim: &mut S, meter: &mut Meter) -> Schedule {
    let n = graph.steps.len();
    if n == 0 {
        return Schedule::Found(Vec::new());
    }
    if n > MAX_SEARCH_STEPS {
        return Schedule::Unsupported(format!(
            "diff has {n} steps; the search profile allows {MAX_SEARCH_STEPS}"
        ));
    }
    let index: BTreeMap<D, usize> = graph
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let mut prereq = vec![0u64; n];
    for e in graph.edges.iter().filter(|e| e.kind.requires()) {
        let (Some(&a), Some(&b)) = (index.get(&e.from), index.get(&e.to)) else {
            return Schedule::Unsupported("edge names an unknown step".into());
        };
        prereq[b] |= 1 << a;
    }
    let full = u64::MAX >> (64 - n);
    // Reject a structural cycle (Kahn).
    {
        let mut done = 0u64;
        while let Some(i) = (0..n).find(|i| done & (1 << i) == 0 && prereq[*i] & !done == 0) {
            done |= 1 << i;
        }
        if done != full {
            return Schedule::Unsupported("structural prerequisites are cyclic".into());
        }
    }
    let root = sim.root();
    let mut search = Search {
        sim,
        graph,
        prereq,
        full,
        meter,
        failed: BTreeSet::new(),
        barred: BTreeMap::new(),
        dead: BTreeSet::new(),
        spent: BTreeSet::new(),
        refused: BTreeSet::new(),
        explored: BTreeSet::new(),
        order_dependent: 0,
        undecided: 0,
        never: false,
        witnesses: Vec::new(),
        nodes: 0,
    };
    for k in 1..=n {
        let mut acc = Vec::new();
        match search.solve(&root, 0, k, &mut acc) {
            Ok(true) if search.undecided == 0 => return Schedule::Found(acc),
            Ok(true) => {
                return Schedule::Interrupted {
                    limit: Limit::Profile,
                    k,
                    nodes: search.nodes,
                }
            }
            Ok(false) if search.never => break,
            Ok(false) => {}
            Err(SimError::Limit(limit)) => {
                return Schedule::Interrupted {
                    limit,
                    k,
                    nodes: search.nodes,
                }
            }
            Err(SimError::Fatal(reason)) => return Schedule::Unsupported(reason),
            Err(SimError::Failed(reason)) => return Schedule::Failed(reason),
        }
    }
    Schedule::Exhausted {
        witnesses: search.witnesses,
    }
}

/// What the search does after a unit, or everything that begins with it.
enum Next {
    Found,
    /// Try the next sequence in order.
    On,
    /// No unit that begins with this many of the chosen steps succeeds.
    Cut(usize),
}

/// The search and what its refusals have ruled out. A set of steps is a bit
/// mask; `done` names a unit's parent by the steps already published there.
struct Search<'a, S: Simulator> {
    sim: &'a mut S,
    graph: &'a StepGraph,
    prereq: Vec<u64>,
    full: u64,
    meter: &'a mut Meter,
    /// `(done, units left)` with no completion.
    failed: BTreeSet<(u64, usize)>,
    /// The steps refused on the rows of `done` themselves.
    barred: BTreeMap<u64, u64>,
    /// `(done, sequence)` refused at its last step.
    dead: BTreeSet<(u64, Vec<usize>)>,
    /// `(done, after)` refused on the rows of `after`.
    spent: BTreeSet<(u64, u64)>,
    /// `(done, unit)` refused for a reason that may depend on its order.
    refused: BTreeSet<(u64, Vec<usize>)>,
    /// `(done, units left, after)` whose every extension failed, none of them
    /// for a reason that may depend on the order.
    explored: BTreeSet<(u64, usize, u64)>,
    /// How many refusals so far may depend on the order.
    order_dependent: u64,
    /// Undecided units among those chosen so far.
    undecided: usize,
    /// The policy never permits one of the steps, so nothing succeeds.
    never: bool,
    witnesses: Vec<String>,
    nodes: u64,
}

impl<S: Simulator> Search<'_, S> {
    /// Known to have no completion. A last unit takes every remaining step, so
    /// one that is refused at its parent decides it.
    fn hopeless(&self, done: u64, units_left: usize) -> bool {
        units_left == 0
            || self.never
            || self.failed.contains(&(done, units_left))
            || (units_left == 1 && self.barred_at(done) & !done != 0)
    }

    fn barred_at(&self, done: u64) -> u64 {
        self.barred.get(&done).copied().unwrap_or(0)
    }

    /// Skipping is cheap but not free, so an exhausted meter still stops it.
    fn skip(&mut self) -> Result<(), SimError> {
        self.meter.charge(Limit::Work, 1).map_err(SimError::Limit)
    }

    fn solve(
        &mut self,
        node: &S::Node,
        done: u64,
        units_left: usize,
        acc: &mut Vec<Vec<usize>>,
    ) -> Result<bool, SimError> {
        if self.hopeless(done, units_left) {
            return Ok(false);
        }
        let next = self.extend(node, done, units_left, &mut Vec::new(), 0, acc)?;
        let found = matches!(next, Next::Found);
        if !found {
            self.failed.insert((done, units_left));
        }
        Ok(found)
    }

    fn extend(
        &mut self,
        node: &S::Node,
        done: u64,
        units_left: usize,
        chosen: &mut Vec<usize>,
        mask: u64,
        acc: &mut Vec<Vec<usize>>,
    ) -> Result<Next, SimError> {
        let after = done | mask;
        if self.explored.contains(&(done, units_left, after)) {
            self.skip()?;
            return Ok(Next::On);
        }
        let order_dependent = self.order_dependent;
        // No empty-unit retry: the last unit must cover the rest, an earlier
        // one must leave something.
        if !chosen.is_empty() && (units_left == 1) == (after == self.full) {
            let next = self.try_unit(node, done, units_left, chosen, after, acc)?;
            if !matches!(next, Next::On) {
                return Ok(next);
            }
        }
        for i in 0..self.graph.steps.len() {
            let bit = 1u64 << i;
            if (after | self.barred_at(done)) & bit != 0 || self.prereq[i] & !after != 0 {
                continue;
            }
            chosen.push(i);
            let next = if self.dead.contains(&(done, chosen.clone())) {
                self.skip()?;
                Next::On
            } else {
                self.extend(node, done, units_left, chosen, mask | bit, acc)?
            };
            chosen.pop();
            match next {
                Next::Found => return Ok(Next::Found),
                Next::Cut(kept) if kept <= chosen.len() => return Ok(Next::Cut(kept)),
                Next::Cut(_) | Next::On => {}
            }
        }
        if self.order_dependent == order_dependent {
            self.explored.insert((done, units_left, after));
        }
        Ok(Next::On)
    }

    fn try_unit(
        &mut self,
        node: &S::Node,
        done: u64,
        units_left: usize,
        chosen: &[usize],
        after: u64,
        acc: &mut Vec<Vec<usize>>,
    ) -> Result<Next, SimError> {
        let last = units_left == 1;
        if self.spent.contains(&(done, after)) || (!last && self.hopeless(after, units_left - 1)) {
            self.skip()?;
            return Ok(Next::On);
        }
        if self.refused.contains(&(done, chosen.to_vec())) {
            self.order_dependent += 1;
            self.skip()?;
            return Ok(Next::On);
        }
        if self.graph.steps.len() > EXHAUSTIVE_STEPS && self.nodes >= MAX_LARGE_TRIALS {
            return Err(SimError::Limit(Limit::Attempts));
        }
        self.meter
            .charge(Limit::Work, 1 + chosen.len() as u64)
            .map_err(SimError::Limit)?;
        self.nodes += 1;
        // Every step lowers to one rule, so positions in the two agree.
        let rules: Vec<StepDto> = chosen
            .iter()
            .flat_map(|i| lower2(&self.graph.steps[*i]))
            .collect();
        let (child, undecided) = match self.sim.trial(node, &rules, last)? {
            Trial::Reject { reason, reach } => {
                if self.witnesses.len() < 16 && !self.witnesses.contains(&reason) {
                    self.witnesses.push(reason);
                }
                return Ok(self.learn(done, chosen, after, last, reach));
            }
            Trial::Accept(child) => (child, 0),
            Trial::Undecided(child) => (child, 1),
        };
        acc.push(chosen.to_vec());
        self.undecided += undecided;
        if last {
            return Ok(Next::Found);
        }
        let child = child.ok_or_else(|| SimError::Failed("missing child".into()))?;
        let order_dependent = self.order_dependent;
        if self.solve(&child, after, units_left - 1, acc)? {
            return Ok(Next::Found);
        }
        // Later units start from the rows of `after`, whatever order this unit
        // took to reach them.
        self.order_dependent = order_dependent;
        self.undecided -= undecided;
        acc.pop();
        Ok(if self.never { Next::Cut(0) } else { Next::On })
    }

    /// Record what a refusal rules out.
    fn learn(
        &mut self,
        done: u64,
        chosen: &[usize],
        after: u64,
        last: bool,
        reach: Option<Reach>,
    ) -> Next {
        match reach {
            Some(Reach::Never(_)) => {
                self.never = true;
                Next::Cut(0)
            }
            Some(Reach::Parent(at)) => {
                *self.barred.entry(done).or_default() |= 1 << chosen[at];
                Next::Cut(if last { 0 } else { at + 1 })
            }
            Some(Reach::Prefix(at)) => {
                self.dead.insert((done, chosen[..=at].to_vec()));
                Next::Cut(at + 1)
            }
            Some(Reach::FinalRows) => {
                self.spent.insert((done, after));
                if last {
                    Next::Cut(0)
                } else {
                    Next::On
                }
            }
            None => {
                self.refused.insert((done, chosen.to_vec()));
                self.order_dependent += 1;
                Next::On
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Goal and ground target (reference rewire)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rewire {
    pub victim: RowId,
    pub into: RowId,
}

/// A directive retirement (F3 `retire`): every row of `relation` whose `arrow`
/// points at `victim` is a directive about the victim. It is NOT a source of
/// the rewire (no successor is derived from it); the goal requires its removal,
/// ordered before or together with the victim by the arrow edge. The directive
/// stays in the goal's retained origin for every check.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retirement {
    pub relation: String,
    pub arrow: String,
    pub victim: RowId,
}

/// A same-key revision: the destination-origin row `row` keeps its key and
/// every arrow and takes the attribute values in `set` (F3 `SuccessorKey::Same`).
/// The planner emits it as one in-place `Update` step (`Rule2`), never as
/// delete + add, so rows that reference it survive.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub row: RowId,
    pub set: BTreeMap<String, String>,
}

/// Spec vectors are sets (F0): identity must not depend on declaration order.
fn sorted<T: Ord + Clone + Serialize, S: serde::Serializer>(
    v: &[T],
    s: S,
) -> Result<S::Ok, S::Error> {
    let mut v = v.to_vec();
    v.sort();
    v.serialize(s)
}

/// The expected goal decides whether a migration refutation requires a proof.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefutationProfile {
    #[default]
    #[serde(skip)]
    Legacy,
    LeanFdV1,
    LeanTraceV1,
}

impl RefutationProfile {
    fn is_legacy(&self) -> bool {
        matches!(self, Self::Legacy)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationSpec {
    #[serde(default, skip_serializing_if = "RefutationProfile::is_legacy")]
    pub refutation_profile: RefutationProfile,
    /// Optional ordering profile, retained as part of the goal's identity.
    #[serde(
        default,
        skip_serializing_if = "super::migrate_constraints::EgdOrder::is_legacy"
    )]
    pub egd_order: super::migrate_constraints::EgdOrder,
    #[serde(
        default,
        skip_serializing_if = "super::migrate_constraints::TargetBirthProfile::is_legacy"
    )]
    pub target_births: super::migrate_constraints::TargetBirthProfile,
    #[serde(serialize_with = "sorted")]
    pub rewires: Vec<Rewire>,
    /// Same-key attribute revisions. Absent in every earlier goal.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "sorted"
    )]
    pub revise: Vec<Revision>,
    /// Directive retirements (F3 `retire`). Absent in every earlier goal.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "sorted"
    )]
    pub retire: Vec<Retirement>,
    /// Source-to-target TGDs with existential heads (F3 migration chase).
    /// Absent in every earlier goal, so earlier goal identities are unchanged.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "sorted"
    )]
    pub st: Vec<super::migrate_chase::StTgd>,
    /// Declared target constraints chased with the s-t rules (slice 5a).
    /// Absent in every earlier goal, so earlier goal identities are unchanged.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "sorted"
    )]
    pub target_tgds: Vec<super::migrate_constraints::TargetTgd>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "sorted"
    )]
    pub egds: Vec<super::migrate_constraints::TargetEgd>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "sorted"
    )]
    pub denials: Vec<super::migrate_constraints::Denial>,
}

impl WireDoc for MigrationSpec {
    const FORMAT: &'static str = "brix.world.migration-spec@1";
}

impl MigrationSpec {
    /// The spec's content address.
    pub fn spec_ref(&self) -> Result<Ref, InputError> {
        super::super::transition_contract::doc_ref(self)
    }

    /// Whether the row is a retired directive.
    pub fn retires(&self, schema: &Schema, id: &RowId, fields: &BTreeMap<String, String>) -> bool {
        self.retire.iter().any(|r| {
            id.relation == r.relation
                && fields.get(&r.arrow) == Some(&r.victim.key)
                && schema
                    .relations
                    .get(&r.relation)
                    .and_then(|rel| rel.arrows.get(&r.arrow))
                    == Some(&r.victim.relation)
        })
    }

    /// The retired directive rows present in `rows`.
    pub fn retired_rows(&self, schema: &Schema, rows: &Rows) -> BTreeSet<RowId> {
        if self.retire.is_empty() {
            return BTreeSet::new();
        }
        rows.iter()
            .filter(|(id, f)| self.retires(schema, id, f))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// The ONE catalogue validator of a spec (Astra r3 R05): every source and
    /// head relation, field, key expression and constant of each source-target
    /// rule and every target constraint, checked before any enumeration (an
    /// empty extent is not a licence to skip). Called by `execute::open`, the
    /// entry of plot, check, finish and every verifier.
    pub fn check_typed(&self, cat: &super::Catalogue) -> Result<(), InputError> {
        self.constraints()
            .check_typed(cat)
            .map_err(|why| InputError::new("$.goal.spec", why))?;
        self.egd_order
            .sorts(cat.schema(), &self.egds)
            .map_err(|why| InputError::new("$.goal.spec", why))?;
        self.target_births
            .frontiers(cat.schema(), self.constraints())
            .map_err(|why| InputError::new("$.goal.spec.target_births", why))?;
        for (i, rule) in self.st.iter().enumerate() {
            rule.check_typed(cat)
                .map_err(|why| InputError::new(format!("$.goal.spec.st[{i}]"), why))?;
        }
        if self.refutation_profile == RefutationProfile::LeanTraceV1 {
            if !self.revise.is_empty() || !self.retire.is_empty() || !self.rewires.is_empty() {
                return Err(InputError::new(
                    "$.goal.spec",
                    "Lean trace requires source rules without revise, retire or rewire clauses",
                ));
            }
            super::migrate_chase::check_trace_fragment(cat.schema(), &self.st, self.constraints())
                .map_err(|why| InputError::new("$.goal.spec", why))?;
        }
        Ok(())
    }

    pub fn constraints(&self) -> super::migrate_constraints::Constraints<'_> {
        super::migrate_constraints::Constraints {
            tgds: &self.target_tgds,
            egds: &self.egds,
            denials: &self.denials,
        }
    }
}

/// The goal: original pins, enrolled later source pins and the spec.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Goal {
    pub origin: Pin,
    pub dest_origin: Pin,
    /// F3 `Set<Pin>`: the order in memory carries no meaning.
    #[serde(with = "crate::world::transition_contract::wire_set_members")]
    pub enrolled: Vec<Pin>,
    /// The content address of `spec` as a document
    /// (`brix.world.migration-spec@1`). When present, every record derived
    /// from the goal names the spec by this digest and `validate` refuses a
    /// spec that does not hash to it (a substituted spec). Absent in every
    /// earlier goal, so earlier goal, plan and completion bytes are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_ref: Option<Ref>,
    pub spec: MigrationSpec,
}

/// Pins in semantic order: (manifest digest, revision, revision digest).
pub(super) fn semantic_pins(pins: &[Pin]) -> Vec<Pin> {
    let mut out = pins.to_vec();
    out.sort_by_key(|p| (p.manifest_digest, p.revision_seq, p.revision_digest));
    out
}

impl PartialEq for Goal {
    fn eq(&self, other: &Self) -> bool {
        // Exhaustive, so a new field cannot be left out of equality.
        let Self {
            origin,
            dest_origin,
            enrolled,
            spec_ref,
            spec,
        } = self;
        *origin == other.origin
            && *dest_origin == other.dest_origin
            && semantic_pins(enrolled) == semantic_pins(&other.enrolled)
            && *spec_ref == other.spec_ref
            && *spec == other.spec
    }
}
impl Eq for Goal {}

impl WireDoc for Goal {
    const FORMAT: &'static str = "brix.world.migration-goal@1";
}

impl Goal {
    pub fn goal_ref(&self) -> Result<Ref, InputError> {
        super::super::transition_contract::doc_ref(self)
    }

    /// Source pins: origin first, then enrollments in semantic pin order.
    pub fn source_pins(&self) -> Vec<Pin> {
        std::iter::once(self.origin)
            .chain(semantic_pins(&self.enrolled))
            .collect()
    }

    pub fn validate(&self) -> Result<(), InputError> {
        let bad = |why: &str| Err(InputError::new("$.goal", why));
        if self.dest_origin.manifest_digest != self.origin.manifest_digest {
            return bad("dest_origin is outside the origin's world");
        }
        // In place (one world) the destination frame is derived at the origin
        // itself: a later dest_origin would drop a foreign deletion's protected
        // row from the frame (Astra r2 B06; F3 contract line 465).
        if self.dest_origin != self.origin {
            return bad("in place, dest_origin must equal origin");
        }
        if let Some(named) = &self.spec_ref {
            if *named != self.spec.spec_ref()? {
                return bad("spec does not match its content address");
            }
        }
        let mut last: Option<Pin> = None;
        for pin in semantic_pins(&self.enrolled) {
            if pin.manifest_digest != self.origin.manifest_digest {
                return bad("an enrolled pin belongs to another world");
            }
            if pin.revision_seq <= self.origin.revision_seq {
                return bad("an enrolled pin is not later than the origin");
            }
            if last == Some(pin) {
                return bad("an enrolled pin is listed twice");
            }
            if last.is_some_and(|l| l.revision_seq == pin.revision_seq) {
                return bad("two enrolled pins name one revision");
            }
            last = Some(pin);
        }
        if self.spec.rewires.is_empty() && self.spec.st.is_empty() && self.spec.revise.is_empty() {
            return bad("spec has no rewires, revisions or source-target rules");
        }
        let revised: BTreeSet<&RowId> = self.spec.revise.iter().map(|r| &r.row).collect();
        if revised.len() != self.spec.revise.len()
            || self.spec.revise.iter().any(|r| r.set.is_empty())
            || self
                .spec
                .rewires
                .iter()
                .any(|w| revised.contains(&w.victim))
        {
            return bad("revisions must be distinct, non-empty and not victims");
        }
        if !self.spec.constraints().is_empty() && self.spec.st.is_empty() {
            return bad("target constraints need at least one source-target rule");
        }
        if let Err(why) = self.spec.constraints().admit() {
            return bad(&why);
        }
        let names: BTreeSet<&str> = self.spec.st.iter().map(|t| t.name.as_str()).collect();
        if names.len() != self.spec.st.len() {
            return bad("two source-target rules share a name");
        }
        let victims: BTreeSet<&RowId> = self.spec.rewires.iter().map(|r| &r.victim).collect();
        if victims.len() != self.spec.rewires.len() {
            return bad("two rewires name one victim");
        }
        let retired: BTreeSet<&Retirement> = self.spec.retire.iter().collect();
        if retired.len() != self.spec.retire.len()
            || self
                .spec
                .retire
                .iter()
                .any(|r| !victims.contains(&r.victim) || r.relation == r.victim.relation)
        {
            return bad(
                "a retirement must be unique and name a rewired victim from another relation",
            );
        }
        for r in &self.spec.rewires {
            if r.victim == r.into
                || r.victim.relation != r.into.relation
                || victims.contains(&r.into)
            {
                return bad("replacement must be a distinct, non-victim row of the same relation");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Blocker {
    /// A row outside the goal's snapshots uses a victim (a later-arriving use
    /// is named until it is enrolled and the goal replotted).
    ForeignReference {
        source: RowId,
        arrow: String,
        target: RowId,
    },
    /// A declared denial matches the saturated target.
    Denied {
        constraint: String,
        witness: BTreeMap<String, String>,
    },
    /// A revision names a key or arrow field, or an undeclared field.
    BadRevision {
        row: RowId,
        field: String,
    },
    /// A frame row changed or disappeared at the destination after dest_origin.
    ForeignEdit {
        row: RowId,
    },
    SourceChanged {
        row: RowId,
    },
    SuccessorOccupied {
        source: RowId,
        successor: RowId,
    },
    TargetMissing {
        row: RowId,
    },
    Unit {
        reason: String,
    },
    /// A migration null's key collides with an incompatible row, or an
    /// adopted materialization's key is occupied (named, with the row).
    NullConflict {
        row: RowId,
        reason: String,
    },
}

/// One `source → successor` obligation retained from a source pin.
#[derive(Clone, Debug)]
pub struct Obligation {
    pub pin: Pin,
    pub source: RowId,
    pub source_fields: BTreeMap<String, String>,
    pub successor: RowId,
    pub successor_fields: BTreeMap<String, String>,
    pub intos: Vec<RowId>,
}

pub fn successor_id(manifest: &D, source: &RowId, replaced: &[(String, &Rewire)]) -> RowId {
    let mut key = CanonWriter::new();
    key.write_tag("brix.world.migration.rewire-key@1");
    key.write_bytes(manifest.as_bytes());
    key.write_str(&source.relation);
    key.write_str(&source.key);
    for (arrow, rewire) in replaced {
        key.write_str(arrow);
        key.write_str(&rewire.victim.relation);
        key.write_str(&rewire.victim.key);
        key.write_str(&rewire.into.relation);
        key.write_str(&rewire.into.key);
    }
    RowId {
        relation: source.relation.clone(),
        key: format!("rewire/{}", key.digest(Domain::Value).to_hex()),
    }
}

/// Enumerate obligations from the retained rows of every source pin, in
/// canonical (pin order, row id) order. Rows identical across pins coalesce;
/// a row that differs across pins is a conflicting directive.
pub fn obligations(
    schema: &Schema,
    goal: &Goal,
    pin_rows: &[(Pin, Rows)],
    meter: &mut Meter,
) -> Result<Result<Vec<Obligation>, InputError>, Limit> {
    let victims: BTreeMap<&RowId, &Rewire> =
        goal.spec.rewires.iter().map(|r| (&r.victim, r)).collect();
    for r in &goal.spec.retire {
        let declared = schema
            .relations
            .get(&r.relation)
            .and_then(|rel| rel.arrows.get(&r.arrow));
        if declared != Some(&r.victim.relation) {
            return Ok(Err(InputError::new(
                "$.goal",
                "a retirement names an undeclared relation or arrow",
            )));
        }
    }
    let mut out: Vec<Obligation> = Vec::new();
    for (pin, rows) in pin_rows {
        for (id, fields) in rows {
            meter.charge(Limit::Work, 1)?;
            let Some(rel) = schema.relations.get(&id.relation) else {
                continue;
            };
            if goal.spec.retires(schema, id, fields) {
                // A directive about the victim: removed, never rewired.
                continue;
            }
            let mut replaced = Vec::new();
            for (arrow, target_rel) in &rel.arrows {
                let Some(key) = fields.get(arrow) else {
                    continue;
                };
                let target = RowId {
                    relation: target_rel.clone(),
                    key: key.clone(),
                };
                if let Some(rewire) = victims.get(&target) {
                    replaced.push((arrow.clone(), *rewire));
                }
            }
            if replaced.is_empty() {
                continue;
            }
            if victims.contains_key(id) {
                return Ok(Err(InputError::new(
                    "$.goal",
                    "a victim row is itself a source of the rewire",
                )));
            }
            let successor = successor_id(&goal.origin.manifest_digest, id, &replaced);
            let mut successor_fields = fields.clone();
            for (arrow, rewire) in &replaced {
                successor_fields.insert(arrow.clone(), rewire.into.key.clone());
            }
            if let Some(existing) = out.iter().find(|o| o.source == *id) {
                if existing.source_fields != *fields {
                    return Ok(Err(InputError::new(
                        "$.goal",
                        "a source row differs across enrolled pins",
                    )));
                }
                continue;
            }
            out.push(Obligation {
                pin: *pin,
                source: id.clone(),
                source_fields: fields.clone(),
                successor,
                successor_fields,
                intos: replaced.iter().map(|(_, r)| r.into.clone()).collect(),
            });
        }
    }
    out.sort_by(|a, b| (a.pin.revision_seq, &a.source).cmp(&(b.pin.revision_seq, &b.source)));
    Ok(Ok(out))
}

/// The ground target for `now`, or the blockers that prevent one.
pub enum Derived {
    Target(GroundTarget),
    Blocked(Vec<Blocker>),
}

pub fn derive_target(
    schema: &Schema,
    goal: &Goal,
    obligations: &[Obligation],
    frame: &Rows,
    now: &Rows,
    meter: &mut Meter,
) -> Result<Derived, Limit> {
    derive_target_with(schema, goal, obligations, &[], frame, now, meter)
}

/// `derive_target` plus the rows the migration chase demands. Chase events
/// are numbered after the rewire obligation events.
pub fn derive_target_with(
    schema: &Schema,
    goal: &Goal,
    obligations: &[Obligation],
    demanded: &[super::migrate_chase::Demanded],
    frame: &Rows,
    now: &Rows,
    meter: &mut Meter,
) -> Result<Derived, Limit> {
    let victims: BTreeSet<&RowId> = goal.spec.rewires.iter().map(|r| &r.victim).collect();
    let sources: BTreeSet<&RowId> = obligations.iter().map(|o| &o.source).collect();
    let revised: BTreeSet<&RowId> = goal.spec.revise.iter().map(|r| &r.row).collect();
    let retiring = goal.spec.retired_rows(schema, frame);
    let mut blockers: BTreeSet<Blocker> = BTreeSet::new();
    let mut target = now.clone();
    let mut producers: BTreeMap<RowId, BTreeSet<u64>> = BTreeMap::new();

    // Frame: every destination-origin row outside the sources and victims is
    // preserved unchanged.
    for (id, fields) in frame {
        meter.charge(Limit::Work, 1)?;
        if sources.contains(id)
            || victims.contains(id)
            || revised.contains(id)
            || retiring.contains(id)
        {
            continue;
        }
        if now.get(id) != Some(fields) {
            blockers.insert(Blocker::ForeignEdit { row: id.clone() });
        }
    }
    let mut released: BTreeSet<RowId> = BTreeSet::new();
    for (event, ob) in obligations.iter().enumerate() {
        meter.charge(Limit::Work, 1 + ob.successor_fields.len() as u64)?;
        match (now.get(&ob.source), now.get(&ob.successor)) {
            (Some(actual), _) if *actual != ob.source_fields => {
                blockers.insert(Blocker::SourceChanged {
                    row: ob.source.clone(),
                });
            }
            (Some(_), Some(actual)) if *actual == ob.successor_fields => {
                // A committed prefix already published the exact successor.
                released.insert(ob.source.clone());
                target.remove(&ob.source);
            }
            (Some(_), Some(_)) => {
                blockers.insert(Blocker::SuccessorOccupied {
                    source: ob.source.clone(),
                    successor: ob.successor.clone(),
                });
            }
            (Some(_), None) => {
                // Release the retained source row; demand the exact successor.
                released.insert(ob.source.clone());
                target.remove(&ob.source);
                target.insert(ob.successor.clone(), ob.successor_fields.clone());
                producers
                    .entry(ob.successor.clone())
                    .or_default()
                    .insert(event as u64);
            }
            (None, Some(actual)) if *actual != ob.successor_fields => {
                blockers.insert(Blocker::SuccessorOccupied {
                    source: ob.source.clone(),
                    successor: ob.successor.clone(),
                });
            }
            (None, Some(_)) => {}
            (None, None) => {
                // A retired source cannot erase the ST obligation: the
                // successor is still demanded from the retained directive.
                target.insert(ob.successor.clone(), ob.successor_fields.clone());
                producers
                    .entry(ob.successor.clone())
                    .or_default()
                    .insert(event as u64);
            }
        }
    }
    let offset = obligations.len() as u64;
    for d in demanded {
        meter.charge(Limit::Work, 1 + d.fields.len() as u64)?;
        match now.get(&d.id) {
            None => {
                target.insert(d.id.clone(), d.fields.clone());
                producers
                    .entry(d.id.clone())
                    .or_default()
                    .extend(d.producers.iter().map(|e| offset + e));
            }
            Some(f) if d.fields.iter().all(|(k, v)| f.get(k) == Some(v)) => {}
            Some(_) => {
                blockers.insert(Blocker::NullConflict {
                    row: d.id.clone(),
                    reason: "demanded row key is occupied by an incompatible row".into(),
                });
            }
        }
    }
    for row in &retiring {
        meter.charge(Limit::Work, 1)?;
        if let Some(fields) = now.get(row) {
            if frame.get(row) != Some(fields) {
                blockers.insert(Blocker::ForeignEdit { row: row.clone() });
            }
            target.remove(row);
        }
    }
    for victim in &victims {
        meter.charge(Limit::Work, 1)?;
        if let Some(fields) = now.get(*victim) {
            if frame.get(*victim) != Some(fields) {
                blockers.insert(Blocker::ForeignEdit {
                    row: (*victim).clone(),
                });
            }
            target.remove(*victim);
        }
    }
    // Same-key revisions: the row keeps its key and arrows; only the named
    // attributes change. Planned as one in-place Update.
    for rev in &goal.spec.revise {
        meter.charge(Limit::Work, 1 + rev.set.len() as u64)?;
        let Some(rel) = schema.relations.get(&rev.row.relation) else {
            blockers.insert(Blocker::TargetMissing {
                row: rev.row.clone(),
            });
            continue;
        };
        let mut bad = false;
        for field in rev.set.keys() {
            if !rel.attributes.contains_key(field) {
                blockers.insert(Blocker::BadRevision {
                    row: rev.row.clone(),
                    field: field.clone(),
                });
                bad = true;
            }
        }
        let (Some(original), Some(current)) = (frame.get(&rev.row), now.get(&rev.row)) else {
            blockers.insert(Blocker::TargetMissing {
                row: rev.row.clone(),
            });
            continue;
        };
        if bad {
            continue;
        }
        let mut revised_fields = original.clone();
        revised_fields.extend(rev.set.iter().map(|(k, v)| (k.clone(), v.clone())));
        if *current == revised_fields {
            // A committed prefix already published the revision.
        } else if current == original {
            target.insert(rev.row.clone(), revised_fields);
        } else {
            blockers.insert(Blocker::ForeignEdit {
                row: rev.row.clone(),
            });
        }
    }
    for rewire in &goal.spec.rewires {
        if !now.contains_key(&rewire.into) {
            blockers.insert(Blocker::TargetMissing {
                row: rewire.into.clone(),
            });
        }
    }
    // Surviving references to a victim or to a released source.
    for (id, fields) in now {
        meter.charge(Limit::Work, 1)?;
        if released.contains(id) || retiring.contains(id) {
            continue;
        }
        let Some(rel) = schema.relations.get(&id.relation) else {
            continue;
        };
        for (arrow, target_rel) in &rel.arrows {
            let Some(key) = fields.get(arrow) else {
                continue;
            };
            let t = RowId {
                relation: target_rel.clone(),
                key: key.clone(),
            };
            if (victims.contains(&t) && !victims.contains(id))
                || released.contains(&t)
                || retiring.contains(&t)
            {
                blockers.insert(Blocker::ForeignReference {
                    source: id.clone(),
                    arrow: arrow.clone(),
                    target: t,
                });
            }
        }
    }
    if blockers.is_empty() {
        Ok(Derived::Target(GroundTarget {
            rows: target,
            producers,
        }))
    } else {
        Ok(Derived::Blocked(blockers.into_iter().collect()))
    }
}
