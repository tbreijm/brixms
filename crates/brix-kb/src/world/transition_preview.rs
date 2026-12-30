//! Checked DPO transitions for opt-in worlds. Fields are stored as UTF-8
//! strings, but every attribute declares an [`AttrType`] whose canonical text
//! form is enforced at admission (fragments, snapshots and results alike).
//! Keys and arrow fields are always `Str`.
//!
//! `Date` is a canonical `YYYY-MM-DD` string (year 0001-9999, real calendar
//! days including leap years). The Brix finite-decision input layer has no
//! native Date value (`InputValue` is Int/Bool/Str/Sum/...), so gates bind a
//! Date attribute as `GateScalar::Str`; ISO dates compare correctly as text.
//!
//! Rule legs and supplied matches are key-preserving inclusions.

use super::{
    TupleRecord, WorldBatchOp, WorldError, WorldKey, WorldSession, WorldSnapshot, WorldTuple,
};
use brix_canon::{CanonWriter, Digest, Domain};
use serde::{Deserialize, Serialize};
use soc_core::store::TrieMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod gate;
pub mod proof_gate;
mod publication;
pub use gate::{
    AuditedGate, DecisionGate, GateInput, GateReport, GateScalar, GateSnapshot, GateSource,
    GateTrigger,
};
pub use publication::proof as proof_publication;
pub(in crate::world) use publication::CheckedTransition;
pub use publication::{apply, current_base, init, verify, TransitionRequest};

const MAX_RELATIONS: usize = 64;
const MAX_FIELDS: usize = 32;
const MAX_EQUATIONS: usize = 32;
const MAX_PATH: usize = 16;
const MAX_ROWS: usize = 10_000;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub relations: BTreeMap<String, Relation>,
    pub equations: Vec<PathEquation>,
    #[serde(default)]
    pub gates: BTreeMap<String, DecisionGate>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Relation {
    pub key_field: String,
    pub attributes: BTreeMap<String, AttrType>,
    /// Value field to target relation. The value is the target's full key.
    pub arrows: BTreeMap<String, String>,
}

/// Canonical value type of an attribute.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttrType {
    Str,
    /// Canonical i64 decimal: no `+`, no leading zeros, no `-0`.
    Int,
    /// Exactly `true` or `false`.
    Bool,
    /// Canonical `YYYY-MM-DD`, a real calendar date.
    Date,
}

impl AttrType {
    pub fn accepts(self, value: &str) -> bool {
        match self {
            Self::Str => true,
            Self::Int => value
                .parse::<i64>()
                .is_ok_and(|parsed| parsed.to_string() == value),
            Self::Bool => value == "true" || value == "false",
            Self::Date => is_canonical_date(value),
        }
    }
}

fn is_canonical_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return false;
    }
    let number = |range: std::ops::Range<usize>| value[range].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year >= 1 && (1..=days).contains(&day)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PathEquation {
    pub source: String,
    pub left: Vec<String>,
    pub right: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct RowId {
    pub relation: String,
    pub key: String,
}

/// Keys are carried by RowId. Each row supplies all other fields.
pub type Rows = BTreeMap<RowId, BTreeMap<String, String>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(with = "rows_json")]
    pub left: Rows,
    #[serde(with = "rows_json")]
    pub interface: Rows,
    #[serde(with = "rows_json")]
    pub right: Rows,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Base {
    #[serde(with = "publication::digest_json")]
    pub manifest_digest: Digest,
    pub revision_seq: u64,
    #[serde(with = "publication::digest_json")]
    pub revision_digest: Digest,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "snake_case")]
pub enum Violation {
    RowShape(RowId),
    GateDenied {
        gate: String,
        /// The removed row the gate was evaluated for; `None` for fixed gates.
        row: Option<RowId>,
        candidate: String,
        context_digest: String,
    },
    AttributeType {
        row: RowId,
        field: String,
        expected: AttrType,
    },
    Dangling {
        source: RowId,
        arrow: String,
        target: RowId,
    },
    Equation {
        source: RowId,
        equation: usize,
        left: RowId,
        right: RowId,
    },
}

