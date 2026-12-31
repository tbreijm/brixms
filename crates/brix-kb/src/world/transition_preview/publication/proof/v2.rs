//! Proof-policy profile @2: multi-step units, row/unit/finish gate sites,
//! GatePropV1 formulas, role-split authority and policy denials.
//!
//! The retained record carries only evidence. Every requirement is derived
//! afresh from the authenticated policy and the replayed steps, and the record
//! is accepted only when it equals that derivation. A policy @1 world keeps its
//! own writer and reader untouched; this profile is selected by the policy
//! document itself.
pub use super::super::super::proof_gate::wire::{Change, Site};
use super::super::super::proof_gate::{
    self, decision,
    decision::{DecisionInputs, DecisionRequirement},
    instantiate::{self, formula_digest, FormulaInput},
    prop::{AdmitCtx, Formula, ProofLimits, PropTerm, Scope, VarRef},
    wire::{GateBinding, GateEvidence, GateReport2, Trigger},
    ProofGateRole,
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
use crate::world::categorical::final_goal::FinalGoal;
use crate::world::categorical::match_search::{find, validate_seed, Instance};
use crate::world::categorical::{
    apply_rule2, check_pattern, check_template, instantiate_detailed, Catalogue, PinnedStore,
};
use crate::world::session::transition_record_digest;
use crate::world::transition_contract::{
    doc_digest, encode_doc, At, Engine, InputError, Matches, Meter, MeterLimits, Mode, Pattern,
    Pin, Query, Ref, ReplayProfile, Require, Rule2, Run, Scoped, Selection, Template, WireDoc,
    WorldIds,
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
const FINAL_GOAL_TAG: &str = "brix.world.finish-goal@1";
/// Request-key prefix of a credential-issuance unit (C-1 l.95-99). Only the
/// owner entry point `issue_credentials` may publish one; the ordinary writers
/// refuse the prefix, and replay accepts it because the retained key says so.
const ISSUE_PREFIX: &str = "issue:";

const REQUEST_TAG: &str = "brix.world.transition.request@2";
pub(super) const RECORD_FORMAT: &str = "brix.world.proof-transition-record@2";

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

/// F4 `Requirement`: the closed set of positive requirements. Only an audited
/// allowed decision or a kernel-accepted `Holds` can satisfy a gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Requirement {
    DecisionAllows(DecisionRequirement),
    KernelHolds { prop: Formula, limits: ProofLimits },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateV2 {
    pub on: GateOn,
    pub role: ProofGateRole,
    pub requirement: Requirement,
}
impl GateV2 {
    /// A kernel gate with the given formula and bounds.
    pub fn kernel(on: GateOn, role: ProofGateRole, prop: Formula, limits: ProofLimits) -> Self {
        Self {
            on,
            role,
            requirement: Requirement::KernelHolds { prop, limits },
        }
    }
    pub fn decision(on: GateOn, role: ProofGateRole, req: DecisionRequirement) -> Self {
        Self {
            on,
            role,
            requirement: Requirement::DecisionAllows(req),
        }
    }
    /// Digest of the executable gate content (`GateBinding.gate_program`).
    fn program_digest(&self) -> Result<Digest, PreviewError> {
        match &self.requirement {
            Requirement::KernelHolds { prop, .. } => formula_digest(prop),
            Requirement::DecisionAllows(d) => document_digest("brix.world.gate-decision@1", d),
        }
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
    /// Relations that hold approval credentials: ordinary managed transitions
    /// may not write them (C-1 l.95-99). Declared by the policy owner; the
    /// attribute-scoped `Exists` pattern is also recognized without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<String>,
    /// Relations explicitly declared to be ordinary state preconditions.
    /// This overrides credential inference from subject-scoped gate formulas.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preconditions: Vec<String>,
    /// Declared immutable `(relation, field)` pairs enforced on every step and net diff.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub immutable_fields: Vec<crate::world::transition_policy::FieldId>,
    /// Subject-scoped protected grants bound to admitted `Permits` documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_grants: Vec<ProtectedGrant>,
    /// Action-triggered successor obligations enforced on the unit result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub successors: Vec<ActionSuccessors>,
    /// Canonical F2 `Schema2` source document when lowered via `admit_schema2`.
    /// Retains exact F2 `Schema2` and `Policy` distinctions (including schema
    /// permit names) across persistence, genesis pinning, preview and replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_schema2: Option<crate::world::transition_policy::Schema2>,
}

/// A protected action bound to a verified `brix.world.permits@1` document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtectedGrant {
    pub relation: String,
    pub change: Change,
    pub permits_ref: Ref,
    pub permits: crate::world::transition_policy::Permits,
}

/// Per-action successor replacements enforced when `(relation, change)` fires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionSuccessors {
    pub relation: String,
    pub change: Change,
    pub replacements: Vec<crate::world::transition_policy::Replacement>,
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
            credentials: Vec::new(),
            preconditions: Vec::new(),
            immutable_fields: Vec::new(),
            protected_grants: Vec::new(),
            successors: Vec::new(),
            admitted_schema2: None,
        }
    }
    pub fn with_immutable_fields(
        mut self,
        immutable_fields: Vec<crate::world::transition_policy::FieldId>,
    ) -> Self {
        self.immutable_fields = immutable_fields;
        self
    }
    pub fn with_protected_grants(mut self, protected_grants: Vec<ProtectedGrant>) -> Self {
        self.protected_grants = protected_grants;
        self
    }
    pub fn with_successors(mut self, successors: Vec<ActionSuccessors>) -> Self {
        self.successors = successors;
        self
    }
    pub fn with_admitted_schema2(
        mut self,
        schema2: crate::world::transition_policy::Schema2,
    ) -> Self {
        self.admitted_schema2 = Some(schema2);
        self
    }
    pub fn with_preconditions(mut self, preconditions: Vec<String>) -> Self {
        self.preconditions = preconditions;
        self
    }
    pub fn with_credentials(mut self, credentials: Vec<String>) -> Self {
        self.credentials = credentials;
        self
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
    /// Exact F2 `Doc<Policy>` digest when admitted from `Schema2`; otherwise
    /// the standalone `ProofPolicyV2` envelope digest.
    pub fn policy_identity(&self) -> Result<Digest, PreviewError> {
        match &self.admitted_schema2 {
            Some(s2) => doc_digest(&s2.policy).map_err(|e| PreviewError::Document(e.to_string())),
            None => self.digest(),
        }
    }
    /// Exact F2 `Doc<Schema2>` digest when admitted from `Schema2`; otherwise
    /// the catalogue `Schema` digest.
    pub fn schema_identity(&self) -> Result<Digest, PreviewError> {
        match &self.admitted_schema2 {
            Some(s2) => doc_digest(s2).map_err(|e| PreviewError::Document(e.to_string())),
            None => self.schema.digest(),
        }
    }
    pub(in crate::world) fn catalogue(&self) -> Result<Catalogue, PreviewError> {
        Ok(Catalogue::new(self.schema.clone())
            .map_err(|_| PreviewError::InvalidSchema)?
            .with_schema_identity(self.schema_identity()?))
    }

    pub(in crate::world) fn world_ids(&self) -> Result<WorldIds, PreviewError> {
        Ok(WorldIds {
            schema: self.schema_identity()?,
            policy: self.policy_identity()?,
            program: self.digest()?,
            profile: doc_digest(&ReplayProfile::BETA1)
                .map_err(|e| PreviewError::Document(e.to_string()))?,
        })
    }

    /// C-1 requires policies to “scope approval evidence to the exact action
    /// and subject” and allows mutable parent facts to satisfy state
    /// preconditions. A relation is a credential when explicitly declared
    /// or when an Authorization gate compares a direct field of a quantified
    /// row to a direct field of the gated subject. An explicit precondition
    /// declaration overrides inference. Arrow traversal and subject-free
    /// checks can express ordinary state preconditions.
    pub(super) fn credential_relations(&self) -> BTreeSet<String> {
        fn direct(t: &PropTerm, var: &str) -> bool {
            matches!(t, PropTerm::Field { var: VarRef::Bound { name }, arrows, .. }
                if name == var && arrows.is_empty())
        }
        fn subject(t: &PropTerm) -> bool {
            matches!(
                t,
                PropTerm::Field { var: VarRef::Subject, arrows, .. } if arrows.is_empty()
            )
        }
        fn scoped(f: &Formula, var: &str) -> bool {
            match f {
                Formula::True | Formula::False => false,
                Formula::Cmp { lhs, rhs, .. } => {
                    (direct(lhs, var) && subject(rhs)) || (direct(rhs, var) && subject(lhs))
                }
                Formula::And { a, b } | Formula::Or { a, b } => scoped(a, var) || scoped(b, var),
                Formula::ForAll {
                    var: inner, body, ..
                }
                | Formula::Exists {
                    var: inner, body, ..
                } => inner != var && scoped(body, var),
            }
        }
        fn walk(f: &Formula, out: &mut BTreeSet<String>) {
            match f {
                Formula::True | Formula::False | Formula::Cmp { .. } => {}
                Formula::And { a, b } | Formula::Or { a, b } => {
                    walk(a, out);
                    walk(b, out);
                }
                Formula::ForAll { var, scope, body } | Formula::Exists { var, scope, body } => {
                    let (Scope::All { relation } | Scope::Incoming { relation, .. }) = scope;
                    if scoped(body, var) {
                        out.insert(relation.clone());
                    }
                    walk(body, out);
                }
            }
        }
        let mut inferred = BTreeSet::new();
        for gate in self.gates.values() {
            if gate.role == ProofGateRole::Authorization {
                if let Requirement::KernelHolds { prop, .. } = &gate.requirement {
                    walk(prop, &mut inferred);
                }
            }
        }
        let mut out: BTreeSet<String> = inferred
            .into_iter()
            .filter(|r| !self.preconditions.contains(r))
            .collect();
        out.extend(self.credentials.iter().cloned());
        out
    }

    pub(in crate::world) fn validate(&self) -> Result<(), PreviewError> {
        self.validate_core()?;
        if let Some(s2) = &self.admitted_schema2 {
            if !self.credentials.is_empty() || !self.preconditions.is_empty() {
                return Err(PreviewError::InvalidSchema);
            }
            let lookup_template = |r: &Ref| {
                self.guards
                    .iter()
                    .find(|g| {
                        crate::world::transition_contract::doc_ref(&g.template)
                            .ok()
                            .as_ref()
                            == Some(r)
                    })
                    .map(|g| g.template.clone())
            };
            let lookup_permits = |r: &Ref| {
                self.protected_grants
                    .iter()
                    .find(|p| &p.permits_ref == r)
                    .map(|p| p.permits.clone())
            };
            let mut meter = meter_for(5_000_000);
            let rederived = match crate::world::transition_policy::admit_schema2_with_permits(
                s2,
                lookup_template,
                lookup_permits,
                &mut meter,
            ) {
                Ok(Run::Finished(admitted)) => admitted,
                _ => return Err(PreviewError::InvalidSchema),
            };
            if encode_document(rederived.policy())? != encode_document(self)? {
                return Err(PreviewError::InvalidSchema);
            }
        }
        Ok(())
    }

    pub(in crate::world) fn validate_core(&self) -> Result<(), PreviewError> {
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
                    match (actions.grant(*change), gate.role) {
                        (Grant::RequireProof, ProofGateRole::Authorization) => {
                            authorized.push((relation.clone(), *change));
                        }
                        (Grant::RequireProof, ProofGateRole::Integrity)
                        | (Grant::Permit, ProofGateRole::Integrity)
                        | (Grant::Deny, _) => {}
                        (Grant::Permit, ProofGateRole::Authorization) => {
                            return Err(PreviewError::InvalidSchema);
                        }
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
            let ctx = AdmitCtx {
                schema: &self.schema,
                subject,
                role: gate.role,
                add,
            };
            match &gate.requirement {
                Requirement::KernelHolds { prop, limits } => prop.admit(&ctx, limits)?,
                Requirement::DecisionAllows(d) => d.admit(name, &ctx)?,
            }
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
        if self
            .credentials
            .iter()
            .chain(&self.preconditions)
            .any(|c| !self.actions.contains_key(c))
            || self
                .credentials
                .iter()
                .any(|c| self.preconditions.contains(c))
        {
            return Err(PreviewError::InvalidSchema);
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
            // The seed is admitted against the checked template at init and
            // open: names, sorts and catalogue, as the matcher would.
            match check_template(&cat, guard.template.clone(), &mut meter_for(100_000)) {
                Ok(Run::Finished(checked)) => {
                    validate_seed(checked.left(), &guard.query)
                        .map_err(|_| PreviewError::InvalidSchema)?;
                }
                _ => return Err(PreviewError::InvalidSchema),
            }
        }
        for field_id in &self.immutable_fields {
            let known = self
                .schema
                .relations
                .get(&field_id.relation)
                .is_some_and(|r| {
                    r.key_field == field_id.field
                        || r.attributes.contains_key(&field_id.field)
                        || r.arrows.contains_key(&field_id.field)
                });
            if !known {
                return Err(PreviewError::InvalidSchema);
            }
        }
        let mut seen_protected = BTreeSet::new();
        for pg in &self.protected_grants {
            let Some(actions) = self
                .schema
                .relations
                .get(&pg.relation)
                .and_then(|_| self.actions.get(&pg.relation))
            else {
                return Err(PreviewError::InvalidSchema);
            };
            if actions.grant(pg.change) == Grant::Deny
                || !seen_protected.insert((pg.relation.clone(), pg.change))
                || pg.permits_ref.format != crate::world::transition_policy::FORMAT_PERMITS
                || doc_digest(&pg.permits).map_err(|_| PreviewError::InvalidSchema)?
                    != pg.permits_ref.digest
            {
                return Err(PreviewError::InvalidSchema);
            }
            for permit in pg.permits.0.iter() {
                if !self.schema.relations.contains_key(&permit.action.relation)
                    || permit
                        .subject
                        .as_ref()
                        .is_some_and(|s| s.relation != permit.action.relation)
                {
                    return Err(PreviewError::InvalidSchema);
                }
            }
        }
        let mut seen_successors = BTreeSet::new();
        for succ in &self.successors {
            if !self.actions.contains_key(&succ.relation)
                || succ.replacements.is_empty()
                || !seen_successors.insert((succ.relation.clone(), succ.change))
            {
                return Err(PreviewError::InvalidSchema);
            }
            let cat =
                Catalogue::new(self.schema.clone()).map_err(|_| PreviewError::InvalidSchema)?;
            let mut meter = meter_for(100_000);
            for rep in &succ.replacements {
                match crate::world::transition_policy::validate_replacement(
                    &cat,
                    &succ.relation,
                    rep,
                    "$.successors",
                    &mut meter,
                ) {
                    Ok(None) => {}
                    _ => return Err(PreviewError::InvalidSchema),
                }
            }
        }
        Ok(())
    }
}

/// The policy generation a managed proof world was created under.
pub(in crate::world) enum AnyPolicy {
    V1(super::ProofWorldPolicy),
    V2(Box<ProofPolicyV2>),
}
impl AnyPolicy {
    pub(in crate::world) fn schema(&self) -> &Schema {
        match self {
            Self::V1(p) => &p.schema,
            Self::V2(p) => &p.schema,
        }
    }
    pub(in crate::world) fn policy_identity(&self) -> Result<Digest, PreviewError> {
        match self {
            Self::V1(p) => p.digest(),
            Self::V2(p) => p.policy_identity(),
        }
    }
}

/// Version-dispatching policy reader. A document is read as @1 first; the @2
/// document carries a `format` key that @1 rejects, so the two cannot alias.
pub(in crate::world) fn load_any(world: &WorldSession) -> Result<AnyPolicy, PreviewError> {
    match super::load_policy(world) {
        Ok(policy) => Ok(AnyPolicy::V1(policy)),
        Err(first) => match load_v2(world) {
            Ok(policy) => Ok(AnyPolicy::V2(Box::new(policy))),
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
// Boxing `goal` would change the public constructor used by every caller.
#[allow(clippy::large_enum_variant)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Purpose {
    Direct,
    /// Completes a goal: the independently recomputed finish check must be
    /// Satisfied on the staged result rows.
    Finish {
        spec: ReadOnlySpec,
        /// The full goal constraints (target TGDs, EGDs, denials, revised
        /// rows, ST obligations) the final rows must satisfy.
        #[serde(default, skip_serializing_if = "FinalGoal::is_empty")]
        goal: FinalGoal,
    },
    /// A non-final unit of a goal: it retains the goal, bindings and adoptions
    /// it was derived under (F2 `Purpose::Continue`), with the goal document
    /// itself in [`UnitRequest::intent`]. Per-step policy still applies at
    /// every step; the spec's final constraints are judged only by the Finish.
    Continue {
        goal: Ref,
        bindings: Vec<crate::world::categorical::execute::Bind>,
        adoptions: Vec<Ref>,
    },
}

/// The source closure a `Continue` or intent-carrying `Finish` retains: the
/// authoritative goal document and the adoption documents its intent names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedIntent {
    pub goal: crate::world::categorical::plot::Goal,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adoption_docs: Vec<crate::world::categorical::migrate_chase::AdoptionDoc>,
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
    pub steps: Vec<StepDto>,
    /// The retained goal closure of a `Continue` or intent-carrying `Finish`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Box<RetainedIntent>>,
}

/// One concrete step of a unit. `Rule` is the legacy form (a same-key update
/// must be lowered to delete + add); `Rule2` is staged through `apply_rule2`, so
/// a same-key update keeps every incoming reference. The legacy form keeps its
/// exact old wire bytes, so existing records decode, digest and replay unchanged.
#[derive(Clone, Debug)]
pub enum StepDto {
    Rule(Rule),
    Rule2(Rule2),
}
/// Former name of the legacy-only step wrapper.
pub type RuleDto = StepDto;

impl PartialEq for StepDto {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Rule(a), Self::Rule(b)) => {
                a.left == b.left && a.interface == b.interface && a.right == b.right
            }
            (Self::Rule2(a), Self::Rule2(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for StepDto {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule2Wire {
    form: String,
    rule: Rule2,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum StepWire {
    Two(Rule2Wire),
    One(Rule),
}
const RULE2_FORM: &str = "rule2";

impl Serialize for StepDto {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Rule(r) => r.serialize(s),
            Self::Rule2(r) => Rule2Wire {
                form: RULE2_FORM.into(),
                rule: r.clone(),
            }
            .serialize(s),
        }
    }
}
impl<'de> Deserialize<'de> for StepDto {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match StepWire::deserialize(d)? {
            StepWire::One(r) => Ok(Self::Rule(r)),
            StepWire::Two(w) if w.form == RULE2_FORM => Ok(Self::Rule2(w.rule)),
            StepWire::Two(_) => Err(serde::de::Error::custom("unknown step form")),
        }
    }
}

impl StepDto {
    /// Stage this step on the in-memory intermediate rows. Returns the rows
    /// before (as given) and after.
    fn stage(
        &self,
        before: Rows,
        schema: &Schema,
        budget: &mut Budget,
    ) -> Result<(Rows, Rows), PreviewError> {
        match self {
            Self::Rule(rule) => {
                spend(
                    budget,
                    proof_gate::stage_cost_for_rows(before.len(), schema, rule),
                )?;
                let staged = stage_rows(before, schema, rule)?;
                Ok((staged.before, staged.after))
            }
            Self::Rule2(rule) => {
                let sides = rule.left.len() + rule.interface.len() + rule.right.len();
                let fields = schema
                    .relations
                    .values()
                    .map(|r| r.attributes.len() + r.arrows.len())
                    .max()
                    .unwrap_or(0);
                spend(
                    budget,
                    before
                        .len()
                        .saturating_add(sides)
                        .saturating_add(1)
                        .saturating_mul(16 + fields * 4 + schema.equations.len() * 8),
                )?;
                let after = apply_rule2(schema, &before, rule)
                    .map_err(|e| PreviewError::Document(format!("rule2 step refused: {e:?}")))?;
                Ok((before, after))
            }
        }
    }
}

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
            steps: steps.into_iter().map(StepDto::Rule).collect(),
            intent: None,
        };
        request.digest()?;
        Ok(request)
    }
    /// Build a request from explicit steps, which may include `Rule2` steps.
    pub fn with_steps(
        base: Base,
        steps: Vec<StepDto>,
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
            steps,
            intent: None,
        };
        request.digest()?;
        Ok(request)
    }
    /// The same request retaining its goal closure.
    pub fn with_intent(mut self, intent: Option<Box<RetainedIntent>>) -> Self {
        self.intent = intent;
        self
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(REQUEST_TAG, self)
    }
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        decode_document(bytes)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteRecord {
    pub site: Site,
    #[serde(with = "digest_json")]
    pub before: Digest,
    #[serde(with = "digest_json")]
    pub after: Digest,
    pub reports: Vec<GateReport2>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishCheck {
    #[serde(with = "digest_json")]
    pub spec: Digest,
    /// Always `satisfied`: any other outcome is a refusal, never a record.
    pub outcome: String,
    /// The digest of the full final-goal obligations judged (absent when there
    /// were none), so a record whose obligations were weakened and rehashed no
    /// longer equals the independent derivation (Astra r2 B02).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "opt_digest_json"
    )]
    pub goal: Option<Digest>,
}

