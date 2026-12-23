//! F2 public transition documents: `Schema2`, `Policy` and `Permits`, with
//! their F3 `Replacement` closure, and the checked lowering onto the managed
//! proof-policy profile.
//!
//! Decoding yields an untrusted document and nothing else. [`admit_schema2`]
//! checks it and returns a [`ProofPolicyV2`]. A declared constraint that the
//! publisher cannot enforce is a typed refusal, never a silent drop.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::categorical::match_search::validate_seed;
use super::categorical::pattern::stop;
use super::categorical::{check_pattern, check_template, Catalogue};
use super::transition_contract::{
    canonical_json, doc_digest, doc_ref, encode_doc, required_option, wire_set_json, Attr, Id,
    InputError, Limit, Map, Meter, Pattern, Query, Ref, ReplayProfile, Require, Run, Selection,
    Set, Template, Term, WireDoc, D,
};
use super::transition_preview::proof_gate::prop::AdmitCtx;
use super::transition_preview::proof_publication::v2 as proof;
use super::transition_preview::{AttrType, PathEquation, Relation, Schema};

pub use super::transition_preview::proof_gate::prop::{Formula, ProofLimits};
pub use super::transition_preview::proof_gate::wire::{Change, Trigger};
pub use super::transition_preview::proof_gate::ProofGateRole as Role;
pub use proof::{GateOn as On, GateV2 as Gate, Requirement};

pub const FORMAT_TRANSITION_SCHEMA: &str = "brix.world.transition-schema@2";
pub const FORMAT_TRANSITION_POLICY: &str = "brix.world.transition-policy@1";
pub const FORMAT_PERMITS: &str = "brix.world.permits@1";

// ---------------------------------------------------------------------------
// Sets of structured members
// ---------------------------------------------------------------------------

/// A wire `Set<T>` whose members have no `Ord` of their own: each member is
/// identified and ordered by its canonical JSON bytes.
#[derive(Clone, Debug)]
pub struct WireSet<T>(BTreeMap<Vec<u8>, T>);

impl<T: Serialize> WireSet<T> {
    /// Rejects a member whose canonical bytes repeat an earlier one.
    pub fn new(items: impl IntoIterator<Item = T>) -> Result<Self, InputError> {
        let mut out = BTreeMap::new();
        for item in items {
            if out.insert(canonical_json(&item)?, item).is_some() {
                return Err(InputError::new("$", "duplicate set member"));
            }
        }
        Ok(WireSet(out))
    }
}

impl<T> WireSet<T> {
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.values()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T> Default for WireSet<T> {
    fn default() -> Self {
        WireSet(BTreeMap::new())
    }
}

impl<T> PartialEq for WireSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.keys().eq(other.0.keys())
    }
}
impl<T> Eq for WireSet<T> {}
impl<T> PartialOrd for WireSet<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for WireSet<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.keys().cmp(other.0.keys())
    }
}

impl<T: Serialize> Serialize for WireSet<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.values())
    }
}

impl<'de, T: Deserialize<'de> + Serialize> Deserialize<'de> for WireSet<T> {
    fn deserialize<De: Deserializer<'de>>(de: De) -> Result<Self, De::Error> {
        WireSet::new(Vec::<T>::deserialize(de)?).map_err(|e| serde::de::Error::custom(e.reason))
    }
}

// ---------------------------------------------------------------------------
// F3 closure of `ActionPolicy.successors`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    pub fixed: Pattern,
    pub observed: Pattern,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SuccessorKeyWire", into = "SuccessorKeyWire")]
pub enum SuccessorKey {
    Same,
    Derived { prefix: String, slot: String },
    Source(Term),
}

// The mixed enum: a unit, a named-field and a single-payload variant.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SuccessorKeyWire {
    Same,
    Derived { prefix: String, slot: String },
    Source { value: Term },
}

impl From<SuccessorKeyWire> for SuccessorKey {
    fn from(w: SuccessorKeyWire) -> Self {
        match w {
            SuccessorKeyWire::Same => Self::Same,
            SuccessorKeyWire::Derived { prefix, slot } => Self::Derived { prefix, slot },
            SuccessorKeyWire::Source { value } => Self::Source(value),
        }
    }
}