#[derive(Debug)]
pub enum PreviewError {
    World(WorldError),
    PinMismatch,
    IncompleteCatalogue,
    IncompleteScan(String),
    BudgetExceeded,
    InvalidSchema,
    InvalidSnapshot(Box<Violation>),
    InvalidFragment(Box<Violation>),
    InvalidInterface(RowId),
    Blocked(Box<Violation>),
    ResultMismatch,
    /// The staged final rows violate the goal they were published to finish.
    FinishViolated {
        items: Vec<String>,
    },
    InvalidRecord,
    InvalidRequestKey,
    GateInconclusive {
        gate: String,
        reason: String,
    },
    PolicyDenied {
        subject: RowId,
        change: &'static str,
    },
    ProofViolated {
        gate: String,
        subject: RowId,
    },
    DeliveryIndeterminate {
        base: Box<Base>,
        request_key: String,
        request_digest: Digest,
    },
    Document(String),
    MatchMismatch(RowId),
    KeyOccupied(RowId),
}

impl std::fmt::Display for PreviewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::World(error) => error.fmt(formatter),
            Self::Document(error) => formatter.write_str(error),
            other => write!(formatter, "{other:?}"),
        }
    }
}

impl std::error::Error for PreviewError {}

impl From<WorldError> for PreviewError {
    fn from(error: WorldError) -> Self {
        Self::World(error)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Preview {
    Blocked(Violation),
    Ready {
        base: Base,
        result_digest: Digest,
        /// Canonical relation/key order. The preview has no publishing authority.
        operations: Vec<WorldBatchOp>,
        gate_reports: Vec<GateReport>,
    },
}

/// Check a supplied match in an exact, locally retained revision. Catalogue
/// coverage means every declared base relation was scanned. External inventory
/// coverage and destination policy require separate evidence.
pub fn preview(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
) -> Result<Preview, PreviewError> {
    require_ungated_legacy_schema(schema)?;
    let world = WorldSession::open_transition_for_views(root)?;
    plan(&world, base, schema, rule)
}

pub(in crate::world) fn pinned_snapshot(
    world: &WorldSession,
    base: Base,
    schema: &Schema,
) -> Result<WorldSnapshot, PreviewError> {
    schema.validate()?;
    pinned_snapshot_with_program(world, base, schema, schema.digest()?)
}

// The proof publication profile uses its admitted policy envelope as the
// program anchor. Both profiles still verify the exact same catalogue and pin.
pub(in crate::world) fn pinned_snapshot_with_program(
    world: &WorldSession,
    base: Base,
    schema: &Schema,
    expected_program: Digest,
) -> Result<WorldSnapshot, PreviewError> {
    if expected_program != world.manifest().program_digest {
        return Err(PreviewError::IncompleteCatalogue);
    }
    if world.manifest().digest() != base.manifest_digest {
        return Err(PreviewError::PinMismatch);
    }
    let snapshot = world.pin_revision(base.revision_seq)?;
    if snapshot.revision_digest() != base.revision_digest {
        return Err(PreviewError::PinMismatch);
    }
    if schema
        .relations
        .keys()
        .ne(world.manifest().relations.keys())
        || snapshot
            .revision
            .relation_roots
            .keys()
            .chain(snapshot.revision.relation_cardinalities.keys())
            .any(|name| !schema.relations.contains_key(name))
    {
        return Err(PreviewError::IncompleteCatalogue);
    }
    for (name, relation) in &schema.relations {
        let declaration = &world.manifest().relations[name];
        let value_fields = relation.value_fields();
        if declaration.key_fields.as_slice() != [relation.key_field.as_str()]
            || declaration.value_fields.len() != value_fields.len()
            || declaration.value_fields.iter().collect::<BTreeSet<_>>() != value_fields
            || !declaration.secondary_indexes.is_empty()
        {
            return Err(PreviewError::IncompleteCatalogue);
        }
    }
    Ok(snapshot)
}

pub(crate) struct StagedTransition {
    before: Rows,
    pub(crate) after: Rows,
    operations: Vec<WorldBatchOp>,
}

/// Shared structural stage. This reconstructs the candidate; it grants no
/// authorization, and callers decide which independent gate policy to check.
fn stage_snapshot(
    snapshot: &WorldSnapshot,
    schema: &Schema,
    rule: &Rule,
) -> Result<StagedTransition, PreviewError> {
    validate_rule(schema, rule)?;

    let rows = scan(snapshot, schema)?;
    schema
        .validate_rows(&rows)
        .map_err(PreviewError::InvalidSnapshot)?;
    stage_rows(rows, schema, rule)
}

/// Apply one rule to already validated rows (a snapshot, or an intermediate
/// result of an earlier step of the same unit).
pub(crate) fn stage_rows(
    mut rows: Rows,
    schema: &Schema,
    rule: &Rule,
) -> Result<StagedTransition, PreviewError> {
    validate_rule(schema, rule)?;
    for (id, fields) in &rule.left {
        if rows.get(id) != Some(fields) {
            return Err(PreviewError::MatchMismatch(id.clone()));
        }
    }

    let additions = rule
        .right
        .iter()
        .filter(|(id, _)| !rule.interface.contains_key(*id));
    for (id, _) in additions.clone() {
        if rows.contains_key(id) {
            return Err(PreviewError::KeyOccupied(id.clone()));
        }
    }

    // Removing L minus K constructs the complement when every surviving
    // arrow still resolves. L and the complement then intersect exactly in K.
    let before_rows = rows.clone();
    let mut operations = BTreeMap::new();
    for id in rule
        .left
        .keys()
        .filter(|id| !rule.interface.contains_key(*id))
    {
        rows.remove(id);
        operations.insert(
            id,
            WorldBatchOp::Remove {
                relation: id.relation.clone(),
                key: WorldKey::from_str(&id.key),
            },
        );
    }
    if let Err(violation) = schema.validate_rows(&rows) {
        return Err(PreviewError::Blocked(violation));
    }

    // Glue R to the complement along K. Fresh keys keep this union injective.
    for (id, fields) in additions {
        let tuple = record(id, fields, &schema.relations[&id.relation]).to_tuple();
        operations.insert(
            id,
            WorldBatchOp::Upsert {
                relation: id.relation.clone(),
                key: WorldKey::from_str(&id.key),
                tuple,
            },
        );
        rows.insert(id.clone(), fields.clone());
    }
    check_size(&rows)?;
    // The verifier rescans the child under the same charge; refuse here what it
    // would refuse there, so Ready (and apply) never outruns verify.
    check_scan_footprint(&rows, schema)?;
    if let Err(violation) = schema.validate_rows(&rows) {
        return Err(PreviewError::Blocked(violation));
    }

    Ok(StagedTransition {
        before: before_rows,
        after: rows,
        operations: operations.into_values().collect(),
    })
}

pub(in crate::world) fn require_ungated_legacy_schema(schema: &Schema) -> Result<(), PreviewError> {
    if !schema.gates.is_empty() {
        return Err(PreviewError::PolicyDenied {
            subject: RowId {
                relation: "<policy>".into(),
                key: String::new(),
            },
            change: "managed_policy_required",
        });
    }
    Ok(())
}

pub(in crate::world) fn require_unmanaged_legacy_world(
    world: &WorldSession,
) -> Result<(), PreviewError> {
    if world.paths.transition_proof_policy_file().exists() {
        return Err(PreviewError::PolicyDenied {
            subject: RowId {
                relation: "<policy>".into(),
                key: String::new(),
            },
            change: "managed_policy_required",
        });
    }
    Ok(())
}

fn plan(
    world: &WorldSession,
    base: Base,
    schema: &Schema,
    rule: &Rule,
) -> Result<Preview, PreviewError> {
    schema.validate()?;
    require_unmanaged_legacy_world(world)?;
    let snapshot = pinned_snapshot(world, base, schema)?;
    let staged = match stage_snapshot(&snapshot, schema, rule) {
        Ok(staged) => staged,
        Err(PreviewError::Blocked(violation)) => return Ok(Preview::Blocked(*violation)),
        Err(error) => return Err(error),
    };
    let gate_reports = match gate::check(schema, &staged.before, &staged.after) {
        Ok(reports) => reports,
        Err(PreviewError::Blocked(violation)) => return Ok(Preview::Blocked(*violation)),
        Err(error) => return Err(error),
    };
    Ok(Preview::Ready {
        base,
        result_digest: result_digest(&staged.after, schema),
        operations: staged.operations,
        gate_reports,
    })
}

fn validate_rule(schema: &Schema, rule: &Rule) -> Result<(), PreviewError> {
    for fragment in [&rule.left, &rule.interface, &rule.right] {
        check_size(fragment)?;
        schema
            .validate_rows(fragment)
            .map_err(PreviewError::InvalidFragment)?;
    }
    for (id, fields) in &rule.interface {
        if rule.left.get(id) != Some(fields) || rule.right.get(id) != Some(fields) {
            return Err(PreviewError::InvalidInterface(id.clone()));
        }
    }
    Ok(())
}

pub(in crate::world) fn result_digest(rows: &Rows, schema: &Schema) -> Digest {
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.world.transition.logical-result@1");
    writer.write_uint(rows.len() as u64);
    for (id, fields) in rows {
        let tuple = record(id, fields, &schema.relations[&id.relation]).to_tuple();
        writer.write_str(&id.relation);
        writer.write_str(&id.key);
        writer.write_bytes(tuple.as_bytes());
    }
    writer.digest(Domain::Value)
}

impl Relation {
    fn value_fields(&self) -> BTreeSet<&String> {
        self.attributes.keys().chain(self.arrows.keys()).collect()
    }
}

impl Base {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        publication::decode_document(bytes)
    }
}

impl Rule {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        publication::decode_document(bytes)
    }
}