mod opt_digest_json {
    use super::Digest;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(v: &Option<Digest>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().map(Digest::to_hex).serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Digest>, D::Error> {
        match Option::<String>::deserialize(d)? {
            None => Ok(None),
            Some(t) => crate::world::transition_contract::parse_digest_hex(&t)
                .map(Some)
                .map_err(serde::de::Error::custom),
        }
    }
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

pub(in crate::world) fn diff(before: &Rows, after: &Rows) -> Vec<(RowId, Change)> {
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

struct StepSnapshots<'a> {
    parent: &'a Rows,
    rows: &'a [Rows],
    changes: &'a [Vec<(RowId, Change)>],
}

impl StepSnapshots<'_> {
    fn before(&self, index: usize) -> &Rows {
        if index == 0 {
            self.parent
        } else {
            &self.rows[index - 1]
        }
    }
}

fn is_issuance(request: &UnitRequest) -> bool {
    request.request_key.starts_with(ISSUE_PREFIX)
}

/// Who is asking for a derivation. This is the ONE place the reserved `issue:`
/// request-key prefix is judged (R14): ordinary preview, proposed-request
/// admission and ordinary apply refuse it; only the owner entry point derives
/// in `Issue` mode; only replay of an already retained record trusts the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeriveMode {
    Ordinary,
    Issue,
    Replay,
}

