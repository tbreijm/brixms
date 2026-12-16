//! Plan and replay an in-place reference rewire followed by retirement.
//!
//! The retained origin fixes the source rows and their exact successors. The
//! current pin determines pending work and foreign references. Each invocation
//! proposes at most one concrete checked-publication unit.

use super::chase::{
    admit_read_only_spec, read_only_chase, verify_read_only_log, CheckedReadOnlySpec,
    ReadOnlyFinish, ReadOnlyGoal, ReadOnlyLog, ReadOnlySpec, ReadOnlyTgd,
};
use super::pattern::stop_with;
use super::{scan_at, Catalogue, PinnedStore, VerifiedInstance};
use crate::world::transition_contract::{
    doc_ref, encode_doc, Atom, Const, Cursor, InputError, Lease, Limit, Meter, Pattern, Phase, Pin,
    Ref, Run, Stop, SymRow, Term, Value, WireDoc, WorkScope, WorldIds,
};
use crate::world::transition_preview::{
    proof_publication::{self, ProofPublicationReceipt},
    PreviewError, RowId, Rows, TransitionRequest,
};
use brix_canon::{CanonWriter, Domain};
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod plan;
use plan::Derivation;
pub use plan::{MigrationBlocker, MigrationUnitKind};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationGoal {
    pub origin: Pin,
    pub incoming_relation: String,
    pub incoming_arrow: String,
    pub retire: RowId,
    pub replacement_target: RowId,
}

impl WireDoc for MigrationGoal {
    const FORMAT: &'static str = "brix.world.motif-rewire-goal@1";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationPlan {
    pub goal: Ref,
    pub target: Pin,
    pub origin_log: Ref,
    pub kind: MigrationUnitKind,
    pub request: TransitionRequest,
}

impl WireDoc for MigrationPlan {
    const FORMAT: &'static str = "brix.world.motif-rewire-plan@1";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationCompletion {
    pub goal: Ref,
    pub origin: Pin,
    pub target: Pin,
    pub origin_log: Ref,
}

impl WireDoc for MigrationCompletion {
    const FORMAT: &'static str = "brix.world.motif-rewire-completion@1";
}

#[derive(Clone, Debug)]
pub enum MigrationStatus {
    Ready(MigrationPlan),
    Remaining(Vec<MigrationBlocker>),
    Satisfied(MigrationCompletion),
}

#[derive(Debug)]
pub enum MigrationError {
    Input(InputError),
    Publication(PreviewError),
    OriginNotSatisfied,
    InvalidPlan,
    InvalidCompletion,
    InvalidReceipt,
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(error) => error.fmt(formatter),
            Self::Publication(error) => error.fmt(formatter),
            Self::OriginNotSatisfied => {
                formatter.write_str("origin chase did not satisfy the goal")
            }
            Self::InvalidPlan => formatter.write_str("plan differs from the derived next unit"),
            Self::InvalidCompletion => {
                formatter.write_str("completion differs from the pinned finish check")
            }
            Self::InvalidReceipt => formatter.write_str("receipt differs from the derived unit"),
        }
    }
}

impl std::error::Error for MigrationError {}

impl From<InputError> for MigrationError {
    fn from(error: InputError) -> Self {
        Self::Input(error)
    }
}

impl From<PreviewError> for MigrationError {
    fn from(error: PreviewError) -> Self {
        Self::Publication(error)
    }
}

type Successors = BTreeMap<RowId, (RowId, BTreeMap<String, String>)>;

struct Origin {
    source: VerifiedInstance,
    successors: Successors,
    chase_goal: ReadOnlyGoal,
    spec: CheckedReadOnlySpec,
    _successor_rows: Lease,
}

fn unfinished<T>(limit: Limit, phase: Phase, input: &Ref) -> Run<T> {
    Run::Unfinished(stop_with(
        limit,
        Vec::new(),
        vec![Cursor {
            phase,
            scope: WorkScope::Whole {
                input: input.clone(),
            },
        }],
    ))
}

fn with_scope(mut stop: Stop, phase: Phase, input: &Ref) -> Stop {
    if stop.unsearched.is_empty() {
        stop.unsearched.push(Cursor {
            phase,
            scope: WorkScope::Whole {
                input: input.clone(),
            },
        });
    }
    stop
}