impl Schema {
    pub fn from_json(bytes: &[u8]) -> Result<Self, PreviewError> {
        publication::decode_document(bytes)
    }

    /// Complete catalogue and path equations, including their diagnostic order.
    pub fn digest(&self) -> Result<Digest, PreviewError> {
        publication::document_digest("brix.world.transition.schema@1", self)
    }

    pub(in crate::world) fn validate(&self) -> Result<(), PreviewError> {
        if self.relations.len() > MAX_RELATIONS || self.equations.len() > MAX_EQUATIONS {
            return Err(PreviewError::BudgetExceeded);
        }
        if self.relations.is_empty() {
            return Err(PreviewError::InvalidSchema);
        }
        for (name, relation) in &self.relations {
            let fields = relation.value_fields();
            if fields.len() > MAX_FIELDS {
                return Err(PreviewError::BudgetExceeded);
            }
            if name.is_empty()
                || relation.key_field.is_empty()
                || fields.iter().any(|field| field.is_empty())
                || fields.contains(&relation.key_field)
                || fields.len() != relation.attributes.len() + relation.arrows.len()
                || relation
                    .arrows
                    .values()
                    .any(|target| !self.relations.contains_key(target))
            {
                return Err(PreviewError::InvalidSchema);
            }
        }

        // A relation can be resolved once all its target relations are resolved.
        let mut resolved = BTreeSet::new();
        while resolved.len() < self.relations.len() {
            let before = resolved.len();
            for (name, relation) in &self.relations {
                if relation
                    .arrows
                    .values()
                    .all(|target| resolved.contains(target))
                {
                    resolved.insert(name);
                }
            }
            if resolved.len() == before {
                return Err(PreviewError::InvalidSchema);
            }
        }

        for equation in &self.equations {
            if equation.left.len().max(equation.right.len()) > MAX_PATH {
                return Err(PreviewError::BudgetExceeded);
            }
            let left = self.path_target(&equation.source, &equation.left);
            let right = self.path_target(&equation.source, &equation.right);
            if left.is_none() || left != right {
                return Err(PreviewError::InvalidSchema);
            }
        }
        gate::validate(self)
    }