fn issuing(mode: DeriveMode, request: &UnitRequest) -> Result<bool, PreviewError> {
    match (mode, is_issuance(request)) {
        (DeriveMode::Ordinary, true) | (DeriveMode::Issue, false) => {
            Err(PreviewError::PolicyDenied {
                subject: unit_site(),
                change: "issuance",
            })
        }
        (DeriveMode::Ordinary, false) => Ok(false),
        (DeriveMode::Issue, true) => Ok(true),
        (DeriveMode::Replay, prefixed) => Ok(prefixed),
    }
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
    issuing: bool,
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    // C-1 (l.95-99), F2 (l.366): a relation an Authorization gate can be
    // satisfied from by ADDING rows (an `Exists` scope) is an approval
    // credential. No ordinary managed transition may write, remove, update or
    // re-key such a row, so a writer cannot issue the approval it consumes.
    let credentials = policy.credential_relations();
    for (id, change) in changes {
        spend(budget, 1)?;
        // An issuance unit writes credentials and nothing else; every other
        // unit writes no credential at all.
        if credentials.contains(&id.relation) != issuing
            || policy.actions[&id.relation].grant(*change) == Grant::Deny
        {
            return Err(PreviewError::PolicyDenied {
                subject: id.clone(),
                change: change.label(),
            });
        }
        if let Some(pg) = policy
            .protected_grants
            .iter()
            .find(|p| p.relation == id.relation && p.change == *change)
        {
            let allowed = pg.permits.0.iter().any(|permit| {
                permit.action.relation == id.relation
                    && permit.action.change == *change
                    && (permit.subject.is_none() || permit.subject.as_ref() == Some(id))
            });
            if !allowed {
                return Err(PreviewError::PolicyDenied {
                    subject: id.clone(),
                    change: change.label(),
                });
            }
        }
    }
    Ok(())
}

fn check_immutable_fields(
    policy: &ProofPolicyV2,
    parent: &Rows,
    results: &[Rows],
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    if policy.immutable_fields.is_empty() {
        return Ok(());
    }
    let mut seen: BTreeMap<(RowId, &str), String> = BTreeMap::new();
    for rows in std::iter::once(parent).chain(results.iter()) {
        for imm in &policy.immutable_fields {
            let Some(rel) = policy.schema.relations.get(&imm.relation) else {
                continue;
            };
            if imm.field == rel.key_field {
                continue;
            }
            for (id, fields) in rows {
                if id.relation != imm.relation {
                    continue;
                }
                spend(budget, 1)?;
                let Some(val) = fields.get(&imm.field) else {
                    continue;
                };
                match seen.get(&(id.clone(), imm.field.as_str())) {
                    Some(prev) if prev != val => {
                        return Err(PreviewError::PolicyDenied {
                            subject: id.clone(),
                            change: "immutable_field",
                        });
                    }
                    Some(_) => {}
                    None => {
                        seen.insert((id.clone(), imm.field.as_str()), val.clone());
                    }
                }
            }
        }
    }
    Ok(())
}

fn eval_replacement_term(
    t: &crate::world::transition_contract::Term,
    bind: &BTreeMap<String, crate::world::transition_contract::Value>,
) -> Option<String> {
    use crate::world::transition_contract::{Term, Value};
    match t {
        Term::Const(c) => Some(c.text.clone()),
        Term::Var(v) => match bind.get(v)? {
            Value::Const(c) => Some(c.text.clone()),
            Value::Null(_) => None,
        },
    }
}

fn all_matches(
    cat: &Catalogue,
    rows: &Rows,
    pattern: &Pattern,
    seed: BTreeMap<String, crate::world::transition_contract::Value>,
    budget: &mut Budget,
) -> Result<Vec<crate::world::transition_contract::Match>, PreviewError> {
    let mut meter = meter_for(budget.max_steps as u64);
    let checked = match check_pattern(cat, pattern.clone(), &mut meter) {
        Ok(Run::Finished(c)) => c,
        Ok(Run::Unfinished(_)) => return Err(PreviewError::BudgetExceeded),
        Err(_) => return Err(PreviewError::InvalidSchema),
    };
    let instance = Instance::from_rows(cat, rows).map_err(|_| PreviewError::InvalidRecord)?;
    let query = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed,
    };
    let found = find(&instance, &checked, &query, Engine::Scan, &mut meter)
        .map_err(|_| PreviewError::InvalidRecord)?;
    spend(budget, (meter.used().work as usize).max(1))?;
    match found.result {
        Run::Finished(Matches::Exhaustive(ms)) => Ok(ms),
        Run::Finished(Matches::NoMatch) => Ok(Vec::new()),
        Run::Finished(Matches::Witness(m)) => Ok(vec![m]),
        Run::Finished(Matches::Ambiguous { first, second }) => Ok(vec![first, second]),
        Run::Unfinished(_) => Err(PreviewError::BudgetExceeded),
    }
}

fn check_successors(
    policy: &ProofPolicyV2,
    cat: &Catalogue,
    steps: &StepSnapshots<'_>,
    final_rows: &Rows,
    net_changes: &[(RowId, Change)],
    budget: &mut Budget,
) -> Result<(), PreviewError> {
    use crate::world::categorical::chase::NullDoc;
    use crate::world::transition_contract::{Const, RowKey, Value};
    use crate::world::transition_policy::SuccessorKey;

    if policy.successors.is_empty() {
        return Ok(());
    }
    let check_event = |subject_id: &RowId,
                       change: Change,
                       source_before: &Rows,
                       source_after: &Rows,
                       budget: &mut Budget|
     -> Result<(), PreviewError> {
        let Some(entry) = policy
            .successors
            .iter()
            .find(|s| s.relation == subject_id.relation && s.change == change)
        else {
            return Ok(());
        };
        let subject_rk = RowKey {
            relation: subject_id.relation.clone(),
            key: Value::Const(Const::key(&subject_id.relation, &subject_id.key)),
        };
        for rep in &entry.replacements {
            let rep_digest = doc_digest(rep).map_err(|e| PreviewError::Document(e.to_string()))?;
            let fixed_has_victim = rep.source.fixed.rows.contains_key(&rep.victim);
            let obs_has_victim = rep.source.observed.rows.contains_key(&rep.victim);
            let fixed_rows = if change == Change::Add && fixed_has_victim {
                source_after
            } else {
                source_before
            };
            let obs_rows = if change == Change::Add && obs_has_victim {
                source_after
            } else {
                source_before
            };
            let fixed_matches =
                all_matches(cat, fixed_rows, &rep.source.fixed, BTreeMap::new(), budget)?;
            for fm in fixed_matches {
                if fixed_has_victim && fm.rows.get(&rep.victim) != Some(&subject_rk) {
                    continue;
                }
                let mut seed = BTreeMap::new();
                for var in rep.source.observed.vars.keys() {
                    if let Some(val) = fm.bindings.get(var) {
                        seed.insert(var.clone(), val.clone());
                    }
                }
                let obs_matches = all_matches(cat, obs_rows, &rep.source.observed, seed, budget)?;
                for om in obs_matches {
                    if obs_has_victim && om.rows.get(&rep.victim) != Some(&subject_rk) {
                        continue;
                    }
                    let mut bind = fm.bindings.clone();
                    bind.extend(om.bindings.clone());
                    let succ_key = match &rep.key {
                        SuccessorKey::Same => subject_id.key.clone(),
                        SuccessorKey::Derived { prefix, slot } => {
                            let birth = doc_digest(&NullDoc {
                                frontier: bind.clone(),
                                rule: rep_digest,
                                slot: slot.clone(),
                            })
                            .map_err(|e| PreviewError::Document(e.to_string()))?;
                            format!("{prefix}{}", birth.to_hex())
                        }
                        SuccessorKey::Source(term) => {
                            eval_replacement_term(term, &bind).ok_or(PreviewError::InvalidRecord)?
                        }
                    };
                    let mut succ_fields = BTreeMap::new();
                    for (f, term) in &rep.fields {
                        let v = eval_replacement_term(term, &bind)
                            .ok_or(PreviewError::InvalidRecord)?;
                        succ_fields.insert(f.clone(), v);
                    }
                    let succ_id = RowId {
                        relation: rep.into.clone(),
                        key: succ_key,
                    };
                    if final_rows.get(&succ_id) != Some(&succ_fields) {
                        return Err(PreviewError::PolicyDenied {
                            subject: subject_id.clone(),
                            change: "successor",
                        });
                    }
                }
            }
        }
        Ok(())
    };
    // Keep each transition event separate. An Add followed by a Remove must
    // still match its victim in the Add's after-state, even when it is absent
    // from the unit result.
    for (index, changes) in steps.changes.iter().enumerate() {
        let before = steps.before(index);
        let after = &steps.rows[index];
        for (subject, change) in changes {
            check_event(subject, *change, before, after, budget)?;
        }
    }
    // The net delta is an additional action surface. It uses the parent and
    // unit result snapshots, independently of the intermediate steps.
    for (subject, change) in net_changes {
        check_event(subject, *change, steps.parent, final_rows, budget)?;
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
) -> Result<(Vec<Rule2>, Vec<Rows>), PreviewError> {
    let denied = |why: &'static str| PreviewError::PolicyDenied {
        subject: unit_site(),
        change: why,
    };
    let cat = policy.catalogue()?;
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
    let at = Scoped {
        at: At {
            pin: request.base,
            logical: parent_digest,
        },
        ids: policy.world_ids()?,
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
    Ok((rules, out))
}

/// The retained dual evidence of a refused gate (`brix.world.gate-violation@1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateViolation {
    #[serde(with = "digest_json")]
    pub request: Digest,
    pub site: Site,
    pub report: GateReport2,
}
pub const VIOLATION_FORMAT: &str = "brix.world.gate-violation@1";
impl GateViolation {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        let v: Self = decode_document(bytes)?;
        if encode_document(&v)? != bytes {
            return Err(PreviewError::InvalidRecord);
        }
        Ok(v)
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        document_digest(VIOLATION_FORMAT, self)
    }
}

/// How far a refusal reaches beyond the unit it was found in. Indices are
/// positions in the refused unit's step list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The policy never permits the change this step makes.
    Never(usize),
    /// This step is refused on the unit's parent rows, whatever precedes it.
    Parent(usize),
    /// This step is refused on the rows that it and the steps before it
    /// produce, so every unit that begins the same way is refused.
    Prefix(usize),
    /// The final rows are refused, and any order of the same steps ends there.
    FinalRows,
}

/// What a refused derivation leaves behind.
#[derive(Default)]
struct RefusalSlot {
    /// The dual evidence of a violated gate.
    violation: std::cell::RefCell<Option<GateViolation>>,
    /// The reach of the check that is running; `None` when it is not known.
    reach: std::cell::Cell<Option<Reach>>,
    /// The final rows of a unit that nothing refuses, when a gate on it could
    /// not be decided.
    undecided: std::cell::RefCell<Option<Rows>>,
}

/// The gates that could not be decided, of which the first is kept. A refusal
/// anywhere in the unit outweighs them, so they are reported only when every
/// other check is done. The answer then does not depend on the gates' names,
/// which decide the order they are asked in.
#[derive(Default)]
struct Undecided(Option<PreviewError>);

impl Undecided {
    /// The report of a gate that was decided.
    fn defer<T>(&mut self, judged: Result<T, PreviewError>) -> Result<Option<T>, PreviewError> {
        match judged {
            Err(e @ PreviewError::GateInconclusive { .. }) => {
                self.0.get_or_insert(e);
                Ok(None)
            }
            other => other.map(Some),
        }
    }
}

struct Ctx<'a> {
    policy: &'a ProofPolicyV2,
    ids: WorldIds,
    request: &'a UnitRequest,
    request_digest: Digest,
    parent: Rows,
    parent_digest: Digest,
    unit_result: Digest,
    refusal: &'a RefusalSlot,
}