fn check_goal_shape(
    goal: &MigrationGoal,
    catalogue: &Catalogue,
    rows: &Rows,
) -> Result<(), InputError> {
    if goal.retire == goal.replacement_target
        || goal.retire.relation != goal.replacement_target.relation
        || !rows.contains_key(&goal.retire)
        || !rows.contains_key(&goal.replacement_target)
    {
        return Err(InputError::new(
            "$.goal",
            "expected two distinct retained targets of the same relation",
        ));
    }
    let target = catalogue
        .schema()
        .relations
        .get(&goal.incoming_relation)
        .and_then(|relation| relation.arrows.get(&goal.incoming_arrow));
    if target != Some(&goal.retire.relation) {
        return Err(InputError::new(
            "$.incoming_arrow",
            "arrow does not target the retired relation",
        ));
    }
    Ok(())
}

fn successor_id(goal: &MigrationGoal, source: &RowId) -> RowId {
    let mut key = CanonWriter::new();
    key.write_tag("brix.world.migration.rewire-key@1");
    key.write_bytes(goal.origin.manifest_digest.as_bytes());
    key.write_str(&source.relation);
    key.write_str(&source.key);
    key.write_str(&goal.incoming_arrow);
    key.write_str(&goal.retire.relation);
    key.write_str(&goal.retire.key);
    key.write_str(&goal.replacement_target.relation);
    key.write_str(&goal.replacement_target.key);
    RowId {
        relation: source.relation.clone(),
        key: format!("rewire/{}", key.digest(Domain::Value).to_hex()),
    }
}

fn row_pattern(
    catalogue: &Catalogue,
    label: &str,
    id: &RowId,
    fields: &BTreeMap<String, String>,
) -> Result<Pattern, InputError> {
    let field_sorts = catalogue
        .value_fields(&id.relation)
        .ok_or_else(|| InputError::new("$.goal", "source relation is absent from the catalogue"))?;
    let key = Const::new(catalogue.key_sort(&id.relation), id.key.clone())
        .map_err(|error| InputError::new("$.goal", error.to_string()))?;
    let fields = fields
        .iter()
        .map(|(field, text)| {
            let sort = field_sorts
                .get(field)
                .ok_or_else(|| InputError::new("$.goal", "source row has an undeclared field"))?;
            let value = Const::new(sort.clone(), text.clone())
                .map_err(|error| InputError::new("$.goal", error.to_string()))?;
            Ok((field.clone(), Term::Const(value)))
        })
        .collect::<Result<_, InputError>>()?;
    Ok(Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::from([(
            label.into(),
            Atom {
                relation: id.relation.clone(),
                key: Term::Const(key),
                fields,
            },
        )]),
        tests: BTreeSet::new(),
    })
}

fn scan_pin(
    store: &PinnedStore,
    pin: Pin,
    ids: &WorldIds,
    meter: &mut Meter,
) -> Result<Run<VerifiedInstance>, InputError> {
    scan_at(store, pin, ids, meter).map_err(|_| {
        InputError::new(
            "$.pin",
            "pinned rows failed authentication or catalogue validation",
        )
    })
}