    fn path_target<'a>(&'a self, source: &'a str, path: &[String]) -> Option<&'a str> {
        let mut current = source;
        self.relations.get(current)?;
        for arrow in path {
            current = self.relations.get(current)?.arrows.get(arrow)?;
        }
        Some(current)
    }

    pub(in crate::world) fn validate_rows(&self, rows: &Rows) -> Result<(), Box<Violation>> {
        for (id, fields) in rows {
            let relation = self
                .relations
                .get(&id.relation)
                .ok_or_else(|| Box::new(Violation::RowShape(id.clone())))?;
            if fields.len() != relation.attributes.len() + relation.arrows.len()
                || relation
                    .attributes
                    .keys()
                    .chain(relation.arrows.keys())
                    .any(|field| !fields.contains_key(field))
            {
                return Err(Box::new(Violation::RowShape(id.clone())));
            }
            for (field, expected) in &relation.attributes {
                if !expected.accepts(&fields[field]) {
                    return Err(Box::new(Violation::AttributeType {
                        row: id.clone(),
                        field: field.clone(),
                        expected: *expected,
                    }));
                }
            }
            for (arrow, target_relation) in &relation.arrows {
                let target = RowId {
                    relation: target_relation.clone(),
                    key: fields[arrow].clone(),
                };
                if !rows.contains_key(&target) {
                    return Err(Box::new(Violation::Dangling {
                        source: id.clone(),
                        arrow: arrow.clone(),
                        target,
                    }));
                }
            }
        }
        for id in rows.keys() {
            for (equation, paths) in self.equations.iter().enumerate() {
                if paths.source == id.relation {
                    let left = self.follow(rows, id, &paths.left);
                    let right = self.follow(rows, id, &paths.right);
                    if left != right {
                        return Err(Box::new(Violation::Equation {
                            source: id.clone(),
                            equation,
                            left,
                            right,
                        }));
                    }
                }
            }
        }
        Ok(())
    }