impl Ctx<'_> {
    fn binding(
        &self,
        site: &Site,
        before: Digest,
        after: Digest,
        req: &Req<'_>,
    ) -> Result<GateBinding, PreviewError> {
        Ok(GateBinding {
            ids: self.ids,
            parent: self.request.base,
            request: self.request_digest,
            site: site.clone(),
            site_before: before,
            site_after: after,
            unit_result: self.unit_result,
            action: match (&req.subject, req.change) {
                (Some(s), Some(c)) => Some(Trigger {
                    relation: s.relation.clone(),
                    change: c,
                }),
                _ => None,
            },
            subject: req.subject.clone(),
            gate: req.gate.to_owned(),
            role: req.decl.role,
            gate_program: req.decl.program_digest()?,
        })
    }

    fn judge(
        &self,
        site: &Site,
        before: Digest,
        after_digest: Digest,
        after: &Rows,
        req: &Req<'_>,
        budget: &mut Budget,
    ) -> Result<GateReport2, PreviewError> {
        let binding = self.binding(site, before, after_digest, req)?;
        // Authorization is judged at the exact unit parent and nowhere else.
        let rows = match req.decl.role {
            ProofGateRole::Authorization => &self.parent,
            ProofGateRole::Integrity => after,
        };
        let schema = &self.policy.schema;
        let report = match &req.decl.requirement {
            Requirement::KernelHolds { prop, limits } => {
                let input = FormulaInput {
                    schema,
                    binding: &binding,
                    formula: prop,
                    limits: *limits,
                    rows,
                };
                let j = instantiate::judge(&input, budget)?;
                GateReport2 {
                    target: binding,
                    judged_at: j.locus,
                    reads: j.reads,
                    evidence: GateEvidence::Kernel { proof: j.proof },
                    blobs: None,
                }
            }
            Requirement::DecisionAllows(d) => {
                let input = DecisionInputs {
                    schema,
                    binding: &binding,
                    requirement: d,
                    rows,
                };
                let j = decision::judge(&input, budget)?;
                GateReport2 {
                    target: binding,
                    judged_at: j.locus,
                    reads: j.reads,
                    evidence: GateEvidence::Decision { proof: j.proof },
                    blobs: Some(j.blobs),
                }
            }
        };
        if !report.is_positive() {
            // Publish nothing; keep the dual so the refusal can be replayed.
            *self.refusal.violation.borrow_mut() = Some(GateViolation {
                request: self.request_digest,
                site: site.clone(),
                report,
            });
            return Err(PreviewError::ProofViolated {
                gate: req.gate.to_owned(),
                subject: req.subject.clone().unwrap_or_else(unit_site),
            });
        }
        Ok(report)
    }
}

/// Recompute the whole unit from the verified parent rows.
fn derive(
    policy: &ProofPolicyV2,
    request: &UnitRequest,
    parent: Rows,
    budget: &mut Budget,
    mode: DeriveMode,
) -> Result<Derived, PreviewError> {
    derive_with(
        policy,
        request,
        parent,
        budget,
        &RefusalSlot::default(),
        mode,
    )
}

fn derive_with(
    policy: &ProofPolicyV2,
    request: &UnitRequest,
    parent: Rows,
    budget: &mut Budget,
    refusal: &RefusalSlot,
    mode: DeriveMode,
) -> Result<Derived, PreviewError> {
    let issuing = issuing(mode, request)?;
    let schema = &policy.schema;
    let cat = policy.catalogue()?;
    let ctx = Ctx {
        policy,
        ids: policy.world_ids()?,
        request,
        request_digest: request.digest()?,
        parent_digest: result_digest(&parent, schema),
        unit_result: request.expected_result_digest,
        parent,
        refusal,
    };

    // Stage every concrete step against the preceding intermediate.
    let mut results: Vec<Rows> = Vec::with_capacity(request.steps.len());
    let mut step_changes: Vec<Vec<(RowId, Change)>> = Vec::new();
    for step in &request.steps {
        let before = results.last().unwrap_or(&ctx.parent);
        let (staged_before, staged_after) = step.stage(before.clone(), schema, budget)?;
        step_changes.push(diff(&staged_before, &staged_after));
        results.push(staged_after);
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
        let (expected_rules, expected) = guard_expansion(
            policy,
            first,
            request,
            &ctx.parent,
            ctx.parent_digest,
            budget,
        )?;
        // The request's ordered rules must BE the canonical expansion: every
        // side of every rule at every position, not merely the same results.
        let exact = request.steps.len() == expected_rules.len()
            && request
                .steps
                .iter()
                .zip(&expected_rules)
                .all(|(step, rule)| match step {
                    StepDto::Rule2(r) => r == rule,
                    // The legacy step form is the same rule with row maps.
                    StepDto::Rule(r) => {
                        let side = |rows: &[crate::world::transition_contract::Row]| {
                            rows.iter()
                                .map(|row| (row.id.clone(), row.fields.clone()))
                                .collect::<Rows>()
                        };
                        r.left == side(&rule.left)
                            && r.interface == side(&rule.interface)
                            && r.right == side(&rule.right)
                    }
                });
        if !exact || expected != results {
            return Err(PreviewError::PolicyDenied {
                subject: unit_site(),
                change: "guard",
            });
        }
    }

    // Policy denials hold at every intermediate result and at the unit result.
    for (i, rows) in results.iter().enumerate() {
        refusal.reach.set(Some(Reach::Prefix(i)));
        check_denials(policy, &cat, rows, budget)?;
    }
    refusal.reach.set(None);
    check_immutable_fields(policy, &ctx.parent, &results, budget)?;
    check_successors(
        policy,
        &cat,
        &StepSnapshots {
            parent: &ctx.parent,
            rows: &results,
            changes: &step_changes,
        },
        &final_rows,
        &net_changes,
        budget,
    )?;

    let mut undecided = Undecided::default();
    let mut sites = Vec::new();
    let mut before_rows = &ctx.parent;
    let mut before_digest = ctx.parent_digest;
    for (i, (rows, changes)) in results.iter().zip(&step_changes).enumerate() {
        let site = Site::Step { index: i as u32 };
        refusal.reach.set(Some(Reach::Never(i)));
        check_grants(policy, changes, issuing, budget)?;
        let after_digest = result_digest(rows, schema);
        let reqs = requirements(policy, changes, false, false, budget)?;
        let mut reports = Vec::new();
        for req in &reqs {
            refusal.reach.set(Some(match req.decl.role {
                ProofGateRole::Authorization => Reach::Parent(i),
                ProofGateRole::Integrity => Reach::Prefix(i),
            }));
            let judged = ctx.judge(&site, before_digest, after_digest, rows, req, budget);
            reports.extend(undecided.defer(judged)?);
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
    refusal.reach.set(Some(Reach::FinalRows));
    let net = diff(&ctx.parent, &final_rows);
    check_grants(policy, &net, issuing, budget)?;
    // Net requirements come from the full net diff: a step that touched the
    // same subject never suppresses the net-site judgment.
    let reqs = requirements(policy, &net, true, false, budget)?;
    let mut reports = Vec::new();
    for req in &reqs {
        reports.extend(undecided.defer(ctx.judge(
            &Site::Net,
            ctx.parent_digest,
            final_digest,
            &final_rows,
            req,
            budget,
        ))?);
    }
    sites.push(SiteRecord {
        site: Site::Net,
        before: ctx.parent_digest,
        after: final_digest,
        reports,
    });

    // Finish: recompute the goal check on the staged rows; gates only follow.
    let mut finish = None;
    if let Purpose::Finish { spec, goal } = &request.purpose {
        finish = Some(check_finish(
            policy,
            request,
            spec,
            goal,
            &final_rows,
            final_digest,
        )?);
        let reqs = requirements(policy, &[], false, true, budget)?;
        let mut reports = Vec::new();
        for req in &reqs {
            reports.extend(undecided.defer(ctx.judge(
                &Site::Finish,
                final_digest,
                final_digest,
                &final_rows,
                req,
                budget,
            ))?);
        }
        sites.push(SiteRecord {
            site: Site::Finish,
            before: final_digest,
            after: final_digest,
            reports,
        });
    }
    if let Undecided(Some(error)) = undecided {
        *refusal.undecided.borrow_mut() = Some(final_rows);
        return Err(error);
    }
    Ok(Derived {
        results,
        sites,
        finish,
    })
}

/// Independently re-derive what a goal-carrying request must carry (Astra r2
/// B02; F2 lines 334-346, 372-374, F3 line 471). A `Continue` or an
/// intent-carrying `Finish` must retain its goal document; the goal's content
/// address, bindings, adoptions and pinned source closure are validated at the
/// request's own parent, and a `Finish` must equal the finish spec and the full
/// final obligations derived from that retained intent. A caller-supplied
/// subset therefore never stands in for the goal. A `Finish` with no intent is
/// the hand-built low-level form and carries only what its caller states.
fn check_intent(root: &Path, request: &UnitRequest) -> Result<(), PreviewError> {
    use crate::world::categorical::execute as ex;
    let fail = || Err(PreviewError::InvalidRecord);
    let (spec, final_goal, intent) = match (&request.purpose, &request.intent) {
        (Purpose::Direct, None) => return Ok(()),
        (Purpose::Direct, Some(_)) | (Purpose::Continue { .. }, None) => return fail(),
        (Purpose::Finish { goal, .. }, None) => {
            return if goal.intent.is_none() {
                Ok(())
            } else {
                fail()
            }
        }
        (Purpose::Finish { goal, .. }, Some(_)) if goal.intent.is_none() => return fail(),
        (
            Purpose::Continue {
                goal,
                bindings,
                adoptions,
            },
            Some(retained),
        ) => (
            None,
            None,
            (
                ex::BoundIntent {
                    goal: goal.clone(),
                    bindings: bindings.clone(),
                    adoptions: adoptions.clone(),
                },
                retained,
            ),
        ),
        (Purpose::Finish { spec, goal }, Some(retained)) => (
            Some(spec),
            Some(goal),
            (
                goal.intent.clone().ok_or(PreviewError::InvalidRecord)?,
                retained,
            ),
        ),
    };
    let (bound, retained) = intent;
    let docs = &retained.adoption_docs;
    let mut meter = meter_for(5_000_000);
    let base = request.base;
    let exec = |e: ex::ExecError| match e {
        ex::ExecError::Preview(p) => p,
        _ => PreviewError::InvalidRecord,
    };
    match (spec, final_goal) {
        (Some(spec), Some(goal)) => {
            let derived = ex::derive_finish(root, &retained.goal, base, &bound, docs, &mut meter)
                .map_err(exec)?;
            let (want_spec, want_goal) = match derived {
                Run::Finished(v) => v,
                Run::Unfinished(_) => return Err(PreviewError::BudgetExceeded),
            };
            let mut carried = goal.clone();
            carried.intent = None;
            let same_spec = document_digest(FINAL_GOAL_TAG, spec)?
                == document_digest(FINAL_GOAL_TAG, &want_spec)?;
            if !same_spec || carried != want_goal {
                return fail();
            }
        }
        _ => match ex::verify_intent(root, &retained.goal, base, &bound, docs, &mut meter)
            .map_err(exec)?
        {
            Run::Finished(()) => {}
            Run::Unfinished(_) => return Err(PreviewError::BudgetExceeded),
        },
    }
    Ok(())
}

/// What the published record at a pin says about goal completion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "binding", content = "goal", rename_all = "snake_case")]
pub enum FinishBinding {
    /// The record at the pin is not a Finish (or the pin has no record).
    NoFinish,
    /// An intent-less Finish: it certifies only the obligations its caller
    /// supplied and is never evidence for any named goal.
    Unbound,
    /// A Finish whose retained intent names this goal.
    Goal(Ref),
}

/// The finish binding of the record that produced `pin`. A record must replay
/// (its own verification is `verify_edge`); this reads what it claims.
pub fn finish_binding(root: &Path, pin: Base) -> Result<FinishBinding, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let Ok(policy) = load_v2(&world) else {
        return Ok(FinishBinding::NoFinish);
    };
    let snap = pinned_snapshot_with_program(&world, pin, &policy.schema, policy.digest()?)?;
    if snap.revision.transition_digest.is_none() {
        return Ok(FinishBinding::NoFinish);
    }
    let (record, _) = retained_record(&world, &snap.revision)?;
    Ok(match &record.request.purpose {
        Purpose::Finish { goal, .. } => match &goal.intent {
            Some(i) => FinishBinding::Goal(i.goal.clone()),
            None => FinishBinding::Unbound,
        },
        _ => FinishBinding::NoFinish,
    })
}

/// What the REPLAYED published edge into a pin says about goal completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayedBinding {
    /// The pin has no retained transition record, or its record is not a Finish.
    NoFinish,
    /// A verified intent-less Finish: never evidence for any named goal.
    Unbound,
    /// A verified Finish whose retained intent is exactly this (goal, typed
    /// assignments, adoption references).
    Intent(crate::world::categorical::execute::BoundIntent),
}

