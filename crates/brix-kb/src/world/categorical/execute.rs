//! Plot, verify, execute and replan for the reference-rewire goal (F3).
//!
//! A plan is bound to the exact parent pin, goal and canonical bound intent.
//! `execute_next` never trusts a supplied plan: it replots at the expected
//! target and requires byte equality before building the unit request, which
//! then goes through policy @2's independent checked publication.

use super::chase::{
    admit_read_only_spec, read_only_chase, verify_read_only_log, ReadOnlyFinish, ReadOnlyGoal,
    ReadOnlyLog, ReadOnlySpec, ReadOnlyTgd,
};
use super::final_goal::{FinalAbsent, FinalGoal, FinalPresent, FinalRow, FinalSt};
use super::migrate_chase::{
    check_assignment, class_tables, migrate_chase, triggers, verify_migrate_log, AdoptionDoc,
    ChaseInput, Contradiction, Demanded, MConflict, MEvent, MigrateError, MigrateLog, MigrateOut,
    NullClass, Resolved, ADOPTION_FORMAT,
};
use super::pattern::stop_with;
use super::plot::{
    derive_target_with, diff_steps, lower, lower2, obligations, rows_digest, schedule, Blocker,
    Derived, Goal, GroundTarget, PlotError, Schedule, SimError, Simulator, Step, StepEdge, Trial,
};
use super::witness::{self, Known};
use super::{scan_at, PinnedStore};
use crate::world::durable::Scratch;
use crate::world::transition_contract::{
    doc_digest, doc_ref, encode_doc, Atom, Const, Cursor, InputError, Limit, Meter, Phase, Pin,
    Ref, Run, Stop, Term, WireDoc, WorkScope, WorldIds, D,
};
use crate::world::transition_preview::proof_publication::{
    v2::{self, Purpose, StepDto},
    ProofPublicationReceipt,
};
use crate::world::transition_preview::{current_base, Base, PreviewError, RowId, Rows, Rule};
use brix_canon::{CanonWriter, Domain};
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

// ---------------------------------------------------------------------------
// Errors and wire documents
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum ExecError {
    Input(InputError),
    Plot(PlotError),
    Preview(PreviewError),
    /// The supplied plan, intent or completion does not match the expected one.
    Refused(String),
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(e) => e.fmt(f),
            Self::Plot(e) => e.fmt(f),
            Self::Preview(e) => e.fmt(f),
            Self::Refused(r) => write!(f, "refused: {r}"),
        }
    }
}
impl std::error::Error for ExecError {}
impl From<InputError> for ExecError {
    fn from(e: InputError) -> Self {
        Self::Input(e)
    }
}
impl From<PlotError> for ExecError {
    fn from(e: PlotError) -> Self {
        Self::Plot(e)
    }
}
impl From<PreviewError> for ExecError {
    fn from(e: PreviewError) -> Self {
        Self::Preview(e)
    }
}

pub use crate::world::transition_contract::Bind;