fn origin_input(
    store: &PinnedStore,
    ids: WorldIds,
    goal: &MigrationGoal,
    scope: &Ref,
    meter: &mut Meter,
) -> Result<Run<Origin>, InputError> {
    let source = match scan_pin(store, goal.origin, &ids, meter)? {
        Run::Finished(source) => source,
        Run::Unfinished(stop) => {
            return Ok(Run::Unfinished(with_scope(stop, Phase::SourceBody, scope)))
        }
    };
    let rows = source.rows();
    let catalogue = store.catalogue();
    check_goal_shape(goal, catalogue, rows)?;
    if let Err(limit) = meter.charge(Limit::Work, rows.len() as u64) {
        return Ok(unfinished(limit, Phase::SourceBody, scope));
    }

    let is_source = |id: &RowId, fields: &BTreeMap<String, String>| {
        id.relation == goal.incoming_relation
            && fields.get(&goal.incoming_arrow) == Some(&goal.retire.key)
    };
    let count = rows
        .iter()
        .filter(|(id, fields)| is_source(id, fields))
        .count();
    let lease = match meter.reserve(
        Limit::Rows,
        (count as u64).saturating_mul(3).saturating_add(2),
    ) {
        Ok(lease) => lease,
        Err(limit) => return Ok(unfinished(limit, Phase::SourceBody, scope)),
    };
    let mut declared = BTreeMap::new();
    let mut keys = BTreeSet::new();
    // Both endpoints are required at the origin. A goal-specific label binds
    // the chase spec to the exact rewire even when there are no original uses.
    let endpoint = format!("goal_{}", scope.digest.to_hex());
    let mut rules = vec![ReadOnlyTgd {
        body: row_pattern(catalogue, &endpoint, &goal.retire, &rows[&goal.retire])?,
        head: row_pattern(
            catalogue,
            &endpoint,
            &goal.replacement_target,
            &rows[&goal.replacement_target],
        )?,
        exists: BTreeMap::new(),
    }];
    for (id, fields) in rows.iter().filter(|(id, fields)| is_source(id, fields)) {
        if let Err(limit) = meter.charge(
            Limit::Work,
            (fields.len() as u64).saturating_mul(2).saturating_add(1),
        ) {
            return Ok(unfinished(limit, Phase::SourceBody, scope));
        }
        let successor = successor_id(goal, id);
        if rows.contains_key(&successor) || !keys.insert(successor.clone()) {
            return Err(InputError::new(
                "$.origin",
                format!(
                    "derived successor {}/{} is occupied",
                    successor.relation, successor.key
                ),
            ));
        }
        let mut successor_fields = fields.clone();
        successor_fields.insert(
            goal.incoming_arrow.clone(),
            goal.replacement_target.key.clone(),
        );
        rules.push(ReadOnlyTgd {
            body: row_pattern(catalogue, "source", id, fields)?,
            head: row_pattern(catalogue, "successor", &successor, &successor_fields)?,
            exists: BTreeMap::new(),
        });
        declared.insert(id.clone(), (successor, successor_fields));
    }
    let spec = match admit_read_only_spec(
        catalogue,
        ReadOnlySpec {
            target: rules,
            denials: Vec::new(),
            equalities: Vec::new(),
        },
        meter,
    )? {
        Run::Finished(spec) => spec,
        Run::Unfinished(stop) => {
            return Ok(Run::Unfinished(with_scope(stop, Phase::Admission, scope)))
        }
    };
    let chase_goal = ReadOnlyGoal {
        pin: goal.origin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: spec.digest(),
        },
    };
    Ok(Run::Finished(Origin {
        source,
        successors: declared,
        chase_goal,
        spec,
        _successor_rows: lease,
    }))
}

fn check_chase_target(
    origin: &Origin,
    target: &[SymRow],
    input: &Ref,
    meter: &mut Meter,
) -> Result<Run<()>, MigrationError> {
    let source = origin.source.rows();
    if target.len() != source.len().saturating_add(origin.successors.len()) {
        return Err(MigrationError::OriginNotSatisfied);
    }
    if let Err(limit) = meter.charge(
        Limit::Work,
        (origin.successors.len() as u64).saturating_add(target.len() as u64),
    ) {
        return Ok(unfinished(limit, Phase::SourceBody, input));
    }
    let expected: BTreeMap<_, _> = origin
        .successors
        .values()
        .map(|(row, fields)| (row, fields))
        .collect();
    let mut seen = BTreeSet::new();
    for row in target {
        if let Err(limit) = meter.charge(Limit::Work, row.fields.len() as u64) {
            return Ok(unfinished(limit, Phase::SourceBody, input));
        }
        let Some(id) = super::match_search::ground_id(&row.id) else {
            return Err(MigrationError::OriginNotSatisfied);
        };
        let Some(fields) = expected.get(&id).copied().or_else(|| source.get(&id)) else {
            return Err(MigrationError::OriginNotSatisfied);
        };
        if row.fields.len() != fields.len()
            || !row
                .fields
                .iter()
                .zip(fields)
                .all(|((actual_field, actual), (field, text))| {
                    field == actual_field
                        && matches!(actual, Value::Const(value) if &value.text == text)
                })
            || !seen.insert(id)
        {
            return Err(MigrationError::OriginNotSatisfied);
        }
    }
    Ok(Run::Finished(()))
}

