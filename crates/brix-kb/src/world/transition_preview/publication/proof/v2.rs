//! Proof-policy profile @2: multi-step units, row/unit/finish gate sites,
//! GatePropV1 formulas, role-split authority and policy denials.
//!
//! The retained record carries only evidence. Every requirement is derived
//! afresh from the authenticated policy and the replayed steps, and the record
//! is accepted only when it equals that derivation. A policy @1 world keeps its
//! own writer and reader untouched; this profile is selected by the policy
//! document itself.
use super::super::super::proof_gate::{
    self,
    instantiate::{self, FormulaEvidence, FormulaInput, Side},
    prop::{AdmitCtx, Formula, ProofLimits},
    ProofGatePolarity, ProofGateRole,
};
use super::super::super::{
    pinned_snapshot_with_program, result_digest, scan, stage_rows, Base, PreviewError, RowId, Rows,
    Rule, Schema,
};
use super::super::{
    decode_document, digest_json, document_digest, encode_document, head_base, read_document,
    record_path, CheckedTransition, MAX_REQUEST_KEY,
};
use super::{spend, ProofPublicationReceipt};
use crate::world::categorical::chase::{
    admit_read_only_spec, check_read_only_goal, ReadOnlyFinish, ReadOnlyGoal, ReadOnlySpec,
};
use crate::world::categorical::match_search::{find, Instance};
use crate::world::categorical::{
    apply_rule2, check_pattern, check_template, instantiate_detailed, Catalogue, PinnedStore,
};
use crate::world::session::transition_record_digest;
use crate::world::transition_contract::{
    doc_digest, At, Engine, InputError, Matches, Meter, MeterLimits, Mode, Pattern, Pin, Query,
    Ref, ReplayProfile, Require, Run, Scoped, Selection, Template, WireDoc, WorldIds,
};
use crate::world::{
    RelationDecl, WorldBatch, WorldBatchOp, WorldError, WorldKey, WorldManifest, WorldRevision,
    WorldSession,
};
use brix_canon::Digest;
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const POLICY_TAG: &str = "brix.world.proof-world-policy@2";
const GATE_TAG: &str = "brix.world.proof-gate-policy@2";
const REQUEST_TAG: &str = "brix.world.transition.request@2";
pub(super) const RECORD_FORMAT: &str = "brix.world.proof-transition-record@2";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Add,
    Remove,
    Update,
}
impl Change {
    fn label(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Update => "update",
        }
    }
}

