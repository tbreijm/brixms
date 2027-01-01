//! Conservative dependency recording for pinned world decisions.
//!
//! This first profile reopens a real world, authenticates the exact pin and
//! executable program, and independently evaluates the retained base snapshot.
//! It covers the whole persisted base inventory, a conservative superset of
//! the reachable graph; it does not claim F6 wire compatibility or transport.
use super::decision_codec::{decision_key, decision_tuple, SettledDecision};
use super::reference::{self, ReferenceWorkMeter};
use super::transition_contract::{self as tc, *};
use super::{WorldError, WorldKey, WorldSession, WorldTuple};
use serde::{Deserialize, Serialize};
use soc_core::store::TrieMap;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionDepRequest {
    pub pin: Pin,
    #[serde(with = "tc::digest_hex")]
    pub program: D,
    /// Expected persisted execution profile digest, as lowercase hex. Missing
    /// profiles are not supported by this extractor.
    pub exec_profile: String,
    pub decide: String,
    pub entity: String,
}
impl WireDoc for DecisionDepRequest {
    const FORMAT: &'static str = "brix.world.decision-dep-request@1";
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionReadMode {
    Positive,
    Negative,
    Aggregate,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionReadExtent {
    pub relation: String,
    pub mode: DecisionReadMode,
}
/// A storage key is represented by its complete bytes, not a decoded display key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionReadRow {
    pub relation: String,
    pub key_hex: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionDepOutcome {
    pub candidate: String,
    pub priority: u64,
    pub phase: u64,
    pub value: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionDeps {
    /// Independently recomputed identity of the complete request.
    pub subject: Ref,
    /// Semantic extractor identity (independent of incremental engine choice).
    pub extractor: Ref,
    pub request: DecisionDepRequest,
    pub scans: Vec<DecisionReadExtent>,
    pub rows: Vec<DecisionReadRow>,
    /// Exact decision-index key looked up, whether found or absent.
    pub decision_lookup: DecisionReadRow,
    pub outcome: Option<DecisionDepOutcome>,
}
impl WireDoc for DecisionDeps {
    const FORMAT: &'static str = "brix.world.decision-deps-whole-base@1";
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractorIdentity {
    profile: String,
}
impl WireDoc for ExtractorIdentity {
    const FORMAT: &'static str = "brix.world.decision-deps-extractor@1";
}
/// A verified footprint cannot be built or modified by a caller.
#[derive(Clone, Debug)]
pub struct VerifiedDecisionDeps {
    record: DecisionDeps,
}
impl VerifiedDecisionDeps {
    pub fn record(&self) -> &DecisionDeps {
        &self.record
    }
}
#[derive(Debug)]
pub enum DecisionDepError {
    Unsupported(String),
    Mismatch(String),
    World(WorldError),
}
impl From<WorldError> for DecisionDepError {
    fn from(e: WorldError) -> Self {
        Self::World(e)
    }
}
fn stop_at(limit: Limit, request: &DecisionDepRequest) -> Result<Stop, DecisionDepError> {
    let digest = doc_digest(request).map_err(|e| DecisionDepError::Unsupported(e.to_string()))?;
    Ok(Stop {
        limit,
        checkpoint: None,
        outstanding: vec![],
        contradicted: vec![],
        found: vec![],
        unsearched: vec![Cursor {
            phase: Phase::Scan,
            scope: WorkScope::Whole {
                input: Ref {
                    format: DecisionDepRequest::FORMAT.into(),
                    digest,
                },
            },
        }],
    })
}
fn convert_value(v: &reference::Value) -> super::decision_codec::Value {
    use super::decision_codec::Value as P;
    use reference::Value as R;
    match v {
        R::Null => P::Null,
        R::Bool(x) => P::Bool(*x),
        R::Int(x) => P::Int(*x),
        R::Str(x) => P::Str(x.clone()),
        R::F64(x) => P::F64(*x),
        R::Decimal(x) => P::Decimal(*x),
        R::Date(x) => P::Date(*x),
        R::List(xs) => P::List(xs.iter().map(convert_value).collect()),
        R::Record { nominal, fields } => P::Record {
            nominal: nominal.clone(),
            fields: fields
                .iter()
                .map(|(k, v)| (k.clone(), convert_value(v)))
                .collect(),
        },
        R::Variant {
            nominal,
            variant,
            args,
        } => P::Variant {
            nominal: nominal.clone(),
            variant: variant.clone(),
            args: args.iter().map(convert_value).collect(),
        },
    }
}
// Count the canonical document's exact compact JSON length without allocating
// it. Sorting object keys does not change the byte length.
fn bounded_record_bytes(
    record: &DecisionDeps,
    m: &Meter,
) -> Result<Option<Vec<u8>>, DecisionDepError> {
    struct Count {
        left: usize,
        exhausted: bool,
    }
    impl Write for Count {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.left.checked_sub(buf.len()) {
                Some(left) => {
                    self.left = left;
                    Ok(buf.len())
                }
                None => {
                    self.exhausted = true;
                    Err(io::Error::other("byte limit"))
                }
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[derive(Serialize)]
    struct Envelope<'a> {
        format: &'static str,
        body: &'a DecisionDeps,
    }
    let mut counter = Count {
        left: m
            .limits()
            .bytes
            .saturating_sub(m.used().bytes)
            .min(usize::MAX as u64) as usize,
        exhausted: false,
    };
    let result = serde_json::to_writer(
        &mut counter,
        &Envelope {
            format: DecisionDeps::FORMAT,
            body: record,
        },
    );
    if counter.exhausted {
        return Ok(None);
    }
    result.map_err(|e| DecisionDepError::Unsupported(format!("dependency encoding: {e}")))?;
    encode_doc(record)
        .map(Some)
        .map_err(|e| DecisionDepError::Unsupported(e.to_string()))
}
fn validate_request(request: &DecisionDepRequest) -> Result<(), DecisionDepError> {
    let n = request
        .decide
        .len()
        .saturating_add(request.entity.len())
        .saturating_add(request.exec_profile.len());
    if n > ReplayProfile::BETA1.document_bytes as usize {
        return Err(DecisionDepError::Unsupported(
            "decision dependency request exceeds profile size".into(),
        ));
    }
    Ok(())
}
fn derive(
    root: &Path,
    request: &DecisionDepRequest,
    m: &mut Meter,
    verifying: bool,
) -> Result<Run<DecisionDeps>, DecisionDepError> {
    validate_request(request)?;
    if let Err(l) = m.charge(Limit::Work, 1) {
        return Ok(Run::Unfinished(stop_at(l, request)?));
    }
    let world = WorldSession::open_for_views(root)?;
    if world.manifest().digest() != request.pin.manifest_digest {
        return Err(DecisionDepError::Mismatch("manifest pin".into()));
    }
    let snapshot = world.pin_revision(request.pin.revision_seq)?;
    if snapshot.revision_digest() != request.pin.revision_digest {
        return Err(DecisionDepError::Mismatch("revision pin".into()));
    }
    if snapshot.revision.program_digest != Some(request.program)
        || world.manifest().program_digest != request.program
    {
        return Err(DecisionDepError::Mismatch(
            "program identity or historical program unsupported".into(),
        ));
    }
    let profile = snapshot.revision.exec_profile_digest.ok_or_else(|| {
        DecisionDepError::Unsupported("missing execution profile identity".into())
    })?;
    if request.exec_profile != profile.to_hex() {
        return Err(DecisionDepError::Mismatch(
            "execution profile identity".into(),
        ));
    }
    let exec = world.exec_profile.as_ref().ok_or_else(|| {
        DecisionDepError::Unsupported("missing retained execution profile".into())
    })?;
    if !exec.is_supported() || exec.digest() != profile {
        return Err(DecisionDepError::Unsupported(
            "execution profile unavailable or unsupported".into(),
        ));
    }
    let linked = world.load_linked_program()?;
    let program = reference::from_program_with_collect_ordering(&linked, exec.collect_ordering()?)?;
    let decide = program
        .decides
        .iter()
        .find(|d| d.name == request.decide)
        .ok_or_else(|| DecisionDepError::Unsupported("unknown decision".into()))?;
    let entity = super::decision_codec::decode_entity_id(&request.entity, &decide.per_types)
        .map_err(|_| DecisionDepError::Unsupported("invalid typed entity key".into()))?;
    if super::decision_codec::encode_entity_id(&entity) != request.entity {
        return Err(DecisionDepError::Unsupported(
            "entity key is not canonical".into(),
        ));
    }
    let total = snapshot
        .revision
        .relation_cardinalities
        .values()
        .try_fold(0u64, |n, v| n.checked_add(*v as u64))
        .ok_or_else(|| DecisionDepError::Unsupported("row count overflow".into()))?;
    let _lease = match m.reserve(Limit::Rows, total) {
        Ok(v) => v,
        Err(l) => return Ok(Run::Unfinished(stop_at(l, request)?)),
    };
    let mut all: BTreeMap<String, BTreeMap<WorldKey, WorldTuple>> = BTreeMap::new();
    let mut scans = Vec::new();
    let mut rows = Vec::new();
    // Lower bound for retained row strings; stop before allocating a key's
    // hex representation when it cannot fit the remaining output allowance.
    let mut row_string_bytes = 0u64;
    for (relation, trie) in &snapshot.relations {
        for mode in [
            DecisionReadMode::Positive,
            DecisionReadMode::Negative,
            DecisionReadMode::Aggregate,
        ] {
            scans.push(DecisionReadExtent {
                relation: relation.clone(),
                mode,
            });
        }
        let mut values = BTreeMap::new();
        let expected_count = *snapshot
            .revision
            .relation_cardinalities
            .get(relation)
            .ok_or_else(|| DecisionDepError::Unsupported("missing relation cardinality".into()))?;
        if verifying {
            // Replay uses the snapshot's scoped public pager and token checks,
            // independently of the recorder's direct trie cursor below.
            let mut cursor: Option<String> = None;
            loop {
                if let Err(l) = m.charge(Limit::Work, 1) {
                    return Ok(Run::Unfinished(stop_at(l, request)?));
                }
                let left = m.limits().work.saturating_sub(m.used().work);
                if left == 0 {
                    return Ok(Run::Unfinished(stop_at(Limit::Work, request)?));
                }
                let page =
                    snapshot.query_page(relation, cursor.as_deref(), left.min(128) as usize)?;
                if let Err(l) = m.charge(Limit::Work, page.entries.len() as u64) {
                    return Ok(Run::Unfinished(stop_at(l, request)?));
                }
                if page.entries.len() > expected_count.saturating_sub(values.len()) {
                    return Err(DecisionDepError::Mismatch("relation cardinality".into()));
                }
                for (key, value) in page.entries {
                    row_string_bytes = row_string_bytes
                        .saturating_add(relation.len() as u64)
                        .saturating_add((key.as_bytes().len() as u64).saturating_mul(2));
                    if row_string_bytes > m.limits().bytes.saturating_sub(m.used().bytes) {
                        return Ok(Run::Unfinished(stop_at(Limit::Bytes, request)?));
                    }
                    rows.push(DecisionReadRow {
                        relation: relation.clone(),
                        key_hex: key.to_hex(),
                    });
                    values.insert(key, value);
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
        } else {
            let mut cursor = None;
            loop {
                if let Err(l) = m.charge(Limit::Work, 1) {
                    return Ok(Run::Unfinished(stop_at(l, request)?));
                }
                let left = m.limits().work.saturating_sub(m.used().work);
                if left == 0 {
                    return Ok(Run::Unfinished(stop_at(Limit::Work, request)?));
                }
                let (page, next) = trie
                    .iter_page_with_store(
                        cursor.as_ref().map(|(h, k)| (h, k)),
                        left.min(128) as usize,
                        &snapshot.node_store,
                    )
                    .map_err(WorldError::from)?;
                if let Err(l) = m.charge(Limit::Work, page.len() as u64) {
                    return Ok(Run::Unfinished(stop_at(l, request)?));
                }
                if page.len() > expected_count.saturating_sub(values.len()) {
                    return Err(DecisionDepError::Mismatch("relation cardinality".into()));
                }
                for (key, value) in page {
                    row_string_bytes = row_string_bytes
                        .saturating_add(relation.len() as u64)
                        .saturating_add((key.as_bytes().len() as u64).saturating_mul(2));
                    if row_string_bytes > m.limits().bytes.saturating_sub(m.used().bytes) {
                        return Ok(Run::Unfinished(stop_at(Limit::Bytes, request)?));
                    }
                    rows.push(DecisionReadRow {
                        relation: relation.clone(),
                        key_hex: key.to_hex(),
                    });
                    values.insert(key, value);
                }
                cursor = next;
                if cursor.is_none() {
                    break;
                }
            }
        }
        if values.len() != expected_count {
            return Err(DecisionDepError::Mismatch("relation cardinality".into()));
        }
        all.insert(relation.clone(), values);
    }
    rows.sort();
    scans.sort();
    let mut work = ReferenceWorkMeter::default();
    let remaining = m.limits().work.saturating_sub(m.used().work);
    let result =
        match reference::evaluate_with_budget(&program, &all, &mut work, Some(remaining), 0) {
            Ok(v) => v,
            Err(WorldError::BudgetExhausted) => {
                // The independent evaluator may stop in the middle of a unit;
                // consume the allowance so retries cannot reset the global budget.
                let _ = m.charge(Limit::Work, remaining);
                return Ok(Run::Unfinished(stop_at(Limit::Work, request)?));
            }
            Err(e) => return Err(DecisionDepError::World(e)),
        };
    if let Err(l) = m.charge(Limit::Work, work.total_work()) {
        return Ok(Run::Unfinished(stop_at(l, request)?));
    }
    let winner = result
        .settlements
        .get(&request.decide)
        .and_then(|v| v.get(&request.entity));
    let derived = winner.map(|w| SettledDecision {
        entity_id: w.entity_id.clone(),
        candidate_name: w.candidate_name.clone(),
        priority: w.priority,
        phase: w.phase,
        value: convert_value(&w.value),
        calendar_key: w.calendar_key,
        is_composite: false,
    });
    let root = snapshot
        .revision
        .decision_root
        .ok_or_else(|| DecisionDepError::Unsupported("pinned decision root missing".into()))?;
    let persisted = TrieMap::<WorldKey, WorldTuple>::from_root_digest(root, 1)
        .get_with_store(
            &decision_key(&request.decide, &request.entity),
            &snapshot.node_store,
        )
        .map_err(WorldError::from)?;
    if persisted != derived.as_ref().map(decision_tuple) {
        return Err(DecisionDepError::Mismatch(
            "independent decision replay disagrees with pinned settlement".into(),
        ));
    }
    let outcome = winner.map(|w| DecisionDepOutcome {
        candidate: w.candidate_name.clone(),
        priority: w.priority,
        phase: w.phase,
        value: convert_value(&w.value).to_bytes(),
    });
    let subject = Ref {
        format: DecisionDepRequest::FORMAT.into(),
        digest: doc_digest(request).map_err(|e| DecisionDepError::Unsupported(e.to_string()))?,
    };
    let extractor = Ref {
        format: ExtractorIdentity::FORMAT.into(),
        digest: doc_digest(&ExtractorIdentity {
            profile: "whole-base-reference@1".into(),
        })
        .map_err(|e| DecisionDepError::Unsupported(e.to_string()))?,
    };
    let decision_lookup = DecisionReadRow {
        relation: "@decision-index".into(),
        key_hex: decision_key(&request.decide, &request.entity).to_hex(),
    };
    let record = DecisionDeps {
        subject,
        extractor,
        request: request.clone(),
        scans,
        rows,
        decision_lookup,
        outcome,
    };
    let bytes = match bounded_record_bytes(&record, m)? {
        Some(v) => v,
        None => return Ok(Run::Unfinished(stop_at(Limit::Bytes, request)?)),
    };
    if let Err(l) = m.charge(Limit::Bytes, bytes.len() as u64) {
        return Ok(Run::Unfinished(stop_at(l, request)?));
    }
    Ok(Run::Finished(record))
}
/// The persisted base relations a decision can read, by statically closing
/// the lowered relation graph from the decide's source relation (lane P:
/// relation-level precision for impact).
///
/// `Ok(None)` means the closure cannot be made soundly (a name that is neither
/// a lowered relation nor a persisted base relation, or a relation with a
/// valid-time clause): callers must keep the whole-base footprint. The pin,
/// program and execution profile are authenticated exactly as `derive` does.
/// The reference evaluator computes a decision from its source relation and
/// the proposals' pure expressions only, so this closure is its complete read
/// set; a caller that classifies `Stable` from it should still compare the
/// destination recomputation (see `decision_impact`).
pub fn static_footprint(
    root: &Path,
    request: &DecisionDepRequest,
) -> Result<Option<std::collections::BTreeSet<String>>, DecisionDepError> {
    validate_request(request)?;
    let world = WorldSession::open_for_views(root)?;
    if world.manifest().digest() != request.pin.manifest_digest {
        return Err(DecisionDepError::Mismatch("manifest pin".into()));
    }
    let snapshot = world.pin_revision(request.pin.revision_seq)?;
    if snapshot.revision_digest() != request.pin.revision_digest {
        return Err(DecisionDepError::Mismatch("revision pin".into()));
    }
    if snapshot.revision.program_digest != Some(request.program)
        || world.manifest().program_digest != request.program
    {
        return Err(DecisionDepError::Mismatch(
            "program identity or historical program unsupported".into(),
        ));
    }
    let profile = snapshot.revision.exec_profile_digest.ok_or_else(|| {
        DecisionDepError::Unsupported("missing execution profile identity".into())
    })?;
    if request.exec_profile != profile.to_hex() {
        return Err(DecisionDepError::Mismatch(
            "execution profile identity".into(),
        ));
    }
    let exec = world.exec_profile.as_ref().ok_or_else(|| {
        DecisionDepError::Unsupported("missing retained execution profile".into())
    })?;
    if !exec.is_supported() || exec.digest() != profile {
        return Err(DecisionDepError::Unsupported(
            "execution profile unavailable or unsupported".into(),
        ));
    }
    let linked = world.load_linked_program()?;
    let program = reference::from_program_with_collect_ordering(&linked, exec.collect_ordering()?)?;
    let decide = program
        .decides
        .iter()
        .find(|d| d.name == request.decide)
        .ok_or_else(|| DecisionDepError::Unsupported("unknown decision".into()))?;
    let mut base = std::collections::BTreeSet::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![decide.source_relation.clone()];
    while let Some(name) = stack.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if program.dag.relation_valid_time.contains_key(&name) {
            return Ok(None);
        }
        // A persisted relation is a leaf even when the lowered graph lists it
        // (inputs carry an empty dependency list); anything else must be a
        // lowered relation whose dependencies we can follow.
        if snapshot.relations.contains_key(&name) {
            base.insert(name);
        } else if let Some(deps) = program.dag.relation_dependencies.get(&name) {
            stack.extend(deps.iter().cloned());
        } else {
            return Ok(None);
        }
    }
    Ok(Some(base))
}
/// Reopen and replay at the independently requested pin; no world writes.
pub fn record_decision_deps(
    root: &Path,
    expected: &DecisionDepRequest,
    m: &mut Meter,
) -> Result<Run<DecisionDeps>, DecisionDepError> {
    derive(root, expected, m, false)
}
/// Recompute the footprint and decision from the separately supplied request.
pub fn verify_decision_deps(
    root: &Path,
    expected: &DecisionDepRequest,
    proposed: &DecisionDeps,
    m: &mut Meter,
) -> Result<Run<VerifiedDecisionDeps>, DecisionDepError> {
    validate_request(expected)?;
    if &proposed.request != expected {
        return Err(DecisionDepError::Mismatch(
            "request differs from expected target".into(),
        ));
    }
    let proposed_bytes = match bounded_record_bytes(proposed, m)? {
        Some(bytes) => bytes,
        None => return Ok(Run::Unfinished(stop_at(Limit::Bytes, expected)?)),
    };
    if let Err(l) = m.charge(Limit::Bytes, proposed_bytes.len() as u64) {
        return Ok(Run::Unfinished(stop_at(l, expected)?));
    }
    match derive(root, expected, m, true)? {
        Run::Unfinished(s) => Ok(Run::Unfinished(s)),
        Run::Finished(actual) => {
            if &actual == proposed {
                Ok(Run::Finished(VerifiedDecisionDeps { record: actual }))
            } else {
                Err(DecisionDepError::Mismatch(
                    "footprint or decision differs from independently replayed snapshot".into(),
                ))
            }
        }
    }
}