    // Called after checking totality and validating every equation's path.
    fn follow(&self, rows: &Rows, start: &RowId, path: &[String]) -> RowId {
        let mut current = start.clone();
        for arrow in path {
            current = RowId {
                relation: self.relations[&current.relation].arrows[arrow].clone(),
                key: rows[&current][arrow].clone(),
            };
        }
        current
    }
}

pub(in crate::world) fn scan(
    snapshot: &WorldSnapshot,
    schema: &Schema,
) -> Result<Rows, PreviewError> {
    let mut rows = Rows::new();
    let mut bytes = 0usize;
    for (name, relation) in &schema.relations {
        let expected = snapshot
            .revision
            .relation_cardinalities
            .get(name)
            .copied()
            .unwrap_or(0);
        if expected > MAX_ROWS - rows.len() {
            return Err(PreviewError::BudgetExceeded);
        }
        let reported_root = snapshot.revision.relation_roots.get(name).copied();
        if snapshot.revision_seq() != 0
            && (reported_root.is_none()
                || !snapshot.revision.relation_cardinalities.contains_key(name))
        {
            return Err(PreviewError::IncompleteScan(name.clone()));
        }
        let mut reconstructed = TrieMap::<_, _>::new();
        let mut count = 0;
        let mut cursor = None;
        loop {
            let page = snapshot.query_page(name, cursor.as_deref(), 128)?;
            for (key, tuple) in page.entries {
                count += 1;
                if count > expected {
                    return Err(PreviewError::IncompleteScan(name.clone()));
                }
                bytes = bytes.saturating_add(scan_row_bytes(name, &key, &tuple));
                if bytes > MAX_BYTES {
                    return Err(PreviewError::BudgetExceeded);
                }
                let mut record = TupleRecord::from_tuple(&tuple)?;
                if record.to_tuple() != tuple {
                    return Err(PreviewError::IncompleteScan(name.clone()));
                }
                reconstructed = reconstructed.insert(key.clone(), tuple);
                let key_text = record
                    .fields
                    .remove(&relation.key_field)
                    .and_then(|value| String::from_utf8(value).ok())
                    .ok_or_else(|| PreviewError::IncompleteScan(name.clone()))?;
                let id = RowId {
                    relation: name.clone(),
                    key: key_text,
                };
                if WorldKey::from_str(&id.key) != key {
                    return Err(PreviewError::InvalidSnapshot(Box::new(
                        Violation::RowShape(id),
                    )));
                }
                let fields = record
                    .fields
                    .into_iter()
                    .map(|(field, value)| String::from_utf8(value).map(|text| (field, text)))
                    .collect::<Result<_, _>>()
                    .map_err(|_| {
                        PreviewError::InvalidSnapshot(Box::new(Violation::RowShape(id.clone())))
                    })?;
                if rows.insert(id, fields).is_some() {
                    return Err(PreviewError::IncompleteScan(name.clone()));
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        if count != expected
            || reported_root.is_some_and(|root| root != reconstructed.root_digest())
        {
            return Err(PreviewError::IncompleteScan(name.clone()));
        }
    }
    Ok(rows)
}

/// The scan's per-row charge: relation name, storage key and encoded tuple.
/// Shared by `scan` and `check_scan_footprint` so the two cannot drift.
fn scan_row_bytes(relation: &str, key: &WorldKey, tuple: &WorldTuple) -> usize {
    relation
        .len()
        .saturating_add(key.as_bytes().len())
        .saturating_add(tuple.as_bytes().len())
}

/// Charge a candidate row set exactly as `scan` would when re-reading it.
pub(in crate::world) fn check_scan_footprint(
    rows: &Rows,
    schema: &Schema,
) -> Result<(), PreviewError> {
    let mut bytes = 0usize;
    for (id, fields) in rows {
        let tuple = record(id, fields, &schema.relations[&id.relation]).to_tuple();
        bytes = bytes.saturating_add(scan_row_bytes(
            &id.relation,
            &WorldKey::from_str(&id.key),
            &tuple,
        ));
        if bytes > MAX_BYTES {
            return Err(PreviewError::BudgetExceeded);
        }
    }
    Ok(())
}

pub(in crate::world) fn check_gates(
    schema: &Schema,
    before: &Rows,
    after: &Rows,
) -> Result<Vec<GateReport>, PreviewError> {
    gate::check(schema, before, after)
}

pub(in crate::world) fn check_size(rows: &Rows) -> Result<(), PreviewError> {
    if rows.len() > MAX_ROWS {
        return Err(PreviewError::BudgetExceeded);
    }
    let mut bytes = 0usize;
    for (id, fields) in rows {
        if fields.len() > MAX_FIELDS {
            return Err(PreviewError::BudgetExceeded);
        }
        bytes = bytes
            .saturating_add(id.relation.len())
            .saturating_add(id.key.len());
        for (field, value) in fields {
            bytes = bytes
                .saturating_add(field.len())
                .saturating_add(value.len());
        }
        if bytes > MAX_BYTES {
            return Err(PreviewError::BudgetExceeded);
        }
    }
    Ok(())
}

fn record(id: &RowId, fields: &BTreeMap<String, String>, relation: &Relation) -> TupleRecord {
    let mut record = TupleRecord::new();
    record.set_str(&relation.key_field, &id.key);
    for (field, value) in fields {
        record.set_str(field, value);
    }
    record
}

mod rows_json {
    use super::{RowId, Rows};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row<T> {
        id: T,
        fields: BTreeMap<String, String>,
    }

    pub(super) fn serialize<S: Serializer>(rows: &Rows, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct BorrowedRow<'a> {
            id: &'a RowId,
            fields: &'a BTreeMap<String, String>,
        }
        let entries = rows.iter().map(|(id, fields)| BorrowedRow { id, fields });
        serializer.collect_seq(entries)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Rows, D::Error> {
        let mut rows = Rows::new();
        for row in Vec::<Row<RowId>>::deserialize(deserializer)? {
            if rows.insert(row.id, row.fields).is_some() {
                return Err(serde::de::Error::custom("duplicate transition row"));
            }
        }
        Ok(rows)
    }
}