/// What the operator or job expects: one canonical assignment per class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundIntent {
    pub goal: Ref,
    pub bindings: Vec<Bind>,
    pub adoptions: Vec<Ref>,
}
impl WireDoc for BoundIntent {
    const FORMAT: &'static str = "brix.world.bound-intent@1";
}
impl BoundIntent {
    /// The canonical reference a read-only finish recheck names (F6 `ReadFinish`).
    pub fn intent_ref(&self) -> Result<Ref, InputError> {
        doc_ref(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub steps: Vec<D2>,
    pub before: D2,
    pub after: D2,
    /// F3 `Unit.gates`: the policy gate obligations this unit owes (row gates
    /// per changed subject, every-unit gates, and finish gates on the last
    /// unit), in canonical order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<crate::world::transition_contract::Obligation>,
}

/// Include every actual step and the net change. In particular a Rule2
/// update is one step, even though its logical simulation removes and inserts.
fn unit_gates(
    policy: Option<&v2::ProofPolicyV2>,
    changes: &BTreeSet<(RowId, v2::Change)>,
    last: bool,
) -> Vec<crate::world::transition_contract::Obligation> {
    use crate::world::transition_contract::Obligation;
    let Some(policy) = policy else {
        return Vec::new();
    };
    let mut out: Vec<Obligation> = Vec::new();
    for (name, gate) in &policy.gates {
        match &gate.on {
            v2::GateOn::Row { relation, change } => {
                for (id, c) in changes {
                    if id.relation == *relation && c == change {
                        out.push(Obligation::Gate {
                            name: name.clone(),
                            subject: Some(id.clone()),
                            role: gate.role,
                        });
                    }
                }
            }
            v2::GateOn::EveryUnit => out.push(Obligation::Gate {
                name: name.clone(),
                subject: None,
                role: gate.role,
            }),
            v2::GateOn::FinishIntegrity if last => out.push(Obligation::Gate {
                name: name.clone(),
                subject: None,
                role: gate.role,
            }),
            v2::GateOn::FinishIntegrity => {}
        }
    }
    out.sort_by_key(|o| crate::world::transition_contract::canonical_json(o).unwrap_or_default());
    out
}

/// A digest that serializes as lowercase hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct D2(pub D);
impl Serialize for D2 {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0.to_hex())
    }
}
impl<'de> Deserialize<'de> for D2 {
    fn deserialize<De: serde::Deserializer<'de>>(de: De) -> Result<Self, De::Error> {
        let text = String::deserialize(de)?;
        crate::world::transition_contract::parse_digest_hex(&text)
            .map(D2)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrolledChase {
    pub pin: Pin,
    pub chase: ChaseRecord,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChaseRecord {
    /// The read-only ST constraints chased at the origin pin.
    pub spec: ReadOnlySpec,
    /// The saturated, independently replayable log.
    pub log: ReadOnlyLog,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub goal: Ref,
    pub current: Pin,
    pub bindings: Vec<Bind>,
    pub adoptions: Vec<Ref>,
    pub steps: Vec<Step>,
    pub edges: Vec<StepEdge>,
    pub units: Vec<Unit>,
    /// Saturated origin chase (F3 `Plan.chase`).
    pub chase: ChaseRecord,
    /// One saturated chase per further enrolled pin that carries source
    /// obligations, in canonical pin order (F3 source-obligation log events).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enrolled_chases: Vec<EnrolledChase>,
    /// Content addresses the plan depends on: spec and chase log.
    pub deps: Vec<Ref>,
    /// F3 migration chase log with its retained adoption documents; absent
    /// for goals without source-target rules (earlier plan bytes unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<Box<MigrationRecord>>,
    /// The goal's spec content address, when the goal names one (absent in
    /// earlier plans, whose bytes are unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<Ref>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationRecord {
    pub log: MigrateLog,
    pub adoption_docs: Vec<AdoptionDoc>,
}

impl WireDoc for Plan {
    const FORMAT: &'static str = "brix.world.migration-plan@1";
}

impl Plan {
    pub fn id(&self) -> Result<D, InputError> {
        doc_digest(self)
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, InputError> {
        encode_doc(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckItem {
    pub item: String,
    pub satisfied: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
struct FinishChecks(Vec<CheckItem>);
impl WireDoc for FinishChecks {
    const FORMAT: &'static str = "brix.world.finish-checks@1";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishCheck {
    pub goal: Ref,
    pub origin: Pin,
    /// F3 `Set<Pin>`: the order in memory carries no meaning.
    #[serde(with = "crate::world::transition_contract::wire_set_members")]
    pub enrolled: Vec<Pin>,
    #[serde(with = "crate::world::transition_contract::digest_hex")]
    pub target_content: D,
    pub bindings: Vec<Bind>,
    pub adoptions: Vec<Ref>,
    #[serde(with = "crate::world::transition_contract::digest_hex")]
    pub checks: D,
    /// The goal's spec content address, when the goal names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<Ref>,
}

impl PartialEq for FinishCheck {
    fn eq(&self, other: &Self) -> bool {
        let Self {
            goal,
            origin,
            enrolled,
            target_content,
            bindings,
            adoptions,
            checks,
            spec,
        } = self;
        *goal == other.goal
            && *origin == other.origin
            && super::plot::semantic_pins(enrolled) == super::plot::semantic_pins(&other.enrolled)
            && *target_content == other.target_content
            && *bindings == other.bindings
            && *adoptions == other.adoptions
            && *checks == other.checks
            && *spec == other.spec
    }
}
impl Eq for FinishCheck {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    Satisfied(Box<FinishCheck>),
    Remaining(Vec<CheckItem>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub target: Pin,
    pub check: FinishCheck,
    /// Retained adoption documents named by `check.adoptions`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adoption_docs: Vec<AdoptionDoc>,
}
impl WireDoc for Completion {
    const FORMAT: &'static str = "brix.world.completion@1";
}

#[derive(Clone, Debug)]
pub enum Plot {
    Ready(Plan),
    Satisfied(Completion),
    Blocked {
        residual: Vec<Blocker>,
    },
    /// Operator-key null classes with no binding (F3 `Plot::NeedsBindings`).
    NeedsBindings {
        open: Vec<NullClass>,
    },
    /// A genuine contradiction: the chase stopped at its first clash. The
    /// verified log carries the clash event with BOTH origins and whether it
    /// depends on operator inputs or retained foreign rows (`under_inputs`).
    Contradicted {
        log: MigrateLog,
        contradiction: Contradiction,
    },
}

/// Chase the origin-pin source obligations (`source -> successor` TGDs). With
/// `supplied`, replay that log instead (independent scan engine) and require it
/// to be saturated and equal to the production chase.
fn origin_chase(
    ctx: &Ctx,
    goal: &Goal,
    inputs: &Inputs,
    supplied: Option<&ReadOnlyLog>,
    meter: &mut Meter,
) -> Result<Run<ChaseRecord>, ExecError> {
    pin_chase(ctx, inputs, goal.origin, supplied, meter)
}

/// The same chase for any enrolled pin: that pin's source obligations only,
/// read from that pin's rows, so every enrolled source observation has its
/// own canonical, replayable log (F3 source-obligation events).
fn pin_chase(
    ctx: &Ctx,
    inputs: &Inputs,
    chase_pin: Pin,
    supplied: Option<&ReadOnlyLog>,
    meter: &mut Meter,
) -> Result<Run<ChaseRecord>, ExecError> {
    let cat = ctx.store.catalogue();
    let mut target = Vec::new();
    for ob in inputs.obligations.iter().filter(|o| o.pin == chase_pin) {
        target.push(ReadOnlyTgd {
            body: one_row("source", const_atom(cat, &ob.source, &ob.source_fields)?),
            head: one_row(
                "successor",
                const_atom(cat, &ob.successor, &ob.successor_fields)?,
            ),
            exists: Default::default(),
        });
    }
    let spec = ReadOnlySpec {
        target,
        denials: Vec::new(),
        equalities: Vec::new(),
    };
    let checked = match admit_read_only_spec(cat, spec.clone(), meter)? {
        Run::Finished(c) => c,
        Run::Unfinished(stop) => {
            return Ok(Run::Unfinished(with_cursor(
                stop,
                Phase::Admission,
                &ctx.goal_ref,
            )))
        }
    };
    let rgoal = ReadOnlyGoal {
        pin: chase_pin,
        ids: ctx.ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: checked.digest(),
        },
    };
    let result = match supplied {
        None => read_only_chase(&ctx.store, &rgoal, &checked, meter)?,
        Some(log) => verify_read_only_log(&ctx.store, &rgoal, &checked, log, meter)?,
    };
    let result = match result {
        Run::Finished(r) => r,
        Run::Unfinished(stop) => {
            return Ok(Run::Unfinished(with_cursor(
                stop,
                Phase::TargetBody,
                &ctx.goal_ref,
            )))
        }
    };
    if result.finish != ReadOnlyFinish::Satisfied {
        return Err(ExecError::Refused("origin chase is not saturated".into()));
    }
    Ok(Run::Finished(ChaseRecord {
        spec,
        log: result.log,
    }))
}

/// A plan re-derived from the expected intent. Only `verify_plan` makes one.
#[derive(Clone, Debug)]
pub struct VerifiedPlan {
    plan: Plan,
    id: D,
}

impl VerifiedPlan {
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn id(&self) -> D {
        self.id
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn stop_at(limit: Limit, phase: Phase, goal: &Ref) -> Stop {
    stop_with(
        limit,
        Vec::new(),
        vec![Cursor {
            phase,
            scope: WorkScope::Whole {
                input: goal.clone(),
            },
        }],
    )
}

fn with_cursor(mut stop: Stop, phase: Phase, goal: &Ref) -> Stop {
    if stop.unsearched.is_empty() {
        stop.unsearched.push(Cursor {
            phase,
            scope: WorkScope::Whole {
                input: goal.clone(),
            },
        });
    }
    stop
}

struct Ctx {
    store: PinnedStore,
    ids: WorldIds,
    goal_ref: Ref,
}

fn open(root: &Path, goal: &Goal) -> Result<Ctx, ExecError> {
    goal.validate()?;
    let (store, ids) = PinnedStore::open_proof_world(root)?;
    // Typed constraint admission on every entry (plot, finish, verify, execute):
    // a misspelled field is an error, not an absent match (Astra r2 B07).
    goal.spec.check_typed(store.catalogue())?;
    Ok(Ctx {
        store,
        ids,
        goal_ref: goal.goal_ref()?,
    })
}

fn scan(ctx: &Ctx, pin: Pin, meter: &mut Meter) -> Result<Run<Rows>, ExecError> {
    match scan_at(&ctx.store, pin, &ctx.ids, meter) {
        Ok(Run::Finished(instance)) => Ok(Run::Finished(instance.rows().clone())),
        Ok(Run::Unfinished(stop)) => Ok(Run::Unfinished(with_cursor(
            stop,
            Phase::Scan,
            &ctx.goal_ref,
        ))),
        Err(_) => Err(InputError::new(
            "$.pin",
            "pinned rows failed authentication or catalogue validation",
        )
        .into()),
    }
}

/// The authenticated rows of the proof world at the exact `pin` (read-only).
pub fn rows_at(root: &Path, pin: Pin, meter: &mut Meter) -> Result<Run<Rows>, ExecError> {
    let (store, ids) = PinnedStore::open_proof_world(root)?;
    let ctx = Ctx {
        store,
        ids,
        goal_ref: Ref {
            format: "brix.world.rows-at@1".into(),
            digest: rows_digest(&Rows::new()),
        },
    };
    scan(&ctx, pin, meter)
}

macro_rules! finished {
    ($run:expr) => {
        match $run {
            Run::Finished(value) => value,
            Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
        }
    };
}

struct Inputs {
    obligations: Vec<super::plot::Obligation>,
    frame: Rows,
    now: Rows,
    origin: Rows,
    resolved: Vec<Resolved>,
    /// The operator bindings of the validated intent (one per typed class).
    bindings: Vec<Bind>,
    migration: Option<MigrateOut>,
}

/// The intent half of the inputs: bindings, adoption refs and the retained
/// adoption documents those refs address.
#[derive(Clone, Copy)]
struct Assign<'a> {
    bindings: &'a [Bind],
    adoptions: &'a [Ref],
    docs: &'a [AdoptionDoc],
}

fn sorted_docs(docs: &[AdoptionDoc]) -> Vec<AdoptionDoc> {
    let mut v = docs.to_vec();
    v.sort_by_key(|d| doc_ref(d).map(|r| r.digest).ok());
    v
}

fn refused<T>(why: impl Into<String>) -> Result<T, ExecError> {
    Err(ExecError::Refused(why.into()))
}

/// The honest frontier of a stop inside the constraint phase: the last
/// consistent checkpoint (the partial log, content addressed) and the
/// constraint (with its rule) that was left unexamined.
pub(super) fn constraint_stop(
    limit: Limit,
    phase: Phase,
    constraint: Option<D>,
    partial: &MigrateLog,
    goal: &Ref,
    (cat, spec_goal, now): (&super::Catalogue, &Goal, &Rows),
) -> Result<Stop, ExecError> {
    let mut stop = stop_at(limit, phase, goal);
    stop.checkpoint = Some(doc_ref(partial)?);
    let mut known = Known::default();
    witness::migration_log(&mut known, cat, spec_goal, now, partial)?;
    known.report(&mut stop);
    if let Some(constraint) = constraint {
        stop.unsearched.push(Cursor {
            phase,
            scope: WorkScope::Subtree {
                at: crate::world::transition_contract::Point::Published(partial.current),
                constraint,
                prefix: Default::default(),
                label: format!("after-event-{}", partial.events.len()),
                first_key: None,
            },
        });
    }
    Ok(stop)
}

fn mig_unfinished<T>(
    e: MigrateError,
    ctx: &Ctx,
    (goal, now): (&Goal, &Rows),
    phase: Phase,
) -> Result<Run<T>, ExecError> {
    match e {
        MigrateError::Limit(limit) => Ok(Run::Unfinished(stop_at(limit, phase, &ctx.goal_ref))),
        MigrateError::Stopped {
            limit,
            phase,
            constraint,
            partial,
        } => Ok(Run::Unfinished(constraint_stop(
            limit,
            phase,
            constraint,
            &partial,
            &ctx.goal_ref,
            (ctx.store.catalogue(), goal, now),
        )?)),
        MigrateError::Input(why) => refused(why),
    }
}

/// Verify the adoption chain independently (AR-9): canonical ref list, each
/// document hashes to its ref, the goal is ours, `base` is an ancestor of
/// `target` on the admitted branch and not before `dest_origin`, the prior
/// adoption list is strictly shorter and itself verified, and replaying the
/// chase at `base` under the *prior* assignments reproduces the document's
/// log and fires exactly the adopted birth class.
#[allow(clippy::too_many_arguments)]
fn resolve_adoptions(
    ctx: &Ctx,
    goal: &Goal,
    refs: &[Ref],
    docs: &[AdoptionDoc],
    target: Pin,
    origin_rows: &Rows,
    replace: (&Rows, &[super::plot::Obligation]),
    meter: &mut Meter,
) -> Result<Run<Vec<Resolved>>, ExecError> {
    if refs.windows(2).any(|w| w[0].digest >= w[1].digest) {
        return refused("adoptions must be unique and in canonical digest order");
    }
    let mut out: Vec<Resolved> = Vec::new();
    for r in refs {
        if r.format != ADOPTION_FORMAT {
            return refused("adoption ref has the wrong format");
        }
        let mut hit = docs.iter().filter(|d| doc_ref(*d).ok().as_ref() == Some(r));
        let (Some(doc), None) = (hit.next(), hit.next()) else {
            return refused("adoption document is missing or ambiguous");
        };
        if doc.goal != ctx.goal_ref {
            return refused("adoption belongs to another goal");
        }
        if doc.prior_adoptions.len() >= refs.len() {
            return refused("adoption chain is not strictly shorter");
        }
        for (lo, hi) in [(goal.dest_origin, doc.base), (doc.base, target)] {
            if let Run::Unfinished(stop) = ctx.store.verify_proof_history(lo, hi, meter)? {
                return Ok(Run::Unfinished(with_cursor(
                    stop,
                    Phase::Scan,
                    &ctx.goal_ref,
                )));
            }
        }
        let prior = finished!(resolve_adoptions(
            ctx,
            goal,
            &doc.prior_adoptions,
            docs,
            doc.base,
            origin_rows,
            replace,
            meter
        )?);
        let (frame, obligations) = replace;
        let base_rows = finished!(scan(ctx, doc.base, meter)?);
        let base_rows = comparison_state(
            ctx.store.catalogue().schema(),
            goal,
            obligations,
            frame,
            &base_rows,
        );
        let input = ChaseInput {
            refutation_profile: goal.spec.refutation_profile,
            target_births: goal.spec.target_births,
            egd_order: goal.spec.egd_order,
            schema: ctx.store.catalogue().schema(),
            st: &goal.spec.st,
            origin: origin_rows,
            dest: &base_rows,
            bindings: &doc.prior_bindings,
            adoptions: &prior,
            goal: ctx.goal_ref.clone(),
            current: doc.base,
            adoption_refs: &doc.prior_adoptions,
            constraints: goal.spec.constraints(),
        };
        let replay = match migrate_chase(&input, meter) {
            Ok(o) => o,
            Err(e) => {
                let run = mig_unfinished(e, ctx, (goal, &base_rows), Phase::TargetBody)?;
                return Ok(witness::at_another_pin(run));
            }
        };
        if doc_ref(&replay.log)? != doc.log {
            return refused("adoption's historical log does not replay at its base");
        }
        let fired = replay
            .log
            .events
            .iter()
            .any(|e| matches!(e, MEvent::Fire { birth, .. } if *birth == doc.birth));
        if !fired || doc.requested_value.is_empty() {
            return refused("adoption's birth class did not fire at its base");
        }
        out.push(Resolved {
            birth: doc.birth,
            value: doc.requested_value.clone(),
            adoption: r.clone(),
        });
    }
    out.sort_by_key(|r| r.birth);
    Ok(Run::Finished(out))
}

fn reachable_docs(refs: &[Ref], docs: &[AdoptionDoc]) -> usize {
    let mut seen: BTreeSet<D> = BTreeSet::new();
    let mut work: Vec<Ref> = refs.to_vec();
    while let Some(r) = work.pop() {
        if let Some(d) = docs.iter().find(|d| doc_ref(*d).ok().as_ref() == Some(&r)) {
            if seen.insert(r.digest) {
                work.extend(d.prior_adoptions.iter().cloned());
            }
        }
    }
    seen.len()
}

/// THE one derivation of the comparison state (Astra r3 R09): planning,
/// `verify_plan`, adoption replay and standalone `verify_migration_log` all
/// call this, so no verifier judges a different state than the planner.
///
/// The destination the migration chase runs over: the retained current rows
/// with the goal's own required replacements already applied (Astra r2 B16).
/// Released sources, retired directives and rewired victims are gone, the exact
/// successors stand and revisions hold. A mandatory replacement that is still
/// pending is therefore not a violation of a target constraint, so a spec
/// denial or EGD is judged on the candidate the plan reaches, never on a
/// transient intermediate world. Foreign rows are kept, and a row that is
/// foreign-edited or occupied is left as found for `derive_target_with` to
/// block on.
fn comparison_state(
    schema: &crate::world::transition_preview::Schema,
    goal: &Goal,
    obligations: &[super::plot::Obligation],
    frame: &Rows,
    now: &Rows,
) -> Rows {
    let mut rows = now.clone();
    for row in goal.spec.retired_rows(schema, frame) {
        rows.remove(&row);
    }
    for rewire in &goal.spec.rewires {
        rows.remove(&rewire.victim);
    }
    for ob in obligations {
        if now.get(&ob.source) == Some(&ob.source_fields) {
            rows.remove(&ob.source);
        }
        rows.entry(ob.successor.clone())
            .or_insert_with(|| ob.successor_fields.clone());
    }
    for rev in &goal.spec.revise {
        if let Some(fields) = rows.get_mut(&rev.row) {
            fields.extend(rev.set.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    rows
}

/// Read every retained snapshot: each source pin, the destination frame and
/// the current pin, each exactly once. With `chase`, run the migration chase
/// at `now` as well.
fn read_inputs(
    ctx: &Ctx,
    goal: &Goal,
    now: Pin,
    assign: Assign,
    chase: bool,
    meter: &mut Meter,
    known: &mut Known,
) -> Result<Run<Inputs>, ExecError> {
    // The journal must contain origin and dest_origin as ancestors of `now`.
    for pin in [goal.origin, goal.dest_origin] {
        let history = ctx.store.verify_proof_history(pin, now, meter)?;
        if let Run::Unfinished(stop) = history {
            return Ok(Run::Unfinished(with_cursor(
                stop,
                Phase::Scan,
                &ctx.goal_ref,
            )));
        }
    }
    let mut cache: Vec<(Pin, Rows)> = Vec::new();
    let mut need: Vec<Pin> = goal.source_pins();
    need.push(goal.dest_origin);
    need.push(now);
    for pin in need {
        if cache.iter().any(|(p, _)| *p == pin) {
            continue;
        }
        let rows = finished!(scan(ctx, pin, meter)?);
        cache.push((pin, rows));
    }
    let rows_of = |pin: Pin| {
        cache
            .iter()
            .find(|(p, _)| *p == pin)
            .map(|(_, r)| r.clone())
            .unwrap_or_default()
    };
    let sources: Vec<(Pin, Rows)> = goal
        .source_pins()
        .into_iter()
        .map(|p| (p, rows_of(p)))
        .collect();
    let obs = match obligations(ctx.store.catalogue().schema(), goal, &sources, meter) {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(e.into()),
        Err(limit) => {
            return Ok(Run::Unfinished(stop_at(
                limit,
                Phase::SourceBody,
                &ctx.goal_ref,
            )))
        }
    };
    let origin = rows_of(goal.origin);
    let now_rows = rows_of(now);
    let frame = rows_of(goal.dest_origin);
    // A retained source row whose successor is not there yet is still owed.
    for ob in &obs {
        if now_rows.get(&ob.successor) != Some(&ob.successor_fields) {
            known.obligation(witness::successor(ctx.store.catalogue(), ob)?);
        }
    }
    let mut resolved = Vec::new();
    let mut migration = None;
    // Checked for every goal: a document nothing references is never verified,
    // so it must not be retained beside one that has no source rules either.
    if reachable_docs(assign.adoptions, assign.docs) != assign.docs.len() {
        return refused("unreferenced adoption document");
    }
    if goal.spec.st.is_empty() {
        reject_bindings(assign.bindings)?;
        if !assign.adoptions.is_empty() {
            return refused("adoption names a null class this goal does not have");
        }
    } else {
        resolved = finished!(resolve_adoptions(
            ctx,
            goal,
            assign.adoptions,
            assign.docs,
            now,
            &origin,
            (&frame, &obs),
            meter
        )?);
        if let Err(why) = goal
            .spec
            .constraints()
            .check_relations(&|r| ctx.store.catalogue().schema().relations.contains_key(r))
        {
            return refused(why);
        }
        let trigs = match triggers(&goal.spec.st, &origin) {
            Ok(t) => t,
            Err(e) => return mig_unfinished(e, ctx, (goal, &now_rows), Phase::SourceBody),
        };
        let (classes, rels) = class_tables(&goal.spec.st, &trigs);
        if let Err(why) = check_assignment(&classes, &rels, assign.bindings, &resolved) {
            return refused(why);
        }
        if chase {
            let dest = comparison_state(
                ctx.store.catalogue().schema(),
                goal,
                &obs,
                &frame,
                &now_rows,
            );
            let input = ChaseInput {
                refutation_profile: goal.spec.refutation_profile,
                target_births: goal.spec.target_births,
                egd_order: goal.spec.egd_order,
                schema: ctx.store.catalogue().schema(),
                st: &goal.spec.st,
                origin: &origin,
                dest: &dest,
                bindings: assign.bindings,
                adoptions: &resolved,
                goal: ctx.goal_ref.clone(),
                current: now,
                adoption_refs: assign.adoptions,
                constraints: goal.spec.constraints(),
            };
            let out = match migrate_chase(&input, meter) {
                Ok(o) => o,
                Err(e) => return mig_unfinished(e, ctx, (goal, &now_rows), Phase::TargetBody),
            };
            witness::migration_log(known, ctx.store.catalogue(), goal, &now_rows, &out.log)?;
            migration = Some(out);
        }
    }
    Ok(Run::Finished(Inputs {
        obligations: obs,
        frame,
        now: now_rows,
        origin,
        resolved,
        bindings: assign.bindings.to_vec(),
        migration,
    }))
}

pub(super) fn const_atom(
    cat: &super::Catalogue,
    id: &crate::world::transition_preview::RowId,
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<Atom, ExecError> {
    let sorts = cat
        .value_fields(&id.relation)
        .ok_or_else(|| ExecError::Refused("relation outside the catalogue".into()))?;
    let bad = |e: String| ExecError::Input(InputError::new("$.finish", e));
    let key =
        Const::new(cat.key_sort(&id.relation), id.key.clone()).map_err(|e| bad(e.to_string()))?;
    let mut out = std::collections::BTreeMap::new();
    for (f, v) in fields {
        let sort = sorts.get(f).ok_or_else(|| bad("undeclared field".into()))?;
        out.insert(
            f.clone(),
            Term::Const(Const::new(sort.clone(), v.clone()).map_err(|e| bad(e.to_string()))?),
        );
    }
    Ok(Atom {
        relation: id.relation.clone(),
        key: Term::Const(key),
        fields: out,
    })
}

fn one_row(label: &str, atom: Atom) -> crate::world::transition_contract::Pattern {
    crate::world::transition_contract::Pattern {
        vars: Default::default(),
        rows: std::collections::BTreeMap::from([(label.to_owned(), atom)]),
        tests: Default::default(),
    }
}

/// The read-only goal the publisher and verifier recompute on the staged
/// final rows (V-10): every exact successor follows from its retained
/// replacement target, no victim row exists, and nothing references a victim.
/// (Frame preservation is not expressible as a read-only constraint; it stays
/// in plan derivation and `check_goal`.)
fn build_finish_spec(ctx: &Ctx, goal: &Goal, inputs: &Inputs) -> Result<ReadOnlySpec, ExecError> {
    let cat = ctx.store.catalogue();
    let mut target = Vec::new();
    let mut denials = Vec::new();
    // Spec lists are sets, and the retained goal stores them sorted. Deriving
    // in declaration order would give the publisher a spec that its own
    // replay, which decodes the stored goal, could not reproduce.
    let rewires: BTreeSet<_> = goal.spec.rewires.iter().collect();
    let revise: BTreeSet<_> = goal.spec.revise.iter().collect();
    for ob in &inputs.obligations {
        for into in &ob.intos {
            let Some(into_fields) = inputs.now.get(into) else {
                return Err(ExecError::Refused("replacement row is absent".into()));
            };
            target.push(ReadOnlyTgd {
                body: one_row("body", const_atom(cat, into, into_fields)?),
                head: one_row(
                    "head",
                    const_atom(cat, &ob.successor, &ob.successor_fields)?,
                ),
                exists: Default::default(),
            });
        }
    }
    for rewire in rewires {
        denials.push(one_row(
            "victim",
            const_atom(cat, &rewire.victim, &Default::default())?,
        ));
        let schema = cat.schema();
        for (rel_name, rel) in &schema.relations {
            for (arrow, t) in &rel.arrows {
                if *t != rewire.victim.relation {
                    continue;
                }
                let sorts = cat.value_fields(rel_name).unwrap_or_default();
                let sort = sorts
                    .get(arrow)
                    .cloned()
                    .ok_or_else(|| ExecError::Refused("arrow sort".into()))?;
                let value = Const::new(sort, rewire.victim.key.clone())
                    .map_err(|e| ExecError::Input(InputError::new("$.finish", e.to_string())))?;
                let mut p = one_row(
                    "ref",
                    Atom {
                        relation: rel_name.clone(),
                        key: Term::Var("k".into()),
                        fields: std::collections::BTreeMap::from([(
                            arrow.clone(),
                            Term::Const(value),
                        )]),
                    },
                );
                p.vars.insert("k".into(), cat.key_sort(rel_name));
                denials.push(p);
            }
        }
    }
    for row in goal.spec.retired_rows(cat.schema(), &inputs.frame) {
        denials.push(one_row(
            "directive",
            const_atom(cat, &row, &Default::default())?,
        ));
    }
    for rev in &revise {
        // A revised row, wherever it stands, holds every revised attribute: the
        // finish spec itself carries the revision, so a request that reaches a
        // different value fails the read-only check even when its caller omits
        // the final-goal obligations (Astra r2 B02).
        target.push(ReadOnlyTgd {
            body: one_row("body", const_atom(cat, &rev.row, &Default::default())?),
            head: one_row("head", const_atom(cat, &rev.row, &rev.set)?),
            exists: Default::default(),
        });
    }
    for rev in &revise {
        // The old value of every revised attribute must be gone from the row.
        let Some(original) = inputs.frame.get(&rev.row) else {
            return Err(ExecError::Refused("revised row is absent".into()));
        };
        for (field, new) in &rev.set {
            if original.get(field) == Some(new) {
                continue;
            }
            if let Some(old) = original.get(field) {
                denials.push(one_row(
                    "stale",
                    const_atom(
                        cat,
                        &rev.row,
                        &std::collections::BTreeMap::from([(field.clone(), old.clone())]),
                    )?,
                ));
            }
        }
    }
    if let Some(mig) = &inputs.migration {
        // Every demanded atom (fired, merged or adopted) follows from its
        // retained source row. A satisfied-by-witness trigger is left to
        // `check_goal`'s generic witness item.
        let demanded: std::collections::BTreeMap<&RowId, &Demanded> =
            mig.demanded.iter().map(|d| (&d.id, d)).collect();
        for ev in &mig.log.events {
            let (source, row) = match ev {
                MEvent::Fire { source, row, .. }
                | MEvent::Adopted { source, row, .. }
                | MEvent::Merge { source, row, .. } => (source, row),
                _ => continue,
            };
            let (Some(d), Some(src_fields)) = (demanded.get(row), inputs.origin.get(source)) else {
                continue;
            };
            target.push(ReadOnlyTgd {
                body: one_row("body", const_atom(cat, source, src_fields)?),
                head: one_row("head", const_atom(cat, &d.id, &d.fields)?),
                exists: Default::default(),
            });
        }
    }
    target.sort_by_key(|t| doc_digest(&t.head).ok());
    target.dedup_by_key(|t| doc_digest(&t.head).ok().zip(doc_digest(&t.body).ok()));
    Ok(ReadOnlySpec {
        target,
        denials,
        equalities: Vec::new(),
    })
}

/// The full goal constraints a final world must satisfy, built from the goal
/// and the inputs only (never from the planner's diff).
fn final_goal(
    schema: &crate::world::transition_preview::Schema,
    goal: &Goal,
    inputs: &Inputs,
) -> Result<FinalGoal, MigrateError> {
    let cons = goal.spec.constraints();
    // Unconditional ground obligations, derived from the pinned inputs alone.
    let victims: BTreeSet<_> = goal.spec.rewires.iter().map(|r| r.victim.clone()).collect();
    let sources: BTreeSet<_> = inputs
        .obligations
        .iter()
        .map(|o| o.source.clone())
        .collect();
    let revised: BTreeSet<_> = goal.spec.revise.iter().map(|r| r.row.clone()).collect();
    let retiring = goal.spec.retired_rows(schema, &inputs.frame);
    let frame: Vec<FinalRow> = inputs
        .frame
        .iter()
        .filter(|(id, _)| {
            !sources.contains(*id)
                && !victims.contains(*id)
                && !revised.contains(*id)
                && !retiring.contains(*id)
        })
        .map(|(id, fields)| FinalRow {
            relation: id.relation.clone(),
            key: id.key.clone(),
            fields: Some(fields.clone()),
        })
        .collect();
    let mut absent: Vec<FinalAbsent> = Vec::new();
    for v in &victims {
        absent.push(FinalAbsent {
            item: format!("retired:{}/{}", v.relation, v.key),
            relation: v.relation.clone(),
            key: v.key.clone(),
        });
    }
    for r in &retiring {
        absent.push(FinalAbsent {
            item: format!("retired-directive:{}/{}", r.relation, r.key),
            relation: r.relation.clone(),
            key: r.key.clone(),
        });
    }
    let mut present: Vec<FinalPresent> = Vec::new();
    for ob in &inputs.obligations {
        present.push(FinalPresent {
            item: format!("successor:{}/{}", ob.successor.relation, ob.successor.key),
            relation: ob.successor.relation.clone(),
            key: ob.successor.key.clone(),
            fields: ob.successor_fields.clone(),
        });
        absent.push(FinalAbsent {
            item: format!("source-released:{}/{}", ob.source.relation, ob.source.key),
            relation: ob.source.relation.clone(),
            key: ob.source.key.clone(),
        });
    }
    absent.sort_by(|a, b| a.item.cmp(&b.item));
    absent.dedup();
    present.sort_by(|a, b| a.item.cmp(&b.item));
    present.dedup();
    let mut revisions: Vec<FinalRow> = goal
        .spec
        .revise
        .iter()
        .map(|rev| FinalRow {
            relation: rev.row.relation.clone(),
            key: rev.row.key.clone(),
            fields: inputs.frame.get(&rev.row).map(|original| {
                let mut want = original.clone();
                want.extend(rev.set.iter().map(|(k, v)| (k.clone(), v.clone())));
                want
            }),
        })
        .collect();
    revisions.sort_by(|a, b| (&a.relation, &a.key).cmp(&(&b.relation, &b.key)));
    let mut st = Vec::new();
    if !goal.spec.st.is_empty() {
        for t in triggers(&goal.spec.st, &inputs.origin)? {
            let tgd = &goal.spec.st[t.tgd];
            if let Some(a) = inputs.resolved.iter().find(|a| a.birth == t.birth) {
                st.push(FinalSt {
                    item: format!("adopted:{}/{}", tgd.head_relation, a.value),
                    relation: tgd.head_relation.clone(),
                    key: Some(a.value.clone()),
                    head: t.head.clone(),
                });
            } else if let Some(b) = inputs.bindings.iter().find(|b| b.null.birth == t.birth) {
                // A validated operator assignment fixes the class's key, so the
                // generic witness of an unrelated row cannot stand in for it.
                st.push(FinalSt {
                    item: format!("bound:{}/{}", tgd.head_relation, b.value.text),
                    relation: tgd.head_relation.clone(),
                    key: Some(b.value.text.clone()),
                    head: t.head.clone(),
                });
            } else {
                st.push(FinalSt {
                    item: format!("st:{}/{}/{}", tgd.name, t.source.relation, t.source.key),
                    relation: tgd.head_relation.clone(),
                    key: t.key.clone(),
                    head: t.head.clone(),
                });
            }
        }
    }
    // Canonical order: the goal document is retained and decoded (where its
    // constraint lists may be re-ordered), so the derived obligations are
    // sorted to compare equal across publish and replay.
    let mut tgds = cons.tgds.to_vec();
    tgds.sort();
    let mut egds = cons.egds.to_vec();
    egds.sort();
    let mut denials = cons.denials.to_vec();
    denials.sort();
    Ok(FinalGoal {
        tgds,
        egds,
        denials,
        revisions,
        st,
        frame,
        absent,
        present,
        intent: None,
    })
}

/// The finish spec for `goal` as published at `now` (inputs read at `now`).
pub fn finish_spec(
    root: &Path,
    goal: &Goal,
    now: Pin,
    meter: &mut Meter,
) -> Result<Run<ReadOnlySpec>, ExecError> {
    let none = Assign {
        bindings: &[],
        adoptions: &[],
        docs: &[],
    };
    Ok(match finish_spec_assigned(root, goal, now, none, meter)? {
        Run::Finished((spec, _)) => Run::Finished(spec),
        Run::Unfinished(stop) => Run::Unfinished(stop),
    })
}

fn finish_spec_assigned(
    root: &Path,
    goal: &Goal,
    now: Pin,
    assign: Assign,
    meter: &mut Meter,
) -> Result<Run<(ReadOnlySpec, FinalGoal)>, ExecError> {
    let mut known = Known::default();
    let run = finish_spec_known(root, goal, now, assign, meter, &mut known)?;
    Ok(known.attach(run))
}

fn finish_spec_known(
    root: &Path,
    goal: &Goal,
    now: Pin,
    assign: Assign,
    meter: &mut Meter,
    known: &mut Known,
) -> Result<Run<(ReadOnlySpec, FinalGoal)>, ExecError> {
    let ctx = open(root, goal)?;
    let inputs = finished!(read_inputs(&ctx, goal, now, assign, true, meter, known)?);
    let fg = match final_goal(ctx.store.catalogue().schema(), goal, &inputs) {
        Ok(f) => f,
        Err(e) => return mig_unfinished(e, &ctx, (goal, &inputs.now), Phase::Finish),
    };
    Ok(Run::Finished((build_finish_spec(&ctx, goal, &inputs)?, fg)))
}

/// The finish spec and the full final obligations a goal-carrying request must
/// equal when published with parent `base` (independent re-derivation).
pub fn derive_finish(
    root: &Path,
    goal: &Goal,
    base: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
) -> Result<Run<(ReadOnlySpec, FinalGoal)>, ExecError> {
    if intent.goal != goal.goal_ref()? {
        return refused("intent names another goal");
    }
    let assign = Assign {
        bindings: &intent.bindings,
        adoptions: &intent.adoptions,
        docs,
    };
    finish_spec_assigned(root, goal, base, assign, meter)
}

/// Validate a retained intent at `base`: the goal document hashes to the
/// intent's goal, its pins are ancestors of `base`, and the bindings and
/// adoption chain are consistent with the goal's classes.
pub fn verify_intent(
    root: &Path,
    goal: &Goal,
    base: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
) -> Result<Run<()>, ExecError> {
    if intent.goal != goal.goal_ref()? {
        return refused("intent names another goal");
    }
    let ctx = open(root, goal)?;
    let assign = Assign {
        bindings: &intent.bindings,
        adoptions: &intent.adoptions,
        docs,
    };
    let mut known = Known::default();
    let run = read_inputs(&ctx, goal, base, assign, false, meter, &mut known)?;
    let run = match run {
        Run::Finished(_) => Run::Finished(()),
        Run::Unfinished(stop) => Run::Unfinished(stop),
    };
    Ok(known.attach(run))
}

fn apply_logic(rows: &mut Rows, rule: &Rule) {
    for id in rule
        .left
        .keys()
        .filter(|i| !rule.interface.contains_key(*i))
    {
        rows.remove(id);
    }
    for (id, f) in rule
        .right
        .iter()
        .filter(|(i, _)| !rule.interface.contains_key(*i))
    {
        rows.insert(id.clone(), f.clone());
    }
}

fn reject_bindings(binds: &[Bind]) -> Result<(), ExecError> {
    if binds.is_empty() {
        Ok(())
    } else {
        Err(ExecError::Refused(
            "binding names a null class this goal does not have".into(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Simulation of unit trials: preview at the simulated parent, publish only in
// a scratch copy of the world, never in the real one.
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SimNode {
    root: PathBuf,
    base: Base,
    /// The rows here, when no world holds them: an undecided unit led to them,
    /// and such a unit is not published even in a scratch copy. `base` then
    /// only names them.
    rows: Option<Rc<Rows>>,
    _keep: Option<Rc<Scratch>>,
}

impl SimNode {
    /// The node after a unit that ends at `rows` and is not published.
    fn unpublished(&self, rows: Rows) -> Self {
        Self {
            root: self.root.clone(),
            base: Base {
                revision_seq: self.base.revision_seq + 1,
                revision_digest: rows_digest(&rows),
                ..self.base
            },
            rows: Some(Rc::new(rows)),
            _keep: self._keep.clone(),
        }
    }
}

struct WorldSim {
    root: PathBuf,
    base: Base,
    budget: Budget,
    counter: u64,
    scratch_root: PathBuf,
    finish: ReadOnlySpec,
    final_goal: FinalGoal,
}

/// Copy a world, except the journal files `skip` names. The node store copies its own part,
/// since another process may be merging packs in a live world.
fn copy_world(
    from: &Path,
    to: &Path,
    skip: &dyn Fn(&std::ffi::OsStr) -> bool,
) -> std::io::Result<()> {
    fn copy(
        from: &Path,
        to: &Path,
        depth: usize,
        journal: bool,
        skip: &dyn Fn(&std::ffi::OsStr) -> bool,
    ) -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            let target = to.join(&name);
            if entry.file_type()?.is_dir() {
                if depth == 0 && name == "objects" {
                    soc_core::store::FileNodeStore::open_read_only_lazy(from)?.copy_to(to)?;
                } else {
                    let journal = journal || name == "revisions" || name == "receipts";
                    copy(&entry.path(), &target, depth + 1, journal, skip)?;
                }
            } else if !(journal && skip(&name)) {
                std::fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    copy(from, to, 0, false, skip)
}

/// The leading revision number of a journal file name (`3.json`, `3.transition`,
/// `.3.tmp`), if it has one.
fn journal_seq(name: &std::ffi::OsStr) -> Option<u64> {
    let name = name.to_str()?.trim_start_matches('.');
    let digits: String = name.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Why the journal filter matters (review of slice 5b): the live checked writer
/// publishes a revision with tmp-write + `rename`, which replaces a file already
/// at the next sequence number. That is deliberate crash recovery: a file
/// beyond HEAD is an orphan of an interrupted publish (HEAD is renamed last), so
/// a committed revision can never sit above HEAD in the live world and the live
/// writer cannot clobber one. In a scratch copy the filter is what makes that
/// true: without it a later FOREIGN revision/receipt would sit above the
/// rewound HEAD and the simulated unit would silently replace it. The filter is
/// therefore pinned by `historical_world_drops_every_journal_file_after_the_pin`.
///
/// A scratch copy of the world rewound to the authenticated historical `pin`:
/// every journal file after the pin is left out and HEAD names the pin. The pin
/// must already be verified on the journal of the live world. The live world is
/// only read.
fn historical_world(root: &Path, pin: Pin, into: &Path) -> std::io::Result<()> {
    copy_world(root, into, &|name| {
        journal_seq(name).is_some_and(|seq| seq > pin.revision_seq)
    })?;
    std::fs::write(
        into.join("HEAD"),
        format!("{} {}\n", pin.revision_seq, pin.revision_digest.to_hex()),
    )
}

impl Simulator for WorldSim {
    type Node = SimNode;
    fn root(&mut self) -> SimNode {
        SimNode {
            root: self.root.clone(),
            base: self.base,
            rows: None,
            _keep: None,
        }
    }
    fn trial(
        &mut self,
        parent: &SimNode,
        unit: &[StepDto],
        last: bool,
    ) -> Result<Trial<SimNode>, SimError> {
        // A scratch key must be absent from the (copied) live journal: a
        // history that already uses `sim/N` must not read as an idempotency
        // conflict, nor turn a feasible plan into infeasibility (Astra r2 B17).
        let key = {
            let world = crate::world::WorldSession::open_transition_for_views(&parent.root)
                .map_err(|e| SimError::Failed(e.to_string()))?;
            loop {
                self.counter += 1;
                let key = format!("sim/{}", self.counter);
                match world.transition_lookup(&key) {
                    Ok(None) => break key,
                    Ok(Some(_)) => continue,
                    Err(e) => return Err(SimError::Failed(e.to_string())),
                }
            }
        };
        let (request, after) = match v2::preview_trial(
            &parent.root,
            (parent.base, parent.rows.as_deref()),
            unit.to_vec(),
            &key,
            if last {
                Purpose::Finish {
                    spec: self.finish.clone(),
                    goal: self.final_goal.clone(),
                }
            } else {
                Purpose::Direct
            },
            self.budget,
        ) {
            Ok(checked) => checked,
            Err(v2::TrialError {
                undecided: Some(rows),
                ..
            }) => {
                let child = (!last).then(|| parent.unpublished(rows));
                return Ok(Trial::Undecided(child));
            }
            Err(v2::TrialError { error, reach, .. }) => {
                return match *error {
                    PreviewError::BudgetExceeded => Err(SimError::Limit(Limit::Work)),
                    PreviewError::PolicyDenied { .. }
                    | PreviewError::ProofViolated { .. }
                    | PreviewError::Blocked(_)
                    | PreviewError::KeyOccupied(_)
                    | PreviewError::MatchMismatch(_)
                    | PreviewError::InvalidFragment(_)
                    | PreviewError::InvalidInterface(_)
                    | PreviewError::ResultMismatch
                    | PreviewError::FinishViolated { .. } => Ok(Trial::Reject {
                        reason: format!("{error:?}"),
                        reach,
                    }),
                    PreviewError::World(e) => Err(SimError::Failed(e.to_string())),
                    e => Err(SimError::Fatal(format!("{e:?}"))),
                }
            }
        };
        if last {
            return Ok(Trial::Accept(None));
        }
        if parent.rows.is_some() {
            return Ok(Trial::Accept(Some(parent.unpublished(after))));
        }
        let dir = self.scratch_root.join(format!("n{}", self.counter));
        let scratch = Scratch::create(dir).map_err(|e| SimError::Failed(e.to_string()))?;
        let world = scratch.path().join("world");
        copy_world(&parent.root, &world, &|_| false)
            .map_err(|e| SimError::Failed(e.to_string()))?;
        // Applying costs more than the preview did: it also replays the unit.
        let receipt = v2::apply_unit(&world, &request, self.budget).map_err(|e| match e {
            PreviewError::BudgetExceeded => SimError::Limit(Limit::Work),
            e => SimError::Failed(format!("scratch apply: {e:?}")),
        })?;
        Ok(Trial::Accept(Some(SimNode {
            root: world,
            base: receipt.child,
            rows: None,
            _keep: Some(Rc::new(scratch)),
        })))
    }
}

// ---------------------------------------------------------------------------
// plot
// ---------------------------------------------------------------------------

fn check_refutation(
    ctx: &Ctx,
    goal: &Goal,
    origin: &Rows,
    log: &MigrateLog,
    meter: &mut Meter,
) -> Result<Run<()>, ExecError> {
    use super::refutation::{self, Error};
    match refutation::check(goal, origin, ctx.store.catalogue().schema(), log, meter) {
        Ok(()) => Ok(Run::Finished(())),
        #[cfg(feature = "lean-chase-refutation")]
        Err(Error::Limit(limit)) => Ok(Run::Unfinished(stop_at(
            limit,
            Phase::Equality,
            &ctx.goal_ref,
        ))),
        Err(Error::Refused(why)) => Err(ExecError::Refused(why.into())),
    }
}

/// Plot the next units from the exact pin `now`.
pub fn plot(
    root: &Path,
    goal: &Goal,
    now: Pin,
    binds: &[Bind],
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<Plot>, ExecError> {
    let intent = BoundIntent {
        goal: goal.goal_ref()?,
        bindings: binds.to_vec(),
        adoptions: Vec::new(),
    };
    plot_with(root, goal, now, &intent, &[], meter, budget)
}

/// `plot` under a full bound intent and its retained adoption documents.
pub fn plot_with(
    root: &Path,
    goal: &Goal,
    now: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<Plot>, ExecError> {
    let mut known = Known::default();
    let run = plot_known(root, goal, now, intent, docs, meter, budget, &mut known)?;
    Ok(known.attach(run))
}

#[allow(clippy::too_many_arguments)]
fn plot_known(
    root: &Path,
    goal: &Goal,
    now: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
    budget: Budget,
    known: &mut Known,
) -> Result<Run<Plot>, ExecError> {
    if intent.goal != goal.goal_ref()? {
        return refused("intent names another goal");
    }
    let binds = &intent.bindings;
    let assign = Assign {
        bindings: binds,
        adoptions: &intent.adoptions,
        docs,
    };
    let ctx = open(root, goal)?;
    if let Err(limit) = meter.charge(Limit::Work, 1) {
        return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &ctx.goal_ref)));
    }
    if !binds.is_empty()
        && goal
            .spec
            .target_tgds
            .iter()
            .any(|rule| !rule.exists.is_empty())
        && v2::finish_binding(root, now).ok() == Some(v2::FinishBinding::Goal(ctx.goal_ref.clone()))
    {
        if let Eligible::PublishedFinish(parent) =
            finished!(published_finish_gate(root, intent, now, meter)?)
        {
            if finished!(target_bindings_realized(
                &ctx, goal, parent, now, assign, meter
            )?) {
                // A fresh restricted chase would skip the already realized
                // target firings, so it cannot rediscover their birth IDs.
                if let Finish::Satisfied(check) =
                    finished!(check_goal_with(root, goal, now, intent, docs, meter)?)
                {
                    return Ok(Run::Finished(Plot::Satisfied(completion_at(
                        now, *check, docs,
                    ))));
                }
            }
        }
    }
    let inputs = finished!(read_inputs(&ctx, goal, now, assign, true, meter, known)?);
    let schema = ctx.store.catalogue().schema();
    let (demanded, open_classes, mig_conflicts): (&[Demanded], &[NullClass], &[MConflict]) =
        match &inputs.migration {
            Some(m) => (&m.demanded, &m.open, &m.conflicts),
            None => (&[], &[], &[]),
        };
    if let Some(mig) = &inputs.migration {
        if let Some(contradiction) = &mig.contradiction {
            finished!(check_refutation(
                &ctx,
                goal,
                &inputs.origin,
                &mig.log,
                meter
            )?);
            return Ok(Run::Finished(Plot::Contradicted {
                log: mig.log.clone(),
                contradiction: contradiction.clone(),
            }));
        }
        if !mig.denied.is_empty() {
            return Ok(Run::Finished(Plot::Blocked {
                residual: mig
                    .denied
                    .iter()
                    .map(|d| Blocker::Denied {
                        constraint: d.name.clone(),
                        witness: d.witness.clone(),
                    })
                    .collect(),
            }));
        }
    }
    if !open_classes.is_empty() {
        return Ok(Run::Finished(Plot::NeedsBindings {
            open: open_classes.to_vec(),
        }));
    }
    if !mig_conflicts.is_empty() {
        return Ok(Run::Finished(Plot::Blocked {
            residual: mig_conflicts
                .iter()
                .map(|c| Blocker::NullConflict {
                    row: c.row.clone(),
                    reason: c.reason.clone(),
                })
                .collect(),
        }));
    }
    let derived = match derive_target_with(
        schema,
        goal,
        &inputs.obligations,
        demanded,
        &inputs.frame,
        &inputs.now,
        meter,
    ) {
        Ok(d) => d,
        Err(limit) => return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &ctx.goal_ref))),
    };
    let target: GroundTarget = match derived {
        Derived::Blocked(residual) => return Ok(Run::Finished(Plot::Blocked { residual })),
        Derived::Target(t) => t,
    };
    // The planner judges the FINAL ground rows (revisions already applied)
    // against every goal constraint, independently of the diff and of the
    // pre-revision chase. A violated denial/EGD/TGD/revision/ST item blocks.
    {
        let fg = match final_goal(ctx.store.catalogue().schema(), goal, &inputs) {
            Ok(f) => f,
            Err(e) => return mig_unfinished(e, &ctx, (goal, &inputs.now), Phase::Plot),
        };
        match fg.violations(&target.rows, meter) {
            Ok(bad) if bad.is_empty() => {}
            Ok(bad) => {
                return Ok(Run::Finished(Plot::Blocked {
                    residual: bad
                        .into_iter()
                        .map(|reason| Blocker::Unit {
                            reason: format!("final rows violate {reason}"),
                        })
                        .collect(),
                }))
            }
            Err(limit) => return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &ctx.goal_ref))),
        }
    }
    let graph = match diff_steps(schema, &inputs.now, &target, meter) {
        Ok(Ok(g)) => g,
        Ok(Err(e)) => return Err(e.into()),
        Err(limit) => return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &ctx.goal_ref))),
    };
    if graph.steps.is_empty() {
        // A zero-step body still needs the full satisfaction check at `now`.
        return Ok(Run::Finished(
            match finished!(complete(root, goal, now, intent, docs, meter)?) {
                Complete::Satisfied(c) => Plot::Satisfied(*c),
                Complete::Remaining(items) => Plot::Blocked {
                    residual: items
                        .into_iter()
                        .filter(|i| !i.satisfied)
                        .map(|i| Blocker::Unit { reason: i.item })
                        .collect(),
                },
                Complete::Ineligible(reason) => Plot::Blocked {
                    residual: vec![Blocker::Unit { reason }],
                },
            },
        ));
    }
    use crate::world::transition_preview::proof_publication::{load_any, AnyPolicy};
    let world = ctx.store.proof_world().ok_or(PreviewError::InvalidSchema)?;
    let policy = match load_any(world)? {
        AnyPolicy::V2(p) => Some(p),
        AnyPolicy::V1(_) => None,
    };
    // Every concrete step of the diff is required in any winning order.
    // Preserve known gate obligations even if scheduling or log replay stops.
    let required = graph
        .steps
        .iter()
        .flat_map(|step| v2::diff(&step.body.rule.left, &step.body.rule.right))
        .collect();
    for gate in unit_gates(policy.as_deref(), &required, true) {
        known.obligation(gate);
    }
    let scratch = Scratch::create(std::env::temp_dir().join(format!(
        "brix-plot-sim-{}-{}-{}",
        std::process::id(),
        SIM_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        doc_digest_hex(&ctx.goal_ref, now)
    )))
    .map_err(|e| ExecError::Refused(format!("no scratch folder: {e}")))?;
    // The simulator applies units in scratch copies, which need HEAD == base. At
    // a historical pin the live (advanced) world is never the parent: the exact
    // pin is checked on the authenticated journal, then rewound into scratch.
    let sim_root = if current_base(root)? == now {
        root.to_path_buf()
    } else {
        if let Run::Unfinished(stop) = ctx.store.verify_proof_history(now, now, meter)? {
            return Ok(Run::Unfinished(with_cursor(
                stop,
                Phase::Plot,
                &ctx.goal_ref,
            )));
        }
        let hist = scratch.path().join("historical");
        if let Err(e) = historical_world(root, now, &hist) {
            return Err(ExecError::Refused(format!(
                "historical pin unreadable: {e}"
            )));
        }
        hist
    };
    let mut sim = WorldSim {
        root: sim_root,
        base: now,
        budget,
        counter: 0,
        scratch_root: scratch.path().to_path_buf(),
        finish: build_finish_spec(&ctx, goal, &inputs)?,
        final_goal: match final_goal(ctx.store.catalogue().schema(), goal, &inputs) {
            Ok(f) => f,
            Err(e) => return mig_unfinished(e, &ctx, (goal, &inputs.now), Phase::Plot),
        },
    };
    let outcome = schedule(&graph, &mut sim, meter);
    drop(sim);
    drop(scratch);
    let order = match outcome {
        Schedule::Found(order) => order,
        Schedule::Exhausted { witnesses } => {
            return Ok(Run::Finished(Plot::Blocked {
                residual: witnesses
                    .into_iter()
                    .map(|reason| Blocker::Unit { reason })
                    .collect(),
            }))
        }
        Schedule::Unsupported(reason) => {
            return Ok(Run::Finished(Plot::Blocked {
                residual: vec![Blocker::Unit { reason }],
            }))
        }
        Schedule::Interrupted { limit, .. } => {
            return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &ctx.goal_ref)))
        }
        Schedule::Failed(reason) => {
            return Err(ExecError::Refused(format!(
                "a planned unit could not be simulated: {reason}"
            )))
        }
    };
    let chase = finished!(origin_chase(&ctx, goal, &inputs, None, meter)?);
    let mut enrolled_pins: Vec<Pin> = inputs
        .obligations
        .iter()
        .map(|o| o.pin)
        .filter(|p| *p != goal.origin)
        .collect();
    enrolled_pins.sort_by_key(|p| (p.revision_seq, p.revision_digest));
    enrolled_pins.dedup();
    let mut enrolled_chases = Vec::new();
    for pin in enrolled_pins {
        let record = finished!(pin_chase(&ctx, &inputs, pin, None, meter)?);
        enrolled_chases.push(EnrolledChase { pin, chase: record });
    }
    let mut rows = inputs.now.clone();
    let mut units = Vec::new();
    for (n, unit) in order.iter().enumerate() {
        let before = rows_digest(&rows);
        let rows_before = rows.clone();
        let mut changes = BTreeSet::new();
        let mut ids = Vec::new();
        for i in unit {
            ids.push(D2(graph.steps[*i].id));
            let step = &graph.steps[*i];
            changes.extend(v2::diff(&step.body.rule.left, &step.body.rule.right));
            for rule in lower(step) {
                apply_logic(&mut rows, &rule);
            }
        }
        changes.extend(v2::diff(&rows_before, &rows));
        units.push(Unit {
            steps: ids,
            before: D2(before),
            after: D2(rows_digest(&rows)),
            gates: unit_gates(policy.as_deref(), &changes, n + 1 == order.len()),
        });
    }
    if rows != target.rows {
        return Err(ExecError::Refused(
            "winning schedule does not reach the ground target".into(),
        ));
    }
    let plan = Plan {
        goal: ctx.goal_ref.clone(),
        current: now,
        bindings: binds.clone(),
        adoptions: intent.adoptions.clone(),
        steps: graph.steps,
        edges: graph.edges,
        units,
        chase: chase.clone(),
        enrolled_chases: enrolled_chases.clone(),
        deps: {
            let mut deps = vec![
                Ref {
                    format: ReadOnlySpec::FORMAT.into(),
                    digest: doc_digest(&chase.spec)?,
                },
                doc_ref(&chase.log)?,
            ];
            if let Some(m) = &inputs.migration {
                deps.push(doc_ref(&m.log)?);
            }
            for e in &enrolled_chases {
                deps.push(doc_ref(&e.chase.log)?);
            }
            deps
        },
        migration: inputs.migration.as_ref().map(|m| {
            Box::new(MigrationRecord {
                log: m.log.clone(),
                adoption_docs: sorted_docs(docs),
            })
        }),
        spec: goal.spec_ref.clone(),
    };
    if let Err(limit) = meter.charge(Limit::Bytes, plan.canonical_bytes()?.len() as u64) {
        return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &ctx.goal_ref)));
    }
    Ok(Run::Finished(Plot::Ready(plan)))
}

static SIM_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn doc_digest_hex(goal: &Ref, now: Pin) -> String {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.plan.sim-scratch@1");
    w.write_bytes(goal.digest.as_bytes());
    w.write_uint(now.revision_seq);
    w.write_bytes(now.revision_digest.as_bytes());
    w.digest(Domain::Value).to_hex()[..16].to_owned()
}

// ---------------------------------------------------------------------------
// Finish and completion
// ---------------------------------------------------------------------------

/// Default budget of the kernel replay of a policy finish gate when the
/// operator set none (the meter carries the operator's allowance).
pub const FINISH_GATE_BUDGET: (usize, usize) = (5_000_000, 64);

/// The shared finish-gate verifier as `CheckItem`s: one `finish-gate:<name>`
/// item per policy `FinishIntegrity` gate, replayed at the exact `target`
/// under the exact finish intent. A refused gate is unsatisfied. A gate that
/// cannot be decided (`Limit::Profile`) or an exhausted allowance
/// (`Limit::Work`) is an interruption, never a verdict. The kernel allowance is
/// the caller's: it is drawn from the meter and what remains is handed back.
fn finish_gates(
    root: &Path,
    target: Pin,
    goal_ref: &Ref,
    intent: &BoundIntent,
    meter: &mut Meter,
) -> Result<Run<Vec<CheckItem>>, ExecError> {
    if let Err(limit) = meter.charge(Limit::Work, 1) {
        return Ok(Run::Unfinished(stop_at(limit, Phase::Finish, goal_ref)));
    }
    let finish = v2::FinishIntent::new(
        intent.goal.clone(),
        target,
        &intent.bindings,
        &intent.adoptions,
    );
    let mut budget: Budget = meter.kernel_budget();
    let verdict = v2::recheck_finish_gates(root, &finish, None, &mut budget);
    meter.restore_kernel_budget(budget);
    Ok(Run::Finished(match verdict {
        Ok(v2::FinishGates::Holds(js)) => js
            .into_iter()
            .map(|j| CheckItem {
                item: format!("finish-gate:{}", j.gate),
                satisfied: true,
            })
            .collect(),
        Ok(v2::FinishGates::Violated(j)) => vec![CheckItem {
            item: format!("finish-gate:{}", j.gate),
            satisfied: false,
        }],
        Err(PreviewError::BudgetExceeded) => {
            return Ok(Run::Unfinished(stop_at(
                Limit::Work,
                Phase::Finish,
                goal_ref,
            )))
        }
        Err(PreviewError::GateInconclusive { .. }) => {
            return Ok(Run::Unfinished(stop_at(
                Limit::Profile,
                Phase::Finish,
                goal_ref,
            )))
        }
        Err(e) => return Err(e.into()),
    }))
}

/// The full satisfaction predicate at the exact pin `target`, computed
/// independently of the planner's diff: frame, retired victims and sources,
/// every exact successor, and no surviving reference to a victim.
pub fn check_goal(
    root: &Path,
    goal: &Goal,
    target: Pin,
    binds: &[Bind],
    meter: &mut Meter,
) -> Result<Run<Finish>, ExecError> {
    let intent = BoundIntent {
        goal: goal.goal_ref()?,
        bindings: binds.to_vec(),
        adoptions: Vec::new(),
    };
    check_goal_with(root, goal, target, &intent, &[], meter)
}

/// `check_goal` under a full bound intent. Adopted atoms are checked exactly,
/// even when a different witness satisfies the generic existential.
pub fn check_goal_with(
    root: &Path,
    goal: &Goal,
    target: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
) -> Result<Run<Finish>, ExecError> {
    let mut known = Known::default();
    let run = check_goal_known(root, goal, target, intent, docs, meter, &mut known)?;
    Ok(known.attach(run))
}

fn check_goal_known(
    root: &Path,
    goal: &Goal,
    target: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
    known: &mut Known,
) -> Result<Run<Finish>, ExecError> {
    if intent.goal != goal.goal_ref()? {
        return refused("intent names another goal");
    }
    let assign = Assign {
        bindings: &intent.bindings,
        adoptions: &intent.adoptions,
        docs,
    };
    let ctx = open(root, goal)?;
    if let Err(limit) = meter.charge(Limit::Work, 1) {
        return Ok(Run::Unfinished(stop_at(
            limit,
            Phase::Finish,
            &ctx.goal_ref,
        )));
    }
    let inputs = finished!(read_inputs(
        &ctx, goal, target, assign, false, meter, known
    )?);
    let schema = ctx.store.catalogue().schema();
    let victims: BTreeSet<_> = goal.spec.rewires.iter().map(|r| r.victim.clone()).collect();
    let mut items: Vec<CheckItem> = Vec::new();
    let mut charge = |n: u64| meter.charge(Limit::Work, n);
    let mut dangling: Vec<String> = Vec::new();
    for (id, fields) in &inputs.now {
        if let Err(limit) = charge(1) {
            return Ok(Run::Unfinished(stop_at(
                limit,
                Phase::Finish,
                &ctx.goal_ref,
            )));
        }
        let Some(rel) = schema.relations.get(&id.relation) else {
            continue;
        };
        for (arrow, target_rel) in &rel.arrows {
            if let Some(key) = fields.get(arrow) {
                let t = crate::world::transition_preview::RowId {
                    relation: target_rel.clone(),
                    key: key.clone(),
                };
                if victims.contains(&t) {
                    known.obligation(witness::dangling(id, arrow, &t));
                    dangling.push(format!("{}/{}.{}", id.relation, id.key, arrow));
                }
            }
        }
    }
    items.push(CheckItem {
        item: "no-reference-to-victim".into(),
        satisfied: dangling.is_empty(),
    });
    // Revisions, ST obligations and declared target constraints are judged by
    // the one shared final-rows verifier (also run by plot, simulation,
    // publication and replay).
    let fg = match final_goal(ctx.store.catalogue().schema(), goal, &inputs) {
        Ok(f) => f,
        Err(e) => return mig_unfinished(e, &ctx, (goal, &inputs.now), Phase::Finish),
    };
    let mut found = Vec::new();
    let judged = fg.items_into(&inputs.now, meter, &mut found);
    witness::unsatisfied_items(known, ctx.store.catalogue(), goal, &fg, &inputs.now, &found)?;
    match judged {
        Ok(()) => {
            // The ground frame, retirement, successor and release items come
            // from the same `FinalGoal::items` the staged publisher judges.
            if !found.iter().any(|(item, _)| item == "frame") {
                items.push(CheckItem {
                    item: "frame".into(),
                    satisfied: true,
                });
            }
            items.extend(
                found
                    .into_iter()
                    .map(|(item, satisfied)| CheckItem { item, satisfied }),
            )
        }
        Err(limit) => {
            return Ok(Run::Unfinished(stop_at(
                limit,
                Phase::Finish,
                &ctx.goal_ref,
            )))
        }
    }
    // Every policy FinishIntegrity gate is replayed at the exact published
    // target, so a zero-step plot, finish and verify-completion can never
    // certify a world a finish gate refuses (Astra 6.3 blocker 2).
    match finish_gates(root, target, &ctx.goal_ref, intent, meter)? {
        // What is already missing outweighs a gate that cannot be decided.
        Run::Unfinished(stop)
            if stop.limit == Limit::Profile && items.iter().any(|i| !i.satisfied) => {}
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
        Run::Finished(gates) => items.extend(gates),
    }
    items.sort_by(|a, b| a.item.cmp(&b.item));
    if items.iter().any(|i| !i.satisfied) {
        return Ok(Run::Finished(Finish::Remaining(items)));
    }
    let checks = doc_digest(&FinishChecks(items))?;
    Ok(Run::Finished(Finish::Satisfied(Box::new(FinishCheck {
        goal: ctx.goal_ref.clone(),
        origin: goal.origin,
        enrolled: super::plot::semantic_pins(&goal.enrolled),
        target_content: rows_digest(&inputs.now),
        bindings: intent.bindings.clone(),
        adoptions: intent.adoptions.clone(),
        checks,
        spec: goal.spec_ref.clone(),
    }))))
}

/// Reconstruct the jointly demanded rows for bound target firings at the
/// authenticated Finish parent and check their realization at its child.
/// The reconstructed row producers follow the canonical equality rewrites.
fn target_bindings_realized(
    ctx: &Ctx,
    goal: &Goal,
    parent: Pin,
    child: Pin,
    assign: Assign<'_>,
    meter: &mut Meter,
) -> Result<Run<bool>, ExecError> {
    let mut at_parent = Known::default();
    let run = read_inputs(ctx, goal, parent, assign, true, meter, &mut at_parent)?;
    let inputs = finished!(witness::at_another_pin(run));
    let Some(migration) = inputs.migration else {
        return Ok(Run::Finished(false));
    };
    if migration.contradiction.is_some() {
        return Ok(Run::Finished(false));
    }
    let bound: BTreeSet<_> = assign.bindings.iter().map(|bind| bind.null.birth).collect();
    let mut firings = BTreeSet::new();
    for (index, event) in migration.log.events.iter().enumerate() {
        let births: &[_] = match event {
            MEvent::TgdFire { births, .. } => births,
            _ => &[],
        };
        if let Err(limit) = meter.charge(Limit::Work, 1 + births.len() as u64) {
            return Ok(Run::Unfinished(stop_at(
                limit,
                Phase::Finish,
                &ctx.goal_ref,
            )));
        }
        if births.iter().any(|birth| bound.contains(&birth.birth)) {
            firings.insert(index as u64);
        }
    }
    if firings.is_empty() {
        return Ok(Run::Finished(false));
    }
    let rows = finished!(scan(ctx, child, meter)?);
    let mut witnessed = BTreeSet::new();
    for row in &migration.demanded {
        if let Err(limit) = meter.charge(
            Limit::Work,
            1 + row.producers.len() as u64 + row.fields.len() as u64,
        ) {
            return Ok(Run::Unfinished(stop_at(
                limit,
                Phase::Finish,
                &ctx.goal_ref,
            )));
        }
        let mut producers = row.producers.intersection(&firings).peekable();
        if producers.peek().is_none() {
            continue;
        }
        let realized = rows.get(&row.id).is_some_and(|have| {
            row.fields
                .iter()
                .all(|(field, value)| have.get(field) == Some(value))
        });
        if !realized {
            return Ok(Run::Finished(false));
        }
        witnessed.extend(producers.copied());
    }
    Ok(Run::Finished(witnessed == firings))
}

/// Whether a completion for `expected` may exist at `target`.
#[derive(Debug, PartialEq, Eq)]
enum Eligible {
    Yes,
    PublishedFinish(Pin),
    No(String),
}

/// The ONE published-edge gate on completions, shared by issuance
/// (`complete`, `plot_with`, the CLI) and `verify_completion`: the edge that
/// produced `target` is reconstructed and replayed in full (R03). A Finish
/// there is evidence only for the exact intent it published (goal, typed
/// assignments and adoption references), never a weaker or different one (R04),
/// and an intent-less Finish can never complete a named goal (CQ-R2-2, R11).
fn published_finish_gate(
    root: &Path,
    expected: &BoundIntent,
    target: Pin,
    meter: &mut Meter,
) -> Result<Run<Eligible>, ExecError> {
    let mut budget: Budget = meter.kernel_budget();
    let replayed = v2::replay_target_binding_with_parent(root, target, &mut budget);
    meter.restore_kernel_budget(budget);
    Ok(Run::Finished(match replayed {
        Ok((v2::ReplayedBinding::NoFinish, _)) => Eligible::Yes,
        Ok((v2::ReplayedBinding::Unbound, _)) => {
            Eligible::No("the published finish is unbound to any goal".into())
        }
        Ok((v2::ReplayedBinding::Intent(i), _)) if i.goal != expected.goal => {
            Eligible::No("the published finish names another goal".into())
        }
        Ok((v2::ReplayedBinding::Intent(i), _)) if i != *expected => {
            Eligible::No("the published finish carries a different intent".into())
        }
        Ok((v2::ReplayedBinding::Intent(_), Some(parent))) => Eligible::PublishedFinish(parent),
        Ok((v2::ReplayedBinding::Intent(_), None)) => {
            Eligible::No("the published finish has no verified parent".into())
        }
        Err(PreviewError::BudgetExceeded) => {
            return Ok(Run::Unfinished(stop_at(
                Limit::Work,
                Phase::Finish,
                &expected.goal,
            )))
        }
        Err(e) => Eligible::No(format!("the published edge does not replay: {e:?}")),
    }))
}

#[derive(Debug)]
pub enum Complete {
    Satisfied(Box<Completion>),
    Remaining(Vec<CheckItem>),
    /// The goal holds on the rows but the published edge cannot carry a
    /// completion for this intent (unbound, other intent, or no replay).
    Ineligible(String),
}

fn completion_at(target: Pin, check: FinishCheck, docs: &[AdoptionDoc]) -> Completion {
    Completion {
        target,
        check,
        adoption_docs: sorted_docs(docs),
    }
}

/// Issue a completion using the ground check at `target` and the same
/// published-edge gate `verify_completion` applies.
pub fn complete(
    root: &Path,
    goal: &Goal,
    target: Pin,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
) -> Result<Run<Complete>, ExecError> {
    Ok(Run::Finished(
        match finished!(check_goal_with(root, goal, target, intent, docs, meter)?) {
            Finish::Remaining(items) => Complete::Remaining(items),
            Finish::Satisfied(check) => {
                match finished!(published_finish_gate(root, intent, target, meter)?) {
                    Eligible::No(why) => Complete::Ineligible(why),
                    Eligible::Yes | Eligible::PublishedFinish(_) => {
                        Complete::Satisfied(Box::new(completion_at(target, *check, docs)))
                    }
                }
            }
        },
    ))
}

/// Recheck a completion at the exact published pin against the expected intent.
pub fn verify_completion(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    completion: &Completion,
    meter: &mut Meter,
) -> Result<Run<FinishCheck>, ExecError> {
    if doc_ref(goal)? != expected.goal
        || completion.check.goal != expected.goal
        || completion.check.bindings != expected.bindings
        || completion.check.adoptions != expected.adoptions
        || completion.check.spec != goal.spec_ref
        || completion.target != expected_target
    {
        return Err(ExecError::Refused(
            "completion differs from the expected intent".into(),
        ));
    }
    // The exact target edge is replayed (every mandatory Finish record, site,
    // check and report) and its published intent must equal the supplied one.
    if let Eligible::No(why) = finished!(published_finish_gate(
        root,
        expected,
        expected_target,
        meter
    )?) {
        return Err(ExecError::Refused(why));
    }
    match finished!(check_goal_with(
        root,
        goal,
        expected_target,
        expected,
        &completion.adoption_docs,
        meter
    )?) {
        Finish::Satisfied(check) if *check == completion.check => Ok(Run::Finished(*check)),
        _ => Err(ExecError::Refused(
            "completion differs from the pinned finish check".into(),
        )),
    }
}

// ---------------------------------------------------------------------------
// verify_plan / execute_next
// ---------------------------------------------------------------------------

/// Re-derive the plan for the expected intent at the expected target and
/// require byte equality with the supplied one.
pub fn verify_plan(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    plan: &Plan,
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<VerifiedPlan>, ExecError> {
    let mut known = Known::default();
    let run = verify_plan_known(
        root,
        goal,
        expected,
        expected_target,
        plan,
        meter,
        budget,
        &mut known,
    )?;
    Ok(known.attach(run))
}

#[allow(clippy::too_many_arguments)]
fn verify_plan_known(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    plan: &Plan,
    meter: &mut Meter,
    budget: Budget,
    known: &mut Known,
) -> Result<Run<VerifiedPlan>, ExecError> {
    if goal.goal_ref()? != expected.goal {
        return Err(ExecError::Refused("goal is not the expected goal".into()));
    }
    if plan.goal != expected.goal
        || plan.bindings != expected.bindings
        || plan.adoptions != expected.adoptions
    {
        return Err(ExecError::Refused(
            "plan was derived for another intent".into(),
        ));
    }
    if plan.current != expected_target {
        return Err(ExecError::Refused(
            "plan is bound to a different parent pin".into(),
        ));
    }
    if plan.spec != goal.spec_ref {
        return Err(ExecError::Refused(
            "plan names a different spec than the goal".into(),
        ));
    }
    let docs: Vec<AdoptionDoc> = plan
        .migration
        .as_ref()
        .map(|m| m.adoption_docs.clone())
        .unwrap_or_default();
    {
        // The supplied chase logs are replayed independently first.
        let ctx = open(root, goal)?;
        let assign = Assign {
            bindings: &expected.bindings,
            adoptions: &expected.adoptions,
            docs: &docs,
        };
        let inputs = finished!(read_inputs(
            &ctx,
            goal,
            expected_target,
            assign,
            false,
            meter,
            known
        )?);
        if goal.spec.st.is_empty() != plan.migration.is_none() {
            return refused("plan's migration record does not match the goal");
        }
        if let Some(rec) = &plan.migration {
            let dest = comparison_state(
                ctx.store.catalogue().schema(),
                goal,
                &inputs.obligations,
                &inputs.frame,
                &inputs.now,
            );
            let input = ChaseInput {
                refutation_profile: goal.spec.refutation_profile,
                target_births: goal.spec.target_births,
                egd_order: goal.spec.egd_order,
                schema: ctx.store.catalogue().schema(),
                st: &goal.spec.st,
                origin: &inputs.origin,
                dest: &dest,
                bindings: &expected.bindings,
                adoptions: &inputs.resolved,
                goal: expected.goal.clone(),
                current: expected_target,
                adoption_refs: &expected.adoptions,
                constraints: goal.spec.constraints(),
            };
            match verify_migrate_log(&input, &rec.log, meter) {
                Ok(_) => witness::migration_log(
                    known,
                    ctx.store.catalogue(),
                    goal,
                    &inputs.now,
                    &rec.log,
                )?,
                Err(MigrateError::Limit(limit)) => {
                    return Ok(Run::Unfinished(stop_at(
                        limit,
                        Phase::TargetBody,
                        &expected.goal,
                    )))
                }
                Err(MigrateError::Stopped {
                    limit,
                    phase,
                    constraint,
                    partial,
                }) => {
                    return Ok(Run::Unfinished(constraint_stop(
                        limit,
                        phase,
                        constraint,
                        &partial,
                        &expected.goal,
                        (ctx.store.catalogue(), goal, &inputs.now),
                    )?))
                }
                Err(MigrateError::Input(_)) => {
                    return refused("migration log rejected by replay");
                }
            }
        }
        match origin_chase(&ctx, goal, &inputs, Some(&plan.chase.log), meter) {
            Ok(Run::Finished(rec)) if rec.log == plan.chase.log => {}
            Ok(Run::Unfinished(stop)) => return Ok(Run::Unfinished(stop)),
            _ => return Err(ExecError::Refused("chase log rejected by replay".into())),
        }
        for e in &plan.enrolled_chases {
            match pin_chase(&ctx, &inputs, e.pin, Some(&e.chase.log), meter) {
                Ok(Run::Finished(rec)) if rec.log == e.chase.log => {}
                Ok(Run::Unfinished(stop)) => return Ok(Run::Unfinished(stop)),
                _ => {
                    return Err(ExecError::Refused(
                        "enrolled chase log rejected by replay".into(),
                    ))
                }
            }
        }
    }
    let derived = match finished!(plot_with(
        root,
        goal,
        expected_target,
        expected,
        &docs,
        meter,
        budget
    )?) {
        Plot::Ready(p) => p,
        _ => {
            return Err(ExecError::Refused(
                "no plan is derivable at the expected target".into(),
            ))
        }
    };
    let supplied = plan.canonical_bytes()?;
    if let Err(limit) = meter.charge(Limit::Bytes, supplied.len() as u64) {
        return Ok(Run::Unfinished(stop_at(limit, Phase::Plot, &expected.goal)));
    }
    if derived.canonical_bytes()? != supplied {
        return Err(ExecError::Refused(
            "plan differs from the independently derived plan".into(),
        ));
    }
    let id = derived.id()?;
    Ok(Run::Finished(VerifiedPlan { plan: derived, id }))
}

/// F3 / F8 710: replay a migration log (`brix.world.chase-log@1`) against the
/// independently supplied goal, intent and target. Nothing in the log is
/// trusted: the origin, destination and current rows are re-read and the
/// events replayed (the migration half of [`verify_plan`], on its own). The
/// intent's adoption documents are supplied by the caller and verified by
/// replay; a missing, substituted or unreferenced document is refused.
pub fn verify_migration_log(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    log: &MigrateLog,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
) -> Result<Run<()>, ExecError> {
    let mut known = Known::default();
    let run = verify_migration_log_known(
        root,
        goal,
        expected,
        expected_target,
        log,
        docs,
        meter,
        &mut known,
    )?;
    Ok(known.attach(run))
}

#[allow(clippy::too_many_arguments)]
fn verify_migration_log_known(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    log: &MigrateLog,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
    known: &mut Known,
) -> Result<Run<()>, ExecError> {
    if goal.goal_ref()? != expected.goal {
        return Err(ExecError::Refused("goal is not the expected goal".into()));
    }
    if goal.spec.st.is_empty() {
        return Err(ExecError::Refused(
            "the goal has no source-target rules, so it has no migration log".into(),
        ));
    }
    if log.goal != expected.goal
        || log.bindings != expected.bindings
        || log.adoptions != expected.adoptions
        || log.current != expected_target
    {
        return Err(ExecError::Refused(
            "log was derived for another intent or target".into(),
        ));
    }
    let ctx = open(root, goal)?;
    let assign = Assign {
        bindings: &expected.bindings,
        adoptions: &expected.adoptions,
        docs,
    };
    let inputs = finished!(read_inputs(
        &ctx,
        goal,
        expected_target,
        assign,
        false,
        meter,
        known
    )?);
    let dest = comparison_state(
        ctx.store.catalogue().schema(),
        goal,
        &inputs.obligations,
        &inputs.frame,
        &inputs.now,
    );
    let input = ChaseInput {
        refutation_profile: goal.spec.refutation_profile,
        target_births: goal.spec.target_births,
        egd_order: goal.spec.egd_order,
        schema: ctx.store.catalogue().schema(),
        st: &goal.spec.st,
        origin: &inputs.origin,
        dest: &dest,
        bindings: &expected.bindings,
        adoptions: &inputs.resolved,
        goal: expected.goal.clone(),
        current: expected_target,
        adoption_refs: &expected.adoptions,
        constraints: goal.spec.constraints(),
    };
    match verify_migrate_log(&input, log, meter) {
        Ok(_) => {
            witness::migration_log(known, ctx.store.catalogue(), goal, &inputs.now, log)?;
            check_refutation(&ctx, goal, &inputs.origin, log, meter)
        }
        Err(MigrateError::Limit(limit)) => Ok(Run::Unfinished(stop_at(
            limit,
            Phase::TargetBody,
            &expected.goal,
        ))),
        Err(MigrateError::Stopped {
            limit,
            phase,
            constraint,
            partial,
        }) => Ok(Run::Unfinished(constraint_stop(
            limit,
            phase,
            constraint,
            &partial,
            &expected.goal,
            (ctx.store.catalogue(), goal, &inputs.now),
        )?)),
        Err(MigrateError::Input(_)) => Err(ExecError::Refused(
            "migration log rejected by replay".into(),
        )),
    }
}

pub fn unit_request_key(plan_id: &D) -> String {
    format!("plan/{}/unit/0", plan_id.to_hex())
}

/// Verify, then publish the first unit through policy @2. A refusal at any
/// point leaves HEAD unchanged.
pub fn execute_next(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    plan: &Plan,
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<ProofPublicationReceipt>, ExecError> {
    let mut known = Known::default();
    let run = execute_next_known(
        root,
        goal,
        expected,
        expected_target,
        plan,
        meter,
        budget,
        &mut known,
    )?;
    Ok(known.attach(run))
}

#[allow(clippy::too_many_arguments)]
fn execute_next_known(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    expected_target: Pin,
    plan: &Plan,
    meter: &mut Meter,
    budget: Budget,
    known: &mut Known,
) -> Result<Run<ProofPublicationReceipt>, ExecError> {
    let verified = finished!(verify_plan_known(
        root,
        goal,
        expected,
        expected_target,
        plan,
        meter,
        budget,
        known
    )?);
    let plan = verified.plan();
    let Some(first) = plan.units.first() else {
        return Err(ExecError::Refused(
            "zero-unit plan: use check_goal at the published pin".into(),
        ));
    };
    for gate in &first.gates {
        known.obligation(gate.clone());
    }
    let by_id = |id: &D2| plan.steps.iter().find(|s| s.id == id.0);
    let mut rules = Vec::new();
    for id in &first.steps {
        let step =
            by_id(id).ok_or_else(|| ExecError::Refused("unit names an unknown step".into()))?;
        rules.extend(lower2(step));
    }
    let key = unit_request_key(&verified.id());
    // For a fresh request the live HEAD is rechecked under the writer lock by
    // `apply_unit`; an exact retry answers from the retained receipt first.
    // A claimed final unit requests Finish: the publisher recomputes the goal
    // check on the staged rows before HEAD advances, and the verifier again.
    let docs: Vec<AdoptionDoc> = plan
        .migration
        .as_ref()
        .map(|m| m.adoption_docs.clone())
        .unwrap_or_default();
    let retained = Box::new(v2::RetainedIntent {
        goal: goal.clone(),
        adoption_docs: docs.clone(),
    });
    let purpose = if plan.units.len() == 1 {
        let assign = Assign {
            bindings: &expected.bindings,
            adoptions: &expected.adoptions,
            docs: &docs,
        };
        let (spec, mut final_goal) = finished!(finish_spec_known(
            root,
            goal,
            plan.current,
            assign,
            meter,
            known
        )?);
        final_goal.intent = Some(expected.clone());
        Purpose::Finish {
            spec,
            goal: final_goal,
        }
    } else {
        Purpose::Continue {
            goal: expected.goal.clone(),
            bindings: expected.bindings.clone(),
            adoptions: expected.adoptions.clone(),
        }
    };
    let request = match v2::preview_steps_with_intent(
        root,
        plan.current,
        rules,
        &key,
        purpose,
        Some(retained),
        budget,
    ) {
        Ok(request) => request,
        Err(PreviewError::BudgetExceeded) => {
            return Ok(Run::Unfinished(stop_at(
                Limit::Work,
                Phase::Gate,
                &expected.goal,
            )))
        }
        Err(error) => return Err(error.into()),
    };
    if current_base(root)? != plan.current {
        // Stale parent: only an exact retained retry may answer.
        return match v2::apply_unit(root, &request, budget) {
            Ok(r) if r.is_idempotent_replay => Ok(Run::Finished(r)),
            Ok(_) => Err(ExecError::Refused("published at a stale parent".into())),
            Err(e) => Err(e.into()),
        };
    }
    match v2::apply_unit(root, &request, budget) {
        Ok(receipt) => Ok(Run::Finished(receipt)),
        Err(PreviewError::BudgetExceeded) => Ok(Run::Unfinished(stop_at(
            Limit::Work,
            Phase::Gate,
            &expected.goal,
        ))),
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// Driver: replans share one meter
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum DriveOutcome {
    Satisfied(Completion),
    NeedsBindings(Vec<NullClass>),
    Blocked(Vec<Blocker>),
    /// A genuine contradiction with its verified log (nothing was published
    /// for it; any earlier committed prefix stays in `DriveReport.committed`).
    Contradicted {
        log: MigrateLog,
        contradiction: Contradiction,
    },
    Unfinished(Stop),
}

#[derive(Debug)]
pub struct DriveReport {
    /// Receipts of units committed before the outcome (the durable prefix).
    pub committed: Vec<ProofPublicationReceipt>,
    /// Work allowance remaining on the shared meter before each (re)plot.
    pub allowance: Vec<u64>,
    pub outcome: DriveOutcome,
}

/// Plot at HEAD, execute the first unit, replot at the new child; one meter
/// throughout. An interruption reports the committed prefix and the stop's
/// unexamined frontier.
pub fn drive(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    meter: &mut Meter,
    budget: Budget,
    max_units: usize,
) -> Result<DriveReport, ExecError> {
    drive_with(root, goal, expected, &[], meter, budget, max_units)
}

/// `drive` with the retained adoption documents of the intent.
pub fn drive_with(
    root: &Path,
    goal: &Goal,
    expected: &BoundIntent,
    docs: &[AdoptionDoc],
    meter: &mut Meter,
    budget: Budget,
    max_units: usize,
) -> Result<DriveReport, ExecError> {
    let mut committed = Vec::new();
    let mut allowance = Vec::new();
    loop {
        let head = current_base(root)?;
        allowance.push(meter.limits().work.saturating_sub(meter.used().work));
        let outcome = match plot_with(root, goal, head, expected, docs, meter, budget)? {
            Run::Unfinished(stop) => DriveOutcome::Unfinished(stop),
            Run::Finished(Plot::NeedsBindings { open }) => DriveOutcome::NeedsBindings(open),
            Run::Finished(Plot::Satisfied(c)) => DriveOutcome::Satisfied(c),
            Run::Finished(Plot::Blocked { residual }) => DriveOutcome::Blocked(residual),
            Run::Finished(Plot::Contradicted { log, contradiction }) => {
                DriveOutcome::Contradicted { log, contradiction }
            }
            Run::Finished(Plot::Ready(plan)) => {
                if committed.len() >= max_units {
                    return Err(ExecError::Refused("unit limit reached".into()));
                }
                match execute_next(root, goal, expected, head, &plan, meter, budget)? {
                    Run::Finished(receipt) => {
                        committed.push(receipt);
                        continue;
                    }
                    Run::Unfinished(stop) => DriveOutcome::Unfinished(stop),
                }
            }
        };
        return Ok(DriveReport {
            committed,
            allowance,
            outcome,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use brix_canon::Digest;

    #[test]
    fn historical_world_drops_every_journal_file_after_the_pin() {
        let base = std::env::temp_dir().join(format!("brix-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (src, dst) = (base.join("src"), base.join("dst"));
        for d in ["revisions", "receipts", "objects"] {
            std::fs::create_dir_all(src.join(d)).unwrap();
        }
        for f in [
            "revisions/1.json",
            "revisions/1.transition",
            "revisions/2.json",
            "revisions/2.transition",
            "revisions/3.json",
            "revisions/.3.tmp",
            "revisions/12.json",
            "receipts/1.json",
            "receipts/2.json",
            "receipts/3.json",
            "objects/pack-3.pack",
        ] {
            std::fs::write(src.join(f), f).unwrap();
        }
        std::fs::write(src.join("HEAD"), "12 live\n").unwrap();
        let pin = Pin {
            manifest_digest: Digest::from_bytes([1; 32]),
            revision_seq: 2,
            revision_digest: Digest::from_bytes([2; 32]),
        };
        historical_world(&src, pin, &dst).unwrap();
        let mut left: Vec<String> = Vec::new();
        for d in ["revisions", "receipts", "objects"] {
            for e in std::fs::read_dir(dst.join(d)).unwrap() {
                left.push(format!("{d}/{}", e.unwrap().file_name().to_string_lossy()));
            }
        }
        left.sort();
        assert_eq!(
            left,
            [
                "objects/pack-3.pack",
                "receipts/1.json",
                "receipts/2.json",
                "revisions/1.json",
                "revisions/1.transition",
                "revisions/2.json",
                "revisions/2.transition"
            ],
            "nothing above the pin survives; the digit-bearing pack name is not journal"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("HEAD")).unwrap(),
            format!("2 {}\n", pin.revision_digest.to_hex())
        );
        // The live world is only read.
        assert!(src.join("revisions/3.json").exists());
        assert_eq!(
            std::fs::read_to_string(src.join("HEAD")).unwrap(),
            "12 live\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