/// Reconstruct the exact edge that produced `pin` from its retained record and
/// REPLAY it (every mandatory record, site, check and report, through the one
/// `verify_committed`), then report the verified Finish intent. Unlike
/// [`finish_binding`] this never trusts the stored bytes: a record whose Finish
/// check or site was removed fails here (Astra r3 R03/R04).
pub fn replay_target_binding(
    root: &Path,
    pin: Base,
    budget: &mut Budget,
) -> Result<ReplayedBinding, PreviewError> {
    replay_target_binding_with_parent(root, pin, budget).map(|(binding, _)| binding)
}

/// The verified parent is needed to reconstruct the target bindings that
/// were still active when this Finish published.
pub(crate) fn replay_target_binding_with_parent(
    root: &Path,
    pin: Base,
    budget: &mut Budget,
) -> Result<(ReplayedBinding, Option<Base>), PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let Ok(policy) = load_v2(&world) else {
        return Ok((ReplayedBinding::NoFinish, None));
    };
    let program = policy.digest()?;
    let snap = pinned_snapshot_with_program(&world, pin, &policy.schema, program)?;
    if snap.revision.transition_digest.is_none() {
        return Ok((ReplayedBinding::NoFinish, None));
    }
    let (record, record_digest) = retained_record(&world, &snap.revision)?;
    let receipt = ProofPublicationReceipt {
        parent: record.request.base,
        child: pin,
        request_digest: record.request.digest()?,
        record_digest,
        result_digest: record.request.expected_result_digest,
        request_key: snap.revision.idempotency_key.clone(),
        is_idempotent_replay: false,
    };
    verify_committed(&world, &policy, &receipt, budget)?;
    let binding = match &record.request.purpose {
        Purpose::Finish { goal, .. } => match &goal.intent {
            Some(i) => ReplayedBinding::Intent(i.clone()),
            None => ReplayedBinding::Unbound,
        },
        _ => ReplayedBinding::NoFinish,
    };
    Ok((binding, Some(receipt.parent)))
}

fn check_finish(
    policy: &ProofPolicyV2,
    request: &UnitRequest,
    spec: &ReadOnlySpec,
    goal_constraints: &FinalGoal,
    rows: &Rows,
    rows_digest: Digest,
) -> Result<FinishCheck, PreviewError> {
    let cat = policy.catalogue()?;
    let mut meter = meter_for(5_000_000);
    let checked = match admit_read_only_spec(&cat, spec.clone(), &mut meter) {
        Ok(Run::Finished(c)) => c,
        _ => return Err(PreviewError::InvalidRecord),
    };
    goal_constraints
        .check_typed(&cat)
        .map_err(|_| PreviewError::InvalidRecord)?;
    let mut ids = policy.world_ids()?;
    ids.schema = cat.digest();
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
    // The full goal constraints are judged on the same staged rows by the one
    // shared final-rows verifier, so a violating final unit never reaches the
    // write token (publication) or a verified replay.
    match goal_constraints.violations(rows, &mut meter) {
        Ok(bad) if bad.is_empty() => {}
        Ok(items) => return Err(PreviewError::FinishViolated { items }),
        Err(_) => return Err(PreviewError::BudgetExceeded),
    }
    match check_read_only_goal(&store, &goal, &checked, &mut meter) {
        Ok(Run::Finished(ReadOnlyFinish::Satisfied)) => Ok(FinishCheck {
            spec: checked.digest(),
            outcome: "satisfied".into(),
            goal: if goal_constraints.is_empty() {
                None
            } else {
                Some(document_digest(FINAL_GOAL_TAG, goal_constraints)?)
            },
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
    budget: Budget,
) -> Result<UnitRequest, PreviewError> {
    preview_steps(
        root,
        base,
        steps.into_iter().map(StepDto::Rule).collect(),
        request_key,
        purpose,
        budget,
    )
}

/// `preview_unit` for explicit steps, which may be `Rule2` (in-place) steps.
pub fn preview_steps(
    root: &Path,
    base: Base,
    steps: Vec<StepDto>,
    request_key: &str,
    purpose: Purpose,
    budget: Budget,
) -> Result<UnitRequest, PreviewError> {
    preview_steps_with_intent(root, base, steps, request_key, purpose, None, budget)
}

/// `preview_steps` for a `Continue` or intent-carrying `Finish`, retaining the
/// goal closure it was derived from.
pub fn preview_steps_with_intent(
    root: &Path,
    base: Base,
    steps: Vec<StepDto>,
    request_key: &str,
    purpose: Purpose,
    intent: Option<Box<RetainedIntent>>,
    budget: Budget,
) -> Result<UnitRequest, PreviewError> {
    preview_steps_with_maps(root, base, steps, request_key, purpose, intent, budget)
        .map(|(request, _)| request)
}

/// The ONE preview implementation: the checked request (with its retained
/// intent, so its digest equals what execution publishes) and the verified step
/// maps (`maps[0]` is the parent, `maps[i + 1]` the rows after step `i`, for
/// both rule forms).
pub fn preview_steps_with_maps(
    root: &Path,
    base: Base,
    steps: Vec<StepDto>,
    request_key: &str,
    purpose: Purpose,
    intent: Option<Box<RetainedIntent>>,
    budget: Budget,
) -> Result<(UnitRequest, Vec<Rows>), PreviewError> {
    preview_refusable(
        root,
        (base, None),
        steps,
        (request_key, purpose, intent),
        budget,
        &RefusalSlot::default(),
    )
}

/// Why the planner cannot use a unit.
pub(crate) struct TrialError {
    pub error: Box<PreviewError>,
    /// How far a refusal reaches.
    pub reach: Option<Reach>,
    /// The final rows of a unit that nothing refuses, when a gate on it could
    /// not be decided.
    pub undecided: Option<Rows>,
}

/// `preview_steps` for the planner, with the unit's final rows. With `rows`,
/// the unit starts from those instead of the rows that `base` holds.
pub(crate) fn preview_trial(
    root: &Path,
    (base, rows): (Base, Option<&Rows>),
    steps: Vec<StepDto>,
    request_key: &str,
    purpose: Purpose,
    budget: Budget,
) -> Result<(UnitRequest, Rows), TrialError> {
    let refusal = RefusalSlot::default();
    let named = (request_key, purpose, None);
    preview_refusable(root, (base, rows), steps, named, budget, &refusal)
        .map(|(request, mut maps)| (request, maps.pop().unwrap_or_default()))
        .map_err(|error| TrialError {
            error: Box::new(error),
            reach: refusal.reach.get(),
            undecided: refusal.undecided.take(),
        })
}

fn preview_refusable(
    root: &Path,
    parent: (Base, Option<&Rows>),
    steps: Vec<StepDto>,
    (request_key, purpose, intent): (&str, Purpose, Option<Box<RetainedIntent>>),
    mut budget: Budget,
    refusal: &RefusalSlot,
) -> Result<(UnitRequest, Vec<Rows>), PreviewError> {
    let (request, policy, parent) =
        plan_refusable(root, parent, steps, (request_key, purpose, intent), refusal)?;
    check_intent(root, &request)?;
    let derived = derive_with(
        &policy,
        &request,
        parent.clone(),
        &mut budget,
        refusal,
        DeriveMode::Ordinary,
    )?;
    let mut maps = vec![parent];
    maps.extend(derived.results);
    Ok((request, maps))
}

/// The step maps of a published edge, replayed from its retained record after
/// the edge itself verifies (`maps[0]` parent, `maps[i + 1]` after step `i`,
/// the last equal to the child's rows).
pub fn edge_step_maps(
    root: &Path,
    edge: &Edge,
    mut budget: Budget,
) -> Result<Vec<Rows>, PreviewError> {
    verify_edge(root, edge, budget)?;
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let program = policy.digest()?;
    let child = pinned_snapshot_with_program(&world, edge.child, &policy.schema, program)?;
    let (record, _) = retained_record(&world, &child.revision)?;
    let parent_snap = pinned_snapshot_with_program(&world, edge.parent, &policy.schema, program)?;
    let before = scan(&parent_snap, &policy.schema)?;
    let derived = derive(
        &policy,
        &record.request,
        before.clone(),
        &mut budget,
        DeriveMode::Replay,
    )?;
    let mut maps = vec![before];
    maps.extend(derived.results);
    Ok(maps)
}

/// The obligations a derivation owes, as a sorted multiset of order-independent
/// judgment coordinates (C-3 l.119, F4 l.533): gate, role, action, subject,
/// program, the judged side, the instantiated proposition, polarity, grade, and
/// the read footprint. Only the order-dependent coordinates are normalized
/// away: the request digest, the step index, the intermediate before/after
/// digests, and the context, certificate and proof term bound to them. When two
/// orders do not produce equal multisets, equivalence is NOT proved.
fn judgment_multiset(derived: &Derived) -> Vec<String> {
    let mut out: Vec<String> = derived
        .sites
        .iter()
        .flat_map(|s| s.reports.iter().map(move |r| (&s.site, r)))
        .map(|(site, r)| {
            let site = match site {
                Site::Step { .. } => "step",
                Site::Net => "net",
                Site::Finish => "finish",
            };
            let t = &r.target;
            let proof = match &r.evidence {
                GateEvidence::Kernel { proof } => format!(
                    "kernel:{}:{:?}:{:?}",
                    proof.proposition_id.to_hex(),
                    proof.polarity,
                    proof.grade
                ),
                GateEvidence::Decision { proof } => format!(
                    "decision:{}:{}:{}:{}",
                    proof.expected_program.to_hex(),
                    proof.inputs.digest.to_hex(),
                    proof.candidate,
                    proof.allowed
                ),
            };
            // The unit-wide side of an integrity judgment at a Step reads an
            // intermediate world; the Net site reads the final rows.
            let judged = if site == "net" {
                format!("{:?}:{}", r.judged_at.side, r.judged_at.rows.to_hex())
            } else {
                format!("{:?}", r.judged_at.side)
            };
            format!(
                "{site}|{}|{:?}|{:?}|{:?}|{}|{judged}|{proof}|{}:{}:{}",
                t.gate,
                t.role,
                t.action,
                t.subject,
                t.gate_program.to_hex(),
                r.reads.footprint.to_hex(),
                r.reads.extents,
                r.reads.lookups
            )
        })
        .collect();
    out.sort();
    out
}

/// Policy admission of a pair of rules in both orders (C-3 l.119, F2 l.372):
/// each order must be a checked unit under the managed policy (denials, grants,
/// guards and every gate), and both orders must owe the same obligations.
/// Returns the first reason the pair is not order-independent, or `None`.
pub fn orders_admitted(
    root: &Path,
    base: Base,
    a: &Rule2,
    b: &Rule2,
    budget: Budget,
) -> Result<Option<&'static str>, PreviewError> {
    let mut owed: Vec<Vec<String>> = Vec::new();
    let mut digests = Vec::new();
    for (name, steps) in [("ab", [a, b]), ("ba", [b, a])] {
        let steps: Vec<StepDto> = steps.iter().map(|r| StepDto::Rule2((*r).clone())).collect();
        let (request, policy, parent) =
            plan_request(root, base, steps, name, Purpose::Direct, None)?;
        let mut spent = budget;
        match derive(&policy, &request, parent, &mut spent, DeriveMode::Ordinary) {
            Ok(derived) => {
                digests.push(request.expected_result_digest);
                owed.push(judgment_multiset(&derived));
            }
            Err(PreviewError::BudgetExceeded) => return Err(PreviewError::BudgetExceeded),
            Err(_) => return Ok(Some(name)),
        }
    }
    if digests[0] != digests[1] || owed[0] != owed[1] {
        return Ok(Some("obligations"));
    }
    Ok(None)
}

/// Owner entry point: publish approval credentials. The unit may change only
/// credential relations, is checked and replayed like any unit, and is the only
/// path that can write them (C-1 l.95-99: issuance independent of the writer).
pub fn issue_credentials(
    root: &Path,
    base: Base,
    steps: Vec<Rule>,
    request_key: &str,
    budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    let key = format!("{ISSUE_PREFIX}{request_key}");
    let (request, policy, parent) = plan_request(
        root,
        base,
        steps.into_iter().map(StepDto::Rule).collect(),
        &key,
        Purpose::Direct,
        None,
    )?;
    let mut spent = budget;
    derive(&policy, &request, parent, &mut spent, DeriveMode::Issue)?;
    apply_inner(root, &request, budget, true).0
}

/// Build the request for a unit without running any gate. It carries no
/// authority: `apply2` re-derives and refuses it, retaining the dual if a gate
/// says no. This is how a caller obtains a request that `preview_unit` would
/// refuse, to drive and replay the refusal path.
pub fn unchecked_request(
    root: &Path,
    base: Base,
    steps: Vec<Rule>,
    request_key: &str,
    purpose: Purpose,
) -> Result<UnitRequest, PreviewError> {
    unchecked_steps(
        root,
        base,
        steps.into_iter().map(StepDto::Rule).collect(),
        request_key,
        purpose,
    )
}

pub fn unchecked_steps(
    root: &Path,
    base: Base,
    steps: Vec<StepDto>,
    request_key: &str,
    purpose: Purpose,
) -> Result<UnitRequest, PreviewError> {
    plan_request(root, base, steps, request_key, purpose, None).map(|(request, _, _)| request)
}

fn plan_request(
    root: &Path,
    base: Base,
    steps: Vec<StepDto>,
    request_key: &str,
    purpose: Purpose,
    intent: Option<Box<RetainedIntent>>,
) -> Result<(UnitRequest, ProofPolicyV2, Rows), PreviewError> {
    let named = (request_key, purpose, intent);
    plan_refusable(root, (base, None), steps, named, &RefusalSlot::default())
}

fn plan_refusable(
    root: &Path,
    (base, rows): (Base, Option<&Rows>),
    steps: Vec<StepDto>,
    (request_key, purpose, intent): (&str, Purpose, Option<Box<RetainedIntent>>),
    refusal: &RefusalSlot,
) -> Result<(UnitRequest, ProofPolicyV2, Rows), PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let parent = match rows {
        Some(rows) => rows.clone(),
        None => {
            let program = policy.digest()?;
            let snap = pinned_snapshot_with_program(&world, base, &policy.schema, program)?;
            scan(&snap, &policy.schema)?
        }
    };
    policy
        .schema
        .validate_rows(&parent)
        .map_err(PreviewError::InvalidSnapshot)?;
    // The result digest is determined by the steps alone.
    let mut rows = parent.clone();
    let mut staging = Budget::new(usize::MAX / 2, 64);
    for (i, step) in steps.iter().enumerate() {
        refusal.reach.set(Some(Reach::Prefix(i)));
        rows = step.stage(rows, &policy.schema, &mut staging)?.1;
    }
    refusal.reach.set(None);
    let request = UnitRequest::with_steps(
        base,
        steps,
        request_key,
        result_digest(&rows, &policy.schema),
        purpose,
    )?
    .with_intent(intent);
    Ok((request, policy, parent))
}

/// Check and publish one unit under the managed writer lock.
pub fn apply_unit(
    root: &Path,
    request: &UnitRequest,
    budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    apply_inner(root, request, budget, false).0
}

type Applied = (
    Result<ProofPublicationReceipt, PreviewError>,
    Option<GateViolation>,
    Option<Ref>,
);

/// Apply, and on a violated gate retain its dual under `<root>/violations`.
fn apply_inner(root: &Path, request: &UnitRequest, budget: Budget, issuing: bool) -> Applied {
    let slot = RefusalSlot::default();
    let out = WorldSession::with_transition_writer(root, |world| {
        let result = apply_core(world, request, budget, &slot, issuing);
        let evidence = match (&result, slot.violation.borrow().as_ref()) {
            (Err(PreviewError::ProofViolated { .. }), Some(v)) => persist_violation(root, v).ok(),
            _ => None,
        };
        Ok::<_, PreviewError>((result, evidence))
    });
    let violation = slot.violation.into_inner();
    match out {
        Ok((result, evidence)) => (result, violation, evidence),
        Err(e) => (Err(e), violation, None),
    }
}

fn violations_dir(root: &Path) -> std::path::PathBuf {
    root.join("violations")
}

fn persist_violation(root: &Path, v: &GateViolation) -> Result<Ref, PreviewError> {
    let bytes = encode_document(v)?;
    let digest = v.digest()?;
    let dir = violations_dir(root);
    std::fs::create_dir_all(&dir).map_err(WorldError::from)?;
    let path = dir.join(format!("{}.json", digest.to_hex()));
    let tmp = dir.join(format!("{}.tmp", digest.to_hex()));
    std::fs::write(&tmp, &bytes).map_err(WorldError::from)?;
    std::fs::rename(&tmp, &path).map_err(WorldError::from)?;
    Ok(Ref {
        format: VIOLATION_FORMAT.into(),
        digest,
    })
}

/// F2 failure taxonomy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Invalid,
    StaleBase,
    KeyConflict,
    IdempotencyConflict,
    Structural,
    PolicyDenied,
    ProofViolated,
    Inconclusive,
    ReplayLimit,
    InvalidRecord,
    StoreError,
}