impl From<SuccessorKey> for SuccessorKeyWire {
    fn from(k: SuccessorKey) -> Self {
        match k {
            SuccessorKey::Same => Self::Same,
            SuccessorKey::Derived { prefix, slot } => Self::Derived { prefix, slot },
            SuccessorKey::Source(value) => Self::Source { value },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replacement {
    pub source: Sources,
    pub victim: String,
    pub into: String,
    pub key: SuccessorKey,
    pub fields: Map<Term>,
}

// ---------------------------------------------------------------------------
// F2 documents
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueDto {
    pub relations: Map<RelationDto>,
    pub equations: WireSet<PathEquationDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationDto {
    pub key_field: String,
    pub attributes: Map<Attr>,
    pub arrows: Map<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathEquationDto {
    pub source: String,
    pub left: Vec<String>,
    pub right: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldId {
    pub relation: String,
    pub field: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Grant {
    Deny,
    SchemaPermit { name: String },
    Protected { permits: Ref },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permit {
    pub action: Trigger,
    /// `None` is every key of the action's relation.
    #[serde(deserialize_with = "required_option")]
    pub subject: Option<Id>,
}

/// Body of a `brix.world.permits@1` document.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Permits(pub WireSet<Permit>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplateGuard {
    pub template: Ref,
    pub query: Query,
    pub selection: Selection,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionPolicy {
    pub on: Trigger,
    pub grant: Grant,
    #[serde(with = "wire_set_json")]
    pub authorization: Set<String>,
    #[serde(with = "wire_set_json")]
    pub integrity: Set<String>,
    pub successors: WireSet<Replacement>,
    #[serde(deserialize_with = "required_option")]
    pub selection_guard: Option<TemplateGuard>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Wire order is relation (UTF-8), then add, remove, update.
    #[serde(with = "actions_wire")]
    pub actions: Vec<ActionPolicy>,
    #[serde(with = "wire_set_json")]
    pub immutable_fields: Set<FieldId>,
    pub gates: Map<Gate>,
    pub denials: WireSet<Pattern>,
}

fn trigger_key(t: &Trigger) -> (&str, Change) {
    (&t.relation, t.change)
}

mod actions_wire {
    use super::*;

    fn normalized(actions: &[ActionPolicy]) -> Result<Vec<&ActionPolicy>, &'static str> {
        let mut out: Vec<&ActionPolicy> = actions.iter().collect();
        out.sort_by(|a, b| trigger_key(&a.on).cmp(&trigger_key(&b.on)));
        if out.windows(2).any(|w| w[0].on == w[1].on) {
            return Err("duplicate trigger key");
        }
        Ok(out)
    }

    pub fn serialize<S: Serializer>(actions: &[ActionPolicy], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(normalized(actions).map_err(serde::ser::Error::custom)?)
    }

    pub fn deserialize<'de, De: Deserializer<'de>>(de: De) -> Result<Vec<ActionPolicy>, De::Error> {
        let actions = Vec::<ActionPolicy>::deserialize(de)?;
        normalized(&actions)
            .map(|v| v.into_iter().cloned().collect())
            .map_err(serde::de::Error::custom)
    }
}

/// The `brix.world.transition-schema@2` body. It is untrusted data: nothing
/// that publishes accepts it.
///
/// ```compile_fail,E0308
/// use brix_kb::world::transition_policy::Schema2;
/// use brix_kb::world::transition_preview::proof_publication::v2::init;
///
/// fn publish(decoded: &Schema2) {
///     let _ = init(std::path::Path::new("w"), "id", decoded);
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema2 {
    pub catalogue: CatalogueDto,
    pub policy: Policy,
    pub profile: Ref,
}

impl WireDoc for Schema2 {
    const FORMAT: &'static str = FORMAT_TRANSITION_SCHEMA;
}
impl WireDoc for Policy {
    const FORMAT: &'static str = FORMAT_TRANSITION_POLICY;
}
impl WireDoc for Permits {
    const FORMAT: &'static str = FORMAT_PERMITS;
}

// ---------------------------------------------------------------------------
// Admission
// ---------------------------------------------------------------------------

/// A contract constraint the managed publisher has no enforcement for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    ImmutableFields,
    Successors,
    ProtectedGrant,
    /// A schema permit whose only checks are integrity gates.
    IntegrityOnlyPermit,
    /// Row gates declared for an action that is denied.
    GatesOnDeniedAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmitError {
    Invalid(InputError),
    Unsupported { feature: Unsupported, path: String },
}

impl AdmitError {
    pub fn path(&self) -> &str {
        match self {
            Self::Invalid(e) => &e.path,
            Self::Unsupported { path, .. } => path,
        }
    }
}

impl fmt::Display for AdmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(e) => e.fmt(f),
            Self::Unsupported { feature, path } => {
                write!(f, "{path}: unsupported policy feature {feature:?}")
            }
        }
    }
}

impl std::error::Error for AdmitError {}

impl From<InputError> for AdmitError {
    fn from(e: InputError) -> Self {
        Self::Invalid(e)
    }
}

fn invalid(path: impl Into<String>, reason: impl Into<String>) -> AdmitError {
    AdmitError::Invalid(InputError::new(path, reason))
}

/// Re-root an inner `$...` path at `base`.
fn rooted(base: &str, mut e: InputError) -> AdmitError {
    e.path = format!("{base}{}", e.path.strip_prefix('$').unwrap_or(&e.path));
    AdmitError::Invalid(e)
}

/// The result of checking one `Schema2`. It grants nothing by itself: only the
/// managed world created from [`AdmittedSchema::policy`] can publish.
#[derive(Clone, Debug)]
pub struct AdmittedSchema {
    catalogue: Catalogue,
    policy: proof::ProofPolicyV2,
    schema_digest: D,
    policy_digest: D,
}

impl AdmittedSchema {
    pub fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }
    pub fn policy(&self) -> &proof::ProofPolicyV2 {
        &self.policy
    }
    /// `Doc` identity of the admitted `Schema2`.
    pub fn schema_digest(&self) -> D {
        self.schema_digest
    }
    /// `Doc<Policy>` identity.
    pub fn policy_digest(&self) -> D {
        self.policy_digest
    }
}

macro_rules! metered {
    ($meter:expr, $limit:expr, $n:expr) => {
        if let Err(limit) = $meter.charge($limit, $n as u64) {
            return Ok(Run::Unfinished(stop(limit, Vec::new())));
        }
    };
}

fn lower_catalogue(dto: &CatalogueDto) -> Result<Catalogue, AdmitError> {
    let root = "$.body.catalogue";
    for (name, relation) in &dto.relations {
        let at = format!("{root}.relations.{name}");
        if name.is_empty() {
            return Err(invalid(at, "empty relation name"));
        }
        let key = &relation.key_field;
        if key.is_empty()
            || relation.attributes.contains_key(key)
            || relation.arrows.contains_key(key)
        {
            return Err(invalid(
                format!("{at}.key_field"),
                "the key field must be a new, non-empty name",
            ));
        }
        for field in relation.attributes.keys() {
            if field.is_empty() {
                return Err(invalid(format!("{at}.attributes"), "empty field name"));
            }
        }
        for (field, target) in &relation.arrows {
            if field.is_empty() || relation.attributes.contains_key(field) {
                return Err(invalid(
                    format!("{at}.arrows.{field}"),
                    "field names must be non-empty and distinct",
                ));
            }
            if !dto.relations.contains_key(target) {
                return Err(invalid(
                    format!("{at}.arrows.{field}"),
                    "unknown target relation",
                ));
            }
        }
    }
    for (i, eq) in dto.equations.iter().enumerate() {
        let follow = |path: &[String]| {
            let mut at = &eq.source;
            for arrow in path {
                at = dto.relations.get(at)?.arrows.get(arrow)?;
            }
            dto.relations.contains_key(at).then_some(at)
        };
        let left = follow(&eq.left);
        if left.is_none() || left != follow(&eq.right) {
            return Err(invalid(
                format!("{root}.equations[{i}]"),
                "both paths must exist and reach the same relation",
            ));
        }
    }
    let schema = Schema {
        relations: dto
            .relations
            .iter()
            .map(|(name, r)| {
                let attributes = r
                    .attributes
                    .iter()
                    .map(|(f, a)| {
                        let ty = match a {
                            Attr::Str => AttrType::Str,
                            Attr::Int => AttrType::Int,
                            Attr::Bool => AttrType::Bool,
                            Attr::Date => AttrType::Date,
                        };
                        (f.clone(), ty)
                    })
                    .collect();
                let relation = Relation {
                    key_field: r.key_field.clone(),
                    attributes,
                    arrows: r.arrows.clone(),
                };
                (name.clone(), relation)
            })
            .collect(),
        equations: dto
            .equations
            .iter()
            .map(|e| PathEquation {
                source: e.source.clone(),
                left: e.left.clone(),
                right: e.right.clone(),
            })
            .collect(),
        gates: BTreeMap::new(),
    };
    // Size limits and arrow acyclicity.
    Catalogue::new(schema).map_err(|e| invalid(root, e.reason))
}

/// Check `schema` and lower it onto the managed proof policy. `templates`
/// resolves a guard's template `Ref`; the returned document is verified
/// against that digest.
pub fn admit_schema2(
    schema: &Schema2,
    templates: impl Fn(&Ref) -> Option<Template>,
    m: &mut Meter,
) -> Result<Run<AdmittedSchema>, AdmitError> {
    const POLICY: &str = "$.body.policy";
    let policy = &schema.policy;
    metered!(
        m,
        Limit::Work,
        schema.catalogue.relations.len()
            + schema.catalogue.equations.len()
            + policy.actions.len()
            + policy.immutable_fields.len()
            + policy.gates.len()
            + policy.denials.len()
    );

    // One rule for each (relation, change).
    let mut actions: Vec<&ActionPolicy> = policy.actions.iter().collect();
    actions.sort_by(|a, b| trigger_key(&a.on).cmp(&trigger_key(&b.on)));
    for (i, action) in actions.iter().enumerate() {
        if !schema.catalogue.relations.contains_key(&action.on.relation) {
            return Err(invalid(
                format!("{POLICY}.actions[{i}].on.relation"),
                "unknown relation",
            ));
        }
        if i > 0 && actions[i - 1].on == action.on {
            return Err(invalid(
                format!("{POLICY}.actions[{i}].on"),
                "duplicate trigger key",
            ));
        }
    }
    if actions.len() != schema.catalogue.relations.len() * 3 {
        return Err(invalid(
            format!("{POLICY}.actions"),
            "every (relation, change) needs exactly one rule",
        ));
    }

    // Everything below may rely on a document that round-trips.
    let bytes = encode_doc(schema)?;
    metered!(m, Limit::Bytes, bytes.len());

    if schema.profile != doc_ref(&ReplayProfile::BETA1)? {
        return Err(invalid("$.body.profile", "not the Beta 1 replay profile"));
    }
    let catalogue = lower_catalogue(&schema.catalogue)?;

    for (i, id) in policy.immutable_fields.iter().enumerate() {
        let known = schema
            .catalogue
            .relations
            .get(&id.relation)
            .is_some_and(|r| {
                r.key_field == id.field
                    || r.attributes.contains_key(&id.field)
                    || r.arrows.contains_key(&id.field)
            });
        if !known {
            return Err(invalid(
                format!("{POLICY}.immutable_fields[{i}]"),
                "unknown relation or field",
            ));
        }
    }

    for (name, gate) in &policy.gates {
        let at = format!("{POLICY}.gates.{name}");
        if name.is_empty() {
            return Err(invalid(at, "empty gate name"));
        }
        let (subject, add) = match &gate.on {
            On::Row { relation, change } => {
                if !schema.catalogue.relations.contains_key(relation) {
                    return Err(invalid(format!("{at}.on.relation"), "unknown relation"));
                }
                (Some(relation.as_str()), *change == Change::Add)
            }
            On::EveryUnit => (None, false),
            On::FinishIntegrity => {
                if gate.role != Role::Integrity {
                    return Err(invalid(format!("{at}.role"), "must be integrity"));
                }
                (None, false)
            }
        };
        let ctx = AdmitCtx {
            schema: catalogue.schema(),
            subject,
            role: gate.role,
            add,
        };
        let admitted = match &gate.requirement {
            Requirement::KernelHolds { prop, limits } => prop.admit(&ctx, limits),
            Requirement::DecisionAllows(d) => {
                metered!(m, Limit::Bytes, d.source.len());
                d.admit(name, &ctx)
            }
        };
        admitted.map_err(|e| invalid(format!("{at}.requirement"), e.to_string()))?;
    }

    // Each listed gate is a declared row gate of this trigger and role, and
    // each declared row gate is listed.
    let mut listed: BTreeSet<&str> = BTreeSet::new();
    for (i, action) in actions.iter().enumerate() {
        for (field, names, role) in [
            ("authorization", &action.authorization, Role::Authorization),
            ("integrity", &action.integrity, Role::Integrity),
        ] {
            for name in names {
                let fits = policy.gates.get(name).is_some_and(|g| {
                    g.role == role
                        && matches!(&g.on, On::Row { relation, change }
                            if *relation == action.on.relation && *change == action.on.change)
                });
                if !fits {
                    return Err(invalid(
                        format!("{POLICY}.actions[{i}].{field}"),
                        format!("`{name}` is not a {field} gate of this action"),
                    ));
                }
                listed.insert(name);
            }
        }
    }
    if let Some((name, _)) = policy
        .gates
        .iter()
        .find(|(name, g)| matches!(g.on, On::Row { .. }) && !listed.contains(name.as_str()))
    {
        return Err(invalid(
            format!("{POLICY}.gates.{name}"),
            "the matching action does not require this row gate",
        ));
    }

    let mut denials = Vec::new();
    for (i, pattern) in policy.denials.iter().enumerate() {
        let at = format!("{POLICY}.denials[{i}]");
        match check_pattern(&catalogue, pattern.clone(), m).map_err(|e| rooted(&at, e))? {
            Run::Finished(_) => denials.push(pattern.clone()),
            Run::Unfinished(stopped) => return Ok(Run::Unfinished(stopped)),
        }
    }

    let mut guards = Vec::new();
    for (i, action) in actions.iter().enumerate() {
        let Some(guard) = &action.selection_guard else {
            continue;
        };
        let at = format!("{POLICY}.actions[{i}].selection_guard");
        if !matches!(
            (guard.query.require, guard.selection),
            (Require::Unique, Selection::Unique)
                | (Require::All, Selection::ForEach)
                | (Require::All, Selection::Explicit(_))
        ) {
            return Err(invalid(
                format!("{at}.selection"),
                "selection is incompatible with the query requirement",
            ));
        }
        let template = templates(&guard.template)
            .ok_or_else(|| invalid(format!("{at}.template"), "template is not available"))?;
        if guard.template.format != <Template as WireDoc>::FORMAT {
            return Err(invalid(
                format!("{at}.template.format"),
                "not a template reference",
            ));
        }
        let digest = doc_digest(&template).map_err(|e| rooted(&format!("{at}.template"), e))?;
        if digest != guard.template.digest {
            return Err(invalid(
                format!("{at}.template.digest"),
                "resolved template has a different digest",
            ));
        }
        let checked = match check_template(&catalogue, template.clone(), m)
            .map_err(|e| rooted(&format!("{at}.template"), e))?
        {
            Run::Finished(c) => c,
            Run::Unfinished(stopped) => return Ok(Run::Unfinished(stopped)),
        };
        validate_seed(checked.left(), &guard.query).map_err(|e| rooted(&at, e))?;
        guards.push(proof::TemplateGuard {
            relation: action.on.relation.clone(),
            change: action.on.change,
            template,
            query: guard.query.clone(),
            selection: guard.selection,
        });
    }

    // The document is well formed. Now refuse whatever cannot be enforced.
    let unsupported = |feature, path: String| Err(AdmitError::Unsupported { feature, path });
    if !policy.immutable_fields.is_empty() {
        return unsupported(
            Unsupported::ImmutableFields,
            format!("{POLICY}.immutable_fields"),
        );
    }
    let mut lowered: BTreeMap<String, proof::RelationActions> = schema
        .catalogue
        .relations
        .keys()
        .map(|name| {
            let deny = proof::RelationActions {
                add: proof::Grant::Deny,
                remove: proof::Grant::Deny,
                update: proof::Grant::Deny,
            };
            (name.clone(), deny)
        })
        .collect();
    for (i, action) in actions.iter().enumerate() {
        let at = format!("{POLICY}.actions[{i}]");
        if !action.successors.is_empty() {
            return unsupported(Unsupported::Successors, format!("{at}.successors"));
        }
        let gated = !action.authorization.is_empty() || !action.integrity.is_empty();
        let grant = match &action.grant {
            Grant::Protected { .. } => {
                return unsupported(Unsupported::ProtectedGrant, format!("{at}.grant"))
            }
            Grant::Deny if gated => {
                return unsupported(Unsupported::GatesOnDeniedAction, format!("{at}.grant"))
            }
            Grant::Deny => proof::Grant::Deny,
            Grant::SchemaPermit { .. } if !action.authorization.is_empty() => {
                proof::Grant::RequireProof
            }
            Grant::SchemaPermit { .. } if gated => {
                return unsupported(Unsupported::IntegrityOnlyPermit, format!("{at}.integrity"))
            }
            Grant::SchemaPermit { .. } => proof::Grant::Permit,
        };
        let slot = lowered
            .get_mut(&action.on.relation)
            .ok_or_else(|| invalid(format!("{at}.on.relation"), "unknown relation"))?;
        match action.on.change {
            Change::Add => slot.add = grant,
            Change::Remove => slot.remove = grant,
            Change::Update => slot.update = grant,
        }
    }

    let lowered = proof::ProofPolicyV2::new(
        catalogue.schema().clone(),
        lowered,
        policy.gates.clone(),
        denials,
    )
    .with_guards(guards);
    lowered
        .validate()
        .map_err(|e| invalid("$.body", e.to_string()))?;
    Ok(Run::Finished(AdmittedSchema {
        catalogue,
        policy: lowered,
        schema_digest: doc_digest(schema)?,
        policy_digest: doc_digest(policy)?,
    }))
}