/// What a relation's policy says about one kind of change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    Deny,
    Permit,
    /// Every declared gate for the trigger must hold and at least one of them
    /// must be an Authorization gate.
    RequireProof,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationActions {
    pub add: Grant,
    pub remove: Grant,
    pub update: Grant,
}
impl RelationActions {
    fn grant(&self, change: Change) -> Grant {
        match change {
            Change::Add => self.add,
            Change::Remove => self.remove,
            Change::Update => self.update,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GateOn {
    Row {
        relation: String,
        change: Change,
    },
    /// Runs at the net site of every unit, even a zero-net trace.
    EveryUnit,
    /// Integrity only, at the goal-completion statement of a Finish unit.
    FinishIntegrity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateV2 {
    pub on: GateOn,
    pub role: ProofGateRole,
    pub formula: Formula,
    pub limits: ProofLimits,
}
impl GateV2 {
    fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(GATE_TAG, self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofPolicyV2 {
    pub format: String,
    pub schema: Schema,
    pub actions: BTreeMap<String, RelationActions>,
    pub gates: BTreeMap<String, GateV2>,
    /// Patterns that must have no match at every step result and the unit result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denials: Vec<Pattern>,
    /// Pinned templates a touched (relation, change) must be an exact
    /// instantiation of. The guard is policy, never read from a request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<TemplateGuard>,
}

/// `selection_guard`: the unit's whole step list must equal the expansion of
/// `template` found by `query` on the exact unit parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateGuard {
    pub relation: String,
    pub change: Change,
    pub template: Template,
    pub query: Query,
    pub selection: Selection,
}

impl ProofPolicyV2 {
    pub const FORMAT: &'static str = POLICY_TAG;
    pub fn new(
        schema: Schema,
        actions: BTreeMap<String, RelationActions>,
        gates: BTreeMap<String, GateV2>,
        denials: Vec<Pattern>,
    ) -> Self {
        Self {
            format: POLICY_TAG.into(),
            schema,
            actions,
            gates,
            denials,
            guards: Vec::new(),
        }
    }
    pub fn with_guards(mut self, guards: Vec<TemplateGuard>) -> Self {
        self.guards = guards;
        self
    }
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        decode_document(bytes)
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(POLICY_TAG, self)
    }

    pub(super) fn validate(&self) -> Result<(), PreviewError> {
        if self.format != POLICY_TAG {
            return Err(PreviewError::InvalidSchema);
        }
        self.schema.validate()?;
        if !self.schema.gates.is_empty() || self.actions.keys().ne(self.schema.relations.keys()) {
            return Err(PreviewError::InvalidSchema);
        }
        let mut authorized: Vec<(String, Change)> = Vec::new();
        for (name, gate) in &self.gates {
            if name.is_empty() {
                return Err(PreviewError::InvalidSchema);
            }
            let (subject, add) = match &gate.on {
                GateOn::Row { relation, change } => {
                    let actions = self
                        .actions
                        .get(relation)
                        .ok_or(PreviewError::InvalidSchema)?;
                    if actions.grant(*change) != Grant::RequireProof {
                        return Err(PreviewError::InvalidSchema);
                    }
                    if gate.role == ProofGateRole::Authorization {
                        authorized.push((relation.clone(), *change));
                    }
                    (Some(relation.as_str()), *change == Change::Add)
                }
                GateOn::EveryUnit => (None, false),
                GateOn::FinishIntegrity => {
                    if gate.role != ProofGateRole::Integrity {
                        return Err(PreviewError::InvalidSchema);
                    }
                    (None, false)
                }
            };
            gate.formula.admit(
                &AdmitCtx {
                    schema: &self.schema,
                    subject,
                    role: gate.role,
                    add,
                },
                &gate.limits,
            )?;
        }
        for (relation, actions) in &self.actions {
            for change in [Change::Add, Change::Remove, Change::Update] {
                if actions.grant(change) == Grant::RequireProof
                    && !authorized.contains(&(relation.clone(), change))
                {
                    return Err(PreviewError::InvalidSchema);
                }
            }
        }
        for pattern in &self.denials {
            let cat =
                Catalogue::new(self.schema.clone()).map_err(|_| PreviewError::InvalidSchema)?;
            let mut meter = meter_for(100_000);
            match check_pattern(&cat, pattern.clone(), &mut meter) {
                Ok(Run::Finished(_)) => {}
                _ => return Err(PreviewError::InvalidSchema),
            }
        }
        let mut guarded = BTreeSet::new();
        for guard in &self.guards {
            let admitted = matches!(
                (guard.query.require, guard.selection),
                (Require::Unique, Selection::Unique)
                    | (Require::All, Selection::ForEach)
                    | (Require::All, Selection::Explicit(_))
            );
            if !admitted
                || !self.actions.contains_key(&guard.relation)
                || !guarded.insert((guard.relation.clone(), guard.change))
            {
                return Err(PreviewError::InvalidSchema);
            }
            let cat =
                Catalogue::new(self.schema.clone()).map_err(|_| PreviewError::InvalidSchema)?;
            match check_template(&cat, guard.template.clone(), &mut meter_for(100_000)) {
                Ok(Run::Finished(_)) => {}
                _ => return Err(PreviewError::InvalidSchema),
            }
        }
        Ok(())
    }
}

/// The policy generation a managed proof world was created under.
pub(in crate::world) enum AnyPolicy {
    V1(super::ProofWorldPolicy),
    V2(ProofPolicyV2),
}
impl AnyPolicy {
    pub(in crate::world) fn schema(&self) -> &Schema {
        match self {
            Self::V1(p) => &p.schema,
            Self::V2(p) => &p.schema,
        }
    }
}

/// Version-dispatching policy reader. A document is read as @1 first; the @2
/// document carries a `format` key that @1 rejects, so the two cannot alias.
pub(in crate::world) fn load_any(world: &WorldSession) -> Result<AnyPolicy, PreviewError> {
    match super::load_policy(world) {
        Ok(policy) => Ok(AnyPolicy::V1(policy)),
        Err(first) => match load_v2(world) {
            Ok(policy) => Ok(AnyPolicy::V2(policy)),
            Err(_) => Err(first),
        },
    }
}

pub(in crate::world) fn load_v2(world: &WorldSession) -> Result<ProofPolicyV2, PreviewError> {
    let bytes = read_document(&world.paths.transition_proof_policy_file())?;
    let policy: ProofPolicyV2 = decode_document(&bytes)?;
    if encode_document(&policy)? != bytes || policy.digest()? != world.manifest().program_digest {
        return Err(PreviewError::IncompleteCatalogue);
    }
    policy.validate()?;
    Ok(policy)
}

/// Pin a policy @2 envelope in a new managed world.
pub fn init(root: &Path, world_id: &str, policy: &ProofPolicyV2) -> Result<Base, PreviewError> {
    policy.validate()?;
    if world_id.is_empty() || world_id.len() > MAX_REQUEST_KEY {
        return Err(PreviewError::InvalidSchema);
    }
    let bytes = encode_document(policy)?;
    let relations = policy
        .schema
        .relations
        .iter()
        .map(|(name, relation)| {
            RelationDecl::new(
                name,
                vec![relation.key_field.clone()],
                relation.value_fields().into_iter().cloned().collect(),
                Vec::new(),
            )
        })
        .collect();
    let manifest = WorldManifest::new(world_id, "genesis", policy.digest()?, relations);
    WorldSession::create_proof_transition(root, manifest, &bytes)?;
    head_base(&WorldSession::open_transition_for_views(root)?)
}

// ---------------------------------------------------------------------------
// Request and record wire
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Purpose {
    Direct,
    /// Completes a goal: the independently recomputed finish check must be
    /// Satisfied on the staged result rows.
    Finish {
        spec: ReadOnlySpec,
    },
}

/// An ordered unit of concrete rule steps against one pinned parent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitRequest {
    pub base: Base,
    pub request_key: String,
    #[serde(with = "digest_json")]
    pub expected_result_digest: Digest,
    pub purpose: Purpose,
    pub steps: Vec<RuleDto>,
}

/// `Rule` has no `PartialEq`; compare through its canonical encoding.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RuleDto(pub Rule);
impl PartialEq for RuleDto {
    fn eq(&self, other: &Self) -> bool {
        self.0.left == other.0.left
            && self.0.interface == other.0.interface
            && self.0.right == other.0.right
    }
}
impl Eq for RuleDto {}

const MAX_STEPS: usize = 64;

impl UnitRequest {
    pub fn new(
        base: Base,
        steps: Vec<Rule>,
        request_key: &str,
        expected_result_digest: Digest,
        purpose: Purpose,
    ) -> Result<Self, PreviewError> {
        if request_key.is_empty() || request_key.len() > MAX_REQUEST_KEY {
            return Err(PreviewError::InvalidRequestKey);
        }
        if steps.is_empty() || steps.len() > MAX_STEPS {
            return Err(PreviewError::InvalidRecord);
        }
        let request = Self {
            base,
            request_key: request_key.to_owned(),
            expected_result_digest,
            purpose,
            steps: steps.into_iter().map(RuleDto).collect(),
        };
        request.digest()?;
        Ok(request)
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(REQUEST_TAG, self)
    }
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        decode_document(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Site {
    Step { index: u32 },
    Net,
    Finish,
}
impl Site {
    fn tag(&self) -> String {
        match self {
            Self::Step { index } => format!("step:{index}"),
            Self::Net => "net".into(),
            Self::Finish => "finish".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateReportV2 {
    pub gate: String,
    pub role: ProofGateRole,
    pub subject: Option<RowId>,
    pub change: Option<Change>,
    #[serde(with = "digest_json")]
    pub declaration: Digest,
    pub evidence: FormulaEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteRecord {
    pub site: Site,
    #[serde(with = "digest_json")]
    pub before: Digest,
    #[serde(with = "digest_json")]
    pub after: Digest,
    pub reports: Vec<GateReportV2>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishCheck {
    #[serde(with = "digest_json")]
    pub spec: Digest,
    /// Always `satisfied`: any other outcome is a refusal, never a record.
    pub outcome: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordV2 {
    pub format: String,
    pub request: UnitRequest,
    pub sites: Vec<SiteRecord>,
    pub finish: Option<FinishCheck>,
}
impl RecordV2 {
    /// Strictly decode a retained record; decoding alone verifies nothing.
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        strict_record(bytes)
    }
}

pub(super) fn strict_record(bytes: &[u8]) -> Result<RecordV2, PreviewError> {
    let record: RecordV2 = decode_document(bytes)?;
    if record.format != RECORD_FORMAT || encode_document(&record)? != bytes {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(record)
}

// ---------------------------------------------------------------------------
// Derivation: the only place requirements and evidence come from
// ---------------------------------------------------------------------------

fn meter_for(work: u64) -> Meter {
    Meter::new(MeterLimits {
        work,
        bytes: 1 << 26,
        firings: work,
        unions: work,
        rows: 1 << 20,
        nulls: 1 << 16,
        depth: 256,
        matches: work,
        attempts: work,
    })
}

fn diff(before: &Rows, after: &Rows) -> Vec<(RowId, Change)> {
    let mut out = Vec::new();
    for (id, fields) in before {
        match after.get(id) {
            None => out.push((id.clone(), Change::Remove)),
            Some(other) if other != fields => out.push((id.clone(), Change::Update)),
            Some(_) => {}
        }
    }
    for id in after.keys().filter(|id| !before.contains_key(*id)) {
        out.push((id.clone(), Change::Add));
    }
    out.sort();
    out
}

struct Req<'a> {
    gate: &'a str,
    decl: &'a GateV2,
    subject: Option<RowId>,
    change: Option<Change>,
}

struct Derived {
    results: Vec<Rows>,
    sites: Vec<SiteRecord>,
    finish: Option<FinishCheck>,
}

fn unit_site() -> RowId {
    RowId {
        relation: "<unit>".into(),
        key: String::new(),
    }
}

fn check_grants(
    policy: &ProofPolicyV2,
    changes: &[(RowId, Change)],
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    for (id, change) in changes {
        spend(budget, 1)?;
        if policy.actions[&id.relation].grant(*change) == Grant::Deny {
            return Err(PreviewError::PolicyDenied {
                subject: id.clone(),
                change: change.label(),
            });
        }
    }
    Ok(())
}

fn requirements<'a>(
    policy: &'a ProofPolicyV2,
    gate_changes: &[(RowId, Change)],
    every_unit: bool,
    finish: bool,
    budget: &mut Budget,
) -> Result<Vec<Req<'a>>, PreviewError> {
    let mut out = Vec::new();
    let max = super::super::MAX_KB_JSON_BYTES / 64;
    for (name, decl) in &policy.gates {
        spend(budget, 1)?;
        match &decl.on {
            GateOn::Row { relation, change } => {
                for (id, c) in gate_changes {
                    spend(budget, 1)?;
                    if id.relation == *relation && c == change {
                        if out.len() >= max {
                            return Err(PreviewError::BudgetExceeded);
                        }
                        out.push(Req {
                            gate: name,
                            decl,
                            subject: Some(id.clone()),
                            change: Some(*c),
                        });
                    }
                }
            }
            GateOn::EveryUnit if every_unit => out.push(Req {
                gate: name,
                decl,
                subject: None,
                change: None,
            }),
            GateOn::FinishIntegrity if finish => out.push(Req {
                gate: name,
                decl,
                subject: None,
                change: None,
            }),
            _ => {}
        }
    }
    Ok(out)
}

fn check_denials(
    policy: &ProofPolicyV2,
    cat: &Catalogue,
    rows: &Rows,
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    if policy.denials.is_empty() {
        return Ok(());
    }
    let instance = Instance::from_rows(cat, rows).map_err(|_| PreviewError::InvalidRecord)?;
    for pattern in &policy.denials {
        let work = budget.max_steps as u64;
        let mut meter = meter_for(work);
        let checked = match check_pattern(cat, pattern.clone(), &mut meter) {
            Ok(Run::Finished(c)) => c,
            Ok(Run::Unfinished(_)) => return Err(PreviewError::BudgetExceeded),
            Err(_) => return Err(PreviewError::InvalidSchema),
        };
        let query = Query {
            mode: Mode::Arbitrary,
            require: Require::Absent,
            seed: BTreeMap::new(),
        };
        let found = find(&instance, &checked, &query, Engine::Scan, &mut meter)
            .map_err(|_| PreviewError::InvalidRecord)?;
        match found.result {
            // Only an exhaustive NoMatch passes; an interrupted search never does.
            Run::Finished(Matches::NoMatch) => {}
            Run::Finished(_) => {
                return Err(PreviewError::PolicyDenied {
                    subject: RowId {
                        relation: "<denial>".into(),
                        key: checked.digest().to_hex(),
                    },
                    change: "denial",
                })
            }
            Run::Unfinished(_) => return Err(PreviewError::BudgetExceeded),
        }
        spend(budget, rows.len().saturating_add(1))?;
    }
    Ok(())
}

/// The expansion a guard authorizes, applied step by step to the unit parent.
fn guard_expansion(
    policy: &ProofPolicyV2,
    guard: &TemplateGuard,
    request: &UnitRequest,
    parent: &Rows,
    parent_digest: Digest,
    budget: &mut Budget,
) -> Result<Vec<Rows>, PreviewError> {
    let denied = |why: &'static str| PreviewError::PolicyDenied {
        subject: unit_site(),
        change: why,
    };
    let cat = Catalogue::new(policy.schema.clone()).map_err(|_| PreviewError::InvalidSchema)?;
    let mut meter = meter_for(budget.max_steps as u64);
    let checked = match check_template(&cat, guard.template.clone(), &mut meter) {
        Ok(Run::Finished(c)) => c,
        Ok(Run::Unfinished(_)) => return Err(PreviewError::BudgetExceeded),
        Err(_) => return Err(PreviewError::InvalidSchema),
    };
    let instance = Instance::from_rows(&cat, parent).map_err(|_| PreviewError::InvalidRecord)?;
    let found = find(
        &instance,
        checked.left(),
        &guard.query,
        Engine::Indexed,
        &mut meter,
    )
    .map_err(|_| denied("guard"))?;
    let program = policy.digest()?;
    let at = Scoped {
        at: At {
            pin: request.base,
            logical: parent_digest,
        },
        ids: WorldIds {
            schema: cat.digest(),
            policy: program,
            program,
            profile: doc_digest(&ReplayProfile::BETA1)
                .map_err(|e| PreviewError::Document(e.to_string()))?,
        },
    };
    let rules = match instantiate_detailed(
        &at,
        parent,
        &checked,
        &guard.query,
        &guard.selection,
        &found,
        &mut meter,
    ) {
        Ok(Run::Finished(rules)) => rules,
        Ok(Run::Unfinished(_)) => return Err(PreviewError::BudgetExceeded),
        // Ambiguous, mismatched and invalid selections authorize nothing.
        Err(_) => return Err(denied("guard")),
    };
    spend(budget, parent.len().saturating_mul(rules.len().max(1)))?;
    let mut rows = parent.clone();
    let mut out = Vec::new();
    for rule in &rules {
        rows = apply_rule2(&policy.schema, &rows, rule).map_err(|_| denied("guard"))?;
        out.push(rows.clone());
    }
    Ok(out)
}

struct Ctx<'a> {
    policy: &'a ProofPolicyV2,
    schema_digest: Digest,
    policy_digest: Digest,
    program: Digest,
    request: &'a UnitRequest,
    request_digest: Digest,
    parent: Rows,
    parent_digest: Digest,
}

impl Ctx<'_> {
    fn judge(
        &self,
        site: &Site,
        req: &Req<'_>,
        after: &Rows,
        after_digest: Digest,
        budget: &mut Budget,
    ) -> Result<GateReportV2, PreviewError> {
        let (rows, side, rows_digest) = match req.decl.role {
            // Authorization is judged at the exact unit parent and nowhere else.
            ProofGateRole::Authorization => (&self.parent, Side::Parent, self.parent_digest),
            ProofGateRole::Integrity => (after, Side::Result, after_digest),
        };
        let input = FormulaInput {
            schema: &self.policy.schema,
            schema_digest: self.schema_digest,
            policy: self.policy_digest,
            program: self.program,
            gate: req.gate,
            role: req.decl.role,
            formula: &req.decl.formula,
            limits: req.decl.limits,
            parent: self.request.base,
            request: self.request_digest,
            site: &site.tag(),
            subject: req.subject.as_ref(),
            rows,
            side,
            rows_digest,
        };
        let judged = instantiate::judge(&input, budget)?;
        if !judged.holds() {
            return Err(PreviewError::ProofViolated {
                gate: req.gate.to_owned(),
                subject: req.subject.clone().unwrap_or_else(unit_site),
            });
        }
        debug_assert_eq!(judged.evidence.kernel.polarity, ProofGatePolarity::Holds);
        Ok(GateReportV2 {
            gate: req.gate.to_owned(),
            role: req.decl.role,
            subject: req.subject.clone(),
            change: req.change,
            declaration: req.decl.digest()?,
            evidence: judged.evidence,
        })
    }
}

/// Recompute the whole unit from the verified parent rows.
fn derive(
    policy: &ProofPolicyV2,
    request: &UnitRequest,
    parent: Rows,
    budget: &mut Budget,
) -> Result<Derived, PreviewError> {
    let schema = &policy.schema;
    let cat = Catalogue::new(schema.clone()).map_err(|_| PreviewError::InvalidSchema)?;
    let policy_digest = policy.digest()?;
    let ctx = Ctx {
        policy,
        schema_digest: schema.digest()?,
        policy_digest,
        program: policy_digest,
        request,
        request_digest: request.digest()?,
        parent_digest: result_digest(&parent, schema),
        parent,
    };

    // Stage every concrete step against the preceding intermediate.
    let mut results: Vec<Rows> = Vec::with_capacity(request.steps.len());
    let mut step_changes: Vec<Vec<(RowId, Change)>> = Vec::new();
    for step in &request.steps {
        let before = results.last().unwrap_or(&ctx.parent);
        spend(
            budget,
            proof_gate::stage_cost_for_rows(before.len(), schema, &step.0),
        )?;
        let staged = stage_rows(before.clone(), schema, &step.0)?;
        step_changes.push(diff(&staged.before, &staged.after));
        results.push(staged.after);
    }
    // An all-identity trace has no effective change and is never a revision.
    if step_changes.iter().all(Vec::is_empty) {
        return Err(PreviewError::InvalidRecord);
    }
    let final_rows = results.last().cloned().unwrap_or_default();
    let final_digest = result_digest(&final_rows, schema);
    if final_digest != request.expected_result_digest {
        return Err(PreviewError::ResultMismatch);
    }

    // Every touched (relation, change) with a guard must agree on one guard, and
    // the request's steps must realize its entire independent expansion.
    let net_changes = diff(
        &ctx.parent,
        results.last().ok_or(PreviewError::InvalidRecord)?,
    );
    let touched: BTreeSet<(String, Change)> = step_changes
        .iter()
        .flatten()
        .chain(net_changes.iter())
        .map(|(id, c)| (id.relation.clone(), *c))
        .collect();
    let mut triggered = policy
        .guards
        .iter()
        .filter(|g| touched.contains(&(g.relation.clone(), g.change)));
    if let Some(first) = triggered.next() {
        if triggered.any(|g| {
            g.template != first.template || g.query != first.query || g.selection != first.selection
        }) {
            return Err(PreviewError::PolicyDenied {
                subject: unit_site(),
                change: "guard",
            });
        }
        let expected = guard_expansion(
            policy,
            first,
            request,
            &ctx.parent,
            ctx.parent_digest,
            budget,
        )?;
        if expected != results {
            return Err(PreviewError::PolicyDenied {
                subject: unit_site(),
                change: "guard",
            });
        }
    }

    // Policy denials hold at every intermediate result and at the unit result.
    for rows in &results {
        check_denials(policy, &cat, rows, budget)?;
    }

    let mut sites = Vec::new();
    let mut before_rows = &ctx.parent;
    let mut before_digest = ctx.parent_digest;
    for (i, (rows, changes)) in results.iter().zip(&step_changes).enumerate() {
        let site = Site::Step { index: i as u32 };
        check_grants(policy, changes, budget)?;
        let after_digest = result_digest(rows, schema);
        let reqs = requirements(policy, changes, false, false, budget)?;
        let mut reports = Vec::new();
        for req in &reqs {
            reports.push(ctx.judge(&site, req, rows, after_digest, budget)?);
        }
        sites.push(SiteRecord {
            site,
            before: before_digest,
            after: after_digest,
            reports,
        });
        before_rows = rows;
        before_digest = after_digest;
    }
    let _ = before_rows;

    // Net site: the unit delta, plus every EveryUnit gate even if the net is empty.
    let net = diff(&ctx.parent, &final_rows);
    check_grants(policy, &net, budget)?;
    let covered = |id: &RowId, c: Change| {
        step_changes
            .iter()
            .any(|step| step.iter().any(|(i, k)| i == id && *k == c))
    };
    let uncovered: Vec<_> = net
        .iter()
        .filter(|(id, c)| !covered(id, *c))
        .cloned()
        .collect();
    let reqs = requirements(policy, &uncovered, true, false, budget)?;
    let mut reports = Vec::new();
    for req in &reqs {
        reports.push(ctx.judge(&Site::Net, req, &final_rows, final_digest, budget)?);
    }
    sites.push(SiteRecord {
        site: Site::Net,
        before: ctx.parent_digest,
        after: final_digest,
        reports,
    });

    // Finish: recompute the goal check on the staged rows; gates only follow.
    let mut finish = None;
    if let Purpose::Finish { spec } = &request.purpose {
        finish = Some(check_finish(
            policy,
            request,
            spec,
            &final_rows,
            final_digest,
        )?);
        let reqs = requirements(policy, &[], false, true, budget)?;
        let mut reports = Vec::new();
        for req in &reqs {
            reports.push(ctx.judge(&Site::Finish, req, &final_rows, final_digest, budget)?);
        }
        sites.push(SiteRecord {
            site: Site::Finish,
            before: final_digest,
            after: final_digest,
            reports,
        });
    }
    Ok(Derived {
        results,
        sites,
        finish,
    })
}

fn check_finish(
    policy: &ProofPolicyV2,
    request: &UnitRequest,
    spec: &ReadOnlySpec,
    rows: &Rows,
    rows_digest: Digest,
) -> Result<FinishCheck, PreviewError> {
    let cat = Catalogue::new(policy.schema.clone()).map_err(|_| PreviewError::InvalidSchema)?;
    let mut meter = meter_for(5_000_000);
    let checked = match admit_read_only_spec(&cat, spec.clone(), &mut meter) {
        Ok(Run::Finished(c)) => c,
        _ => return Err(PreviewError::InvalidRecord),
    };
    let program = policy.digest()?;
    let ids = WorldIds {
        schema: cat.digest(),
        policy: program,
        program,
        profile: doc_digest(&ReplayProfile::BETA1)
            .map_err(|e| PreviewError::Document(e.to_string()))?,
    };
    let pin = Pin {
        manifest_digest: request.base.manifest_digest,
        revision_seq: request.base.revision_seq + 1,
        revision_digest: rows_digest,
    };
    let goal = ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: checked.digest(),
        },
    };
    let store = PinnedStore::trusted_memory(cat, vec![(pin, rows.clone())], ids)
        .map_err(|_: InputError| PreviewError::InvalidRecord)?;
    match check_read_only_goal(&store, &goal, &checked, &mut meter) {
        Ok(Run::Finished(ReadOnlyFinish::Satisfied)) => Ok(FinishCheck {
            spec: checked.digest(),
            outcome: "satisfied".into(),
        }),
        Ok(Run::Unfinished(_)) => Err(PreviewError::BudgetExceeded),
        _ => Err(PreviewError::InvalidRecord),
    }
}

fn net_ops(
    schema: &Schema,
    before: &Rows,
    after: &Rows,
) -> Result<Vec<WorldBatchOp>, PreviewError> {
    let mut ops = BTreeMap::new();
    for (id, change) in diff(before, after) {
        match change {
            Change::Remove => {
                ops.insert(
                    id.clone(),
                    WorldBatchOp::Remove {
                        relation: id.relation.clone(),
                        key: WorldKey::from_str(&id.key),
                    },
                );
            }
            Change::Add | Change::Update => {
                ops.insert(
                    id.clone(),
                    WorldBatchOp::Upsert {
                        relation: id.relation.clone(),
                        key: WorldKey::from_str(&id.key),
                        tuple: super::super::super::record(
                            &id,
                            &after[&id],
                            &schema.relations[&id.relation],
                        )
                        .to_tuple(),
                    },
                );
            }
        }
    }
    Ok(ops.into_values().collect())
}

// ---------------------------------------------------------------------------
// Writer, preview and verifier
// ---------------------------------------------------------------------------

/// Build the exact request for a unit at a pinned parent without publishing.
/// Runs every check, so a request that would be refused is refused here.
pub fn preview_unit(
    root: &Path,
    base: Base,
    steps: Vec<Rule>,
    request_key: &str,
    purpose: Purpose,
    mut budget: Budget,
) -> Result<UnitRequest, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let snap = pinned_snapshot_with_program(&world, base, &policy.schema, policy.digest()?)?;
    let parent = scan(&snap, &policy.schema)?;
    policy
        .schema
        .validate_rows(&parent)
        .map_err(PreviewError::InvalidSnapshot)?;
    // The result digest is determined by the steps alone.
    let mut rows = parent.clone();
    for step in &steps {
        rows = stage_rows(rows, &policy.schema, step)?.after;
    }
    let request = UnitRequest::new(
        base,
        steps,
        request_key,
        result_digest(&rows, &policy.schema),
        purpose,
    )?;
    derive(&policy, &request, parent, &mut budget)?;
    Ok(request)
}

pub fn apply_unit(
    root: &Path,
    request: &UnitRequest,
    budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    WorldSession::with_transition_writer(root, |world| apply_locked(world, request, budget))
}

fn rebuild(request: &UnitRequest) -> Result<UnitRequest, PreviewError> {
    UnitRequest::new(
        request.base,
        request.steps.iter().map(|s| s.0.clone()).collect(),
        &request.request_key,
        request.expected_result_digest,
        request.purpose.clone(),
    )
}

fn apply_locked(
    world: &mut WorldSession,
    request: &UnitRequest,
    mut budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    let request = rebuild(request)?;
    let request_digest = request.digest()?;
    let policy = load_v2(world)?;
    if let Some(revision) = world.transition_lookup(&request.request_key)? {
        let (retained, record_digest) = retained_record(world, &revision)?;
        if retained.request.digest()? != request_digest {
            return Err(WorldError::IdempotencyConflict {
                key: request.request_key.clone(),
                reason: "idempotency key reused with different transition intent".into(),
            }
            .into());
        }
        let receipt = ProofPublicationReceipt {
            parent: request.base,
            child: Base {
                manifest_digest: world.manifest().digest(),
                revision_seq: revision.seq,
                revision_digest: revision.revision_digest,
            },
            request_digest,
            record_digest,
            result_digest: request.expected_result_digest,
            request_key: request.request_key.clone(),
            is_idempotent_replay: true,
        };
        verify_committed(world, &policy, &receipt, &mut budget)?;
        if std::fs::File::open(&world.root)
            .and_then(|dir| dir.sync_all())
            .is_err()
        {
            return Err(PreviewError::DeliveryIndeterminate {
                base: request.base,
                request_key: request.request_key.clone(),
                request_digest,
            });
        }
        return Ok(receipt);
    }
    let current = head_base(world)?;
    if current.revision_seq != request.base.revision_seq {
        return Err(WorldError::StaleBaseRevision {
            expected: request.base.revision_seq,
            current: current.revision_seq,
        }
        .into());
    }
    if current != request.base {
        return Err(PreviewError::PinMismatch);
    }
    let snap = pinned_snapshot_with_program(world, request.base, &policy.schema, policy.digest()?)?;
    let parent = scan(&snap, &policy.schema)?;
    policy
        .schema
        .validate_rows(&parent)
        .map_err(PreviewError::InvalidSnapshot)?;
    // Reserve the independent child scan the retained-edge verifier will repeat.
    spend(
        &mut budget,
        parent.len().saturating_mul(2).saturating_add(1),
    )?;
    let derived = derive(&policy, &request, parent.clone(), &mut budget)?;
    let result = derived.results.last().ok_or(PreviewError::InvalidRecord)?;
    let ops = net_ops(&policy.schema, &parent, result)?;
    let record = RecordV2 {
        format: RECORD_FORMAT.into(),
        request: request.clone(),
        sites: derived.sites,
        finish: derived.finish,
    };
    let bytes = encode_document(&record)?;
    let decoded = strict_record(&bytes)?;
    // Replay the encoded bytes against the same staged maps before minting.
    let replay = derive(&policy, &decoded.request, parent, &mut budget)?;
    if replay.sites != decoded.sites || replay.finish != decoded.finish {
        return Err(PreviewError::InvalidRecord);
    }
    let record_digest = transition_record_digest(&bytes);
    let batch = WorldBatch::new(request.base.revision_seq, &request.request_key, ops);
    let token = CheckedTransition::new(current.revision_seq, current.revision_digest, batch, bytes);
    let applied = match world.publish_checked_transition(token) {
        Ok(v) => v,
        Err(WorldError::Io(_) | WorldError::InjectedCrash(_) | WorldError::State(_)) => {
            return Err(PreviewError::DeliveryIndeterminate {
                base: request.base,
                request_key: request.request_key.clone(),
                request_digest,
            })
        }
        Err(e) => return Err(e.into()),
    };
    Ok(ProofPublicationReceipt {
        parent: request.base,
        child: Base {
            manifest_digest: world.manifest().digest(),
            revision_seq: applied.revision_seq,
            revision_digest: applied.revision_digest,
        },
        request_digest,
        record_digest,
        result_digest: request.expected_result_digest,
        request_key: request.request_key.clone(),
        is_idempotent_replay: false,
    })
}

fn retained_record(
    world: &WorldSession,
    revision: &WorldRevision,
) -> Result<(RecordV2, Digest), PreviewError> {
    let digest = revision
        .transition_digest
        .ok_or(PreviewError::InvalidRecord)?;
    let bytes = read_document(&record_path(world, revision.seq))?;
    if transition_record_digest(&bytes) != digest {
        return Err(PreviewError::InvalidRecord);
    }
    Ok((strict_record(&bytes)?, digest))
}

pub(super) fn verify_committed(
    world: &WorldSession,
    policy: &ProofPolicyV2,
    expected: &ProofPublicationReceipt,
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    if expected.parent.manifest_digest != world.manifest().digest()
        || expected.child.manifest_digest != expected.parent.manifest_digest
    {
        return Err(PreviewError::PinMismatch);
    }
    let program = policy.digest()?;
    let child = pinned_snapshot_with_program(world, expected.child, &policy.schema, program)?;
    let revision = &child.revision;
    let (record, record_digest) = retained_record(world, revision)?;
    spend(budget, encode_document(&record)?.len())?;
    rebuild(&record.request)?;
    if record_digest != expected.record_digest
        || record.request.digest()? != expected.request_digest
        || record.request.base != expected.parent
        || record.request.request_key != expected.request_key
        || record.request.expected_result_digest != expected.result_digest
    {
        return Err(PreviewError::InvalidRecord);
    }
    if expected.parent.revision_seq.checked_add(1) != Some(expected.child.revision_seq)
        || revision.expected_base_revision != expected.parent.revision_seq
        || revision.previous_revision_digest != Some(expected.parent.revision_digest)
        || revision.idempotency_key != expected.request_key
    {
        return Err(PreviewError::InvalidRecord);
    }
    let journal = world
        .transition_lookup(&expected.request_key)?
        .ok_or(PreviewError::InvalidRecord)?;
    if journal.seq != revision.seq || journal.revision_digest != revision.revision_digest {
        return Err(PreviewError::InvalidRecord);
    }
    let parent_snap =
        pinned_snapshot_with_program(world, expected.parent, &policy.schema, program)?;
    let before = scan(&parent_snap, &policy.schema)?;
    let after = scan(&child, &policy.schema)?;
    spend(
        budget,
        before.len().saturating_add(after.len()).saturating_add(1),
    )?;
    policy
        .schema
        .validate_rows(&before)
        .map_err(PreviewError::InvalidSnapshot)?;
    policy
        .schema
        .validate_rows(&after)
        .map_err(PreviewError::InvalidSnapshot)?;
    let derived = derive(policy, &record.request, before.clone(), budget)?;
    if derived.results.last() != Some(&after) {
        return Err(PreviewError::ResultMismatch);
    }
    if result_digest(&after, &policy.schema) != expected.result_digest {
        return Err(PreviewError::ResultMismatch);
    }
    // Extra, missing, reordered or wrong-site reports fail here even when each
    // supplied report verifies in isolation.
    if derived.sites != record.sites || derived.finish != record.finish {
        return Err(PreviewError::InvalidRecord);
    }
    let ops = net_ops(&policy.schema, &before, &after)?;
    let mut changed = BTreeMap::<String, Vec<WorldKey>>::new();
    for op in &ops {
        changed
            .entry(op.relation().into())
            .or_default()
            .push(op.key().clone());
    }
    let batch = WorldBatch::new(expected.parent.revision_seq, &expected.request_key, ops);
    if revision.batch_digest != Some(batch.digest()) || revision.changed_keys != changed {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(())
}

#[cfg(test)]
mod v2_tests;