pub fn classify(error: &PreviewError) -> FailureKind {
    use PreviewError as E;
    match error {
        E::InvalidSchema
        | E::InvalidRequestKey
        | E::InvalidFragment(_)
        | E::InvalidInterface(_)
        | E::InvalidSnapshot(_)
        | E::Document(_) => FailureKind::Invalid,
        E::PinMismatch => FailureKind::StaleBase,
        E::World(WorldError::StaleBaseRevision { .. }) => FailureKind::StaleBase,
        E::World(WorldError::IdempotencyConflict { .. }) => FailureKind::IdempotencyConflict,
        E::KeyOccupied(_) => FailureKind::KeyConflict,
        E::Blocked(_) | E::MatchMismatch(_) | E::ResultMismatch | E::FinishViolated { .. } => {
            FailureKind::Structural
        }
        E::PolicyDenied { .. } => FailureKind::PolicyDenied,
        E::ProofViolated { .. } => FailureKind::ProofViolated,
        E::GateInconclusive { .. } => FailureKind::Inconclusive,
        E::BudgetExceeded | E::IncompleteScan(_) => FailureKind::ReplayLimit,
        E::InvalidRecord | E::IncompleteCatalogue => FailureKind::InvalidRecord,
        E::World(_) | E::DeliveryIndeterminate { .. } => FailureKind::StoreError,
    }
}

/// F2 `Refusal`: a refused request, with the retained dual when a gate said no.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    pub kind: FailureKind,
    #[serde(deserialize_with = "crate::world::transition_contract::required_option")]
    pub site: Option<Site>,
    #[serde(with = "crate::world::transition_contract::wire_set_ord")]
    pub rows: BTreeSet<RowId>,
    #[serde(deserialize_with = "crate::world::transition_contract::required_option")]
    pub gate: Option<String>,
    pub detail: String,
    #[serde(deserialize_with = "crate::world::transition_contract::required_option")]
    pub evidence: Option<Ref>,
}

impl Refusal {
    /// A refusal before publication has no gate evidence or publication site.
    pub(crate) fn before_apply(kind: FailureKind, detail: impl Into<String>) -> Box<Self> {
        Box::new(Self {
            kind,
            site: None,
            rows: BTreeSet::new(),
            gate: None,
            detail: detail.into(),
            evidence: None,
        })
    }

    pub fn from_error(
        error: &PreviewError,
        violation: Option<&GateViolation>,
        evidence: Option<Ref>,
    ) -> Self {
        let mut rows = BTreeSet::new();
        let mut gate = None;
        match error {
            PreviewError::ProofViolated { gate: g, subject } => {
                gate = Some(g.clone());
                rows.insert(subject.clone());
            }
            PreviewError::PolicyDenied { subject, .. } => {
                rows.insert(subject.clone());
            }
            PreviewError::GateInconclusive { gate: g, .. } => gate = Some(g.clone()),
            _ => {}
        }
        Self {
            kind: classify(error),
            site: violation.map(|v| v.site.clone()),
            rows,
            gate,
            detail: error.to_string(),
            evidence,
        }
    }
}

#[derive(Debug)]
pub enum ApplyError {
    Refused(Box<Refusal>),
    DeliveryIndeterminate {
        base: Box<Base>,
        intent: Digest,
        request_key: String,
    },
}

/// F2 `Edge`: the published parent and child with the request, record and result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub parent: Base,
    pub child: Base,
    #[serde(with = "digest_json")]
    pub request: Digest,
    #[serde(with = "digest_json")]
    pub record: Digest,
    #[serde(with = "digest_json")]
    pub result: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyReceipt {
    pub edge: Edge,
    pub request_key: String,
    pub replay: bool,
}

impl ApplyReceipt {
    /// The shape shared with policy @1 worlds (`proof::verify` input).
    pub fn publication_receipt(&self) -> ProofPublicationReceipt {
        ProofPublicationReceipt {
            parent: self.edge.parent,
            child: self.edge.child,
            request_digest: self.edge.request,
            record_digest: self.edge.record,
            result_digest: self.edge.result,
            request_key: self.request_key.clone(),
            is_idempotent_replay: self.replay,
        }
    }
}

impl From<&ProofPublicationReceipt> for ApplyReceipt {
    fn from(r: &ProofPublicationReceipt) -> Self {
        Self {
            edge: Edge {
                parent: r.parent,
                child: r.child,
                request: r.request_digest,
                record: r.record_digest,
                result: r.result_digest,
            },
            request_key: r.request_key.clone(),
            replay: r.is_idempotent_replay,
        }
    }
}