/// Chase the exact retained source to produce a replayable successor log.
pub fn record_origin(
    root: &Path,
    goal: &MigrationGoal,
    meter: &mut Meter,
) -> Result<Run<ReadOnlyLog>, MigrationError> {
    let scope = doc_ref(goal)?;
    let (store, ids) = PinnedStore::open_proof_world(root)?;
    if let Run::Unfinished(stop) = store.verify_proof_history(goal.origin, goal.origin, meter)? {
        return Ok(Run::Unfinished(with_scope(stop, Phase::Scan, &scope)));
    }
    let origin = match origin_input(&store, ids, goal, &scope, meter)? {
        Run::Finished(origin) => origin,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    let replay = match read_only_chase(&store, &origin.chase_goal, &origin.spec, meter)? {
        Run::Finished(replay) => replay,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    if replay.finish != ReadOnlyFinish::Satisfied {
        return Err(MigrationError::OriginNotSatisfied);
    }
    if let Run::Unfinished(stop) = check_chase_target(&origin, &replay.target, &scope, meter)? {
        return Ok(Run::Unfinished(stop));
    }
    Ok(Run::Finished(replay.log))
}

struct Derived {
    goal: Ref,
    origin_log: Ref,
    state: Derivation,
}

fn derive(
    root: &Path,
    goal: &MigrationGoal,
    current: Pin,
    log: &ReadOnlyLog,
    meter: &mut Meter,
) -> Result<Run<Derived>, MigrationError> {
    let scope = doc_ref(goal)?;
    let (store, ids) = PinnedStore::open_proof_world(root)?;
    if let Run::Unfinished(stop) = store.verify_proof_history(goal.origin, current, meter)? {
        return Ok(Run::Unfinished(with_scope(stop, Phase::Scan, &scope)));
    }
    let origin = match origin_input(&store, ids, goal, &scope, meter)? {
        Run::Finished(origin) => origin,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    let replay = match verify_read_only_log(&store, &origin.chase_goal, &origin.spec, log, meter)? {
        Run::Finished(replay) => replay,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    if replay.finish != ReadOnlyFinish::Satisfied {
        return Err(MigrationError::OriginNotSatisfied);
    }
    if let Run::Unfinished(stop) = check_chase_target(&origin, &replay.target, &scope, meter)? {
        return Ok(Run::Unfinished(stop));
    }
    let origin_log = doc_ref(&replay.log)?;
    let now = match scan_pin(&store, current, &ids, meter)? {
        Run::Finished(now) => now,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(with_scope(stop, Phase::Scan, &scope))),
    };
    let state = match plan::derive(
        store.catalogue().schema(),
        goal,
        origin.source.rows(),
        now.rows(),
        &origin.successors,
        meter,
    )? {
        Run::Finished(state) => state,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(with_scope(stop, Phase::Plot, &scope))),
    };
    Ok(Run::Finished(Derived {
        goal: scope,
        origin_log,
        state,
    }))
}

fn request_key(goal: &Ref, origin_log: &Ref, current: Pin, kind: MigrationUnitKind) -> String {
    let mut key = CanonWriter::new();
    key.write_tag("brix.world.migration.unit-key@1");
    key.write_bytes(goal.digest.as_bytes());
    key.write_bytes(origin_log.digest.as_bytes());
    key.write_bytes(current.manifest_digest.as_bytes());
    key.write_uint(current.revision_seq);
    key.write_bytes(current.revision_digest.as_bytes());
    key.write_tag(match kind {
        MigrationUnitKind::Rewire => "rewire",
        MigrationUnitKind::Retire => "retire",
    });
    format!("migration/{}/unit/0", key.digest(Domain::Value).to_hex())
}

fn completion(goal: &MigrationGoal, target: Pin, derived: Derived) -> MigrationCompletion {
    MigrationCompletion {
        goal: derived.goal,
        origin: goal.origin,
        target,
        origin_log: derived.origin_log,
    }
}

/// Replot from an exact published target using the unchanged origin and log.
pub fn plan_next(
    root: &Path,
    goal: &MigrationGoal,
    current: Pin,
    log: &ReadOnlyLog,
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<MigrationStatus>, MigrationError> {
    let derived = match derive(root, goal, current, log, meter)? {
        Run::Finished(derived) => derived,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    let status = match derived.state {
        Derivation::Remaining(blockers) => MigrationStatus::Remaining(blockers),
        Derivation::Satisfied => MigrationStatus::Satisfied(completion(goal, current, derived)),
        Derivation::Ready { kind, rule } => {
            let key = request_key(&derived.goal, &derived.origin_log, current, kind);
            let request = match proof_publication::preview(root, current, &rule, &key, budget) {
                Ok(request) => request,
                Err(PreviewError::BudgetExceeded) => {
                    return Ok(unfinished(Limit::Work, Phase::Plot, &derived.goal))
                }
                Err(error) => return Err(error.into()),
            };
            let plan = MigrationPlan {
                goal: derived.goal,
                target: current,
                origin_log: derived.origin_log,
                kind,
                request,
            };
            if let Err(limit) = meter.charge(Limit::Bytes, encode_doc(&plan)?.len() as u64) {
                return Ok(unfinished(limit, Phase::Plot, &plan.goal));
            }
            MigrationStatus::Ready(plan)
        }
    };
    Ok(Run::Finished(status))
}

fn verify_plan(
    root: &Path,
    goal: &MigrationGoal,
    current: Pin,
    log: &ReadOnlyLog,
    proposed: &MigrationPlan,
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<MigrationPlan>, MigrationError> {
    if proposed.target != current
        || proposed.request.base != current
        || proposed.goal != doc_ref(goal)?
    {
        return Err(MigrationError::InvalidPlan);
    }
    let expected = match plan_next(root, goal, current, log, meter, budget)? {
        Run::Finished(MigrationStatus::Ready(expected)) => expected,
        Run::Finished(_) => return Err(MigrationError::InvalidPlan),
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    let bytes = encode_doc(&expected)?;
    let supplied = encode_doc(proposed)?;
    if let Err(limit) = meter.charge(Limit::Bytes, supplied.len() as u64) {
        return Ok(unfinished(limit, Phase::Plot, &expected.goal));
    }
    if bytes != supplied {
        return Err(MigrationError::InvalidPlan);
    }
    Ok(Run::Finished(expected))
}

/// Recompute the exact next unit and submit it to the independent locked writer.
pub fn execute_next(
    root: &Path,
    goal: &MigrationGoal,
    expected_current: Pin,
    log: &ReadOnlyLog,
    proposed: &MigrationPlan,
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<ProofPublicationReceipt>, MigrationError> {
    let expected = match verify_plan(root, goal, expected_current, log, proposed, meter, budget)? {
        Run::Finished(expected) => expected,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    match proof_publication::apply(root, &expected.request, budget) {
        Ok(receipt) => Ok(Run::Finished(receipt)),
        Err(PreviewError::BudgetExceeded) => {
            Ok(unfinished(Limit::Work, Phase::Gate, &expected.goal))
        }
        Err(error) => Err(error.into()),
    }
}

/// Check that a retained publication receipt belongs to the derived unit.
#[expect(
    clippy::too_many_arguments,
    reason = "the verifier takes the expected goal, plan and target separately from the retained receipt"
)]
pub fn verify_unit(
    root: &Path,
    goal: &MigrationGoal,
    expected_current: Pin,
    log: &ReadOnlyLog,
    proposed: &MigrationPlan,
    receipt: &ProofPublicationReceipt,
    meter: &mut Meter,
    budget: Budget,
) -> Result<Run<()>, MigrationError> {
    let expected = match verify_plan(root, goal, expected_current, log, proposed, meter, budget)? {
        Run::Finished(expected) => expected,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    if receipt.parent != expected_current
        || receipt.request_key != expected.request.request_key
        || receipt.request_digest != expected.request.digest()?
        || receipt.result_digest != expected.request.expected_result_digest
    {
        return Err(MigrationError::InvalidReceipt);
    }
    match proof_publication::verify(root, receipt, budget) {
        Ok(_) => Ok(Run::Finished(())),
        Err(PreviewError::BudgetExceeded) => {
            Ok(unfinished(Limit::Work, Phase::Gate, &expected.goal))
        }
        Err(error) => Err(error.into()),
    }
}

/// Recheck completion on the actual published pin against the immutable source.
pub fn verify_completion(
    root: &Path,
    goal: &MigrationGoal,
    expected_target: Pin,
    log: &ReadOnlyLog,
    proposed: &MigrationCompletion,
    meter: &mut Meter,
) -> Result<Run<()>, MigrationError> {
    if proposed.target != expected_target
        || proposed.origin != goal.origin
        || proposed.goal != doc_ref(goal)?
    {
        return Err(MigrationError::InvalidCompletion);
    }
    match derive(root, goal, expected_target, log, meter)? {
        Run::Finished(derived) => {
            if matches!(derived.state, Derivation::Satisfied)
                && *proposed == completion(goal, expected_target, derived)
            {
                Ok(Run::Finished(()))
            } else {
                Err(MigrationError::InvalidCompletion)
            }
        }
        Run::Unfinished(stop) => Ok(Run::Unfinished(stop)),
    }
}