/// F2 `apply2` for the @2 profile: a typed refusal, retaining a violated gate's dual.
///
/// The checked token and the managed writer are not reachable from outside the
/// crate, so a caller cannot publish except through this checked path:
///
/// ```compile_fail,E0603
/// use brix_kb::world::transition_preview::CheckedTransition;
/// ```
///
/// ```compile_fail,E0624
/// fn forge(w: &mut brix_kb::world::WorldSession) {
///     let _ = w.publish_checked_transition(todo!());
/// }
/// ```
///
/// ```compile_fail,E0624
/// fn forge(root: &std::path::Path, m: brix_kb::world::WorldManifest) {
///     let _ = brix_kb::world::WorldSession::create_proof_transition(root, m, &[]);
/// }
/// ```
///
/// ```compile_fail,E0624
/// fn forge(root: &std::path::Path) {
///     let _ = brix_kb::world::WorldSession::with_transition_writer::<(), brix_kb::world::WorldError>(
///         root,
///         |_| Ok(()),
///     );
/// }
/// ```
pub fn apply2(
    root: &Path,
    request: &UnitRequest,
    budget: Budget,
) -> Result<ApplyReceipt, ApplyError> {
    let (result, violation, evidence) = apply_inner(root, request, budget, false);
    match result {
        Ok(receipt) => Ok(ApplyReceipt::from(&receipt)),
        Err(PreviewError::DeliveryIndeterminate {
            base,
            request_key,
            request_digest,
        }) => Err(ApplyError::DeliveryIndeterminate {
            base,
            intent: request_digest,
            request_key,
        }),
        Err(e) => Err(ApplyError::Refused(Box::new(Refusal::from_error(
            &e,
            violation.as_ref(),
            evidence,
        )))),
    }
}

/// An edge whose structure, every gate report and batch were replayed.
#[derive(Clone, Debug)]
pub struct VerifiedEdge {
    edge: Edge,
}
impl VerifiedEdge {
    pub fn edge(&self) -> &Edge {
        &self.edge
    }
}

/// F2 `verify2`: reopen both pins and replay the retained record.
pub fn verify_edge(
    root: &Path,
    edge: &Edge,
    mut budget: Budget,
) -> Result<VerifiedEdge, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let program = policy.digest()?;
    let child = pinned_snapshot_with_program(&world, edge.child, &policy.schema, program)?;
    let receipt = ProofPublicationReceipt {
        parent: edge.parent,
        child: edge.child,
        request_digest: edge.request,
        record_digest: edge.record,
        result_digest: edge.result,
        request_key: child.revision.idempotency_key.clone(),
        is_idempotent_replay: false,
    };
    verify_committed(&world, &policy, &receipt, &mut budget)?;
    Ok(VerifiedEdge { edge: edge.clone() })
}

/// The exact row maps a PUBLISHED edge passed through: the retained record is
/// verified (structure, gates, batch) and its retained steps are staged one by
/// one from `parent_rows`. `maps[i]` is the result of step `i`. Impact replay
/// consumes this instead of caller-supplied steps.
pub(in crate::world) fn published_trace(
    root: &Path,
    parent: Pin,
    child: Pin,
    parent_rows: &Rows,
) -> Result<Vec<Rows>, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let program = policy.digest()?;
    let snap = pinned_snapshot_with_program(&world, child, &policy.schema, program)?;
    let (record, record_digest) = retained_record(&world, &snap.revision)?;
    let expected = ProofPublicationReceipt {
        parent,
        child,
        request_digest: record.request.digest()?,
        record_digest,
        result_digest: record.request.expected_result_digest,
        request_key: snap.revision.idempotency_key.clone(),
        is_idempotent_replay: false,
    };
    verify_committed(
        &world,
        &policy,
        &expected,
        &mut Budget::new(usize::MAX / 2, 64),
    )?;
    let mut staging = Budget::new(usize::MAX / 2, 64);
    let mut rows = parent_rows.clone();
    let mut out = Vec::new();
    for step in &record.request.steps {
        rows = step.stage(rows, &policy.schema, &mut staging)?.1;
        out.push(rows.clone());
    }
    Ok(out)
}

/// A refusal replayed by a fresh process: the named gate really judged false.
#[derive(Clone, Debug)]
pub struct VerifiedViolation {
    gate: String,
    site: Site,
    subject: Option<RowId>,
    evidence: Ref,
}
impl VerifiedViolation {
    pub fn gate(&self) -> &str {
        &self.gate
    }
    pub fn site(&self) -> &Site {
        &self.site
    }
    pub fn subject(&self) -> Option<&RowId> {
        self.subject.as_ref()
    }
    pub fn evidence(&self) -> &Ref {
        &self.evidence
    }
}

/// Replay a refusal: load the retained violation blob, re-derive the unit at its
/// pinned parent, and require the same gate to produce the same dual evidence at
/// the expected site. The blob alone proves nothing; the replay does.
pub fn verify_violation(
    root: &Path,
    request: &UnitRequest,
    expected_site: &Site,
    evidence: &Ref,
    mut budget: Budget,
) -> Result<VerifiedViolation, PreviewError> {
    if evidence.format != VIOLATION_FORMAT {
        return Err(PreviewError::InvalidRecord);
    }
    let bytes =
        read_document(&violations_dir(root).join(format!("{}.json", evidence.digest.to_hex())))?;
    let blob = GateViolation::from_json(&bytes)?;
    if blob.digest()? != evidence.digest
        || blob.request != request.digest()?
        || blob.site != *expected_site
        || blob.report.is_positive()
    {
        return Err(PreviewError::InvalidRecord);
    }
    let request = rebuild(request)?;
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let snap =
        pinned_snapshot_with_program(&world, request.base, &policy.schema, policy.digest()?)?;
    let parent = scan(&snap, &policy.schema)?;
    let slot = RefusalSlot::default();
    match derive_with(
        &policy,
        &request,
        parent,
        &mut budget,
        &slot,
        DeriveMode::Replay,
    ) {
        Err(PreviewError::ProofViolated { .. }) => {}
        // An interrupted replay says nothing about the record: keep it
        // distinguishable from a record that replays to something else.
        Err(PreviewError::BudgetExceeded) => return Err(PreviewError::BudgetExceeded),
        _ => return Err(PreviewError::InvalidRecord),
    }
    if slot.violation.into_inner().as_ref() != Some(&blob) {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(VerifiedViolation {
        gate: blob.report.target.gate.clone(),
        site: blob.site.clone(),
        subject: blob.report.target.subject.clone(),
        evidence: evidence.clone(),
    })
}

fn rebuild(request: &UnitRequest) -> Result<UnitRequest, PreviewError> {
    UnitRequest::with_steps(
        request.base,
        request.steps.clone(),
        &request.request_key,
        request.expected_result_digest,
        request.purpose.clone(),
    )
    .map(|r| r.with_intent(request.intent.clone()))
}

/// One gate's judgment as replayed from a unit (lane P: `recheck_at` gate
/// targets). `positive` is false only for a verified dual.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GateJudgment {
    pub gate: String,
    pub site: Site,
    pub subject: Option<RowId>,
    pub role: ProofGateRole,
    pub positive: bool,
    /// `proven` for a kernel proof, `allowed` for an audited decision bundle.
    pub grade: Option<String>,
    #[serde(with = "digest_json")]
    pub issuer: Digest,
    /// Digest of the gate binding that was judged.
    #[serde(rename = "target", with = "digest_json")]
    pub binding: Digest,
    pub context: String,
    pub proposition: Option<String>,
    pub trusted_components: Vec<String>,
    /// Where the judgment was made (side plus exact parent pin).
    pub judged_at: super::super::super::proof_gate::wire::Locus,
    /// The retained record (published) or the violation blob (refused).
    pub evidence: Ref,
}

fn judgment_of(report: &GateReport2, site: &Site, evidence: Ref) -> GateJudgment {
    let (grade, issuer, binding, context, proposition, trusted_components) = match &report.evidence
    {
        GateEvidence::Kernel { proof } => (
            proof.grade.clone(),
            proof.verifier,
            proof.binding,
            proof.context_id.to_hex(),
            Some(proof.proposition_id.to_hex()),
            proof.trusted_components.clone(),
        ),
        GateEvidence::Decision { proof } => (
            proof.allowed.then(|| "allowed".to_owned()),
            proof.expected_program,
            proof.binding,
            proof.decision_context.to_hex(),
            None,
            Vec::new(),
        ),
    };
    GateJudgment {
        gate: report.target.gate.clone(),
        site: site.clone(),
        subject: report.target.subject.clone(),
        role: report.target.role,
        positive: report.is_positive(),
        grade,
        issuer,
        binding,
        context,
        proposition,
        trusted_components,
        judged_at: report.judged_at.clone(),
        evidence,
    }
}

fn select_report<'a>(
    reports: impl Iterator<Item = &'a GateReport2>,
    gate: &str,
    subject: Option<&RowId>,
) -> Result<Option<&'a GateReport2>, PreviewError> {
    let mut hits = reports.filter(|r| {
        r.target.gate == gate && subject.is_none_or(|s| r.target.subject.as_ref() == Some(s))
    });
    let first = hits.next();
    // A selector that matches several subjects is ambiguous: refuse rather
    // than pick one (the caller must name the subject).
    if hits.next().is_some() {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(first)
}

/// Re-verify the published unit `parent -> child` (every retained gate report
/// is replayed) and return the named gate's judgment at `site`. `Ok(None)`:
/// the verified record carries no such gate at that site.
pub fn recheck_applied_gate(
    root: &Path,
    parent: Base,
    child: Base,
    site: &Site,
    gate: &str,
    subject: Option<&RowId>,
    mut budget: Budget,
) -> Result<Option<GateJudgment>, PreviewError> {
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let program = policy.digest()?;
    let snapshot = pinned_snapshot_with_program(&world, child, &policy.schema, program)?;
    let (record, record_digest) = retained_record(&world, &snapshot.revision)?;
    let receipt = ProofPublicationReceipt {
        parent,
        child,
        request_digest: record.request.digest()?,
        record_digest,
        result_digest: record.request.expected_result_digest,
        request_key: snapshot.revision.idempotency_key.clone(),
        is_idempotent_replay: false,
    };
    verify_committed(&world, &policy, &receipt, &mut budget)?;
    let Some(site_record) = record.sites.iter().find(|s| s.site == *site) else {
        return Ok(None);
    };
    let evidence = Ref {
        format: "brix.world.publication-record@2".to_owned(),
        digest: record_digest,
    };
    Ok(select_report(site_record.reports.iter(), gate, subject)?
        .map(|r| judgment_of(r, site, evidence)))
}

/// What replaying the policy `FinishIntegrity` gates at a published target says.
#[derive(Clone, Debug)]
pub enum FinishGates {
    /// Every selected gate judged positively (one judgment per gate).
    Holds(Vec<GateJudgment>),
    /// The first selected gate that judged negatively, with its retained dual.
    Violated(Box<GateJudgment>),
}

pub const FINISH_INTENT_FORMAT: &str = "brix.world.finish-intent@1";

/// The exact read-only finish question: goal, actual target pin, canonical
/// bindings and adoptions (`brix.world.finish-intent@1`). Its digest is the
/// request digest every read-path finish gate binds, so two different goals
/// (or bindings) at one pin never share a judgment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishIntent {
    pub goal: Ref,
    #[serde(with = "crate::world::transition_contract::pin_strict")]
    pub target: Pin,
    pub bindings: Vec<crate::world::categorical::execute::Bind>,
    pub adoptions: Vec<Ref>,
}
impl WireDoc for FinishIntent {
    const FORMAT: &'static str = FINISH_INTENT_FORMAT;
}
impl FinishIntent {
    /// Canonicalize: assignments and adoptions sorted and deduplicated.
    pub fn new(
        goal: Ref,
        target: Pin,
        bindings: &[crate::world::categorical::execute::Bind],
        adoptions: &[Ref],
    ) -> Self {
        let mut bindings = bindings.to_vec();
        bindings.sort();
        bindings.dedup();
        let mut adoptions = adoptions.to_vec();
        adoptions.sort_by_key(|r| (r.format.clone(), r.digest.to_hex()));
        adoptions.dedup();
        Self {
            goal,
            target,
            bindings,
            adoptions,
        }
    }
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        doc_digest(self).map_err(|e| PreviewError::Document(e.to_string()))
    }
    pub fn reference(&self) -> Result<Ref, PreviewError> {
        Ok(Ref {
            format: FINISH_INTENT_FORMAT.to_owned(),
            digest: self.digest()?,
        })
    }
}

fn finish_intent_path(root: &Path, digest: &Digest) -> std::path::PathBuf {
    violations_dir(root).join(format!("finish-intent-{}.json", digest.to_hex()))
}

fn write_content_addressed(path: &Path, bytes: &[u8]) -> Result<(), PreviewError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(WorldError::from)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(WorldError::from)?;
    std::fs::rename(&tmp, path).map_err(WorldError::from)?;
    Ok(())
}

/// Load a persisted finish intent by digest (retained beside a violation).
pub fn load_finish_intent(root: &Path, digest: &Digest) -> Result<FinishIntent, PreviewError> {
    let bytes = read_document(&finish_intent_path(root, digest))?;
    let intent: FinishIntent = crate::world::transition_contract::decode_doc_canonical(
        &bytes,
        &crate::world::transition_contract::WireLimits::V1,
    )
    .map_err(|e| PreviewError::Document(e.to_string()))?;
    if intent.digest()? != *digest {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(intent)
}

enum FinishRun {
    Holds(Vec<GateReport2>),
    Violated(Box<GateViolation>),
}

fn finish_run(
    root: &Path,
    intent: &FinishIntent,
    only: Option<&str>,
    budget: &mut Budget,
) -> Result<FinishRun, PreviewError> {
    let target = intent.target;
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let program = policy.digest()?;
    let snapshot = pinned_snapshot_with_program(&world, target, &policy.schema, program)?;
    let rows = scan(&snapshot, &policy.schema)?;
    policy
        .schema
        .validate_rows(&rows)
        .map_err(PreviewError::InvalidSnapshot)?;
    spend(budget, rows.len().saturating_add(1))?;
    let rows_digest = result_digest(&rows, &policy.schema);
    let request = UnitRequest {
        base: target,
        request_key: "finish-gate-read".into(),
        expected_result_digest: rows_digest,
        purpose: Purpose::Direct,
        steps: Vec::new(),
        intent: None,
    };
    let slot = RefusalSlot::default();
    let ctx = Ctx {
        policy: &policy,
        ids: policy.world_ids()?,
        request: &request,
        // The binding's request is the finish intent, never a synthetic
        // empty request shared by every goal.
        request_digest: intent.digest()?,
        parent: rows.clone(),
        parent_digest: rows_digest,
        unit_result: rows_digest,
        refusal: &slot,
    };
    let mut undecided = Undecided::default();
    let mut out = Vec::new();
    for req in requirements(&policy, &[], false, true, budget)? {
        if only.is_some_and(|g| g != req.gate) {
            continue;
        }
        let judged = ctx.judge(&Site::Finish, rows_digest, rows_digest, &rows, &req, budget);
        match undecided.defer(judged) {
            Ok(report) => out.extend(report),
            Err(PreviewError::ProofViolated { .. }) => {
                let v = slot
                    .violation
                    .into_inner()
                    .ok_or(PreviewError::InvalidRecord)?;
                return Ok(FinishRun::Violated(Box::new(v)));
            }
            Err(e) => return Err(e),
        }
    }
    if let Undecided(Some(error)) = undecided {
        return Err(error);
    }
    Ok(FinishRun::Holds(out))
}

/// The ONE verifier of policy finish gates at a published target. Plot's
/// zero-step path, finish, verify-completion and the explicit ReadFinish
/// recheck all call it (through `check_goal`): the target rows are re-read
/// from the authenticated journal at the exact pin and every `FinishIntegrity`
/// gate (or only `only`) is judged on them, bound to the exact finish intent
/// (`brix.world.finish-intent@1`). Nothing is published and HEAD never moves.
/// The caller's `budget` is drawn down in place: an exhausted allowance is an
/// interruption, never a verdict. A checked dual is persisted outside HEAD
/// together with the finish intent; its judgment carries the replayable
/// `brix.world.gate-violation@1` reference.
pub fn recheck_finish_gates(
    root: &Path,
    intent: &FinishIntent,
    only: Option<&str>,
    budget: &mut Budget,
) -> Result<FinishGates, PreviewError> {
    match finish_run(root, intent, only, budget)? {
        FinishRun::Holds(reports) => {
            let evidence = intent.reference()?;
            Ok(FinishGates::Holds(
                reports
                    .iter()
                    .map(|r| judgment_of(r, &Site::Finish, evidence.clone()))
                    .collect(),
            ))
        }
        FinishRun::Violated(v) => {
            let evidence = persist_violation(root, &v)?;
            write_content_addressed(
                &finish_intent_path(root, &intent.digest()?),
                &encode_doc(intent).map_err(|e| PreviewError::Document(e.to_string()))?,
            )?;
            Ok(FinishGates::Violated(Box::new(judgment_of(
                &v.report,
                &Site::Finish,
                evidence,
            ))))
        }
    }
}

/// Replay a read-finish dual: the retained violation names `intent`, and
/// re-running the gate at the intent's target produces exactly that dual.
pub fn verify_finish_violation(
    root: &Path,
    intent: &FinishIntent,
    evidence: &Ref,
    budget: &mut Budget,
) -> Result<VerifiedViolation, PreviewError> {
    if evidence.format != VIOLATION_FORMAT {
        return Err(PreviewError::InvalidRecord);
    }
    let bytes =
        read_document(&violations_dir(root).join(format!("{}.json", evidence.digest.to_hex())))?;
    let blob = GateViolation::from_json(&bytes)?;
    if blob.digest()? != evidence.digest
        || blob.request != intent.digest()?
        || blob.site != Site::Finish
        || blob.report.is_positive()
    {
        return Err(PreviewError::InvalidRecord);
    }
    let gate = blob.report.target.gate.clone();
    match finish_run(root, intent, Some(&gate), budget)? {
        FinishRun::Violated(v) if *v == blob => Ok(VerifiedViolation {
            gate,
            site: blob.site.clone(),
            subject: blob.report.target.subject.clone(),
            evidence: evidence.clone(),
        }),
        _ => Err(PreviewError::InvalidRecord),
    }
}

/// What re-deriving a proposed (unpublished) unit says about one gate.
#[derive(Clone, Debug)]
pub enum ProposedGate {
    /// The unit derives and the gate judged positively.
    Holds(GateJudgment),
    /// The unit derives to a violation of exactly this gate: a verified dual.
    Violated(GateJudgment),
    /// The unit was refused at a different gate, or carries no such gate.
    Unresolved(String),
}

/// Re-derive `request` at its pinned parent and report the named gate at
/// `site`. Nothing is published and HEAD never moves.
pub fn recheck_proposed_gate(
    root: &Path,
    request: &UnitRequest,
    site: &Site,
    gate: &str,
    subject: Option<&RowId>,
    mut budget: Budget,
) -> Result<ProposedGate, PreviewError> {
    let request = rebuild(request)?;
    // A proposed unit passes the same retained-intent derivation as a publish
    // before any gate is graded (Astra r3 R08): a Finish that names a goal
    // must retain it and equal what that goal derives.
    check_intent(root, &request)?;
    let world = WorldSession::open_transition_for_views(root)?;
    let policy = load_v2(&world)?;
    let snap =
        pinned_snapshot_with_program(&world, request.base, &policy.schema, policy.digest()?)?;
    let parent = scan(&snap, &policy.schema)?;
    let slot = RefusalSlot::default();
    let evidence = Ref {
        format: "brix.world.transition.request@2".to_owned(),
        digest: request.digest()?,
    };
    match derive_with(
        &policy,
        &request,
        parent,
        &mut budget,
        &slot,
        DeriveMode::Ordinary,
    ) {
        Ok(derived) => {
            let Some(site_record) = derived.sites.iter().find(|s| s.site == *site) else {
                return Ok(ProposedGate::Unresolved("no_such_site".into()));
            };
            Ok(
                match select_report(site_record.reports.iter(), gate, subject)? {
                    Some(r) => ProposedGate::Holds(judgment_of(r, site, evidence)),
                    None => ProposedGate::Unresolved("no_such_gate_at_site".into()),
                },
            )
        }
        Err(PreviewError::ProofViolated { .. }) => {
            let Some(v) = slot.violation.into_inner() else {
                return Ok(ProposedGate::Unresolved("violation_not_retained".into()));
            };
            let same = v.site == *site
                && v.report.target.gate == gate
                && subject.is_none_or(|s| v.report.target.subject.as_ref() == Some(s));
            Ok(if same {
                // The refusal store holds the exact negative report, bound to
                // this request and site; the returned Ref replays against it
                // through `verify_violation` (Astra r3 R15).
                let blob = persist_violation(root, &v)?;
                write_content_addressed(
                    &violations_dir(root)
                        .join(format!("request-{}.json", request.digest()?.to_hex())),
                    &encode_document(&request)?,
                )?;
                ProposedGate::Violated(judgment_of(&v.report, site, blob))
            } else {
                ProposedGate::Unresolved(format!("refused_at_gate:{}", v.report.target.gate))
            })
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
fn apply_locked(
    world: &mut WorldSession,
    request: &UnitRequest,
    budget: Budget,
) -> Result<ProofPublicationReceipt, PreviewError> {
    apply_core(world, request, budget, &RefusalSlot::default(), false)
}

fn apply_core(
    world: &mut WorldSession,
    request: &UnitRequest,
    mut budget: Budget,
    refusal: &RefusalSlot,
    issuing: bool,
) -> Result<ProofPublicationReceipt, PreviewError> {
    // An ordinary writer never publishes an issuance unit, and the owner entry
    // point publishes nothing else.
    let mode = if issuing {
        DeriveMode::Issue
    } else {
        DeriveMode::Ordinary
    };
    self::issuing(mode, request)?;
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
        if crate::world::durable::full(&world.root).is_err() {
            return Err(PreviewError::DeliveryIndeterminate {
                base: Box::new(request.base),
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
    // The retained goal closure is validated and every final obligation is
    // re-derived from it before anything is derived or minted.
    check_intent(&world.root, &request)?;
    // Reserve the independent child scan the retained-edge verifier will repeat.
    spend(
        &mut budget,
        parent.len().saturating_mul(2).saturating_add(1),
    )?;
    let derived = derive_with(
        &policy,
        &request,
        parent.clone(),
        &mut budget,
        refusal,
        mode,
    )?;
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
    let replay = derive(&policy, &decoded.request, parent, &mut budget, mode)?;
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
                base: Box::new(request.base),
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
    check_intent(&world.root, &record.request)?;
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
    let derived = derive(
        policy,
        &record.request,
        before.clone(),
        budget,
        DeriveMode::Replay,
    )?;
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
