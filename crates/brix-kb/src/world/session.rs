//! Library session API for the persistent world runtime (ADR-0046 §3.2, P3).

use brix_canon::{CanonReader, CanonWriter, Digest, Domain};
use brix_lower::module_graph::{
    LinkedProgram, ModuleGraph, ModuleLoaderLimits, ProgramGraphManifest, QualifiedName,
};
use brix_lower::relation_dag::{lower_relations, OperatorNode};
use soc_core::store::{FileNodeStore, TrieMap};

use super::state_store::{StateStore, DEFAULT_NODE_CACHE_BYTES};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::batch::{WorldBatch, WorldBatchOp};
use super::chunk_policy::{
    ChunkInput, ChunkPolicy, HeuristicChunkPolicy, DEFAULT_APPLY_HYDRATED_BYTES,
    PENDING_INDEX_BYTES_PER_NODE,
};
use super::codec::{encode_secondary_key, extract_indexed_field, TupleRecord};
use super::cost_profile::CommitCostProfileV1;
use super::decision_codec::compute_decision_root;
use super::durable;
use super::error::{CrashPoint, WorldError};
use super::idempotency::{IdempotencyIndex, IdempotencySource};
use super::manifest::{
    require_legacy_manifest, RelationDecl, WorldManifest, TRANSITION_WORLD_SCHEMA, WORLD_PROFILE,
    WORLD_SCHEMA,
};
use super::network::{
    DecisionExplanation, NetworkLimits, SettledDecision, UpstreamSettlementLink, Value,
    WorldNetwork,
};
use super::network_state::{Loaded, NetworkStateHeader, ValidityKey};
use super::oracle::DiffEvent;
use super::paths::WorldPaths;
use super::revision::{SettlementStatus, WorldRevision, REVISION_SCHEMA_V3};
use super::scoped_query::{
    named_query_identity_v1, AuthorizedHostScope, ScopeError, ScopedCursorBindingsV1,
    ScopedQueryCursorV1, ScopedQueryPageRequestV1, ScopedQueryPageV1,
    MAX_SCOPED_QUERY_EVAL_MATCHES, MAX_SCOPED_QUERY_EVAL_WORK, MAX_SCOPED_QUERY_INPUT_BYTES,
    MAX_SCOPED_QUERY_INPUT_ROWS, MAX_SCOPED_QUERY_OUTPUT_ROWS, MAX_SCOPED_QUERY_PAGE_ROWS,
    SCOPED_QUERY_ORDERING_V2,
};
use super::settlement_checkpoint::{apply_delta, SettlementCheckpoint};
use super::stable_child_key::CollectOrdering;
use super::staging::StagingManager;
use super::state_cache::StateCache;
use super::types::{
    QueryCursor, QueryCursorKind, QueryCursorPosition, WorldCursor, WorldKey, WorldTuple,
};

#[path = "session/managed.rs"]
mod managed;
pub(super) use managed::transition_record_digest;
use managed::{
    check_managed_metadata_size, read_managed_json, read_revision_file, require_transition_record,
};

fn parse_digest(hex: &str, field: &str) -> Result<Digest, WorldError> {
    if hex.len() != 64 {
        return Err(WorldError::Json(format!("{field} must be 64 hex chars")));
    }
    let mut bytes = [0u8; 32];
    let chars: Vec<char> = hex.chars().collect();
    for i in (0..64).step_by(2) {
        let hi = chars[i]
            .to_digit(16)
            .ok_or_else(|| WorldError::Json(format!("invalid hex in {field}")))?;
        let lo = chars[i + 1]
            .to_digit(16)
            .ok_or_else(|| WorldError::Json(format!("invalid hex in {field}")))?;
        bytes[i / 2] = ((hi << 4) | lo) as u8;
    }
    Ok(Digest::from_bytes(bytes))
}

fn link_closure(
    root_module: &str,
    sources: &BTreeMap<String, String>,
) -> Result<
    (
        LinkedProgram,
        ProgramGraphManifest,
        BTreeMap<String, String>,
    ),
    WorldError,
> {
    let loader = |name: &str| sources.get(name).cloned();
    let graph = ModuleGraph::load(root_module, &loader, ModuleLoaderLimits::default())
        .map_err(|e| WorldError::NetworkError(format!("module load error: {e}")))?;
    let linked = graph
        .link()
        .map_err(|e| WorldError::NetworkError(format!("module link error: {e}")))?;
    let graph_manifest = graph.manifest(WORLD_PROFILE);
    let mut closure = BTreeMap::new();
    for name in graph_manifest.modules.keys() {
        let source = sources
            .get(name)
            .ok_or_else(|| WorldError::NetworkError(format!("missing loaded source '{name}'")))?;
        closure.insert(name.clone(), source.clone());
    }
    Ok((linked, graph_manifest, closure))
}

#[derive(Clone)]
struct CachedViewProgram {
    sources: Arc<BTreeMap<String, String>>,
    root: String,
    digest: Digest,
    ordering: CollectOrdering,
    network: WorldNetwork,
}

// Immutable empty templates are process-local. Persisted state and world paths are attached
// only after the caller verifies its own revision.
static VIEW_PROGRAM_CACHE: Mutex<Vec<CachedViewProgram>> = Mutex::new(Vec::new());
const MAX_CACHED_VIEW_PROGRAMS: usize = 8;

fn compile_view_program(
    root: &str,
    sources: Arc<BTreeMap<String, String>>,
    digest: Digest,
    ordering: CollectOrdering,
    expected: Option<SourceProgram<'_>>,
    current_rev: &WorldRevision,
) -> Result<(WorldNetwork, bool), WorldError> {
    if let Some(hit) = VIEW_PROGRAM_CACHE.lock().ok().and_then(|cache| {
        cache
            .iter()
            .find(|hit| {
                hit.root == root
                    && hit.digest == digest
                    && hit.ordering == ordering
                    && hit.sources.as_ref() == sources.as_ref()
            })
            .cloned()
    }) {
        check_expected_program(expected, current_rev, root, hit.sources.as_ref(), digest)?;
        return Ok((hit.network, true));
    }

    let (linked, manifest, closure) = link_closure(root, sources.as_ref())?;
    verify_bound_closure(&manifest, closure.len(), sources.len(), digest)?;
    check_expected_program(expected, current_rev, root, sources.as_ref(), digest)?;
    admit_linked_queries(&linked)?;
    let network = WorldNetwork::from_program_with_collect_ordering(&linked, ordering)?;
    if let Ok(mut cache) = VIEW_PROGRAM_CACHE.lock() {
        cache.retain(|entry| {
            !(entry.root == root && entry.digest == digest && entry.ordering == ordering)
        });
        if cache.len() >= MAX_CACHED_VIEW_PROGRAMS {
            cache.remove(0);
        }
        cache.push(CachedViewProgram {
            sources: sources.clone(),
            root: root.into(),
            digest,
            ordering,
            network: network.clone(),
        });
    }
    Ok((network, false))
}

fn verify_bound_closure(
    manifest: &ProgramGraphManifest,
    closure_len: usize,
    sources_len: usize,
    digest: Digest,
) -> Result<(), WorldError> {
    if closure_len != sources_len {
        return Err(WorldError::InvalidSchema(
            "program source map contains modules outside the transitive closure".into(),
        ));
    }
    if digest != manifest.transitive_manifest_digest {
        return Err(WorldError::InvalidSchema(
            "program closure digest does not match world manifest".into(),
        ));
    }
    Ok(())
}

fn check_expected_program(
    expected: Option<SourceProgram<'_>>,
    current_rev: &WorldRevision,
    root_module: &str,
    closure_sources: &BTreeMap<String, String>,
    digest: Digest,
) -> Result<(), WorldError> {
    if let Some(expected) = expected.filter(|_| current_rev.seq > 0) {
        // The persisted artifact has already been checked as an exact transitive closure.
        // As before, caller-provided unrelated entries are harmless; every persisted source
        // byte must, however, be present and identical in the caller's expected map.
        if expected.root_module != root_module
            || closure_sources
                .iter()
                .any(|(name, source)| expected.sources.get(name) != Some(source))
        {
            return Err(WorldError::InvalidSchema(
                "program differs from the program this world is bound to".into(),
            ));
        }
        if current_rev.program_digest != Some(digest) {
            return Err(WorldError::InvalidSchema(
                "stored program is not bound to the current revision".into(),
            ));
        }
    }
    Ok(())
}

fn admit_linked_queries(linked: &LinkedProgram) -> Result<(), WorldError> {
    brix_lower::relation_dag::admit_named_queries_v1(linked).map_err(|error| {
        WorldError::InvalidSchema(format!("named query admission failed: {error}"))
    })?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionAccess {
    Writer,
    Inspect,
    Views,
    Scoped,
    TransitionViews,
    TransitionWriter,
}

impl SessionAccess {
    fn is_transition(self) -> bool {
        matches!(self, Self::TransitionViews | Self::TransitionWriter)
    }

    fn reads_views(self) -> bool {
        matches!(self, Self::Views | Self::TransitionViews)
    }
}

struct ScopedProgram {
    program: LinkedProgram,
    manifest: ProgramGraphManifest,
}

struct SourceProgram<'a> {
    root_module: &'a str,
    sources: &'a BTreeMap<String, String>,
}

fn has_existing_world(root: &Path) -> bool {
    root.join("world.json").exists() || root.join("HEAD").exists()
}

/// Share of the world's `node_cache_bytes` budget given to each cache tier: the raw
/// encoded-node cache (cheap to hold, decoded on a hit) gets half, the operator-state decoded
/// cache a quarter and the base-relation decoded cache an eighth, so the sum approximates the
/// resident memory the knob is meant to bound.
fn raw_cache_share(budget: usize) -> usize {
    budget / 2
}
fn state_cache_share(budget: usize) -> usize {
    budget / 4
}
fn base_cache_share(budget: usize) -> usize {
    budget / 8
}

fn manifest_node_cache_budget(manifest: &WorldManifest) -> usize {
    manifest
        .node_cache_bytes
        .map_or(DEFAULT_NODE_CACHE_BYTES, |n| {
            usize::try_from(n).unwrap_or(usize::MAX)
        })
}

fn configure_node_store_caches(store: &FileNodeStore, budget: usize) {
    store.set_cache_budget_bytes(raw_cache_share(budget));
    store.set_decoded_cache_capacity(base_cache_share(budget));
}

/// `FileNodeStore::new` repairs a missing or damaged derived `.idx` by writing
/// it. A read-only session must fail closed before calling it in that case.
/// This mirrors the store's pack/index framing checks without modifying files.
fn preflight_read_only_store(root: &Path) -> Result<(), WorldError> {
    const PACK_MAGIC: &[u8; 8] = b"BRIXPK01";
    const PACK_END: &[u8; 8] = b"BRIXEND1";
    const IDX_MAGIC: &[u8; 8] = b"BRIXIDX1";
    const V2_PACK_MAGIC: &[u8; 8] = b"BRIXPK02";
    const V2_PACK_END: &[u8; 8] = b"BRIXEND2";
    const V2_IDX_MAGIC: &[u8; 8] = b"BRIXIDX2";
    const V1_RECORD: u64 = 80;
    const V2_PACK_RECORD: u64 = 76;
    const V2_IDX_RECORD: u64 = 36;
    const FOOTER: u64 = 56;
    const IDX_HEADER: u64 = 8 + 8 + 32 + 256 * 4;
    let objects = root.join("objects");
    if !objects.is_dir() {
        return Err(WorldError::InvalidSchema(
            "read-only open requires an existing objects directory".into(),
        ));
    }
    for entry in fs::read_dir(&objects)? {
        let pack = entry?.path();
        if pack.extension().and_then(|value| value.to_str()) != Some("pack") {
            continue;
        }
        let mut file = fs::File::open(&pack)?;
        let size = file.metadata()?.len();
        if size < 8 + V1_RECORD + FOOTER {
            return Err(WorldError::InvalidSchema("invalid pack size".into()));
        }
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        let (pack_end, idx_magic, pack_record, idx_record) = match &magic {
            value if value == PACK_MAGIC => (
                PACK_END.as_slice(),
                IDX_MAGIC.as_slice(),
                V1_RECORD,
                V1_RECORD,
            ),
            value if value == V2_PACK_MAGIC => (
                V2_PACK_END.as_slice(),
                V2_IDX_MAGIC.as_slice(),
                V2_PACK_RECORD,
                V2_IDX_RECORD,
            ),
            _ => return Err(WorldError::InvalidSchema("invalid pack version".into())),
        };
        if size < 8 + pack_record + FOOTER {
            return Err(WorldError::InvalidSchema("invalid pack size".into()));
        }
        file.seek(SeekFrom::Start(size - FOOTER))?;
        let mut footer = [0; FOOTER as usize];
        file.read_exact(&mut footer)?;
        let start = u64::from_be_bytes(footer[..8].try_into().expect("fixed footer"));
        let count = u64::from_be_bytes(footer[8..16].try_into().expect("fixed footer"));
        if &footer[48..] != pack_end
            || count == 0
            || start < 8
            || start
                .checked_add(count.checked_mul(pack_record).ok_or_else(|| {
                    WorldError::InvalidSchema("pack record count overflow".into())
                })?)
                .and_then(|value| value.checked_add(FOOTER))
                != Some(size)
        {
            return Err(WorldError::InvalidSchema("invalid pack footer".into()));
        }
        let idx = pack.with_extension("idx");
        let mut index = fs::File::open(idx)?;
        if index.metadata()?.len()
            != count
                .checked_mul(idx_record)
                .and_then(|value| value.checked_add(IDX_HEADER + 32))
                .ok_or_else(|| WorldError::InvalidSchema("index size overflow".into()))?
        {
            return Err(WorldError::InvalidSchema(
                "read-only open refuses to repair a damaged pack index".into(),
            ));
        }
        let mut header = vec![0; IDX_HEADER as usize];
        index.read_exact(&mut header)?;
        if &header[..8] != idx_magic
            || u64::from_be_bytes(header[8..16].try_into().expect("fixed index header")) != count
            || header[16..48] != footer[16..48]
        {
            return Err(WorldError::InvalidSchema(
                "read-only open refuses to repair a damaged pack index".into(),
            ));
        }
        let mut previous = 0u32;
        for slot in 0..256 {
            let at = 48 + slot * 4;
            let current =
                u32::from_be_bytes(header[at..at + 4].try_into().expect("fixed fanout entry"));
            if current < previous {
                return Err(WorldError::InvalidSchema(
                    "read-only open refuses to repair a damaged pack index".into(),
                ));
            }
            previous = current;
        }
        if u64::from(previous) != count {
            return Err(WorldError::InvalidSchema(
                "read-only open refuses to repair a damaged pack index".into(),
            ));
        }
    }
    Ok(())
}

/// A persisted base trie as `(root, len)` only. Callers guarantee the trie was persisted.
fn dehydrate_base(
    tries: BTreeMap<String, TrieMap<WorldKey, WorldTuple>>,
) -> BTreeMap<String, TrieMap<WorldKey, WorldTuple>> {
    tries
        .into_iter()
        .map(|(name, t)| {
            let d = TrieMap::from_root_digest(t.root_digest(), t.len());
            (name, d)
        })
        .collect()
}

/// What chunking did for one batch (operational; never reaches a digest).
struct ChunkRun {
    chunks: usize,
    persist_ms: f64,
    /// Objects written by the between-chunk persists.
    objects: usize,
    fallback: bool,
}

impl ChunkRun {
    fn single() -> Self {
        Self {
            chunks: 1,
            persist_ms: 0.0,
            objects: 0,
            fallback: false,
        }
    }
}

/// Errors that are about the environment (disk, store, lock), not about the batch's logic.
/// A chunked run that hits one fails the batch; any other error may be an artifact of the
/// chunk boundaries, so the batch is re-run unchunked and that result is authoritative.
fn is_environmental(e: &WorldError) -> bool {
    matches!(
        e,
        WorldError::Io(_)
            | WorldError::InjectedCrash(_)
            | WorldError::State(_)
            | WorldError::CorruptState(_)
            | WorldError::MissingState(_)
            | WorldError::MissingObject(_)
            | WorldError::CorruptedObject(_)
            | WorldError::WorldLocked(_)
            | WorldError::StateMismatch(_)
            | WorldError::ValidityMismatch(_)
    )
}

/// Apply `ops` to `sn` (a private clone of `net`) in the chunks `policy` plans, persisting and
/// dehydrating the staged network between chunks so the hydrated working set stays near the
/// budget. Output (roots, decision delta, revision) is identical for any chunking; with no
/// limit set, a batch the policy keeps whole runs exactly the unchunked path.
#[allow(clippy::too_many_arguments)]
fn apply_ops_chunked(
    mut sn: WorldNetwork,
    net: &WorldNetwork,
    ops: &[WorldBatchOp],
    limits: Option<&super::network::NetworkLimits>,
    lookup: &super::network::BaseLookup<'_>,
    policy: &dyn ChunkPolicy,
    budget: u64,
    crash: Option<CrashPoint>,
) -> Result<(WorldNetwork, super::network::NetworkDeltaReport, ChunkRun), WorldError> {
    let default_limits = super::network::NetworkLimits::default();
    let lim = limits.unwrap_or(&default_limits);
    let mut input = ChunkInput {
        ops_total: ops.len(),
        ops_done: 0,
        prev_chunk_ops: 0,
        prev_nodes_written: 0,
        pending_index_bytes: 0,
        budget_bytes: budget,
    };
    // Any execution bound is accounted per batch, so a bounded batch is never split (H3).
    let first = if *lim == default_limits {
        policy.chunk_plan(&input)
    } else {
        super::chunk_policy::ChunkDecision {
            ops: ops.len(),
            flush_pack: false,
        }
    };
    if first.ops >= ops.len() {
        let report = sn.apply_ops_staged_view(ops, lim, Some(lookup))?;
        return Ok((sn, report, ChunkRun::single()));
    }

    let mut run = ChunkRun::single();
    let chunked: Result<super::network::NetworkDeltaReport, WorldError> = (|| {
        let mut ctx = sn.begin_batch();
        let mut decision = first;
        loop {
            let remaining = ops.len() - input.ops_done;
            let n = decision.ops.clamp(1, remaining);
            sn.apply_chunk(
                &mut ctx,
                &ops[input.ops_done..input.ops_done + n],
                lim,
                Some(lookup),
            )?;
            input.ops_done += n;
            input.prev_chunk_ops = n;
            if input.ops_done >= ops.len() {
                break;
            }
            let started = Instant::now();
            let written = sn.persist_and_dehydrate_in_place()?;
            run.objects += written;
            run.persist_ms += ms_since(started);
            input.prev_nodes_written = written;
            if crash == Some(CrashPoint::AfterChunkPersistedBeforeNextChunk) {
                return Err(WorldError::InjectedCrash(
                    CrashPoint::AfterChunkPersistedBeforeNextChunk,
                ));
            }
            input.pending_index_bytes =
                sn.state_store().pending_stats().0 as u64 * PENDING_INDEX_BYTES_PER_NODE;
            decision = policy.chunk_plan(&input);
            if decision.flush_pack {
                let started = Instant::now();
                sn.state_store().flush_soon()?;
                run.persist_ms += ms_since(started);
                if crash == Some(CrashPoint::AfterIntermediatePackFlush) {
                    return Err(WorldError::InjectedCrash(
                        CrashPoint::AfterIntermediatePackFlush,
                    ));
                }
            }
        }
        run.chunks = ctx.chunks();
        sn.finish_batch_cascade(ctx, lim, Some(lookup))
    })();
    match chunked {
        Ok(report) => Ok((sn, report, run)),
        Err(e) if is_environmental(&e) => Err(e),
        Err(_) => {
            // The error may be an artifact of where the chunks fell (a transient state the
            // whole batch never reaches). The unchunked run is authoritative: it accepts
            // exactly what it accepted before chunking existed.
            let mut sn = net.clone();
            let report = sn.apply_ops_staged_view(ops, lim, Some(lookup))?;
            Ok((
                sn,
                report,
                ChunkRun {
                    fallback: true,
                    ..run
                },
            ))
        }
    }
}

fn validate_program_relations(
    manifest: &WorldManifest,
    network: &WorldNetwork,
) -> Result<(), WorldError> {
    let declared: std::collections::BTreeSet<_> = manifest.relations.keys().collect();
    let program: std::collections::BTreeSet<_> = network.base_relations.keys().collect();
    if declared != program {
        return Err(WorldError::InvalidSchema(format!(
            "world relations do not match executable program base relations (world: {:?}, program: {:?})",
            declared, program,
        )));
    }
    Ok(())
}

fn default_collect_ordering(program: &LinkedProgram) -> Result<CollectOrdering, WorldError> {
    use brix_lower::relation_dag::GroupProjection;
    let dag = lower_relations(program)?;
    let has_collect = dag.nodes.iter().any(|node| match node {
        OperatorNode::GroupedCount { projections, .. } => {
            projections.iter().any(|(_, projection)| {
                matches!(
                    projection,
                    GroupProjection::Collect { .. } | GroupProjection::CollectTake { .. }
                )
            })
        }
        _ => false,
    });
    Ok(if has_collect {
        CollectOrdering::TypedKeyV1
    } else {
        CollectOrdering::LegacyV1
    })
}

fn scope_world_error(error: ScopeError) -> WorldError {
    match error {
        ScopeError::InvalidCursor => {
            WorldError::InvalidCursor("malformed named-query cursor".into())
        }
        ScopeError::CursorBindingMismatch => {
            WorldError::InvalidCursor("named-query cursor binding mismatch".into())
        }
        other => WorldError::InvalidSchema(format!("named-query scope refused: {other:?}")),
    }
}

fn scoped_query_input_relations(
    program: &LinkedProgram,
    query: &brix_syntax::ast::QueryDecl,
) -> Result<BTreeSet<String>, WorldError> {
    fn resolve(owner: &str, name: &str) -> QualifiedName {
        if let Some((module, local)) = name.rsplit_once("::") {
            QualifiedName::new(module, local)
        } else {
            QualifiedName::new(owner, name)
        }
    }
    fn visit(
        program: &LinkedProgram,
        relation: &str,
        owner: &str,
        inputs: &mut BTreeSet<String>,
        seen: &mut BTreeSet<QualifiedName>,
    ) -> Result<(), WorldError> {
        let qname = resolve(owner, relation);
        if !seen.insert(qname.clone()) {
            return Ok(());
        }
        if program.decides.contains_key(&qname) {
            return Err(WorldError::InvalidSchema(format!(
                "named queries cannot depend on decision relation '{qname}' in the initial scope profile"
            )));
        }
        if program.rel_inputs.contains_key(&qname) {
            inputs.insert(qname.to_string());
            return Ok(());
        }
        if let Some(derived) = program.rel_derived.get(&qname) {
            for binding in &derived.query.from {
                visit(program, &binding.relation, &qname.module, inputs, seen)?;
            }
            if let Some(anti) = &derived.query.exists {
                visit(program, &anti.binding.relation, &qname.module, inputs, seen)?;
            }
            if let Some(optional) = &derived.query.optional {
                visit(
                    program,
                    &optional.binding.relation,
                    &qname.module,
                    inputs,
                    seen,
                )?;
            }
            return Ok(());
        }
        Err(WorldError::InvalidSchema(format!(
            "named query depends on unknown relation '{qname}'"
        )))
    }
    let mut inputs = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for binding in &query.query.from {
        visit(
            program,
            &binding.relation,
            &program.root_module,
            &mut inputs,
            &mut seen,
        )?;
    }
    if let Some(anti) = &query.query.exists {
        visit(
            program,
            &anti.binding.relation,
            &program.root_module,
            &mut inputs,
            &mut seen,
        )?;
    }
    if let Some(optional) = &query.query.optional {
        visit(
            program,
            &optional.binding.relation,
            &program.root_module,
            &mut inputs,
            &mut seen,
        )?;
    }
    Ok(inputs)
}

pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), WorldError> {
    let temp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temp)?;
    use std::io::Write;
    file.write_all(bytes)?;
    drop(file);
    durable::full(&temp)?;
    fs::rename(&temp, path)?;
    if let Some(parent) = path.parent() {
        durable::full(parent)?;
    }
    Ok(())
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Where the time of one commit went: wall milliseconds per phase of `apply_batch`, in order,
/// plus the state store's physical IO over the whole commit. Observation only (never part of
/// a receipt, a revision or a digest); recorded for every commit in
/// [`WorldSession::last_commit_profile`].
#[derive(Clone, PartialEq, Debug, Default)]
pub struct CommitProfile {
    /// `(phase, milliseconds)`: `clone_network`, `apply_ops` (operator network deltas and
    /// settlement), `decision_encode`, `stage_base` (base tries and secondary indexes),
    /// `persist_base`, `persist_state`, `state_header`, `flush`, `publish` (revision, receipt
    /// and HEAD, each fsynced), `dehydrate`.
    pub phases: Vec<(&'static str, f64)>,
    pub total_ms: f64,
    /// Node reads that reached the store (decoded-node-cache misses) during the commit.
    pub state_node_reads: u64,
    /// Body bytes read from packs during the commit.
    pub state_bytes_read: u64,
    /// Bytes appended to the pack (framing and index included) during the commit.
    pub state_bytes_written: u64,
    /// Chunks the batch's operator network was applied in (1: not chunked, CPD off or the
    /// batch under the budget).
    pub chunks: usize,
    /// Milliseconds spent persisting and dehydrating between chunks (inside `apply_ops`).
    pub chunk_persist_ms: f64,
    /// Chunking hit a non-environmental error and the batch was re-run unchunked.
    pub chunk_fallback: bool,
    /// Operator work units charged by the incremental network for this commit.
    pub operator_work: u64,
    /// Successful incremental join matches produced by this commit.
    pub matches: u64,
    /// Actual predicate/projection expressions evaluated by the incremental network.
    pub expressions_evaluated: u64,
    /// Bounded operator and maintained-relation attribution for this commit.
    /// This is observation only and never enters revision receipts or digests.
    pub cost_profile: Option<CommitCostProfileV1>,
}

/// Outcome receipt returned upon applying a batch.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RevisionReceipt {
    pub revision_seq: u64,
    pub revision_digest: Digest,
    pub idempotency_key: String,
    pub is_idempotent_replay: bool,
    pub changed_keys_count: usize,
    pub objects_written: usize,
}

/// A paged query slice of records from a relation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct QueryPage {
    pub relation: String,
    pub entries: Vec<(WorldKey, WorldTuple)>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Opaque continuation for one secondary-index query at one immutable revision.
///
/// Tokens are transport encodings, not authorization credentials. A token cannot be
/// reused for a different revision, relation, index, or encoded indexed value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SecondaryIndexCursor {
    revision: Digest,
    relation: String,
    index_field: String,
    indexed_value: WorldKey,
    position: WorldCursor,
}

impl SecondaryIndexCursor {
    pub fn to_token(&self) -> String {
        let mut writer = CanonWriter::new();
        writer.write_str("brix.secondary-cursor@1");
        writer.write_bytes(self.revision.as_bytes());
        writer.write_str(&self.relation);
        writer.write_str(&self.index_field);
        writer.write_bytes(self.indexed_value.as_bytes());
        writer.write_bytes(&self.position.hash);
        writer.write_bytes(self.position.key.as_bytes());
        WorldKey::new(writer.finish()).to_hex()
    }

    pub fn from_token(token: &str) -> Result<Self, WorldError> {
        let bytes = WorldKey::from_hex(token)?;
        let mut reader = CanonReader::new(bytes.as_bytes());
        let invalid = || WorldError::InvalidCursor("malformed secondary-index cursor".into());
        if reader.read_bytes().map_err(|_| invalid())? != b"brix.secondary-cursor@1" {
            return Err(invalid());
        }
        let revision: [u8; 32] = reader
            .read_bytes()
            .map_err(|_| invalid())?
            .try_into()
            .map_err(|_| invalid())?;
        let relation = std::str::from_utf8(reader.read_bytes().map_err(|_| invalid())?)
            .map_err(|_| invalid())?
            .to_owned();
        let index_field = std::str::from_utf8(reader.read_bytes().map_err(|_| invalid())?)
            .map_err(|_| invalid())?
            .to_owned();
        let indexed_value = WorldKey::new(reader.read_bytes().map_err(|_| invalid())?.to_vec());
        let hash: [u8; 32] = reader
            .read_bytes()
            .map_err(|_| invalid())?
            .try_into()
            .map_err(|_| invalid())?;
        let key = WorldKey::new(reader.read_bytes().map_err(|_| invalid())?.to_vec());
        if !reader.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            revision: Digest::from_bytes(revision),
            relation,
            index_field,
            indexed_value,
            position: WorldCursor::new(hash, key),
        })
    }
}

/// Bounded primary-key memberships returned by an equality secondary index.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SecondaryIndexPage {
    pub keys: Vec<WorldKey>,
    pub next_cursor: Option<SecondaryIndexCursor>,
}

fn secondary_index_page(
    indexes: &BTreeMap<String, TrieMap<WorldKey, WorldTuple>>,
    store: &FileNodeStore,
    revision: Digest,
    query: (&str, &str, &WorldKey),
    cursor: Option<&SecondaryIndexCursor>,
    limit: usize,
) -> Result<SecondaryIndexPage, WorldError> {
    let (relation, index_field, indexed_value) = query;
    if limit == 0 {
        return Err(WorldError::InvalidSchema(
            "secondary-index page limit must be positive".into(),
        ));
    }
    if let Some(cursor) = cursor {
        if cursor.revision != revision
            || cursor.relation != relation
            || cursor.index_field != index_field
            || cursor.indexed_value != *indexed_value
        {
            return Err(WorldError::InvalidCursor(
                "secondary-index cursor query scope mismatch".into(),
            ));
        }
    }
    let sec_name = format!("{relation}:{index_field}");
    let index = indexes
        .get(&sec_name)
        .ok_or_else(|| WorldError::UnknownSecondaryIndex(sec_name.clone()))?;
    let Some(membership) = index.get_with_store(indexed_value, store)? else {
        return Ok(SecondaryIndexPage {
            keys: Vec::new(),
            next_cursor: None,
        });
    };
    let digest: [u8; 32] = membership
        .as_bytes()
        .try_into()
        .map_err(|_| WorldError::CorruptedObject(index.root_digest()))?;
    let members = TrieMap::<WorldKey, WorldTuple>::from_root_digest(Digest::from_bytes(digest), 0);
    let (entries, next) = members.iter_page_with_store(
        cursor.map(|c| (&c.position.hash, &c.position.key)),
        limit,
        store,
    )?;
    Ok(SecondaryIndexPage {
        keys: entries.into_iter().map(|(key, _)| key).collect(),
        next_cursor: next.map(|(hash, key)| SecondaryIndexCursor {
            revision,
            relation: relation.to_owned(),
            index_field: index_field.to_owned(),
            indexed_value: indexed_value.clone(),
            position: WorldCursor::new(hash, key),
        }),
    })
}

/// A paged diff slice of modifications between two revisions.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiffPage {
    pub relation: String,
    pub from_revision: u64,
    pub to_revision: u64,
    pub events: Vec<DiffEvent>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Cache entry for committed batch idempotency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedBatchInfo {
    pub seq: u64,
    pub revision_digest: Digest,
    pub batch_digest: Option<Digest>,
}

/// How long a commit waits for the writer lock before reporting `WorldLocked` (readers hold
/// it only for sub-millisecond publish steps; see [`WorldLockGuard::acquire_wait`]). A process
/// that another thread is just starting also holds a copy of the lock for a moment.
pub(crate) const COMMIT_LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// RAII guard representing exclusive writer ownership over a world directory.
pub struct WorldLockGuard {
    _file: fs::File,
}

impl WorldLockGuard {
    pub fn acquire(root: &Path) -> Result<Self, WorldError> {
        let lock_path = root.join(".lock");
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
        {
            Ok(file) => match file.try_lock() {
                Ok(()) => Ok(Self { _file: file }),
                Err(fs::TryLockError::WouldBlock) => Err(WorldError::WorldLocked(format!(
                    "world '{}' is locked by another writer",
                    root.display()
                ))),
                Err(fs::TryLockError::Error(e)) => Err(WorldError::Io(e)),
            },
            Err(e) => Err(WorldError::Io(e)),
        }
    }
}

impl WorldLockGuard {
    /// [`Self::acquire`], retrying for up to `wait` while another handle holds the lock. For
    /// commits: a reader's opportunistic cache write holds the lock only for a few
    /// milliseconds (it does its heavy work outside it), so a short wait turns a spurious
    /// `WorldLocked` into success, while a genuine second writer still fails after `wait`.
    pub fn acquire_wait(root: &Path, wait: std::time::Duration) -> Result<Self, WorldError> {
        let deadline = Instant::now() + wait;
        loop {
            match Self::acquire(root) {
                Err(WorldError::WorldLocked(m)) => {
                    if Instant::now() >= deadline {
                        return Err(WorldError::WorldLocked(m));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => return other,
            }
        }
    }
}

// The OS releases the lock when the handle closes, including process termination.
// Do not unlink the lock file: a replacement inode would allow a second writer.

/// Tracks reader and checkpoint pins to protect revisions from compaction.
#[derive(Clone, Debug, Default)]
pub struct PinRegistry {
    next_pin_id: u64,
    reader_pins: BTreeMap<u64, (u64, std::time::Instant)>,
    checkpoint_pins: std::collections::BTreeSet<u64>,
}

impl PinRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pin_reader(&mut self, seq: u64) -> u64 {
        self.next_pin_id += 1;
        let id = self.next_pin_id;
        self.reader_pins
            .insert(id, (seq, std::time::Instant::now()));
        id
    }

    pub fn unpin_reader(&mut self, pin_id: u64) -> bool {
        self.reader_pins.remove(&pin_id).is_some()
    }

    pub fn pin_checkpoint(&mut self, seq: u64) {
        self.checkpoint_pins.insert(seq);
    }

    pub fn unpin_checkpoint(&mut self, seq: u64) -> bool {
        self.checkpoint_pins.remove(&seq)
    }

    pub fn checkpoint_pins(&self) -> &std::collections::BTreeSet<u64> {
        &self.checkpoint_pins
    }

    pub fn is_pinned(&self, seq: u64) -> bool {
        if self.checkpoint_pins.contains(&seq) {
            return true;
        }
        self.reader_pins.values().any(|&(s, _)| s == seq)
    }

    pub fn pinned_revisions(&self) -> std::collections::BTreeSet<u64> {
        let mut set = self.checkpoint_pins.clone();
        for &(seq, _) in self.reader_pins.values() {
            set.insert(seq);
        }
        set
    }

    pub fn cleanup_expired(&mut self, max_age: std::time::Duration) {
        let now = std::time::Instant::now();
        self.reader_pins
            .retain(|_, &mut (_, created)| now.duration_since(created) <= max_age);
    }
}

/// The first line of HEAD, and the revision it names.
pub(crate) fn read_head_line(paths: &WorldPaths) -> Result<(u64, String), WorldError> {
    if !paths.head().exists() {
        return Err(WorldError::CorruptedHead("HEAD file missing".to_string()));
    }
    let head = fs::read_to_string(paths.head())?;
    let line = head.lines().next().unwrap_or("").trim();
    let seq = line
        .split_whitespace()
        .next()
        .ok_or_else(|| WorldError::CorruptedHead("empty HEAD".to_string()))?
        .parse()
        .map_err(|_| WorldError::CorruptedHead("invalid integer in HEAD".to_string()))?;
    Ok((seq, line.to_string()))
}

/// Whether the first line of HEAD names `revision`. Only a genesis may lack the digest.
pub(crate) fn check_head(
    line: &str,
    revision: &WorldRevision,
    managed: bool,
) -> Result<(), WorldError> {
    let fields: Vec<_> = line.split_whitespace().collect();
    let named = match fields[..] {
        [seq] => seq.parse() == Ok(revision.seq) && revision.seq == 0 && !managed,
        [seq, digest] => {
            seq.parse() == Ok(revision.seq) && digest == revision.revision_digest.to_hex()
        }
        _ => false,
    };
    if !named {
        return Err(WorldError::CorruptedHead(
            "HEAD revision digest mismatch".into(),
        ));
    }
    Ok(())
}

/// Outcome of a history compaction run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionReport {
    pub revisions_reclaimed: usize,
    pub revisions_retained: usize,
    pub bytes_reclaimed: u64,
    pub pinned_revisions: std::collections::BTreeSet<u64>,
}

/// An immutable read snapshot pinned to a specific revision.
#[derive(Clone, Debug)]
pub struct WorldSnapshot {
    pub world_id: String,
    pub revision: WorldRevision,
    pub relations: BTreeMap<String, TrieMap<WorldKey, WorldTuple>>,
    pub secondary_indexes: BTreeMap<String, TrieMap<WorldKey, WorldTuple>>,
    pub node_store: FileNodeStore,
}

impl WorldSnapshot {
    pub fn revision_seq(&self) -> u64 {
        self.revision.seq
    }

    pub fn revision_digest(&self) -> Digest {
        self.revision.revision_digest
    }

    pub fn get(&self, relation: &str, key: &WorldKey) -> Result<Option<WorldTuple>, WorldError> {
        let trie = self
            .relations
            .get(relation)
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_string()))?;
        let val = trie.get_with_store(key, &self.node_store)?;
        Ok(val)
    }

    /// Collect every matching primary key. For bounded memory, use the paged API.
    /// `indexed_value` must be produced by [`encode_secondary_key`].
    pub fn query_secondary_index(
        &self,
        relation: &str,
        index_field: &str,
        indexed_value: &WorldKey,
    ) -> Result<Vec<WorldKey>, WorldError> {
        let mut keys = Vec::new();
        let mut cursor = None;
        loop {
            let page = self.query_secondary_index_page(
                relation,
                index_field,
                indexed_value,
                cursor.as_ref(),
                1024,
            )?;
            keys.extend(page.keys);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(keys);
            }
        }
    }

    /// Read a bounded page using an explicitly encoded secondary key.
    /// Continuations stay valid on this pinned revision after the writer advances.
    pub fn query_secondary_index_page(
        &self,
        relation: &str,
        index_field: &str,
        indexed_value: &WorldKey,
        cursor: Option<&SecondaryIndexCursor>,
        limit: usize,
    ) -> Result<SecondaryIndexPage, WorldError> {
        secondary_index_page(
            &self.secondary_indexes,
            &self.node_store,
            self.revision.revision_digest,
            (relation, index_field, indexed_value),
            cursor,
            limit,
        )
    }

    pub fn query_page(
        &self,
        relation: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<QueryPage, WorldError> {
        let trie = self
            .relations
            .get(relation)
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_string()))?;

        let parsed_cursor = match cursor {
            Some(token) => {
                let qc = QueryCursor::from_token(token)?;
                if qc.kind == QueryCursorKind::Legacy {
                    return Err(WorldError::InvalidCursor(
                        "legacy cursor not accepted for revision-pinned query".into(),
                    ));
                }
                if qc.world_id != self.world_id
                    || qc.revision != self.revision.revision_digest
                    || qc.relation != relation
                    || qc.ordering != "canonical"
                {
                    return Err(WorldError::InvalidCursor(
                        "query cursor scope mismatch".into(),
                    ));
                }
                match qc.position {
                    QueryCursorPosition::Hamt { hash, key } => Some((hash, key)),
                    QueryCursorPosition::Offset(_) => {
                        return Err(WorldError::InvalidCursor(
                            "query cursor ordering mismatch (offset cursor on hamt relation)"
                                .into(),
                        ));
                    }
                }
            }
            None => None,
        };

        let (entries, next_pos) = trie.iter_page_with_store(
            parsed_cursor.as_ref().map(|(h, k)| (h, k)),
            limit,
            &self.node_store,
        )?;

        let next_cursor = next_pos.map(|(hash, key)| {
            QueryCursor::new_hamt(
                &self.world_id,
                self.revision.revision_digest,
                relation,
                hash,
                key,
            )
            .to_token()
        });
        let has_more = next_cursor.is_some();

        Ok(QueryPage {
            relation: relation.to_string(),
            entries,
            next_cursor,
            has_more,
        })
    }
}

/// Schema tag for [`ExecProfileV1`] (ADR-0046 P6 §1.1).
pub const EXEC_PROFILE_SCHEMA: &str = "brix.world.exec@1";

/// Module-loader resource limits as recorded in [`ExecProfileV1`] — the same
/// four bounds as `brix_lower::module_graph::ModuleLoaderLimits`, named per
/// the P6 audit contract (`depth`/`modules`/`module_bytes`/`total_bytes`)
/// rather than that type's internal field names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExecModuleLoaderLimits {
    pub depth: usize,
    pub modules: usize,
    pub module_bytes: usize,
    pub total_bytes: usize,
}

/// Recorded, **non-authoritative** execution profile (`brix.world.exec@1`,
/// ADR-0046 P6 §1.1, decided 2026-10-04): written into `program.json` at
/// `world init` as an additive field (older files simply lack it — see
/// [`WorldSession::open`]). A verifier *compares* this to its own profile and
/// refuses on mismatch; it never adopts limits from an untrusted artifact
/// (ADR-0046 §3.8, "host operational limits must never be relaxed by an
/// untrusted artifact").
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExecProfileV1 {
    /// Which evaluator produced the world this profile is recorded in —
    /// `"brix-world-net@1"` for the maintained incremental `WorldNetwork`, or
    /// `"brix-world-ref@1"` for the independent reference evaluator.
    pub evaluator: String,
    pub crate_version: String,
    pub module_loader_limits: ExecModuleLoaderLimits,
    pub numeric_semantics: String,
    pub settlement: String,
}

impl ExecProfileV1 {
    /// This crate's current profile for worlds driven by [`WorldNetwork`].
    pub fn current_for_network() -> Self {
        let limits = ModuleLoaderLimits::default();
        Self {
            evaluator: "brix-world-net@1".to_string(),
            crate_version: env!("CARGO_PKG_VERSION").to_string(),
            module_loader_limits: ExecModuleLoaderLimits {
                depth: limits.max_import_depth,
                modules: limits.max_import_modules,
                module_bytes: limits.max_module_source_bytes,
                total_bytes: limits.max_total_source_bytes,
            },
            numeric_semantics: "ADR-0045".to_string(),
            settlement: "least-key(phase,priority,tiebreak)".to_string(),
        }
    }

    /// Explicit collection semantics; the V1 profile remains reproducible.
    pub fn for_collect_ordering(ordering: CollectOrdering) -> Self {
        let mut profile = Self::current_for_network();
        if ordering == CollectOrdering::TypedKeyV1 {
            profile.evaluator = "brix-world-net@2".into();
        }
        profile
    }

    pub fn collect_ordering(&self) -> Result<CollectOrdering, WorldError> {
        match self.evaluator.as_str() {
            "brix-world-net@1" => Ok(CollectOrdering::LegacyV1),
            "brix-world-net@2" => Ok(CollectOrdering::TypedKeyV1),
            _ => Err(WorldError::InvalidSchema(
                "unsupported collection execution profile".into(),
            )),
        }
    }

    /// Whether this execution profile is supported by the current runtime evaluator.
    pub fn is_supported(&self) -> bool {
        let current = Self::current_for_network();
        matches!(
            self.evaluator.as_str(),
            "brix-world-net@1" | "brix-world-net@2"
        ) && self.numeric_semantics == current.numeric_semantics
            && self.settlement == current.settlement
            && self.module_loader_limits == current.module_loader_limits
            && Self::is_supported_version(&self.crate_version)
    }

    pub fn is_supported_version(version: &str) -> bool {
        matches!(
            version,
            "0.1.0-alpha.5"
                | "0.1.0-alpha.6"
                | "0.1.0-alpha.7"
                | "0.1.0-alpha.8"
                | "0.1.0-alpha.9"
                | "0.1.0-alpha.10"
                | "0.1.0-alpha.11"
                | "0.1.0-alpha.12"
        ) || version == env!("CARGO_PKG_VERSION")
    }

    /// Canonical profile identity, including the candidate-value admissibility rule.
    pub fn digest(&self) -> Digest {
        let mut w = CanonWriter::new();
        w.write_tag(EXEC_PROFILE_SCHEMA);
        w.write_str(&self.evaluator);
        w.write_str(&self.crate_version);
        for n in [
            self.module_loader_limits.depth,
            self.module_loader_limits.modules,
            self.module_loader_limits.module_bytes,
            self.module_loader_limits.total_bytes,
        ] {
            w.write_uint(n as u64);
        }
        w.write_str(&self.numeric_semantics);
        w.write_str(&self.settlement);
        w.write_str("same-proposal-entity-supports-must-agree@1");
        w.digest(Domain::Value)
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "profile": EXEC_PROFILE_SCHEMA,
            "evaluator": self.evaluator,
            "crate_version": self.crate_version,
            "module_loader_limits": {
                "depth": self.module_loader_limits.depth,
                "modules": self.module_loader_limits.modules,
                "module_bytes": self.module_loader_limits.module_bytes,
                "total_bytes": self.module_loader_limits.total_bytes,
            },
            "numeric_semantics": self.numeric_semantics,
            "settlement": self.settlement,
        })
    }

    pub fn from_json(v: &serde_json::Value) -> Result<Self, WorldError> {
        let profile = v
            .get("profile")
            .and_then(|x| x.as_str())
            .ok_or_else(|| WorldError::Json("exec_profile missing 'profile'".into()))?;
        if profile != EXEC_PROFILE_SCHEMA {
            return Err(WorldError::InvalidSchema(format!(
                "expected exec profile {EXEC_PROFILE_SCHEMA}, got {profile}"
            )));
        }
        let evaluator = v
            .get("evaluator")
            .and_then(|x| x.as_str())
            .ok_or_else(|| WorldError::Json("exec_profile missing 'evaluator'".into()))?
            .to_string();
        let crate_version = v
            .get("crate_version")
            .and_then(|x| x.as_str())
            .ok_or_else(|| WorldError::Json("exec_profile missing 'crate_version'".into()))?
            .to_string();
        let limits_val = v.get("module_loader_limits").ok_or_else(|| {
            WorldError::Json("exec_profile missing 'module_loader_limits'".into())
        })?;
        let get_usize = |field: &str| -> Result<usize, WorldError> {
            limits_val
                .get(field)
                .and_then(|x| x.as_u64())
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| {
                    WorldError::Json(format!(
                        "exec_profile.module_loader_limits missing '{field}'"
                    ))
                })
        };
        let module_loader_limits = ExecModuleLoaderLimits {
            depth: get_usize("depth")?,
            modules: get_usize("modules")?,
            module_bytes: get_usize("module_bytes")?,
            total_bytes: get_usize("total_bytes")?,
        };
        let numeric_semantics = v
            .get("numeric_semantics")
            .and_then(|x| x.as_str())
            .ok_or_else(|| WorldError::Json("exec_profile missing 'numeric_semantics'".into()))?
            .to_string();
        let settlement = v
            .get("settlement")
            .and_then(|x| x.as_str())
            .ok_or_else(|| WorldError::Json("exec_profile missing 'settlement'".into()))?
            .to_string();
        Ok(Self {
            evaluator,
            crate_version,
            module_loader_limits,
            numeric_semantics,
            settlement,
        })
    }
}

/// How a session obtained its operator network when it was opened (R0 M4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// The persisted network state the HEAD revision names was installed lazily; no base
    /// fact was replayed.
    Restored,
    /// The network was rebuilt by replaying every resident base fact (a legacy revision,
    /// a validity-key change, an explicit `open_replay`, or a freshly created world).
    Replay,
    /// The world has no executable program, so there is no network.
    NoNetwork,
}

impl OpenMode {
    /// The name surfaced in CLI and serve results.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Restored => "restored",
            Self::Replay => "replay",
            Self::NoNetwork => "none",
        }
    }
}

/// A checkpoint further behind HEAD than this many revisions is not used (the frontier is).
const CHECKPOINT_MAX_TAIL: u64 = 256;
/// A checkpoint read that applied more tail revisions than this refreshes the checkpoint.
const CHECKPOINT_REFRESH_TAIL: u64 = 32;
/// Entries of a checkpoint read spot-checked against the persisted decision trie.
const CHECKPOINT_PROBES: usize = 64;

/// Work performed by a read-only view session before its first request.
#[derive(Clone, Debug)]
pub struct ViewOpenStats {
    pub compiled_program: bool,
    pub program_cache_hit: bool,
    pub pack_indexes_opened: usize,
    pub node_reads: u64,
    pub elapsed_ms: u64,
}

/// Operational choices for [`WorldSession::open_with_policy`]. They never change what a
/// session computes, only how much work open does and leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenPolicy {
    /// Rebuild the network by replay and never read persisted operator state.
    pub force_replay: bool,
    /// After a non-forced replay (legacy revision, changed validity key), try to persist the
    /// rebuilt state and a state-cache sidecar so the next open restores. Best effort:
    /// failures (read-only filesystem, held lock) never fail the open.
    pub refresh_after_replay: bool,
}

impl Default for OpenPolicy {
    fn default() -> Self {
        Self {
            force_replay: false,
            refresh_after_replay: true,
        }
    }
}

/// The active persistent world runtime session.
pub struct WorldSession {
    pub root: PathBuf,
    pub paths: WorldPaths,
    pub manifest: WorldManifest,
    genesis_program_digest: Digest,
    pub current_revision: u64,
    pub current_revision_digest: Option<Digest>,
    pub node_store: FileNodeStore,
    pub relations: BTreeMap<String, TrieMap<WorldKey, WorldTuple>>,
    pub secondary_indexes: BTreeMap<String, TrieMap<WorldKey, WorldTuple>>,
    pub idempotency: IdempotencyIndex,
    deferred_idempotency: bool,
    /// The GC generation marker (`objects/GC_EPOCH`) this session's store handle and caches
    /// were built under; compared under the writer lock before anything is written (see
    /// [`Self::sync_gc_epoch`]). `None` while they are being brought up to date.
    gc_epoch: Option<String>,
    /// Whether `all_settlements` may leave a settlement checkpoint behind (best effort);
    /// off for `open_replay`.
    pub checkpoint_autowrite: bool,
    /// A read-only open never publishes cache/checkpoint artifacts or batches.
    read_only: bool,
    /// Owns the exclusive lock for an internal transition publisher handle.
    transition_writer_lock: Option<(PathBuf, WorldLockGuard)>,
    /// The validated source closure of a scoped read-only session.
    scoped_program: Option<ScopedProgram>,
    pub crash_injector: Option<CrashPoint>,
    pub network: Option<WorldNetwork>,
    /// Diagnostic: post-commit dehydrations that failed (network kept hydrated).
    pub dehydrate_failures: u64,
    /// Phase timings and IO of the most recent committed batch (`None` before the first
    /// commit of this session; an idempotent replay commits nothing and leaves it unchanged).
    pub last_commit_profile: Option<CommitProfile>,
    /// Decides where a large batch is split into chunks (CPD). Operational only: no root,
    /// digest or decision delta depends on it.
    pub chunk_policy: Arc<dyn ChunkPolicy>,
    /// Recorded (non-authoritative) execution profile (ADR-0046 P6 §1.1,
    /// decided 2026-10-04); `None` for a storage-only world or a
    /// `program.json` written before this field existed.
    pub exec_profile: Option<ExecProfileV1>,
    /// Retention pins protecting revisions from compaction.
    pub pins: PinRegistry,
    /// How the network was obtained at open (see [`OpenMode`]).
    pub open_mode: OpenMode,
    /// Why a replay happened when one did (`forced`, `legacy-revision`, `validity-key`).
    pub replay_reason: Option<&'static str>,
    /// Wall-clock milliseconds `open` took.
    pub open_ms: u64,
    pub view_open_stats: Option<ViewOpenStats>,
    /// Whether this open reused an authenticated process-local compiled view template.
    pub program_cache_hit: bool,
    /// Committed batches applied on top of the persisted network state at open. Every
    /// commit persists its own state, so this is `0` today; a replay rebuilds the network
    /// from the resident base facts, not from batches, and also reports `0` (see
    /// `open_mode` and `replay_reason`). Reserved for checkpointed state.
    pub tail_batches: u64,
    /// The `network_state_root` of the HEAD revision, if it has one.
    pub network_state_root: Option<Digest>,
    /// Where restored state came from: `"revision"` (named by the HEAD record) or
    /// `"sidecar"` (the state-cache file); `None` unless `open_mode` is `Restored`.
    pub state_source: Option<&'static str>,
    /// Whether this open persisted a state-cache sidecar after replaying.
    pub state_refreshed: bool,
    /// Why a post-replay refresh did not happen, when it was attempted and failed.
    pub state_refresh_error: Option<String>,
}

impl WorldSession {
    /// Create a new world directory from a manifest.
    pub fn create(root: impl AsRef<Path>, manifest: WorldManifest) -> Result<Self, WorldError> {
        if manifest.schema != WORLD_SCHEMA {
            return Err(WorldError::InvalidSchema(format!(
                "ordinary world creation requires {WORLD_SCHEMA}"
            )));
        }
        Self::create_inner(root.as_ref(), manifest, None)
    }

    pub(super) fn create_transition(
        root: &Path,
        manifest: WorldManifest,
    ) -> Result<(), WorldError> {
        Self::create_managed_transition(root, manifest, None)
    }

    pub(super) fn create_proof_transition(
        root: &Path,
        manifest: WorldManifest,
        policy_bytes: &[u8],
    ) -> Result<(), WorldError> {
        check_managed_metadata_size(policy_bytes)?;
        Self::create_managed_transition(root, manifest, Some(policy_bytes))
    }

    fn create_managed_transition(
        root: &Path,
        mut manifest: WorldManifest,
        proof_policy: Option<&[u8]>,
    ) -> Result<(), WorldError> {
        if manifest.program_required {
            return Err(WorldError::InvalidSchema(
                "transition worlds require a storage-only catalogue".into(),
            ));
        }
        manifest.schema = TRANSITION_WORLD_SCHEMA.into();
        manifest.profile = TRANSITION_WORLD_SCHEMA.into();
        Self::create_inner(root, manifest, proof_policy).map(|_| ())
    }

    fn create_inner(
        root: &Path,
        manifest: WorldManifest,
        proof_policy: Option<&[u8]>,
    ) -> Result<Self, WorldError> {
        manifest.validate()?;
        let root = root.to_path_buf();
        if root.exists() && (root.join("world.json").exists() || root.join("HEAD").exists()) {
            return Err(WorldError::WorldAlreadyExists);
        }

        let paths = WorldPaths::new(&root);
        paths.ensure_dirs()?;

        let managed = manifest.schema == TRANSITION_WORLD_SCHEMA;
        let manifest_bytes = serde_json::to_vec_pretty(&manifest.to_json())
            .map_err(|e| WorldError::Json(e.to_string()))?;
        let _init_lock = if managed {
            check_managed_metadata_size(&manifest_bytes)?;
            let lock = WorldLockGuard::acquire(&root)?;
            if has_existing_world(&root) {
                return Err(WorldError::WorldAlreadyExists);
            }
            if let Some(policy_bytes) = proof_policy {
                atomic_write(&paths.transition_proof_policy_file(), policy_bytes)?;
            }
            atomic_write(&paths.world_json(), &manifest_bytes)?;
            Some(lock)
        } else {
            fs::write(paths.world_json(), &manifest_bytes)?;
            fs::write(paths.head(), "0\n")?;
            None
        };

        let gc_epoch = super::gc::read_gc_epoch(&paths);
        let node_store = FileNodeStore::new(&root)?;
        configure_node_store_caches(&node_store, manifest_node_cache_budget(&manifest));
        let mut relations = BTreeMap::new();
        let mut secondary_indexes = BTreeMap::new();

        let mut rev0_sec_roots = BTreeMap::new();
        for (name, decl) in &manifest.relations {
            relations.insert(name.clone(), TrieMap::new());
            for idx in &decl.secondary_indexes {
                let sec_name = format!("{}:{}", name, idx);
                let trie = TrieMap::new();
                rev0_sec_roots.insert(sec_name.clone(), trie.root_digest());
                secondary_indexes.insert(sec_name, trie);
            }
        }

        // Write revision 0 record
        let rev0 = WorldRevision::new(
            0,
            &manifest.created_at,
            0,
            "genesis",
            None,
            None,
            None,
            BTreeMap::new(),
            BTreeMap::new(),
            rev0_sec_roots,
            None,
            BTreeMap::new(),
            SettlementStatus::Committed,
            None,
        );
        let rev0 = if managed {
            rev0.bind_transition(manifest.digest(), None)
        } else {
            rev0
        };
        let rev0_bytes = serde_json::to_vec_pretty(&rev0.to_json())
            .map_err(|e| WorldError::Json(e.to_string()))?;
        if managed {
            check_managed_metadata_size(&rev0_bytes)?;
            atomic_write(&paths.revision_file(0), &rev0_bytes)?;
            atomic_write(
                &paths.head(),
                format!("0 {}\n", rev0.revision_digest.to_hex()).as_bytes(),
            )?;
        } else {
            fs::write(paths.revision_file(0), rev0_bytes)?;
        }

        Ok(Self {
            root,
            paths,
            genesis_program_digest: manifest.program_digest,
            manifest,
            current_revision: 0,
            current_revision_digest: Some(rev0.revision_digest),
            node_store,
            relations,
            secondary_indexes,
            idempotency: IdempotencyIndex::empty(),
            deferred_idempotency: false,
            gc_epoch: Some(gc_epoch),
            checkpoint_autowrite: true,
            read_only: managed,
            transition_writer_lock: None,
            scoped_program: None,
            crash_injector: None,
            network: None,
            dehydrate_failures: 0,
            last_commit_profile: None,
            chunk_policy: Arc::new(HeuristicChunkPolicy),
            exec_profile: None,
            pins: PinRegistry::default(),
            open_mode: OpenMode::NoNetwork,
            replay_reason: None,
            open_ms: 0,
            view_open_stats: None,
            program_cache_hit: false,
            tail_batches: 0,
            network_state_root: None,
            state_source: None,
            state_refreshed: false,
            state_refresh_error: None,
        })
    }

    /// Open an existing world directory (lazy cold open). When the HEAD revision names
    /// persisted network state valid for this binary, it is restored without replaying any
    /// base fact; otherwise (a legacy revision or a changed validity key) the network is
    /// rebuilt by replay and the next commit records restorable state. Persisted state that
    /// is corrupt, missing, or inconsistent with its revision is a hard error, never a
    /// silent fallback: call [`Self::open_replay`] to rebuild deliberately.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, WorldError> {
        Self::open_with_policy(root.as_ref(), OpenPolicy::default())
    }

    /// Open without persistent cache refresh, checkpoint creation, writer
    /// operations, or global network replay. Named queries build their own
    /// ephemeral network after host scoping has reduced the base relations.
    pub fn open_read_only(root: impl AsRef<Path>) -> Result<Self, WorldError> {
        Self::open_with_options(
            root.as_ref(),
            OpenPolicy {
                force_replay: true,
                refresh_after_replay: false,
            },
            SessionAccess::Scoped,
            None,
        )
    }

    /// Open, always rebuilding the network by replaying the resident base facts and never
    /// reading persisted operator state (tests, verification, repair).
    pub fn open_replay(root: impl AsRef<Path>) -> Result<Self, WorldError> {
        Self::open_with_policy(
            root.as_ref(),
            OpenPolicy {
                force_replay: true,
                refresh_after_replay: false,
            },
        )
    }

    /// Open the full network for local inspection without changing persisted state.
    pub fn open_for_inspection(root: &Path) -> Result<Self, WorldError> {
        Self::open_with_options(
            root,
            OpenPolicy {
                force_replay: false,
                refresh_after_replay: false,
            },
            SessionAccess::Inspect,
            None,
        )
    }

    /// Open a read-only session for relation pages and counts. Persisted
    /// output indexes are checked as their nodes are read.
    pub fn open_for_views(root: &Path) -> Result<Self, WorldError> {
        Self::open_with_options(
            root,
            OpenPolicy {
                force_replay: false,
                refresh_after_replay: false,
            },
            SessionAccess::Views,
            None,
        )
    }

    /// Open under an explicit [`OpenPolicy`].
    pub fn open_with_policy(root: &Path, policy: OpenPolicy) -> Result<Self, WorldError> {
        Self::open_with_options(root, policy, SessionAccess::Writer, None)
    }

    fn open_with_options(
        root: &Path,
        policy: OpenPolicy,
        access: SessionAccess,
        expected_program: Option<SourceProgram<'_>>,
    ) -> Result<Self, WorldError> {
        let read_only = access != SessionAccess::Writer;
        let started = Instant::now();
        let root = root.to_path_buf();
        let paths = WorldPaths::new(&root);

        if !paths.world_json().exists() {
            return Err(WorldError::ManifestNotFound);
        }

        let mut manifest = if access.is_transition() {
            WorldManifest::from_transition_json(&read_managed_json(&paths.world_json())?)?
        } else {
            let manifest_bytes = fs::read(paths.world_json())?;
            let manifest_val = serde_json::from_slice(&manifest_bytes)
                .map_err(|error| WorldError::Json(error.to_string()))?;
            WorldManifest::from_json(&manifest_val)?
        };
        let genesis_program_digest = manifest.program_digest;

        let (current_revision, head_line) = read_head_line(&paths)?;

        // Read the GC marker before the store is built: a collection in between is then seen
        // (the marker differs) rather than silently baked into this session's caches.
        let gc_epoch = super::gc::read_gc_epoch(&paths);
        let node_store = if access.reads_views() {
            FileNodeStore::open_read_only_lazy(&root)?
        } else {
            if read_only {
                preflight_read_only_store(&root)?;
            }
            FileNodeStore::new(&root)?
        };
        configure_node_store_caches(&node_store, manifest_node_cache_budget(&manifest));

        // Read current revision record
        let current_rev = read_revision_file(&paths, current_revision, &manifest)?;
        check_head(&head_line, &current_rev, access.is_transition())?;

        if manifest.program_required && current_rev.program_digest != Some(genesis_program_digest) {
            let upgraded = current_rev
                .program_digest
                .filter(|_| current_revision != 0)
                .filter(|digest| paths.archived_program_file(*digest).is_file())
                .ok_or_else(|| {
                    WorldError::InvalidSchema(
                        "executable world revision is not bound to its manifest program digest"
                            .into(),
                    )
                })?;
            manifest.program_digest = upgraded;
        }

        // Lazy hydration: construct TrieMaps from Merkle root digests without loading full tries
        let mut relations = BTreeMap::new();
        for name in manifest.relations.keys() {
            let root_digest = current_rev.relation_roots.get(name).copied();
            let card = current_rev
                .relation_cardinalities
                .get(name)
                .copied()
                .unwrap_or(0);
            match root_digest {
                Some(digest) => {
                    relations.insert(name.clone(), TrieMap::from_root_digest(digest, card));
                }
                None => {
                    relations.insert(name.clone(), TrieMap::new());
                }
            }
        }

        let mut secondary_indexes = BTreeMap::new();
        for (idx_name, &digest) in &current_rev.secondary_index_roots {
            secondary_indexes.insert(idx_name.clone(), TrieMap::from_root_digest(digest, 0));
        }
        for (name, decl) in &manifest.relations {
            for idx in &decl.secondary_indexes {
                let sec_name = format!("{}:{}", name, idx);
                secondary_indexes
                    .entry(sec_name)
                    .or_insert_with(TrieMap::new);
            }
        }

        // The idempotency index: the persisted trie (plus the receipts after it), else a scan.
        let deferred_idempotency = access.reads_views() || access.is_transition();
        let idempotency = if deferred_idempotency {
            IdempotencyIndex::empty()
        } else {
            IdempotencyIndex::load(
                &paths,
                &node_store,
                current_revision,
                current_rev.revision_digest,
            )
        };

        // Restore persisted checkpoint pins. A world whose list is damaged can still be read;
        // whatever changes pins or removes history reads the list again and stops.
        let pins = PinRegistry {
            checkpoint_pins: super::gc::read_pins(&paths).unwrap_or_default(),
            ..Default::default()
        };

        let mut session = Self {
            root,
            paths,
            manifest,
            genesis_program_digest,
            current_revision,
            current_revision_digest: Some(current_rev.revision_digest),
            node_store,
            relations,
            secondary_indexes,
            idempotency,
            deferred_idempotency,
            gc_epoch: Some(gc_epoch),
            checkpoint_autowrite: policy.refresh_after_replay,
            read_only,
            transition_writer_lock: None,
            scoped_program: None,
            crash_injector: None,
            network: None,
            dehydrate_failures: 0,
            last_commit_profile: None,
            chunk_policy: Arc::new(HeuristicChunkPolicy),
            exec_profile: None,
            pins,
            open_mode: OpenMode::NoNetwork,
            replay_reason: None,
            open_ms: 0,
            view_open_stats: None,
            program_cache_hit: false,
            tail_batches: 0,
            network_state_root: current_rev.network_state_root,
            state_source: None,
            state_refreshed: false,
            state_refresh_error: None,
        };
        let mut pending_network: Option<WorldNetwork> = None;

        let mut compiled_program = false;
        let mut program_cache_hit = false;
        let program_file = session.program_path_for(session.manifest.program_digest);
        if access.is_transition() && program_file.exists() {
            return Err(WorldError::InvalidSchema(
                "managed worlds cannot attach an executable world program".into(),
            ));
        }
        if session.manifest.program_required && !program_file.exists() {
            return Err(WorldError::InvalidSchema(
                "executable world is missing program.json source closure".into(),
            ));
        }
        if program_file.exists() {
            let bytes = fs::read(&program_file)?;
            let val: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|e| WorldError::Json(e.to_string()))?;
            let root_mod = val
                .get("root_module")
                .and_then(|x| x.as_str())
                .ok_or_else(|| WorldError::Json("program closure missing root_module".into()))?;
            let src_map = val
                .get("sources")
                .and_then(|x| x.as_object())
                .ok_or_else(|| WorldError::Json("program closure missing sources object".into()))?;
            let mut sources = BTreeMap::new();
            for (name, source) in src_map {
                let text = source.as_str().ok_or_else(|| {
                    WorldError::Json(format!("program source '{name}' must be a string"))
                })?;
                sources.insert(name.clone(), text.to_owned());
            }
            if val.get("schema").and_then(|x| x.as_str()) != Some("brix.world.program@1") {
                return Err(WorldError::InvalidSchema(
                    "unsupported program closure schema".into(),
                ));
            }
            let pinned = val
                .get("program_manifest_digest")
                .and_then(|x| x.as_str())
                .ok_or_else(|| {
                    WorldError::Json("program closure missing program_manifest_digest".into())
                })?;
            let pinned = parse_digest(pinned, "program_manifest_digest")?;
            if pinned != session.manifest.program_digest {
                return Err(WorldError::InvalidSchema(
                    "program closure digest does not match world manifest".into(),
                ));
            }
            // Additive field (ADR-0046 P6 §1.1, decided 2026-10-04): a
            // `program.json` written before `exec_profile` existed simply
            // lacks the key, and decodes as `None` here, not a default-valued
            // profile — the file still opens either way.
            if let Some(profile_val) = val.get("exec_profile") {
                session.exec_profile = Some(ExecProfileV1::from_json(profile_val)?);
            }
            let ordering = session
                .exec_profile
                .as_ref()
                .map(ExecProfileV1::collect_ordering)
                .transpose()?
                .unwrap_or(CollectOrdering::LegacyV1);
            if access == SessionAccess::Scoped {
                let (linked, graph_manifest, closure_sources) = link_closure(root_mod, &sources)?;
                verify_bound_closure(
                    &graph_manifest,
                    closure_sources.len(),
                    sources.len(),
                    pinned,
                )?;
                check_expected_program(
                    expected_program,
                    &current_rev,
                    root_mod,
                    &closure_sources,
                    pinned,
                )?;
                admit_linked_queries(&linked)?;
                session.scoped_program = Some(ScopedProgram {
                    program: linked,
                    manifest: graph_manifest,
                });
            } else {
                let (network, cache_hit) = compile_view_program(
                    root_mod,
                    Arc::new(sources),
                    pinned,
                    ordering,
                    expected_program,
                    &current_rev,
                )?;
                compiled_program = !cache_hit;
                program_cache_hit = cache_hit;
                session.program_cache_hit = cache_hit;
                validate_program_relations(&session.manifest, &network)?;
                pending_network = Some(network);
            }
        }

        if let Some(bound) = current_rev.exec_profile_digest {
            if session.exec_profile.as_ref().map(ExecProfileV1::digest) != Some(bound) {
                return Err(WorldError::InvalidSchema(
                    "execution profile digest mismatch".into(),
                ));
            }
        }
        if let Some(profile) = &session.exec_profile {
            if profile.evaluator == "brix-world-net@2" && current_rev.exec_profile_digest.is_none()
            {
                return Err(WorldError::InvalidSchema(
                    "typed collection semantics require a revision-bound execution profile".into(),
                ));
            }
            if !profile.is_supported() {
                return Err(WorldError::InvalidSchema(
                    "unsupported execution profile".into(),
                ));
            }
        }
        if let Some(network) = pending_network {
            session.install_network(
                network,
                &current_rev,
                policy,
                access == SessionAccess::Views,
            )?;
        }
        if matches!(access, SessionAccess::Writer | SessionAccess::Inspect)
            && current_rev.decision_delta_digest.is_some()
        {
            session.decision_delta(current_revision)?;
        }
        if access != SessionAccess::Scoped {
            if let (Some(expected), Some(net)) = (current_rev.decision_root, &session.network) {
                if net.decision_root() != expected {
                    return Err(WorldError::NetworkError(
                        "restored decision root mismatch".into(),
                    ));
                }
            }
        }
        if !read_only
            && policy.refresh_after_replay
            && session.idempotency.source == IdempotencySource::Scan
            && !session.idempotency.is_empty()
        {
            // A world without the index (written before it existed, or whose sidecar was
            // lost): persist the scan's result so the next open does not scan. Best effort.
            let _ = session.persist_idempotency_index();
        }
        session.open_ms = started.elapsed().as_millis() as u64;
        if access == SessionAccess::Views {
            session.view_open_stats = Some(ViewOpenStats {
                compiled_program,
                program_cache_hit,
                pack_indexes_opened: session.node_store.opened_pack_indexes(),
                node_reads: session.node_store.io_stats().reads,
                elapsed_ms: session.open_ms,
            });
        }
        Ok(session)
    }

    /// Re-read the GC generation marker and, when a garbage collection ran since this session
    /// built its store handle, rebuild the handle's view of the packs and drop every cache that
    /// could vouch for a node GC removed: the file store's known set, Bloom filters, idx
    /// handles, raw and decoded caches, and the network's state-store cache. Called under the
    /// writer lock before any write that persists trie nodes (a decoded-cache hit is taken as
    /// proof a node is stored), so a session that was open across a GC re-writes what GC
    /// deleted instead of committing a HEAD whose nodes are gone. Transparent to the caller.
    ///
    /// The marker can be lost, or replaced by the one this session knows. A collection replaces
    /// every pack there was, so one that is gone tells the same.
    pub(super) fn sync_gc_epoch(&mut self) -> Result<(), WorldError> {
        if self.nothing_collected()? {
            return Ok(());
        }
        self.gc_epoch = None;
        let now = super::gc::read_gc_epoch(&self.paths);
        self.node_store.reload_from_disk()?;
        if let Some(n) = &self.network {
            n.state_store().clear_cache();
        }
        self.replace_unnamed_state()?;
        self.gc_epoch = Some(now);
        Ok(())
    }

    /// Whether every node that this session saw or wrote is still there.
    fn nothing_collected(&self) -> Result<bool, WorldError> {
        let now = super::gc::read_gc_epoch(&self.paths);
        Ok(self.gc_epoch == Some(now) && self.node_store.nothing_removed()?)
    }

    /// The network holds only the roots of its state. A collection keeps the state that HEAD
    /// names, and that is the same one, unless it was rebuilt when this session was opened: for
    /// a HEAD that names none, or one that another version wrote. Then it is rebuilt again.
    fn replace_unnamed_state(&mut self) -> Result<(), WorldError> {
        let Some(network) = &self.network else {
            return Ok(());
        };
        let state = network.state_header(self.validity_key_for(network));
        if self.network_state_root == Some(state.digest()) {
            return Ok(());
        }
        let disk_head = self.read_disk_head()?;
        if disk_head != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: self.current_revision,
                current: disk_head,
            });
        }
        if !self
            .program_path_for(self.manifest.program_digest)
            .try_exists()?
        {
            return Err(WorldError::StaleSession(
                "garbage collection removed the state it had rebuilt; open the world again".into(),
            ));
        }
        let program = self.load_linked_program()?;
        let ordering = self.selected_collect_ordering(&program)?;
        self.set_network(WorldNetwork::from_program_with_collect_ordering(
            &program, ordering,
        )?)
    }

    /// Opt a new world into compressed physical packs and compact derived indexes.
    ///
    /// This changes only the storage envelope: canonical node bytes and revision
    /// identities stay unchanged. Existing V1 packs remain readable, but a world
    /// containing compact packs requires a reader that supports that format.
    /// The opt-in is restricted to revision zero; it never migrates an existing
    /// history. Future opens restore the mode from the store's operational marker.
    pub fn enable_compact_storage(&mut self) -> Result<(), WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        let _lock = WorldLockGuard::acquire_wait(&self.root, COMMIT_LOCK_WAIT)?;
        let disk_head = self.read_disk_head()?;
        if disk_head != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: self.current_revision,
                current: disk_head,
            });
        }
        if self.current_revision != 0 {
            return Err(WorldError::InvalidSchema(
                "compact storage must be enabled before the first fact commit".into(),
            ));
        }
        self.sync_gc_epoch()?;
        self.node_store.enable_compact_storage()?;
        Ok(())
    }

    /// Persist the idempotency index and its sidecar for the current HEAD. A cache refresh,
    /// never authoritative, and built not to get in a writer's way: it fails fast with
    /// `WorldLocked` when a writer holds the lock, writes the trie's nodes (content-addressed
    /// and additive, so safe beside a writer) *without* the lock, and takes the lock only to
    /// publish the sidecar, re-checking under it that HEAD and the GC generation are what the
    /// nodes were written for.
    pub fn persist_idempotency_index(&mut self) -> Result<bool, WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        drop(WorldLockGuard::acquire(&self.root)?);
        let Some(digest) = self.current_revision_digest else {
            return Ok(false);
        };
        self.sync_gc_epoch()?;
        if !self.idempotency.persist_nodes(&mut self.node_store)? {
            return Ok(false);
        }
        let _lock = WorldLockGuard::acquire(&self.root)?;
        if !self.nothing_collected()? {
            return Err(WorldError::StaleSession(
                "garbage collection ran while the idempotency index was written".into(),
            ));
        }
        if self.read_disk_head()? != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: self.current_revision,
                current: self.read_disk_head()?,
            });
        }
        self.idempotency
            .publish(&self.paths, self.current_revision, digest)
    }

    /// The batch committed under `idempotency_key`, if any.
    pub fn idempotency_lookup(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<CommittedBatchInfo>, WorldError> {
        let deferred;
        let index = if self.deferred_idempotency {
            let digest = self.current_revision_digest.ok_or_else(|| {
                WorldError::CorruptedHead("current revision digest missing".into())
            })?;
            deferred = IdempotencyIndex::load(
                &self.paths,
                &self.node_store,
                self.current_revision,
                digest,
            );
            &deferred
        } else {
            &self.idempotency
        };
        match index.get(idempotency_key, &self.node_store) {
            Ok(found) => Ok(found),
            // A cache: damage is answered from the receipts, never an error.
            Err(_) => {
                IdempotencyIndex::from_scan(&self.paths, &self.node_store, self.current_revision)
                    .get(idempotency_key, &self.node_store)
            }
        }
    }

    /// [`Self::idempotency_lookup`] for a commit: when the persisted index cannot answer (a
    /// missing or damaged trie node, an undecodable entry), rebuild it from the receipts and
    /// ask again. The index is a cache and never authority, so damage to it must not block a
    /// commit or an open. The rebuilt index is private to this session (its nodes may share
    /// digests with the damaged ones, which are never re-written, so it is not published) and
    /// the sidecar is removed so the next open rescans the receipts.
    fn committed_info(&mut self, key: &str) -> Result<Option<CommittedBatchInfo>, WorldError> {
        match self.idempotency.get(key, &self.node_store) {
            Ok(found) => Ok(found),
            Err(_) => {
                // A damaged cache node latches the file store's corruption flag; it is
                // cleared (damage is re-detected on any read of the damaged node).
                self.node_store.clear_corruption_latch();
                let mut rebuilt = IdempotencyIndex::from_scan(
                    &self.paths,
                    &self.node_store,
                    self.current_revision,
                );
                rebuilt.set_ephemeral();
                let _ = fs::remove_file(self.paths.idempotency_file());
                self.idempotency = rebuilt;
                self.idempotency.get(key, &self.node_store)
            }
        }
    }

    fn node_cache_budget(&self) -> usize {
        manifest_node_cache_budget(&self.manifest)
    }

    /// The next up-to-`n` base facts (as upserts) of the relations `network` declares, in
    /// relation then key order, continuing from `cursor` (`(relation index, key cursor)`).
    fn next_base_facts(
        &self,
        network: &WorldNetwork,
        cursor: &mut (usize, Option<([u8; 32], WorldKey)>),
        n: usize,
    ) -> Result<Vec<WorldBatchOp>, WorldError> {
        let rels: Vec<(&String, &TrieMap<WorldKey, WorldTuple>)> = self
            .relations
            .iter()
            .filter(|(name, _)| network.base_relations.contains_key(*name))
            .collect();
        let mut out = Vec::with_capacity(n.min(1 << 16));
        while out.len() < n && cursor.0 < rels.len() {
            let (name, trie) = rels[cursor.0];
            let want = n - out.len();
            let (entries, next) = trie.iter_page_with_store(
                cursor.1.as_ref().map(|(h, k)| (h, k)),
                want,
                &self.node_store,
            )?;
            for (key, tuple) in entries {
                out.push(WorldBatchOp::Upsert {
                    relation: name.clone(),
                    key,
                    tuple,
                });
            }
            match next {
                Some(c) => cursor.1 = Some(c),
                None => *cursor = (cursor.0 + 1, None),
            }
        }
        Ok(out)
    }

    /// Replay every base fact the session holds into `network` as one batch. A world big
    /// enough to exceed the hydrated-bytes budget is applied in chunks, persisting and
    /// dehydrating the network between them and streaming the facts from the base tries
    /// instead of materialising all of them (same output as one `apply_ops`).
    fn apply_base_facts(&self, network: &mut WorldNetwork) -> Result<(), WorldError> {
        let total: usize = self
            .relations
            .iter()
            .filter(|(name, _)| network.base_relations.contains_key(*name))
            .map(|(_, t)| t.len())
            .sum();
        if total == 0 {
            return Ok(());
        }
        let budget = self
            .manifest
            .apply_hydrated_bytes
            .unwrap_or(DEFAULT_APPLY_HYDRATED_BYTES);
        let mut input = ChunkInput {
            ops_total: total,
            ops_done: 0,
            prev_chunk_ops: 0,
            prev_nodes_written: 0,
            pending_index_bytes: 0,
            budget_bytes: budget,
        };
        let mut decision = self.chunk_policy.chunk_plan(&input);
        let mut cursor = (0usize, None);
        if decision.ops >= total {
            let ops = self.next_base_facts(network, &mut cursor, total)?;
            network.apply_ops(&ops)?;
            return Ok(());
        }
        let pristine = network.clone();
        let chunked: Result<(), WorldError> = (|| {
            let limits = super::network::NetworkLimits::default();
            let mut ctx = network.begin_batch();
            loop {
                let remaining = total - input.ops_done;
                let n = decision.ops.clamp(1, remaining);
                let ops = self.next_base_facts(network, &mut cursor, n)?;
                network.apply_chunk(&mut ctx, &ops, &limits, None)?;
                input.ops_done += n;
                input.prev_chunk_ops = n;
                if input.ops_done >= total {
                    break;
                }
                input.prev_nodes_written = network.persist_and_dehydrate_in_place()?;
                input.pending_index_bytes =
                    network.state_store().pending_stats().0 as u64 * PENDING_INDEX_BYTES_PER_NODE;
                decision = self.chunk_policy.chunk_plan(&input);
                if decision.flush_pack {
                    network.state_store().flush()?;
                }
            }
            network.finish_batch_cascade(ctx, &limits, None)?;
            Ok(())
        })();
        match chunked {
            Ok(()) => Ok(()),
            Err(e) if is_environmental(&e) => Err(e),
            Err(_) => {
                // As in a commit: the whole-world application is authoritative.
                *network = pristine;
                let mut cursor = (0usize, None);
                let ops = self.next_base_facts(network, &mut cursor, total)?;
                network.apply_ops(&ops)?;
                Ok(())
            }
        }
    }

    /// The validity key under which this binary would persist (and accept) state of
    /// `network` in this world. The network contributes its own structural fingerprint, so
    /// state is never filed under a program other than the one that computed it.
    pub fn validity_key_for(&self, network: &WorldNetwork) -> ValidityKey {
        self.validity_key_for_program(self.manifest.program_digest, network)
    }

    fn validity_key_for_program(&self, program: Digest, network: &WorldNetwork) -> ValidityKey {
        let mut key = ValidityKey::current(
            program,
            self.exec_profile.as_ref().map(ExecProfileV1::digest),
            network.fingerprint(),
        );
        if network.collect_ordering() == CollectOrdering::TypedKeyV1 {
            key.lowering_version =
                super::network_state::NETWORK_LOWERING_TYPED_COLLECT_VERSION.into();
            key.evaluator = "brix-world-net@2".into();
        }
        key
    }

    /// Install the state `root` names into `network`, the single restore path for both a
    /// revision's own `network_state_root` and the state-cache sidecar. `Ok(None)`: restored
    /// and installed. `Ok(Some(why))`: intact but written under another validity key, so
    /// the caller rebuilds. Corrupt, missing or inconsistent state is a hard error.
    fn restore_from_header(
        &mut self,
        network: &mut WorldNetwork,
        rev: &WorldRevision,
        root: Digest,
        source: &'static str,
        lazy_roots: bool,
    ) -> Result<Option<&'static str>, WorldError> {
        let store = StateStore::from_file(
            self.node_store.clone(),
            state_cache_share(self.node_cache_budget()),
        );
        let key = self.validity_key_for(network);
        match NetworkStateHeader::load(&store, &root, &key)? {
            // Produced under another schema, execution profile, program structure or
            // codec/lowering version: sound but not reusable by this binary.
            Loaded::Stale(why) => Ok(Some(why)),
            Loaded::Header(header) => {
                let decision_ok = match rev.decision_root {
                    Some(expected) => header.decision.root == expected,
                    None => header.decision.len == 0,
                };
                if !decision_ok {
                    return Err(WorldError::ValidityMismatch(
                        "persisted network state decision root does not match the revision".into(),
                    ));
                }
                network.attach_state_store(store);
                if lazy_roots {
                    network.install_root_references(&header)?;
                } else {
                    network.restore_state(&header)?;
                }
                network.current_revision = self.current_revision;
                self.open_mode = OpenMode::Restored;
                self.replay_reason = None;
                self.state_source = Some(source);
                self.tail_batches = 0;
                Ok(None)
            }
        }
    }

    /// Give a freshly built network its state: restore it from the persisted header the
    /// revision names (or, failing that, the state-cache sidecar), or replay the base facts.
    fn install_network(
        &mut self,
        mut network: WorldNetwork,
        rev: &WorldRevision,
        policy: OpenPolicy,
        lazy_roots: bool,
    ) -> Result<(), WorldError> {
        let reason: &'static str = if policy.force_replay {
            "forced"
        } else {
            let reason = match rev.network_state_root {
                Some(root) => {
                    match self.restore_from_header(
                        &mut network,
                        rev,
                        root,
                        "revision",
                        lazy_roots,
                    )? {
                        None => {
                            self.network = Some(network);
                            return Ok(());
                        }
                        Some(why) => why,
                    }
                }
                None if rev.schema == REVISION_SCHEMA_V3 => {
                    // A revision that claims restorable state must name it; treating the
                    // absence as a legacy world would hide a damaged or truncated record.
                    return Err(WorldError::InvalidSchema(
                        "revision@3 of an executable world has no network_state_root".into(),
                    ));
                }
                None => "legacy-revision",
            };
            // The sidecar: a cache hit only for exactly this revision under exactly this key.
            let key_digest = self.validity_key_for(&network).digest();
            if let Some(c) = StateCache::read(&self.paths.state_cache_file()) {
                if c.revision_digest == rev.revision_digest && c.validity_key_digest == key_digest {
                    let root = c.network_state_root;
                    match self.restore_from_header(&mut network, rev, root, "sidecar", lazy_roots) {
                        Ok(None) => {
                            self.network = Some(network);
                            return Ok(());
                        }
                        // The state it names is not there, so the file is not the right one.
                        Ok(Some(_)) | Err(WorldError::MissingState(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
            reason
        };
        if self.read_only {
            network.attach_state_store(StateStore::memory(self.node_cache_budget()));
            self.apply_base_facts(&mut network)?;
            network.current_revision = self.current_revision;
            self.open_mode = OpenMode::Replay;
            self.network = Some(network);
        } else {
            self.set_network(network)?;
        }
        self.replay_reason = Some(reason);
        self.state_source = None;
        if !policy.force_replay && policy.refresh_after_replay {
            match self.refresh_state_cache_inner(false) {
                Ok(()) => self.state_refreshed = true,
                Err(e) => self.state_refresh_error = Some(e.to_string()),
            }
        }
        Ok(())
    }

    /// Persist the current network state and point `state-cache.json` at it, so the next
    /// open of this revision restores instead of replaying. Non-blocking: a world another
    /// writer holds is `WorldLocked`. The sidecar is renamed into place only after the
    /// state is flushed and with HEAD re-checked under the lock; it is a cache, never
    /// authoritative.
    pub fn refresh_state_cache(&mut self) -> Result<(), WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        self.refresh_state_cache_inner(true)
    }

    /// `hold_lock`: the explicit operator refresh keeps the writer lock for the whole
    /// operation. Without it (the opportunistic refresh an `open` performs after a replay,
    /// which may persist gigabytes at scale) the lock is only probed up front (a writer
    /// holding it means skip, as `WorldLocked`) and taken again for the final HEAD re-check
    /// and the sidecar rename; the state nodes themselves are content-addressed additions that
    /// need no exclusion, and a GC generation change in between abandons the refresh.
    fn refresh_state_cache_inner(&mut self, hold_lock: bool) -> Result<(), WorldError> {
        let held = if hold_lock {
            Some(WorldLockGuard::acquire(&self.root)?)
        } else {
            drop(WorldLockGuard::acquire(&self.root)?);
            None
        };
        self.sync_gc_epoch()?;
        let Some(net) = self.network.as_ref() else {
            return Err(WorldError::NetworkError("world has no network".into()));
        };
        net.persist_state()?;
        let key = self.validity_key_for(net);
        let root = net.state_header(key.clone()).write(net.state_store());
        if self.crash_injector == Some(CrashPoint::SidecarBeforeFlush) {
            return Err(WorldError::InjectedCrash(CrashPoint::SidecarBeforeFlush));
        }
        durable::flush(&self.node_store)?;
        let _relock = match held {
            Some(_) => None,
            None => Some(WorldLockGuard::acquire(&self.root)?),
        };
        if !self.nothing_collected()? {
            return Err(WorldError::StaleSession(
                "garbage collection ran while the state cache was written".into(),
            ));
        }
        let disk_head = self.read_disk_head()?;
        let Some(revision_digest) = self.current_revision_digest else {
            return Err(WorldError::CorruptedHead(
                "no current revision digest".into(),
            ));
        };
        if disk_head != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: self.current_revision,
                current: disk_head,
            });
        }
        let cache = StateCache {
            revision_seq: self.current_revision,
            revision_digest,
            validity_key_digest: key.digest(),
            network_state_root: root,
        };
        cache.write_tmp(&self.paths.state_cache_tmp())?;
        if self.crash_injector == Some(CrashPoint::SidecarAfterFlushBeforeRename) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::SidecarAfterFlushBeforeRename,
            ));
        }
        fs::rename(self.paths.state_cache_tmp(), self.paths.state_cache_file())?;
        durable::full(&self.root)?;
        if self.crash_injector == Some(CrashPoint::SidecarAfterRename) {
            return Err(WorldError::InjectedCrash(CrashPoint::SidecarAfterRename));
        }
        Ok(())
    }

    pub fn set_crash_point(&mut self, cp: Option<CrashPoint>) {
        self.crash_injector = cp;
    }

    pub fn current_revision(&self) -> u64 {
        self.current_revision
    }

    pub fn current_revision_digest(&self) -> Option<Digest> {
        self.current_revision_digest
    }

    pub fn manifest(&self) -> &WorldManifest {
        &self.manifest
    }

    fn read_disk_head(&self) -> Result<u64, WorldError> {
        read_head_line(&self.paths).map(|(seq, _)| seq)
    }

    /// Read a record by key from a relation.
    pub fn get(&self, relation: &str, key: &WorldKey) -> Result<Option<WorldTuple>, WorldError> {
        let trie = self
            .relations
            .get(relation)
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_string()))?;
        let val = trie.get_with_store(key, &self.node_store)?;
        Ok(val)
    }

    /// Collect every matching primary key. For bounded memory, use the paged API.
    /// `indexed_value` must be produced by [`encode_secondary_key`].
    pub fn query_secondary_index(
        &self,
        relation: &str,
        index_field: &str,
        indexed_value: &WorldKey,
    ) -> Result<Vec<WorldKey>, WorldError> {
        let mut keys = Vec::new();
        let mut cursor = None;
        loop {
            let page = self.query_secondary_index_page(
                relation,
                index_field,
                indexed_value,
                cursor.as_ref(),
                1024,
            )?;
            keys.extend(page.keys);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(keys);
            }
        }
    }

    /// Read a bounded page using an explicitly encoded secondary key.
    /// A continuation from an earlier revision is rejected; pin a snapshot to page
    /// across concurrent commits without changing the result set.
    pub fn query_secondary_index_page(
        &self,
        relation: &str,
        index_field: &str,
        indexed_value: &WorldKey,
        cursor: Option<&SecondaryIndexCursor>,
        limit: usize,
    ) -> Result<SecondaryIndexPage, WorldError> {
        let revision = self
            .current_revision_digest
            .ok_or_else(|| WorldError::CorruptedHead("current revision digest missing".into()))?;
        secondary_index_page(
            &self.secondary_indexes,
            &self.node_store,
            revision,
            (relation, index_field, indexed_value),
            cursor,
            limit,
        )
    }

    /// Evaluate a batch over the current snapshot without publishing it.
    pub fn preview_batch(&self, batch: &WorldBatch) -> Result<WorldNetwork, WorldError> {
        if batch.expected_base_revision != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: batch.expected_base_revision,
                current: self.current_revision,
            });
        }
        let mut network = self
            .network
            .clone()
            .ok_or_else(|| WorldError::InvalidSchema("world has no executable program".into()))?;
        let ops = batch.validate_and_normalize()?;
        for op in &ops {
            if !self.manifest.relations.contains_key(op.relation()) {
                return Err(WorldError::UnknownRelation(op.relation().to_owned()));
            }
        }
        brix_lower::l3_v2::with_eval_stack(|| {
            let lookup = |relation: &str, key: &WorldKey| self.get(relation, key);
            network.apply_ops_staged_view(
                &ops,
                &super::network::NetworkLimits::default(),
                Some(&lookup),
            )
        })
        .ok_or_else(|| {
            WorldError::NetworkError("could not run batch preview evaluator".into())
        })??;
        Ok(network)
    }

    /// Apply a transactional mutation batch.
    pub fn apply_batch(&mut self, batch: WorldBatch) -> Result<RevisionReceipt, WorldError> {
        self.apply_batch_bounded(batch, None)
    }

    /// Apply a transactional mutation batch with explicit execution resource bounds.
    pub fn apply_batch_bounded(
        &mut self,
        batch: WorldBatch,
        limits: Option<&super::network::NetworkLimits>,
    ) -> Result<RevisionReceipt, WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        let _lock = WorldLockGuard::acquire_wait(&self.root, COMMIT_LOCK_WAIT)?;
        self.sync_gc_epoch()?;
        self.apply_batch_locked(batch, limits, None)
    }

    fn apply_batch_locked(
        &mut self,
        mut batch: WorldBatch,
        limits: Option<&super::network::NetworkLimits>,
        transition_digest: Option<Digest>,
    ) -> Result<RevisionReceipt, WorldError> {
        // Check the actual publication path before writing artifacts. The
        // public in-memory manifest cannot authorize an on-disk managed world.
        let manifest_digest = match transition_digest {
            Some(_) => {
                if self.root != self.paths.root
                    || self
                        .transition_writer_lock
                        .as_ref()
                        .is_none_or(|(root, _)| root != &self.root)
                {
                    return Err(WorldError::TransitionWriteRequired);
                }
                let manifest = WorldManifest::from_transition_json(&read_managed_json(
                    &self.paths.world_json(),
                )?)?;
                let digest = manifest.digest();
                if self.manifest.digest() != digest || self.network.is_some() {
                    return Err(WorldError::InvalidSchema(
                        "managed writer parameters differ from its on-disk world".into(),
                    ));
                }
                Some(digest)
            }
            None => {
                require_legacy_manifest(&self.paths.world_json())?;
                None
            }
        };
        let commit_started = Instant::now();
        let io_before = self
            .network
            .as_ref()
            .and_then(|n| n.state_store().io_stats());
        let mut phases: Vec<(&'static str, f64)> = Vec::with_capacity(10);
        let mut phase_started = Instant::now();
        macro_rules! phase {
            ($name:expr) => {{
                phases.push(($name, ms_since(phase_started)));
                phase_started = Instant::now();
            }};
        }

        // Verify disk HEAD matches in-memory current_revision
        let disk_head = self.read_disk_head()?;
        if disk_head != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: batch.expected_base_revision,
                current: disk_head,
            });
        }

        if transition_digest.is_some() {
            let digest = self
                .current_revision_digest
                .ok_or_else(|| WorldError::CorruptedHead("managed HEAD digest missing".into()))?;
            let expected = format!("{disk_head} {}\n", digest.to_hex());
            if fs::read(self.paths.head())? != expected.as_bytes() {
                return Err(WorldError::CorruptedHead(
                    "managed HEAD digest mismatch".into(),
                ));
            }
        }

        // 1. Check idempotency key
        let batch_digest = batch.digest();
        let (committed, committed_transition) = if transition_digest.is_some() {
            match self.transition_lookup(&batch.idempotency_key)? {
                Some(record) => (
                    Some(CommittedBatchInfo {
                        seq: record.seq,
                        revision_digest: record.revision_digest,
                        batch_digest: record.batch_digest,
                    }),
                    record.transition_digest,
                ),
                None => (None, None),
            }
        } else {
            (self.committed_info(&batch.idempotency_key)?, None)
        };
        if let Some(info) = committed {
            if info.batch_digest == Some(batch_digest) && committed_transition == transition_digest
            {
                if let Some(digest) = transition_digest {
                    require_transition_record(&self.paths, info.seq, digest)?;
                }
                return Ok(RevisionReceipt {
                    revision_seq: info.seq,
                    revision_digest: info.revision_digest,
                    idempotency_key: batch.idempotency_key,
                    is_idempotent_replay: true,
                    changed_keys_count: 0,
                    objects_written: 0,
                });
            } else {
                return Err(WorldError::IdempotencyConflict {
                    key: batch.idempotency_key,
                    reason: "idempotency key reused with different batch payload".to_string(),
                });
            }
        }

        // 2. Validate expected base revision
        if batch.expected_base_revision != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: batch.expected_base_revision,
                current: self.current_revision,
            });
        }

        if let Some(digest) = transition_digest {
            let successor = self
                .current_revision
                .checked_add(1)
                .ok_or(WorldError::BudgetExhausted)?;
            require_transition_record(&self.paths, successor, digest)?;
        }

        // 3. Normalize operations and reject conflicting duplicate operations
        let normalized_ops = batch.take_normalized_operations()?;

        let mut chunk_run = ChunkRun::single();
        let mut operator_work = 0;
        let mut matches = 0;
        let mut expressions_evaluated = 0;
        let mut cost_profile = None;
        // Stage operator network updates and deliberation if network is present
        let (staged_network, decision_root, decision_delta_digest, decision_delta_body) =
            if let Some(ref net) = self.network {
                let mut sn = net.clone();
                phase!("clone_network");
                // Pre-batch facts for a network that keeps no copy of its own.
                let base_relations = &self.relations;
                let base_store = &self.node_store;
                let hydrated_budget = self
                    .manifest
                    .apply_hydrated_bytes
                    .unwrap_or(DEFAULT_APPLY_HYDRATED_BYTES);
                // Enter the evaluator's guarded stack once for the complete
                // staged batch. Otherwise each scalar expression with helpers
                // in scope spawns its own evaluation thread. Keep this before
                // publication, and construct the borrowed lookup on the worker
                // rather than requiring every public BaseLookup to be Sync.
                let (sn_applied, delta_report, run) =
                    brix_lower::l3_v2::with_eval_stack(|| {
                        let lookup = |rel: &str,
                                      key: &WorldKey|
                         -> Result<Option<WorldTuple>, WorldError> {
                            let trie = base_relations
                                .get(rel)
                                .ok_or_else(|| WorldError::UnknownRelation(rel.to_string()))?;
                            Ok(trie.get_with_store(key, base_store)?)
                        };
                        apply_ops_chunked(
                            sn,
                            net,
                            &normalized_ops,
                            limits,
                            &lookup,
                            self.chunk_policy.as_ref(),
                            hydrated_budget,
                            self.crash_injector,
                        )
                    })
                    .ok_or_else(|| {
                        WorldError::NetworkError(
                            "Unknown(EvaluationFault): the bounded world evaluation thread could not run"
                                .into(),
                        )
                    })??;
                sn = sn_applied;
                chunk_run = run;
                operator_work = delta_report.diagnostics.work_units;
                matches = delta_report.diagnostics.matches;
                expressions_evaluated = delta_report.diagnostics.expressions_evaluated;
                cost_profile = Some(CommitCostProfileV1::from_network_and_diagnostics(
                    &sn,
                    &delta_report.diagnostics,
                ));
                phase!("apply_ops");
                if sn.decides.is_empty() {
                    (Some(sn), None, None, None)
                } else {
                    let d_root = Some(sn.decision_root());
                    let body = super::network::encode_decision_delta(
                        &delta_report.settlements,
                        &delta_report.removed_settlements,
                    );
                    let d_delta_digest = Some(Digest::of(Domain::Value, &body));
                    (Some(sn), d_root, d_delta_digest, Some(body))
                }
            } else {
                (None, None, None, None)
            };

        phase!("decision_encode");
        // 4. Stage updates across relations and maintain changed keys
        let mut staged_relations = self.relations.clone();
        let mut staged_secondary_indexes = self.secondary_indexes.clone();
        let mut changed_keys: BTreeMap<String, Vec<WorldKey>> = BTreeMap::new();

        let mut inner_objects_written = 0;
        for op in normalized_ops {
            let rel_name = op.relation().to_string();
            let decl = match self.manifest.relations.get(&rel_name) {
                Some(d) => d,
                None => return Err(WorldError::UnknownRelation(rel_name)),
            };

            let trie = staged_relations
                .get_mut(&rel_name)
                .expect("relation in manifest");

            match op {
                WorldBatchOp::Upsert { key, tuple, .. } => {
                    let current_val = trie.get_with_store(&key, &self.node_store)?;
                    if current_val.as_ref() == Some(&tuple) {
                        // Value is identical: no-op!
                        continue;
                    }

                    // Update secondary indexes if any
                    for idx in &decl.secondary_indexes {
                        let sec_name = format!("{}:{}", rel_name, idx);
                        if let Some(sec_trie) = staged_secondary_indexes.get_mut(&sec_name) {
                            let old_field_opt = match &current_val {
                                Some(old_t) => {
                                    Some(extract_indexed_field(&rel_name, decl, idx, old_t)?)
                                }
                                None => None,
                            };
                            let new_field = extract_indexed_field(&rel_name, decl, idx, &tuple)?;

                            // Skip maintenance when projected key is unchanged!
                            if old_field_opt.as_ref() == Some(&new_field) {
                                continue;
                            }

                            // 1. If old field exists, remove key from old customer's set
                            if let Some(old_val) = old_field_opt {
                                let old_k = encode_secondary_key(&old_val);
                                if let Some(old_set_tuple) =
                                    sec_trie.get_with_store(&old_k, &self.node_store)?
                                {
                                    if old_set_tuple.as_bytes().len() == 32 {
                                        let mut d = [0u8; 32];
                                        d.copy_from_slice(old_set_tuple.as_bytes());
                                        let old_digest = Digest::from_bytes(d);
                                        let old_set =
                                            TrieMap::<WorldKey, WorldTuple>::from_root_digest(
                                                old_digest, 0,
                                            );
                                        let (next_old_set, _) =
                                            old_set.remove_with_store(&key, &self.node_store)?;
                                        inner_objects_written +=
                                            next_old_set.persist_to_store(&mut self.node_store);

                                        let empty_d = Digest::of(
                                            brix_canon::Domain::Value,
                                            b"brix:trie:empty:v1",
                                        );
                                        if next_old_set.is_empty()
                                            || next_old_set.root_digest() == empty_d
                                        {
                                            let (next_sec, _) = sec_trie
                                                .remove_with_store(&old_k, &self.node_store)?;
                                            *sec_trie = next_sec;
                                        } else {
                                            let next_set_root = next_old_set.root_digest();
                                            let (next_sec, _) = sec_trie.insert_with_store(
                                                old_k,
                                                WorldTuple::new(next_set_root.as_bytes().to_vec()),
                                                &self.node_store,
                                            )?;
                                            *sec_trie = next_sec;
                                        }
                                    }
                                }
                            }

                            // 2. Insert key into new customer's set
                            let new_k = encode_secondary_key(&new_field);
                            let current_set =
                                match sec_trie.get_with_store(&new_k, &self.node_store)? {
                                    Some(set_tuple) if set_tuple.as_bytes().len() == 32 => {
                                        let mut d = [0u8; 32];
                                        d.copy_from_slice(set_tuple.as_bytes());
                                        let digest = Digest::from_bytes(d);
                                        TrieMap::<WorldKey, WorldTuple>::from_root_digest(digest, 0)
                                    }
                                    _ => TrieMap::<WorldKey, WorldTuple>::new(),
                                };
                            let (next_set, _) = current_set.insert_with_store(
                                key.clone(),
                                WorldTuple::new(vec![]),
                                &self.node_store,
                            )?;
                            inner_objects_written +=
                                next_set.persist_to_store(&mut self.node_store);
                            let next_set_root = next_set.root_digest();
                            let (next_sec, _) = sec_trie.insert_with_store(
                                new_k,
                                WorldTuple::new(next_set_root.as_bytes().to_vec()),
                                &self.node_store,
                            )?;
                            *sec_trie = next_sec;
                        }
                    }

                    let (next_trie, _) =
                        trie.insert_with_store(key.clone(), tuple, &self.node_store)?;
                    *trie = next_trie;
                    changed_keys.entry(rel_name).or_default().push(key);
                }
                WorldBatchOp::Remove { key, .. } => {
                    let current_val = trie.get_with_store(&key, &self.node_store)?;
                    if current_val.is_none() {
                        // Key does not exist: no-op!
                        continue;
                    }

                    if let Some(ref old_t) = current_val {
                        for idx in &decl.secondary_indexes {
                            let sec_name = format!("{}:{}", rel_name, idx);
                            if let Some(sec_trie) = staged_secondary_indexes.get_mut(&sec_name) {
                                let old_val = extract_indexed_field(&rel_name, decl, idx, old_t)?;
                                let old_k = encode_secondary_key(&old_val);
                                if let Some(old_set_tuple) =
                                    sec_trie.get_with_store(&old_k, &self.node_store)?
                                {
                                    if old_set_tuple.as_bytes().len() == 32 {
                                        let mut d = [0u8; 32];
                                        d.copy_from_slice(old_set_tuple.as_bytes());
                                        let old_digest = Digest::from_bytes(d);
                                        let old_set =
                                            TrieMap::<WorldKey, WorldTuple>::from_root_digest(
                                                old_digest, 0,
                                            );
                                        let (next_old_set, _) =
                                            old_set.remove_with_store(&key, &self.node_store)?;
                                        inner_objects_written +=
                                            next_old_set.persist_to_store(&mut self.node_store);

                                        let empty_d = Digest::of(
                                            brix_canon::Domain::Value,
                                            b"brix:trie:empty:v1",
                                        );
                                        if next_old_set.is_empty()
                                            || next_old_set.root_digest() == empty_d
                                        {
                                            let (next_sec, _) = sec_trie
                                                .remove_with_store(&old_k, &self.node_store)?;
                                            *sec_trie = next_sec;
                                        } else {
                                            let next_set_root = next_old_set.root_digest();
                                            let (next_sec, _) = sec_trie.insert_with_store(
                                                old_k,
                                                WorldTuple::new(next_set_root.as_bytes().to_vec()),
                                                &self.node_store,
                                            )?;
                                            *sec_trie = next_sec;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let (next_trie, _) = trie.remove_with_store(&key, &self.node_store)?;
                    *trie = next_trie;
                    changed_keys.entry(rel_name).or_default().push(key);
                }
            }
        }

        phase!("stage_base");
        // 5. Persist modified trie nodes to node store
        let mut objects_written = inner_objects_written + chunk_run.objects;
        for trie in staged_relations.values() {
            objects_written += trie.persist_to_store(&mut self.node_store);
        }
        let mut secondary_index_roots = BTreeMap::new();
        for (sec_name, trie) in &staged_secondary_indexes {
            objects_written += trie.persist_to_store(&mut self.node_store);
            secondary_index_roots.insert(sec_name.clone(), trie.root_digest());
        }

        phase!("persist_base");
        // Crash injection seam: base objects written, no network object yet.
        if self.crash_injector == Some(CrashPoint::AfterBaseObjectsBeforeNetworkObjects) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::AfterBaseObjectsBeforeNetworkObjects,
            ));
        }
        // Persist the settled-decision trie's own nodes (ADR-0046 P6 G2,
        // decided 2026-10-04): previously only its root digest reached the
        // revision record, so historical settlements could not be read back
        // without replaying every base record. Same persistence seam as the
        // relation/secondary-index tries above — same crash-recovery story.
        if let Some(ref sn) = staged_network {
            // Operator state, derived relations, the candidate frontier and the settled
            // decision trie, through the one state store (same pack, same flush).
            objects_written += sn.persist_state()?;
        }
        phase!("persist_state");
        // The header that makes the persisted network state restorable, written in the
        // same pack as everything it names and flushed with it, before HEAD can move.
        let network_state_root = staged_network.as_ref().map(|sn| {
            objects_written += 1;
            sn.state_header(self.validity_key_for(sn))
                .write(sn.state_store())
        });

        let new_seq = self.current_revision + 1;
        // 6. Assemble revision record
        let mut relation_roots = BTreeMap::new();
        let mut relation_cardinalities = BTreeMap::new();
        for (rel, trie) in &staged_relations {
            relation_roots.insert(rel.clone(), trie.root_digest());
            relation_cardinalities.insert(rel.clone(), trie.len());
        }

        let new_revision = WorldRevision::new(
            new_seq,
            iso_now(),
            self.current_revision,
            &batch.idempotency_key,
            Some(batch_digest),
            self.manifest
                .program_required
                .then_some(self.manifest.program_digest),
            self.current_revision_digest,
            relation_roots,
            relation_cardinalities,
            secondary_index_roots,
            decision_root,
            changed_keys.clone(),
            SettlementStatus::Committed,
            decision_delta_digest,
        )
        .bind_exec_profile(self.exec_profile.as_ref().map(ExecProfileV1::digest));
        let new_revision = match network_state_root {
            Some(root) => new_revision.with_network_state_root(root),
            None => new_revision,
        };
        let new_revision = match manifest_digest {
            Some(manifest) => new_revision.bind_transition(manifest, transition_digest),
            None => new_revision,
        };

        // The idempotency index with this commit's key, its nodes written into the same pack
        // and flushed with everything else. Staged on a copy: it replaces the session's only
        // once the commit is published. (The revision digest does not depend on the flush.)
        let mut next_idempotency = self.idempotency.clone();
        if transition_digest.is_none() {
            next_idempotency.record(
                &batch.idempotency_key,
                CommittedBatchInfo {
                    seq: new_seq,
                    revision_digest: new_revision.revision_digest,
                    batch_digest: Some(batch_digest),
                },
                &self.node_store,
            );
            objects_written += next_idempotency.stage(&mut self.node_store);
        }

        phase!("state_header");
        // Crash injection seam: every object written, none flushed.
        if self.crash_injector == Some(CrashPoint::AfterNetworkObjectsBeforeFlush) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::AfterNetworkObjectsBeforeFlush,
            ));
        }

        // Crash injection seam 1
        if self.crash_injector == Some(CrashPoint::BeforeObjectsFsync) {
            return Err(WorldError::InjectedCrash(CrashPoint::BeforeObjectsFsync));
        }

        // Fsync newly written objects
        durable::flush_soon(&self.node_store)?;
        phase!("flush");

        // Crash injection seam 2
        if self.crash_injector == Some(CrashPoint::AfterObjectsFsyncBeforeRevisionFsync) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::AfterObjectsFsyncBeforeRevisionFsync,
            ));
        }

        // Write the decision-delta body durably BEFORE the revision record
        // (ADR-0046 P6 G2/G3, decided 2026-10-04): tmp-write, fsync, rename —
        // the same atomic-write discipline as the revision record itself, one
        // step earlier in the publication order. An uncommitted attempt may
        // leave an orphaned `{seq}.decisions` file; harmless, since nothing
        // ever reads one without the matching revision record's digest.
        if let Some(ref body) = decision_delta_body {
            let tmp_delta_file = self.paths.decision_delta_tmp_file(new_seq);
            fs::write(&tmp_delta_file, body)?;
            durable::soon(&tmp_delta_file)?;
            fs::rename(&tmp_delta_file, self.paths.decision_delta_file(new_seq))?;
        }

        if self.crash_injector == Some(CrashPoint::AfterDecisionDeltaFsyncBeforeRevisionFsync) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::AfterDecisionDeltaFsyncBeforeRevisionFsync,
            ));
        }
        let rev_json = serde_json::to_vec_pretty(&new_revision.to_json())
            .map_err(|e| WorldError::Json(e.to_string()))?;
        if transition_digest.is_some() {
            check_managed_metadata_size(&rev_json)?;
        }

        let tmp_rev_file = self.paths.revision_tmp_file(new_seq);
        fs::write(&tmp_rev_file, rev_json)?;
        durable::soon(&tmp_rev_file)?;
        fs::rename(&tmp_rev_file, self.paths.revision_file(new_seq))?;
        durable::soon(&self.paths.revisions_dir())?;

        // Durable idempotency receipt (preserved independently across compaction)
        let receipt_info = serde_json::json!({
            "seq": new_seq,
            "idempotency_key": batch.idempotency_key,
            "revision_digest": new_revision.revision_digest.to_hex(),
            "batch_digest": batch_digest.to_hex(),
        });
        let receipt_json = serde_json::to_vec_pretty(&receipt_info)
            .map_err(|e| WorldError::Json(e.to_string()))?;
        let tmp_receipt_file = self.paths.receipt_tmp_file(new_seq);
        fs::write(&tmp_receipt_file, receipt_json)?;
        durable::soon(&tmp_receipt_file)?;
        fs::rename(&tmp_receipt_file, self.paths.receipt_file(new_seq))?;
        durable::soon(&self.paths.receipts_dir())?;

        // Crash injection seam 3
        if self.crash_injector == Some(CrashPoint::AfterRevisionFsyncBeforeHeadRename) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::AfterRevisionFsyncBeforeHeadRename,
            ));
        }

        // 7. Atomically publish HEAD pointer
        let head_content = format!("{} {}\n", new_seq, new_revision.revision_digest.to_hex());
        fs::write(self.paths.head_tmp(), &head_content)?;
        // Everything HEAD is about to name is on the drive by now, so this makes it durable too.
        durable::full(&self.paths.head_tmp())?;
        fs::rename(self.paths.head_tmp(), self.paths.head())?;

        // Crash injection seam 4
        if self.crash_injector == Some(CrashPoint::AfterHeadRenameBeforeDirectoryFsync) {
            return Err(WorldError::InjectedCrash(
                CrashPoint::AfterHeadRenameBeforeDirectoryFsync,
            ));
        }

        // Fsync parent directory
        durable::full(&self.root)?;

        phase!("publish");
        // 8. Update in-memory session state
        let total_changed: usize = changed_keys.values().map(|v| v.len()).sum();
        self.current_revision = new_seq;
        self.current_revision_digest = Some(new_revision.revision_digest);
        self.network_state_root = new_revision.network_state_root;
        // Both were persisted above; keep only (root, len) so the next commit does not
        // re-probe unchanged hydrated siblings and the session does not pin the base copy.
        self.relations = dehydrate_base(staged_relations);
        self.secondary_indexes = dehydrate_base(staged_secondary_indexes);
        if let Some(sn) = staged_network {
            // The commit is already durable: dehydrating must never fail it. On the
            // (unexpected) error keep the hydrated network, which is merely larger.
            self.network = Some(match sn.dehydrated() {
                Ok(d) => d,
                Err(_) => {
                    self.dehydrate_failures += 1;
                    debug_assert!(false, "dehydrate after durable commit failed");
                    sn
                }
            });
        }
        self.idempotency = next_idempotency;
        // Best effort, after the commit is durable (its nodes were flushed above): a failure
        // only leaves the sidecar behind HEAD, which the next open catches up from receipts.
        if transition_digest.is_none() {
            let _ = self
                .idempotency
                .publish(&self.paths, new_seq, new_revision.revision_digest);
        }

        phases.push(("dehydrate", ms_since(phase_started)));
        // Also best effort: it copies nodes and forgets none, and every step of it leaves a
        // store that reads the same. Without it the number of packs grows with every commit.
        let merge_started = Instant::now();
        if !durable::is_scratch(&self.root) {
            if let Ok(Some(_)) = self.node_store.merge_small_packs(&mut |_| Ok(())) {
                phases.push(("merge_packs", ms_since(merge_started)));
            }
        }
        let io_after = self
            .network
            .as_ref()
            .and_then(|n| n.state_store().io_stats());
        let (reads, read_bytes, written_bytes) = match (io_before, io_after) {
            (Some(b), Some(a)) => (
                a.reads.saturating_sub(b.reads),
                a.bytes_read.saturating_sub(b.bytes_read),
                a.bytes_written.saturating_sub(b.bytes_written),
            ),
            _ => (0, 0, 0),
        };
        self.last_commit_profile = Some(CommitProfile {
            phases,
            total_ms: ms_since(commit_started),
            state_node_reads: reads,
            state_bytes_read: read_bytes,
            state_bytes_written: written_bytes,
            chunks: chunk_run.chunks,
            chunk_persist_ms: chunk_run.persist_ms,
            chunk_fallback: chunk_run.fallback,
            operator_work,
            matches,
            expressions_evaluated,
            cost_profile,
        });
        Ok(RevisionReceipt {
            revision_seq: new_seq,
            revision_digest: new_revision.revision_digest,
            idempotency_key: batch.idempotency_key,
            is_idempotent_replay: false,
            changed_keys_count: total_changed,
            objects_written,
        })
    }

    /// Pin an immutable read snapshot at revision `seq`.
    pub fn pin_revision(&self, seq: u64) -> Result<WorldSnapshot, WorldError> {
        if seq > self.current_revision {
            return Err(WorldError::RevisionNotFound(seq));
        }
        let rev_file = self.paths.revision_file(seq);
        if !rev_file.exists() {
            return Err(WorldError::RevisionNotFound(seq));
        }
        // History a `--keep-revisions` GC dropped is not damage: say so.
        if self.is_compacted(seq) {
            return Err(WorldError::RevisionCompacted(seq));
        }
        let rev = read_revision_file(&self.paths, seq, &self.manifest)?;
        if rev.seq != seq {
            return Err(WorldError::InvalidSchema(format!(
                "revision file {seq} contains revision {}",
                rev.seq
            )));
        }
        if self.manifest.program_required
            && !rev.program_digest.is_some_and(|digest| {
                digest == self.genesis_program_digest
                    || (seq != 0 && self.paths.archived_program_file(digest).is_file())
            })
        {
            return Err(WorldError::InvalidSchema(format!(
                "revision {seq} is not bound to the world's executable program digest"
            )));
        }

        let mut relations = BTreeMap::new();
        for name in self.manifest.relations.keys() {
            let root_digest = rev.relation_roots.get(name).copied();
            let card = rev.relation_cardinalities.get(name).copied().unwrap_or(0);
            match root_digest {
                Some(digest) => {
                    relations.insert(name.clone(), TrieMap::from_root_digest(digest, card));
                }
                None => {
                    relations.insert(name.clone(), TrieMap::new());
                }
            }
        }

        let mut secondary_indexes = BTreeMap::new();
        for (sec_name, &digest) in &rev.secondary_index_roots {
            secondary_indexes.insert(sec_name.clone(), TrieMap::from_root_digest(digest, 0));
        }

        Ok(WorldSnapshot {
            world_id: self.manifest.world_id.clone(),
            revision: rev,
            relations,
            secondary_indexes,
            node_store: self.node_store.clone(),
        })
    }

    /// Whether a `--keep-revisions` GC dropped what revision `seq` held. Another handle may have
    /// pinned it since this one was opened.
    fn is_compacted(&self, seq: u64) -> bool {
        let floor = super::gc::read_gc_floor(&self.paths);
        seq != 0
            && seq < floor
            // HEAD is always kept, so a floor above it is damaged.
            && self.read_disk_head().is_ok_and(|head| floor <= head)
            && !self.pins.checkpoint_pins().contains(&seq)
            && !super::gc::read_pins(&self.paths).is_ok_and(|pins| pins.contains(&seq))
    }

    /// Pin a revision for an active reader, returning an opaque pin handle ID.
    pub fn pin_reader(&mut self, seq: u64) -> Result<u64, WorldError> {
        if seq > self.current_revision || !self.paths.revision_file(seq).exists() {
            return Err(WorldError::RevisionNotFound(seq));
        }
        Ok(self.pins.pin_reader(seq))
    }

    /// Release an active reader pin.
    pub fn unpin_reader(&mut self, pin_id: u64) -> bool {
        self.pins.unpin_reader(pin_id)
    }

    fn persist_pins(&self) -> Result<(), WorldError> {
        super::gc::write_pins(&self.paths, self.pins.checkpoint_pins())
    }

    /// Pin a revision as an audit checkpoint or evidence anchor.
    pub fn pin_checkpoint(&mut self, seq: u64) -> Result<(), WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        // Other handles pin too, and a GC may be running.
        let _lock = WorldLockGuard::acquire_wait(&self.root, COMMIT_LOCK_WAIT)?;
        self.pins.checkpoint_pins = super::gc::read_pins(&self.paths)?;
        if seq > self.current_revision || !self.paths.revision_file(seq).exists() {
            return Err(WorldError::RevisionNotFound(seq));
        }
        if self.is_compacted(seq) {
            return Err(WorldError::RevisionCompacted(seq));
        }
        if !self.pins.checkpoint_pins.insert(seq) {
            return Ok(());
        }
        let saved = self.persist_pins();
        if saved.is_err() {
            self.pins.checkpoint_pins.remove(&seq);
        }
        saved
    }

    /// Release a checkpoint pin. False if there was none or it could not be released.
    pub fn unpin_checkpoint(&mut self, seq: u64) -> bool {
        if self.read_only || require_legacy_manifest(&self.paths.world_json()).is_err() {
            return false;
        }
        let Ok(_lock) = WorldLockGuard::acquire_wait(&self.root, COMMIT_LOCK_WAIT) else {
            return false;
        };
        let Ok(pins) = super::gc::read_pins(&self.paths) else {
            return false;
        };
        self.pins.checkpoint_pins = pins;
        if !self.pins.unpin_checkpoint(seq) {
            return false;
        }
        let saved = self.persist_pins().is_ok();
        if !saved {
            self.pins.pin_checkpoint(seq);
        }
        saved
    }

    /// Check whether a revision is currently protected from compaction.
    pub fn is_revision_pinned(&self, seq: u64) -> bool {
        seq == 0 || seq == self.current_revision || self.pins.is_pinned(seq)
    }

    /// Measure total retained history bytes across all revision records and decision deltas.
    pub fn measure_retained_bytes(&self) -> Result<u64, WorldError> {
        let mut total_bytes = 0u64;
        let rev_dir = self.paths.revisions_dir();
        if rev_dir.exists() {
            for entry in fs::read_dir(&rev_dir)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    total_bytes += entry.metadata()?.len();
                }
            }
        }
        Ok(total_bytes)
    }

    /// Compact historical revision logs up to `up_to_seq` (inclusive), skipping pinned revisions.
    ///
    /// HEAD, the pins and the records they name are checked first. If this is cut off, `gc`
    /// takes the records that are gone already for lost and stops, until this ran again.
    pub fn compact_history(&mut self, up_to_seq: u64) -> Result<CompactionReport, WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        let _lock = WorldLockGuard::acquire(&self.root)?;
        let history = super::gc::History::read(&self.paths)?;
        let mut given_up = super::gc::GivenUp::read(&self.paths, &history.head)?;
        if history.head.seq < self.current_revision {
            return Err(WorldError::CorruptedHead(format!(
                "HEAD names revision {}, but this session has read revision {}",
                history.head.seq, self.current_revision
            )));
        }
        self.pins.checkpoint_pins = history.pins;
        let mut report = CompactionReport::default();
        let mut gone = std::collections::BTreeSet::new();
        let limit = up_to_seq.min(self.current_revision);
        let removed = self.remove_records(limit, &mut report, &mut gone);
        // GC takes a record that is missing for a loss, unless it is noted here. So only what is
        // gone for good is noted, also when a later one could not be removed.
        let before = given_up.records.len();
        given_up.records.extend(gone);
        if given_up.records.len() > before {
            durable::full(&self.paths.revisions_dir())?;
            given_up.write(&self.paths, &history.head)?;
        }
        removed?;
        Ok(report)
    }

    /// Remove the records up to `limit` that nothing protects, and add those that are gone
    /// afterwards to `gone`.
    fn remove_records(
        &self,
        limit: u64,
        report: &mut CompactionReport,
        gone: &mut std::collections::BTreeSet<u64>,
    ) -> Result<(), WorldError> {
        // How many bytes went, or `None` if there was no such file.
        let remove = |path: PathBuf| match fs::metadata(&path) {
            Ok(meta) => fs::remove_file(&path).map(|()| Some(meta.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        for seq in 1..=limit {
            if self.is_revision_pinned(seq) {
                report.pinned_revisions.insert(seq);
                report.revisions_retained += 1;
                continue;
            }
            let record = remove(self.paths.revision_file(seq))?;
            gone.insert(seq);
            report.bytes_reclaimed += record.unwrap_or(0);
            let delta = remove(self.paths.decision_delta_file(seq));
            report.bytes_reclaimed += delta.as_ref().map_or(0, |bytes| bytes.unwrap_or(0));
            if record.is_some() || matches!(delta, Ok(Some(_))) {
                report.revisions_reclaimed += 1;
            }
            delta?;
        }
        Ok(())
    }

    /// Paginate records from a relation.
    pub fn query_page(
        &self,
        relation: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<QueryPage, WorldError> {
        let current_digest = self
            .current_revision_digest
            .ok_or_else(|| WorldError::CorruptedHead("current revision digest missing".into()))?;
        let trie = self
            .relations
            .get(relation)
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_string()))?;

        let parsed_cursor = match cursor {
            Some(token) => {
                let qc = QueryCursor::from_token(token)?;
                if qc.kind == QueryCursorKind::Versioned
                    && (qc.world_id != self.manifest.world_id
                        || qc.revision != current_digest
                        || qc.relation != relation
                        || qc.ordering != "canonical")
                {
                    return Err(WorldError::InvalidCursor(
                        "query cursor scope mismatch".into(),
                    ));
                }
                match qc.position {
                    QueryCursorPosition::Hamt { hash, key } => Some((hash, key)),
                    QueryCursorPosition::Offset(_) => {
                        return Err(WorldError::InvalidCursor(
                            "query cursor ordering mismatch (offset cursor on hamt relation)"
                                .into(),
                        ));
                    }
                }
            }
            None => None,
        };

        let (entries, next_pos) = trie.iter_page_with_store(
            parsed_cursor.as_ref().map(|(h, k)| (h, k)),
            limit,
            &self.node_store,
        )?;

        let next_cursor = next_pos.map(|(hash, key)| {
            QueryCursor::new_hamt(&self.manifest.world_id, current_digest, relation, hash, key)
                .to_token()
        });
        let has_more = next_cursor.is_some();

        Ok(QueryPage {
            relation: relation.to_string(),
            entries,
            next_cursor,
            has_more,
        })
    }

    /// Number of active typed rows in an input or derived relation, without scanning it.
    pub fn relation_row_count(&self, relation: &str) -> Option<usize> {
        self.relations
            .get(relation)
            .map(TrieMap::len)
            .or_else(|| self.network.as_ref()?.derived_row_count(relation))
    }

    /// Read bounded pages from a derived relation's typed output index.
    ///
    /// The order is deterministic for the pinned revision and differs from the
    /// legacy tuple-record order exposed by `query_derived_page`.
    pub fn query_derived_trie_page(
        &self,
        relation: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<QueryPage, WorldError> {
        use super::state_codec::StateCodec;
        use super::state_store::PageCursor;

        let revision = self
            .current_revision_digest
            .ok_or_else(|| WorldError::CorruptedHead("current revision digest missing".into()))?;
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_owned()))?;
        if limit == 0 {
            return Err(WorldError::InvalidSchema(
                "query page limit must be positive".into(),
            ));
        }
        let position = cursor
            .map(|token| {
                let cursor = QueryCursor::from_token(token)?;
                if cursor.kind != QueryCursorKind::Versioned
                    || cursor.world_id != self.manifest.world_id
                    || cursor.revision != revision
                    || cursor.relation != relation
                    || cursor.ordering != QueryCursor::DERIVED_TRIE_ORDER
                {
                    return Err(WorldError::InvalidCursor(
                        "query cursor scope mismatch".into(),
                    ));
                }
                let QueryCursorPosition::Hamt { hash, key } = cursor.position else {
                    return Err(WorldError::InvalidCursor("expected trie cursor".into()));
                };
                let key = super::network::IntermediateTuple::state_from_bytes(key.as_bytes())
                    .map_err(|error| WorldError::InvalidCursor(error.to_string()))?;
                Ok(PageCursor { hash, key })
            })
            .transpose()?;

        let (rows, next) = network.derived_rows_page(relation, position.as_ref(), limit)?;
        let entries = rows
            .into_iter()
            .map(|row| {
                let key = super::network::distinct_row_output_key(&row);
                (key, row.to_tuple_record().to_tuple())
            })
            .collect();
        let next_cursor = next.map(|cursor| {
            QueryCursor::new_derived_trie(
                &self.manifest.world_id,
                revision,
                relation,
                cursor.hash,
                WorldKey::new(cursor.key.state_bytes()),
            )
            .to_token()
        });
        Ok(QueryPage {
            relation: relation.into(),
            entries,
            has_more: next_cursor.is_some(),
            next_cursor,
        })
    }

    /// Query the rows whose declared validity interval contains `as_of` UTC
    /// epoch seconds. The exact filtered count is computed in the same scan.
    pub fn query_as_of(
        &self,
        sequence: u64,
        relation: &str,
        as_of: i64,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<(QueryPage, usize), WorldError> {
        let network = self
            .network
            .as_ref()
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_owned()))?;
        let snapshot = self.pin_revision(sequence)?;
        let historical_program = self.historical_program_network(&snapshot)?;
        let metadata = historical_program.as_ref().unwrap_or(network);
        let validity = metadata
            .dag
            .relation_valid_time
            .get(relation)
            .ok_or_else(|| {
                WorldError::InvalidSchema(format!(
                    "relation '{relation}' has no declared validity interval"
                ))
            })?;
        let digest = snapshot.revision_digest();
        let scoped_relation = format!("as-of/{as_of}/{relation}");
        let offset = if let Some(token) = cursor {
            let cursor = QueryCursor::from_token(token)?;
            match cursor.position {
                QueryCursorPosition::Offset(offset)
                    if cursor.kind == QueryCursorKind::Versioned
                        && cursor.world_id == self.manifest.world_id
                        && cursor.revision == digest
                        && cursor.relation == scoped_relation =>
                {
                    offset
                }
                _ => {
                    return Err(WorldError::InvalidCursor(
                        "as-of cursor scope mismatch".into(),
                    ))
                }
            }
        } else {
            0
        };

        let schemas = &metadata.dag.relation_schemas[relation];
        let empty_nominal = BTreeMap::new();
        let nominal = metadata
            .program_env
            .as_ref()
            .map(|env| &*env.schemas)
            .unwrap_or(&empty_nominal);
        let mut matched = 0usize;
        let mut entries = Vec::new();
        let mut consider = |key, tuple: WorldTuple| -> Result<(), WorldError> {
            let record = TupleRecord::from_tuple(&tuple)?;
            let field = |name: &str| {
                let bytes = record.get(name).ok_or_else(|| {
                    WorldError::InvalidSchema(
                        format!("missing validity field '{relation}.{name}'",),
                    )
                })?;
                Value::from_typed_bytes_with_schemas(bytes, &schemas[name], nominal)
            };
            let Value::Int(from) = field(&validity.from)? else {
                return Err(WorldError::InvalidSchema("invalid valid-from value".into()));
            };
            let until = match validity.until.as_deref() {
                None => None,
                Some(name) => match field(name)? {
                    Value::Int(until) => Some(until),
                    Value::Variant { variant, args, .. }
                        if variant == "None" && args.is_empty() =>
                    {
                        None
                    }
                    Value::Variant { variant, args, .. } if variant == "Some" => {
                        let [Value::Int(until)] = args.as_slice() else {
                            return Err(WorldError::InvalidSchema(
                                "invalid valid-to payload".into(),
                            ));
                        };
                        Some(*until)
                    }
                    _ => return Err(WorldError::InvalidSchema("invalid valid-to value".into())),
                },
            };
            if until.is_some_and(|until| until < from) {
                return Err(WorldError::InvalidSchema(format!(
                    "invalid validity interval in '{relation}' at key {key}"
                )));
            }
            if from <= as_of && until.is_none_or(|until| as_of < until) {
                if matched >= offset && entries.len() < limit {
                    entries.push((key, tuple));
                }
                matched += 1;
            }
            Ok(())
        };

        if snapshot.relations.contains_key(relation) {
            let mut raw_cursor = None;
            loop {
                let raw = snapshot.query_page(relation, raw_cursor.as_deref(), 512)?;
                for (key, tuple) in raw.entries {
                    consider(key, tuple)?;
                }
                let Some(next) = raw.next_cursor else { break };
                raw_cursor = Some(next);
            }
        } else {
            let historical;
            let source = if sequence == self.current_revision {
                network
            } else {
                historical = self.network_at_snapshot(&snapshot, network)?;
                &historical
            };
            let mut raw_cursor = None;
            loop {
                let (rows, next) = source.derived_rows_page(relation, raw_cursor.as_ref(), 512)?;
                for row in rows {
                    let key = super::network::distinct_row_output_key(&row);
                    consider(key, row.to_tuple_record().to_tuple())?;
                }
                if next.is_none() {
                    break;
                }
                raw_cursor = next;
            }
        }
        let next_offset = offset.saturating_add(entries.len());
        let next_cursor = (limit > 0 && next_offset < matched).then(|| {
            QueryCursor::new_offset(
                &self.manifest.world_id,
                digest,
                scoped_relation,
                next_offset,
            )
            .to_token()
        });
        Ok((
            QueryPage {
                relation: relation.into(),
                entries,
                has_more: next_cursor.is_some(),
                next_cursor,
            },
            matched,
        ))
    }

    /// Compile the historical program when its source binding differs from HEAD.
    pub fn historical_program_network(
        &self,
        snapshot: &WorldSnapshot,
    ) -> Result<Option<WorldNetwork>, WorldError> {
        let Some(program) = snapshot.revision.program_digest else {
            return Ok(None);
        };
        if program == self.manifest.program_digest {
            return Ok(None);
        }
        let linked = self.load_linked_program_at_digest(program)?;
        let ordering = self
            .exec_profile
            .as_ref()
            .map(ExecProfileV1::collect_ordering)
            .transpose()?
            .unwrap_or(CollectOrdering::LegacyV1);
        Ok(Some(WorldNetwork::from_program_with_collect_ordering(
            &linked, ordering,
        )?))
    }

    fn network_at_snapshot(
        &self,
        snapshot: &WorldSnapshot,
        active: &WorldNetwork,
    ) -> Result<WorldNetwork, WorldError> {
        let historical = self.historical_program_network(snapshot)?;
        let template = historical.as_ref().unwrap_or(active);
        let mut network = template.clear_data();
        if let Some(root) = snapshot.revision.network_state_root {
            let store = StateStore::from_file(
                self.node_store.clone(),
                state_cache_share(self.node_cache_budget()),
            );
            let program = snapshot
                .revision
                .program_digest
                .unwrap_or(self.manifest.program_digest);
            let key = self.validity_key_for_program(program, template);
            match NetworkStateHeader::load(&store, &root, &key) {
                Ok(Loaded::Header(header)) => {
                    network.attach_state_store(store);
                    network.install_root_references(&header)?;
                    return Ok(network);
                }
                Ok(Loaded::Stale(_)) | Err(WorldError::MissingState(_)) => {
                    // GC may retire an old network header while preserving the base tries.
                }
                Err(error) => return Err(error),
            }
        }
        let mut ops = Vec::new();
        for (relation, trie) in &snapshot.relations {
            if !network.base_relations.contains_key(relation) {
                continue;
            }
            let (entries, _) = trie.iter_page_with_store(None, usize::MAX, &snapshot.node_store)?;
            ops.extend(
                entries
                    .into_iter()
                    .map(|(key, tuple)| WorldBatchOp::Upsert {
                        relation: relation.clone(),
                        key,
                        tuple,
                    }),
            );
        }
        network.apply_ops(&ops)?;
        Ok(network)
    }

    /// Retrieve derived tuples for a relation from the active operator network.
    ///
    /// `Ok(None)` if there is no network or `relation` is not derived; `Err` if persisted
    /// network state cannot be read (missing or corrupt node).
    pub fn get_derived(&self, relation: &str) -> Result<Option<Vec<TupleRecord>>, WorldError> {
        let Some(net) = self.network.as_ref() else {
            return Ok(None);
        };
        if let Some(rows) = net.get_derived_tuples(relation)? {
            return Ok(Some(rows));
        }
        match net
            .derived_relations
            .keys()
            .find(|k| k.ends_with(&format!("::{relation}")))
        {
            Some(k) => net.get_derived_tuples(k),
            None => Ok(None),
        }
    }

    fn get_derived_entries(
        &self,
        relation: &str,
    ) -> Result<Option<Vec<(WorldKey, TupleRecord)>>, WorldError> {
        let Some(net) = self.network.as_ref() else {
            return Ok(None);
        };
        if let Some(rows) = net.get_derived_entries(relation)? {
            return Ok(Some(rows));
        }
        match net
            .derived_relations
            .keys()
            .find(|k| k.ends_with(&format!("::{relation}")))
        {
            Some(k) => net.get_derived_entries(k),
            None => Ok(None),
        }
    }

    /// Query a paged slice of derived tuples from the active operator network.
    pub fn query_derived_page(
        &self,
        relation: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<QueryPage, WorldError> {
        let current_digest = self
            .current_revision_digest
            .ok_or_else(|| WorldError::CorruptedHead("current revision digest missing".into()))?;
        if limit == 0 {
            return Err(WorldError::InvalidSchema(
                "query page limit must be positive".to_string(),
            ));
        }
        let records = self
            .get_derived_entries(relation)?
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_string()))?;

        let offset = match cursor {
            Some(token) => {
                let qc = QueryCursor::from_token(token)?;
                if qc.kind == QueryCursorKind::Versioned
                    && (qc.world_id != self.manifest.world_id
                        || qc.revision != current_digest
                        || qc.relation != relation
                        || qc.ordering != "offset")
                {
                    return Err(WorldError::InvalidCursor(
                        "query cursor scope mismatch".into(),
                    ));
                }
                match qc.position {
                    QueryCursorPosition::Offset(off) => off,
                    QueryCursorPosition::Hamt { .. } => {
                        return Err(WorldError::InvalidCursor(
                            "query cursor ordering mismatch (hamt cursor on derived relation)"
                                .into(),
                        ));
                    }
                }
            }
            None => 0,
        };

        let total = records.len();
        let entries: Vec<(WorldKey, WorldTuple)> = records
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(key, r)| (key, r.to_tuple()))
            .collect();

        let next_offset = offset + entries.len();
        let has_more = next_offset < total;
        let next_cursor = if has_more {
            Some(
                QueryCursor::new_offset(
                    &self.manifest.world_id,
                    current_digest,
                    relation,
                    next_offset,
                )
                .to_token(),
            )
        } else {
            None
        };

        Ok(QueryPage {
            relation: relation.to_string(),
            entries,
            next_cursor,
            has_more,
        })
    }

    /// Retrieve derived tuples for a relation at a specific historical revision `seq`.
    pub fn get_derived_at(
        &self,
        seq: u64,
        relation: &str,
    ) -> Result<Option<Vec<TupleRecord>>, WorldError> {
        if seq == self.current_revision {
            return self.get_derived(relation);
        }
        let snapshot = self.pin_revision(seq)?;
        let Some(network) = self.network.as_ref() else {
            return Ok(None);
        };
        let historical = self.network_at_snapshot(&snapshot, network)?;
        if let Some(rows) = historical.get_derived_tuples(relation)? {
            return Ok(Some(rows));
        }
        let qualified = historical
            .derived_relations
            .keys()
            .find(|k| k.ends_with(&format!("::{relation}")))
            .cloned();
        if let Some(k) = qualified {
            historical.get_derived_tuples(&k)
        } else {
            Ok(None)
        }
    }

    fn get_derived_entries_at(
        &self,
        seq: u64,
        relation: &str,
    ) -> Result<Option<Vec<(WorldKey, TupleRecord)>>, WorldError> {
        if seq == self.current_revision {
            return self.get_derived_entries(relation);
        }
        let snapshot = self.pin_revision(seq)?;
        let Some(network) = self.network.as_ref() else {
            return Ok(None);
        };
        let historical = self.network_at_snapshot(&snapshot, network)?;
        if let Some(rows) = historical.get_derived_entries(relation)? {
            return Ok(Some(rows));
        }
        let qualified = historical
            .derived_relations
            .keys()
            .find(|k| k.ends_with(&format!("::{relation}")))
            .cloned();
        if let Some(k) = qualified {
            historical.get_derived_entries(&k)
        } else {
            Ok(None)
        }
    }

    /// Query a paged slice of derived tuples at a specific historical revision `seq`.
    pub fn query_derived_page_at(
        &self,
        seq: u64,
        relation: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<QueryPage, WorldError> {
        let snapshot = self.pin_revision(seq)?;
        let rev_digest = snapshot.revision_digest();
        if limit == 0 {
            return Err(WorldError::InvalidSchema(
                "query page limit must be positive".to_string(),
            ));
        }
        let records = self
            .get_derived_entries_at(seq, relation)?
            .ok_or_else(|| WorldError::UnknownRelation(relation.to_string()))?;

        let offset = match cursor {
            Some(token) => {
                let qc = QueryCursor::from_token(token)?;
                if qc.kind == QueryCursorKind::Legacy {
                    return Err(WorldError::InvalidCursor(
                        "legacy cursor not accepted for revision-pinned query".into(),
                    ));
                }
                if qc.world_id != self.manifest.world_id
                    || qc.revision != rev_digest
                    || qc.relation != relation
                    || qc.ordering != "offset"
                {
                    return Err(WorldError::InvalidCursor(
                        "query cursor scope mismatch".into(),
                    ));
                }
                match qc.position {
                    QueryCursorPosition::Offset(off) => off,
                    QueryCursorPosition::Hamt { .. } => {
                        return Err(WorldError::InvalidCursor(
                            "query cursor ordering mismatch (hamt cursor on derived relation)"
                                .into(),
                        ));
                    }
                }
            }
            None => 0,
        };

        let total = records.len();
        let entries: Vec<(WorldKey, WorldTuple)> = records
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(key, r)| (key, r.to_tuple()))
            .collect();

        let next_offset = offset + entries.len();
        let has_more = next_offset < total;
        let next_cursor = if has_more {
            Some(
                QueryCursor::new_offset(&self.manifest.world_id, rev_digest, relation, next_offset)
                    .to_token(),
            )
        } else {
            None
        };

        Ok(QueryPage {
            relation: relation.to_string(),
            entries,
            next_cursor,
            has_more,
        })
    }

    /// Retrieve all settled decisions across all decide blocks.
    ///
    /// Served from the settlement checkpoint (one sequential read, plus the decision deltas of
    /// any revisions after it) when a valid one exists, else from the candidate frontier; the
    /// result is identical either way (the checkpoint is a cache, see
    /// [`super::settlement_checkpoint`]). A frontier read, or a read that had to apply a long
    /// tail, leaves a fresh checkpoint behind (best effort) unless `checkpoint_autowrite` is
    /// off, so the next read is fast; commits never write one.
    pub fn all_settlements(
        &self,
    ) -> Result<BTreeMap<String, BTreeMap<String, SettledDecision>>, WorldError> {
        Ok(self.all_settlements_with_source()?.0)
    }

    /// [`Self::all_settlements`] and where it came from: `"none"` (no network or no decide
    /// blocks), `"checkpoint"`, `"checkpoint+tail"` or `"frontier"`.
    #[allow(clippy::type_complexity)]
    pub fn all_settlements_with_source(
        &self,
    ) -> Result<
        (
            BTreeMap<String, BTreeMap<String, SettledDecision>>,
            &'static str,
        ),
        WorldError,
    > {
        let Some(net) = self.network.as_ref() else {
            return Ok((BTreeMap::new(), "none"));
        };
        if net.decides.is_empty() {
            return Ok((net.all_settlements()?, "none"));
        }
        if let Some((map, tail)) = self.settlements_from_checkpoint(net) {
            if tail > CHECKPOINT_REFRESH_TAIL && self.checkpoint_autowrite {
                let _ = self.write_settlement_checkpoint(net, &map, false);
            }
            return Ok((
                map,
                if tail == 0 {
                    "checkpoint"
                } else {
                    "checkpoint+tail"
                },
            ));
        }
        let map = net.all_settlements()?;
        if self.checkpoint_autowrite {
            let _ = self.write_settlement_checkpoint(net, &map, false);
        }
        Ok((map, "frontier"))
    }

    /// One page of settlements straight from the candidate frontier (never the checkpoint),
    /// at most `limit` buckets after `cursor`, in trie (not name) order. For consumers that
    /// do not need every decision.
    #[allow(clippy::type_complexity)]
    pub fn settlements_page(
        &self,
        cursor: Option<&super::state_store::PageCursor<super::state_codec::FrontierKey>>,
        limit: usize,
    ) -> Result<
        (
            Vec<(String, String, SettledDecision)>,
            Option<super::state_store::PageCursor<super::state_codec::FrontierKey>>,
        ),
        WorldError,
    > {
        match self.network.as_ref() {
            Some(n) => n.settlements_page(cursor, limit),
            None => Ok((Vec::new(), None)),
        }
    }

    /// The checkpoint's settlements brought to HEAD, and how many revisions that took; `None`
    /// on any miss (absent, corrupt, foreign, stale, or a delta that cannot be authenticated).
    fn settlements_from_checkpoint(
        &self,
        net: &WorldNetwork,
    ) -> Option<(super::settlement_checkpoint::Settlements, u64)> {
        let ck = SettlementCheckpoint::read_authentic(&self.paths)?;
        if ck.validity_key_digest != self.validity_key_for(net).digest()
            || ck.revision_seq > self.current_revision
        {
            return None;
        }
        let tail = self.current_revision - ck.revision_seq;
        if tail > CHECKPOINT_MAX_TAIL {
            return None;
        }
        if tail == 0 {
            if Some(ck.revision_digest) != self.current_revision_digest
                || ck.decision_root != Some(net.decision_root())
            {
                return None;
            }
            self.probe_settlements(net, &ck.settlements, &[])?;
            return Some((ck.settlements, 0));
        }
        if ck.revision_seq > 0 {
            let (_, info) =
                super::idempotency::record_of(&self.paths, ck.revision_seq, ck.revision_seq)?;
            if info.revision_digest != ck.revision_digest {
                return None;
            }
        }
        let mut map = ck.settlements;
        let mut touched: Vec<(String, String)> = Vec::new();
        for seq in ck.revision_seq + 1..=self.current_revision {
            let delta = self.decision_delta(seq).ok()?;
            touched.extend(delta.keys().cloned());
            apply_delta(&mut map, delta);
        }
        touched.sort();
        touched.dedup();
        // Every key the tail touched, not a sample.
        self.probe_settlements(net, &map, &touched)?;
        Some((map, tail))
    }

    /// Spot-check `map` against HEAD's persisted decision trie: the same number of
    /// settlements, a spread sample of `CHECKPOINT_PROBES` entries present with exactly the
    /// trie's value, and every `extra` key (those a tail changed) agreeing. A checkpoint with
    /// a flipped, dropped or forged entry is overwhelmingly likely to fail one of these; a
    /// full recompute of the decision root is `verify_settlement_checkpoint`.
    fn probe_settlements(
        &self,
        net: &WorldNetwork,
        map: &super::settlement_checkpoint::Settlements,
        extra: &[(String, String)],
    ) -> Option<()> {
        let count: usize = map.values().map(|m| m.len()).sum();
        if count != net.decision_count() {
            return None;
        }
        let stride = (count / CHECKPOINT_PROBES).max(1);
        let mut i = 0usize;
        for (decide, entities) in map {
            for (entity, d) in entities {
                if i.is_multiple_of(stride) && !net.decision_matches(decide, entity, d).ok()? {
                    return None;
                }
                i += 1;
            }
        }
        for (decide, entity) in extra {
            let ok = match map.get(decide).and_then(|m| m.get(entity)) {
                Some(d) => net.decision_matches(decide, entity, d),
                None => net.decision_absent(decide, entity),
            };
            if !ok.ok()? {
                return None;
            }
        }
        Some(())
    }

    /// Write `map` as the HEAD checkpoint, authenticated under the world's secret. Unless the
    /// caller already proved it (`verified`), the settlements must first hash to the decision
    /// root the checkpoint is stamped with: the frontier walk and a tail-applied map are both
    /// derived data, and a checkpoint is only ever as good as what it was written from.
    fn write_settlement_checkpoint(
        &self,
        net: &WorldNetwork,
        map: &super::settlement_checkpoint::Settlements,
        verified: bool,
    ) -> Result<(), WorldError> {
        let Some(digest) = self.current_revision_digest else {
            return Ok(());
        };
        if !verified && !map.is_empty() && compute_decision_root(map) != net.decision_root() {
            return Err(WorldError::StateMismatch(
                "settlements do not hash to the decision root; checkpoint not written".into(),
            ));
        }
        let Some(key) = super::settlement_checkpoint::load_or_create_key(&self.paths) else {
            return Ok(());
        };
        let bytes = SettlementCheckpoint::encode_parts(
            self.current_revision,
            digest,
            self.validity_key_for(net).digest(),
            Some(net.decision_root()),
            map,
            Some(&key),
        );
        let crash = self.crash_injector == Some(CrashPoint::CheckpointAfterTmpBeforeRename);
        SettlementCheckpoint::write_bytes(&self.paths, &bytes, crash).map_err(|e| {
            if crash {
                WorldError::InjectedCrash(CrashPoint::CheckpointAfterTmpBeforeRename)
            } else {
                e.into()
            }
        })
    }

    /// Rebuild the settlement checkpoint at HEAD from the candidate frontier, after checking
    /// that the settlements hash to the revision's decision root (a mismatch is corrupt
    /// state and nothing is written). Returns the number of settlements.
    pub fn refresh_settlement_checkpoint(&mut self) -> Result<usize, WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        let Some(net) = self.network.as_ref() else {
            return Err(WorldError::NetworkError("world has no network".into()));
        };
        let map = net.all_settlements()?;
        if !map.is_empty() && compute_decision_root(&map) != net.decision_root() {
            return Err(WorldError::StateMismatch(
                "settlements do not hash to the decision root".into(),
            ));
        }
        self.write_settlement_checkpoint(net, &map, true)?;
        Ok(map.values().map(|m| m.len()).sum())
    }

    /// Check the settlement checkpoint on disk: `Ok(None)` if there is none, else its entry
    /// count after strict decoding, a recompute of its decision root from its settlements,
    /// and (when it is at HEAD) equality with the frontier's settlements.
    pub fn verify_settlement_checkpoint(&self) -> Result<Option<usize>, WorldError> {
        let path = self.paths.settlement_checkpoint_file();
        if !path.exists() {
            return Ok(None);
        }
        let ck = SettlementCheckpoint::decode(&fs::read(path)?)?;
        ck.verify_root()?;
        if ck.revision_seq == self.current_revision {
            if let Some(net) = self.network.as_ref() {
                if ck.settlements != net.all_settlements()? {
                    return Err(WorldError::StateMismatch(
                        "settlement checkpoint differs from the candidate frontier".into(),
                    ));
                }
            }
        }
        Ok(Some(ck.count()))
    }

    /// Explain the decision deliberation for an entity key.
    pub fn explain_decision(
        &self,
        entity_key: &str,
    ) -> Result<Option<DecisionExplanation>, WorldError> {
        match self.network.as_ref() {
            Some(n) => n.explain_decision_with_base(
                entity_key,
                Some(&|relation, key| self.get(relation, key)),
            ),
            None => Ok(None),
        }
    }

    /// Explain the decision deliberation for an entity key within a specific decide block.
    pub fn explain_decision_for(
        &self,
        decide_name: &str,
        entity_key: &str,
    ) -> Result<Option<DecisionExplanation>, WorldError> {
        match self.network.as_ref() {
            Some(n) => n.explain_decision_for_with_base(
                decide_name,
                entity_key,
                Some(&|relation, key| self.get(relation, key)),
            ),
            None => Ok(None),
        }
    }

    pub fn historical_explain_decision_for(
        &self,
        seq: u64,
        decide_name: &str,
        entity_key: &str,
    ) -> Result<Option<DecisionExplanation>, WorldError> {
        let snapshot = self.pin_revision(seq)?;
        let Some(network) = self.network.as_ref() else {
            return Ok(None);
        };
        let mut historical = network.clear_data();
        let mut ops = Vec::new();
        for (relation, trie) in &snapshot.relations {
            if !network.base_relations.contains_key(relation) {
                continue;
            }
            let (entries, _) = trie.iter_page_with_store(None, usize::MAX, &snapshot.node_store)?;
            ops.extend(
                entries
                    .into_iter()
                    .map(|(key, tuple)| WorldBatchOp::Upsert {
                        relation: relation.clone(),
                        key,
                        tuple,
                    }),
            );
        }
        historical.apply_ops(&ops)?;
        let mut explanation = historical.explain_decision_for(decide_name, entity_key)?;
        if let Some(explanation) = &mut explanation {
            let revisions =
                self.historical_settlement_revisions(seq, &explanation.upstream_settlements)?;
            for link in &mut explanation.upstream_settlements {
                let key = (link.decide.clone(), link.entity_id.clone());
                link.revision = *revisions.get(&key).ok_or_else(|| {
                    WorldError::NetworkError(format!(
                        "historical provenance has no settlement journal entry for '{}' entity '{}' at revision {seq}",
                        link.decide, link.entity_id
                    ))
                })?;
            }
        }
        Ok(explanation)
    }

    fn historical_settlement_revisions(
        &self,
        seq: u64,
        links: &[UpstreamSettlementLink],
    ) -> Result<BTreeMap<(String, String), u64>, WorldError> {
        let mut unresolved: BTreeSet<(String, String)> = links
            .iter()
            .map(|link| (link.decide.clone(), link.entity_id.clone()))
            .collect();
        let mut found = BTreeMap::new();
        for revision in (1..=seq).rev() {
            if unresolved.is_empty() {
                break;
            }
            for (key, settlement) in self.decision_delta(revision)? {
                if unresolved.remove(&key) && settlement.is_some() {
                    found.insert(key, revision);
                }
            }
        }
        if !unresolved.is_empty() {
            let (decide, entity) = unresolved.iter().next().unwrap();
            return Err(WorldError::NetworkError(format!(
                "historical provenance is missing a settlement journal entry for '{decide}' entity '{entity}' at revision {seq}"
            )));
        }
        Ok(found)
    }

    /// Read and authenticate a committed revision's canonical decision changes.
    /// Legacy records have no trustworthy delta body and explicitly refuse.
    pub fn decision_delta(
        &self,
        seq: u64,
    ) -> Result<super::decision_codec::DecisionDelta, WorldError> {
        let snapshot = self.pin_revision(seq)?;
        let rev = snapshot.revision;
        if !rev.has_decision_evidence() {
            return Err(WorldError::NetworkError(
                "legacy-history-unavailable".into(),
            ));
        }
        let Some(expected) = rev.decision_delta_digest else {
            if rev.decision_root.is_some() {
                return Err(WorldError::NetworkError(
                    "missing decision delta digest".into(),
                ));
            }
            return Ok(BTreeMap::new());
        };
        let path = self.paths.decision_delta_file(seq);
        const MAX_BYTES: u64 = 64 * 1024 * 1024;
        if fs::metadata(&path)?.len() > MAX_BYTES {
            return Err(WorldError::NetworkError("decision delta byte limit".into()));
        }
        let bytes = fs::read(path)?;
        if Digest::of(Domain::Value, &bytes) != expected {
            return Err(WorldError::NetworkError(
                "decision delta digest mismatch".into(),
            ));
        }
        super::decision_codec::decode_decision_delta(&bytes, 1_000_000)
    }

    /// Read a settled decision directly from the persisted decision trie at a
    /// past revision (ADR-0046 P6 G2, decided 2026-10-04) — `brix world
    /// explain --rev n` reads real historical evidence from the node store,
    /// not a replay. Decide-block declarations never change after genesis
    /// (`save_program_closure` refuses re-binding once revisions exist), so
    /// the *current* session's known decide names are valid candidates to
    /// search at any past revision of the same program. Returns `Ok(None)`
    /// when revision `seq` records no settlement for `entity_id` in any
    /// (optionally filtered) decide block — distinct from a decode failure,
    /// which is a typed error.
    pub fn historical_settlement(
        &self,
        seq: u64,
        decide_filter: Option<&str>,
        entity_id: &str,
    ) -> Result<Option<(String, SettledDecision)>, WorldError> {
        let rev = self.pin_revision(seq)?.revision;
        if !rev.has_decision_evidence() {
            return Err(WorldError::NetworkError(
                "legacy-history-unavailable: revision@1 did not persist decision evidence".into(),
            ));
        }
        let Some(decision_root) = rev.decision_root else {
            return Ok(None);
        };

        let known_decides: Vec<String> = self
            .network
            .as_ref()
            .map(|n| n.decides.keys().cloned().collect())
            .unwrap_or_default();
        let candidates: Vec<String> = match decide_filter {
            Some(d) => known_decides
                .into_iter()
                .filter(|k| k == d || k.ends_with(&format!("::{d}")))
                .collect(),
            None => known_decides,
        };

        let tree = TrieMap::<WorldKey, WorldTuple>::from_root_digest(decision_root, 0);
        for decide_name in candidates {
            let block = self
                .network
                .as_ref()
                .and_then(|n| n.decides.get(&decide_name));
            let is_composite = block.is_some_and(|b| b.per_types.len() > 1);
            let norm_entity = block
                .map(|b| super::decision_codec::normalize_entity_id(entity_id, &b.per_types))
                .unwrap_or_else(|| super::decision_codec::normalize_untyped_entity_id(entity_id));
            let key = super::network::decision_key(&decide_name, &norm_entity);
            if let Some(tuple) = tree.get_with_store(&key, &self.node_store)? {
                let mut settled =
                    super::network::decode_settled_decision(&norm_entity, tuple.as_bytes())?;
                settled.is_composite = is_composite;
                return Ok(Some((decide_name, settled)));
            }
        }
        Ok(None)
    }

    /// Attach an operator network to this session and hydrate it with existing committed base records.
    pub fn set_network(&mut self, mut network: WorldNetwork) -> Result<(), WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        // A world's decisions and state are filed under the network that computed them;
        // swapping in a different program would let later commits attest foreign decisions.
        if let Some(existing) = &self.network {
            if existing.fingerprint() != network.fingerprint() {
                return Err(WorldError::InvalidSchema(
                    "program differs from the program this world is bound to".into(),
                ));
            }
        }
        let cache = self.node_cache_budget();
        network.attach_state_store(StateStore::from_file(
            self.node_store.clone(),
            state_cache_share(cache),
        ));
        self.apply_base_facts(&mut network)?;
        network.current_revision = self.current_revision;
        self.open_mode = OpenMode::Replay;
        self.replay_reason = Some("set-network");
        self.tail_batches = 0;
        // Replay built tries that were never persisted; write them once and drop the
        // in-memory copies so the first commit does not rewrite O(world).
        network.persist_state()?;
        durable::flush(&self.node_store)?;
        self.network = Some(network.dehydrated()?);
        Ok(())
    }

    pub(super) fn program_path_for(&self, digest: Digest) -> PathBuf {
        if digest == self.genesis_program_digest {
            self.paths.program_file()
        } else {
            self.paths.archived_program_file(digest)
        }
    }

    /// Activate a compatible relational program at the next revision.
    ///
    /// The source artifact is made durable before the ordinary atomic HEAD
    /// publication. The input catalog and existing trie roots are preserved.
    pub fn upgrade_program(
        &mut self,
        root_module: &str,
        sources: &BTreeMap<String, String>,
    ) -> Result<RevisionReceipt, WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        let (linked, closure, sources) = link_closure(root_module, sources)?;
        admit_linked_queries(&linked)?;
        let program = closure.transitive_manifest_digest;
        let old_program = self.manifest.program_digest;
        if program == old_program {
            return Err(WorldError::InvalidSchema(
                "the world already uses this program".into(),
            ));
        }
        let _lock = WorldLockGuard::acquire_wait(&self.root, COMMIT_LOCK_WAIT)?;
        self.sync_gc_epoch()?;
        let disk_head = self.read_disk_head()?;
        if disk_head != self.current_revision {
            return Err(WorldError::StaleBaseRevision {
                expected: self.current_revision,
                current: disk_head,
            });
        }
        let old = self.network.as_ref().ok_or_else(|| {
            WorldError::InvalidSchema("upgrade requires an executable world".into())
        })?;
        let profile = self.exec_profile.as_ref().ok_or_else(|| {
            WorldError::InvalidSchema("upgrade requires a revision-bound execution profile".into())
        })?;
        let snapshot = self.pin_revision(self.current_revision)?;
        if !self.manifest.program_required
            || snapshot.revision.exec_profile_digest != Some(profile.digest())
        {
            return Err(WorldError::InvalidSchema(
                "upgrade requires a revision-bound execution profile".into(),
            ));
        }
        let mut next =
            WorldNetwork::from_program_with_collect_ordering(&linked, profile.collect_ordering()?)?;
        if !old.decides.is_empty() || !next.decides.is_empty() {
            return Err(WorldError::InvalidSchema(
                "this upgrade profile requires relational programs without decide blocks".into(),
            ));
        }
        super::upgrade::verify_input_catalog(
            &old.dag,
            old.program_env.as_deref(),
            &next.dag,
            next.program_env.as_deref(),
            &self.manifest,
        )?;
        let old_linked = self.load_linked_program()?;
        let constraints_unchanged = old_linked.rel_inputs.iter().all(|(name, input)| {
            linked
                .rel_inputs
                .get(name)
                .is_some_and(|next| next.constraints == input.constraints)
        });

        let store = StateStore::from_file(
            self.node_store.clone(),
            state_cache_share(self.node_cache_budget()),
        );
        next.attach_state_store(store);
        if self.network_state_root.is_some()
            && constraints_unchanged
            && old.functions == next.functions
            && old.program_env.as_ref().map(|env| &env.schemas)
                == next.program_env.as_ref().map(|env| &env.schemas)
        {
            let previous = old.state_header(self.validity_key_for(old));
            let (mut replay, reused) = next.prepare_upgrade_replay(old, previous);
            self.apply_base_facts(&mut replay)?;
            let mut rebuilt = replay.state_header(self.validity_key_for_program(program, &next));
            replay.persist_state()?;
            rebuilt.operators.extend(reused.operators);
            rebuilt.derived.extend(reused.derived);
            next.install_root_references(&rebuilt)?;
        } else {
            self.apply_base_facts(&mut next)?;
        }
        next.current_revision = self.current_revision;

        if program != self.genesis_program_digest {
            let path = self.program_path_for(program);
            fs::create_dir_all(path.parent().expect("program archive directory"))?;
            let artifact = serde_json::json!({
                "schema": "brix.world.program@1",
                "root_module": root_module, "sources": sources,
                "program_manifest_digest": program.to_hex(), "exec_profile": profile.to_json(),
            });
            let bytes = serde_json::to_vec_pretty(&artifact)
                .map_err(|e| WorldError::Json(e.to_string()))?;
            atomic_write(&path, &bytes)?;
            durable::full(&self.root)?;
        }

        self.manifest.program_digest = program;
        let previous = self.network.replace(next);
        let batch = WorldBatch::new(
            self.current_revision,
            format!(
                "program-upgrade:{}:{}",
                snapshot.revision_digest().to_hex(),
                program.to_hex()
            ),
            Vec::new(),
        );
        let result = self.apply_batch_locked(batch, None, None);
        if result.is_err() {
            self.manifest.program_digest = old_program;
            self.network = previous;
        }
        result
    }

    /// Save program closure (source map of modules) to `program.json` in the world directory.
    pub fn save_program_closure(
        &mut self,
        root_module: &str,
        sources: &BTreeMap<String, String>,
    ) -> Result<(), WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        let (linked, graph_manifest, closure_sources) = link_closure(root_module, sources)?;
        let closure_digest = graph_manifest.transitive_manifest_digest;
        brix_lower::relation_dag::admit_named_queries_v1(&linked).map_err(|error| {
            WorldError::InvalidSchema(format!("named query admission failed: {error}"))
        })?;
        let ordering = self.selected_collect_ordering(&linked)?;
        let network = WorldNetwork::from_program_with_collect_ordering(&linked, ordering)?;
        validate_program_relations(&self.manifest, &network)?;
        if self.current_revision > 0 && self.manifest.program_digest != closure_digest {
            return Err(WorldError::InvalidSchema(
                "cannot change executable program after world revisions exist".into(),
            ));
        }
        if self
            .network
            .as_ref()
            .is_some_and(|existing| existing.fingerprint() != network.fingerprint())
        {
            return Err(WorldError::InvalidSchema(
                "program differs from the executable network already bound to this world".into(),
            ));
        }
        let program_path = self.program_path_for(self.manifest.program_digest);
        let preserve_existing_profile =
            program_path.exists() && self.manifest.program_digest == closure_digest;
        let exec_profile = if preserve_existing_profile {
            let head = self.pin_revision(self.current_revision)?.revision;
            let expected_profile_digest = self.exec_profile.as_ref().map(ExecProfileV1::digest);
            if head.program_digest != Some(closure_digest)
                || head.exec_profile_digest != expected_profile_digest
            {
                return Err(WorldError::InvalidSchema(
                    "stored program profile is not bound to the current revision".into(),
                ));
            }
            if let Some(profile) = &self.exec_profile {
                if !profile.is_supported() || profile.collect_ordering()? != ordering {
                    return Err(WorldError::InvalidSchema(
                        "stored execution profile does not match the requested program semantics"
                            .into(),
                    ));
                }
            } else if ordering != CollectOrdering::LegacyV1 {
                return Err(WorldError::InvalidSchema(
                    "profile-less program cannot select typed collection semantics".into(),
                ));
            }
            // Opening and supplying the same program is verification, not a migration.
            // Keep the artifact and current revision bytes untouched when the already-open
            // network is the same one checked above.
            if self.current_revision > 0 {
                if self
                    .network
                    .as_ref()
                    .is_some_and(|existing| existing.fingerprint() == network.fingerprint())
                {
                    return Ok(());
                }
                return Err(WorldError::InvalidSchema(
                    "cannot replace the executable network of a populated world".into(),
                ));
            }
            self.exec_profile.clone()
        } else {
            if self.current_revision > 0 {
                return Err(WorldError::InvalidSchema(
                    "cannot add or change an execution profile after world revisions exist".into(),
                ));
            }
            Some(ExecProfileV1::for_collect_ordering(ordering))
        };
        let mut val = serde_json::json!({
            "schema": "brix.world.program@1",
            "root_module": root_module,
            "sources": closure_sources,
            "program_manifest_digest": closure_digest.to_hex(),
        });
        if let Some(profile) = &exec_profile {
            val["exec_profile"] = profile.to_json();
        }
        let bytes = serde_json::to_vec_pretty(&val).map_err(|e| WorldError::Json(e.to_string()))?;
        atomic_write(&program_path, &bytes)?;
        self.exec_profile = exec_profile;
        if self.current_revision == 0
            || self.manifest.program_digest != closure_digest
            || !self.manifest.program_required
        {
            let mut bound_manifest = self.manifest.clone();
            bound_manifest.program_digest = closure_digest;
            bound_manifest.program_required = true;
            let genesis_path = self.paths.revision_file(0);
            let genesis_json: serde_json::Value = serde_json::from_slice(&fs::read(&genesis_path)?)
                .map_err(|e| WorldError::Json(e.to_string()))?;
            let genesis = WorldRevision::from_json(&genesis_json)?;
            if genesis.seq != 0 || self.current_revision != 0 {
                return Err(WorldError::InvalidSchema(
                    "program closure can only bind at genesis".into(),
                ));
            }
            let rebound = WorldRevision::new(
                genesis.seq,
                genesis.timestamp,
                genesis.expected_base_revision,
                genesis.idempotency_key,
                genesis.batch_digest,
                Some(closure_digest),
                genesis.previous_revision_digest,
                genesis.relation_roots,
                genesis.relation_cardinalities,
                genesis.secondary_index_roots,
                genesis.decision_root,
                genesis.changed_keys,
                genesis.status,
                genesis.decision_delta_digest,
            )
            .bind_exec_profile(self.exec_profile.as_ref().map(ExecProfileV1::digest));
            let manifest_bytes = serde_json::to_vec_pretty(&bound_manifest.to_json())
                .map_err(|e| WorldError::Json(e.to_string()))?;
            let revision_bytes = serde_json::to_vec_pretty(&rebound.to_json())
                .map_err(|e| WorldError::Json(e.to_string()))?;
            // Write the revision before publishing the manifest requirement. A crash
            // between these writes leaves a reopenable storage-only world.
            atomic_write(&genesis_path, &revision_bytes)?;
            atomic_write(&self.paths.world_json(), &manifest_bytes)?;
            self.genesis_program_digest = closure_digest;
            self.manifest = bound_manifest;
            self.current_revision_digest = Some(rebound.revision_digest);
        }
        self.set_network(network)?;
        Ok(())
    }

    /// Read and independently reproduce the exact canonical program-manifest
    /// preimage committed by this world's `program_digest`. Suitable for a
    /// host `ContextResolverV2`; this method performs no writes.
    pub fn program_artifact_preimage(&self) -> Result<Vec<u8>, WorldError> {
        if let Some(scoped) = self.bound_scoped_program() {
            return Ok(scoped.manifest.canonical_preimage());
        }
        let bytes = fs::read(self.program_path_for(self.manifest.program_digest))?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| WorldError::Json(e.to_string()))?;
        if value.get("schema").and_then(|v| v.as_str()) != Some("brix.world.program@1") {
            return Err(WorldError::InvalidSchema(
                "unsupported program artifact schema".into(),
            ));
        }
        let root_module = value
            .get("root_module")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                WorldError::InvalidSchema("program artifact missing root_module".into())
            })?;
        let sources_value = value
            .get("sources")
            .and_then(|v| v.as_object())
            .ok_or_else(|| WorldError::InvalidSchema("program artifact missing sources".into()))?;
        let sources: BTreeMap<String, String> = sources_value
            .iter()
            .map(|(name, source)| {
                source
                    .as_str()
                    .map(|s| (name.clone(), s.to_owned()))
                    .ok_or_else(|| WorldError::InvalidSchema("program source must be text".into()))
            })
            .collect::<Result<_, _>>()?;
        let loader = |name: &str| sources.get(name).cloned();
        let graph = ModuleGraph::load(root_module, &loader, ModuleLoaderLimits::default())
            .map_err(|e| WorldError::NetworkError(format!("module load error: {e}")))?;
        let manifest = graph.manifest(WORLD_PROFILE);
        if manifest.transitive_manifest_digest != self.manifest.program_digest {
            return Err(WorldError::InvalidSchema(
                "program artifact digest does not match world manifest".into(),
            ));
        }
        Ok(manifest.canonical_preimage())
    }

    /// Load the world-bound executable source closure. The returned graph is
    /// checked against the immutable program digest in this session's manifest.
    pub fn load_linked_program(&self) -> Result<LinkedProgram, WorldError> {
        if let Some(scoped) = self.bound_scoped_program() {
            return Ok(scoped.program.clone());
        }
        self.load_linked_program_at_digest(self.manifest.program_digest)
    }

    fn load_linked_program_at_digest(&self, program: Digest) -> Result<LinkedProgram, WorldError> {
        let bytes = fs::read(self.program_path_for(program))?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| WorldError::Json(e.to_string()))?;
        if value.get("schema").and_then(|v| v.as_str()) != Some("brix.world.program@1") {
            return Err(WorldError::InvalidSchema(
                "unsupported program artifact schema".into(),
            ));
        }
        let root_module = value
            .get("root_module")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                WorldError::InvalidSchema("program artifact missing root_module".into())
            })?;
        let sources_value = value
            .get("sources")
            .and_then(|v| v.as_object())
            .ok_or_else(|| WorldError::InvalidSchema("program artifact missing sources".into()))?;
        let sources: BTreeMap<String, String> = sources_value
            .iter()
            .map(|(name, source)| {
                source
                    .as_str()
                    .map(|s| (name.clone(), s.to_owned()))
                    .ok_or_else(|| WorldError::InvalidSchema("program source must be text".into()))
            })
            .collect::<Result<_, _>>()?;
        let declared = value
            .get("program_manifest_digest")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                WorldError::InvalidSchema("program artifact missing program_manifest_digest".into())
            })?;
        if parse_digest(declared, "program_manifest_digest")? != program {
            return Err(WorldError::InvalidSchema(
                "program artifact digest does not match world manifest".into(),
            ));
        }
        let (linked, manifest, closure_sources) = link_closure(root_module, &sources)?;
        verify_bound_closure(&manifest, closure_sources.len(), sources.len(), program)?;
        admit_linked_queries(&linked)?;
        Ok(linked)
    }

    fn bound_scoped_program(&self) -> Option<&ScopedProgram> {
        self.scoped_program.as_ref().filter(|scoped| {
            scoped.manifest.transitive_manifest_digest == self.manifest.program_digest
        })
    }

    /// Execute one host-authorized named query over an ephemeral network whose
    /// base relations have already been reduced to the authorized partition.
    /// The persistent world, HEAD, caches and checkpoints are never modified.
    pub fn query_named_scoped_page(
        &self,
        request: &ScopedQueryPageRequestV1,
        scope: &AuthorizedHostScope,
    ) -> Result<ScopedQueryPageV1, WorldError> {
        let authorized_limits = scope.query_limits();
        if request.limit == 0
            || request.limit > MAX_SCOPED_QUERY_PAGE_ROWS
            || request.max_input_rows == 0
            || request.max_input_rows > MAX_SCOPED_QUERY_INPUT_ROWS
            || request.max_input_bytes == 0
            || request.max_input_bytes > MAX_SCOPED_QUERY_INPUT_BYTES
            || request.max_eval_work == 0
            || request.max_eval_work > MAX_SCOPED_QUERY_EVAL_WORK
            || request.max_eval_matches == 0
            || request.max_eval_matches > MAX_SCOPED_QUERY_EVAL_MATCHES
            || request.max_output_rows == 0
            || request.max_output_rows > MAX_SCOPED_QUERY_OUTPUT_ROWS
            || request.limit > authorized_limits.page_rows
            || request.max_input_rows > authorized_limits.max_input_rows
            || request.max_input_bytes > authorized_limits.max_input_bytes
            || request.max_eval_work > authorized_limits.max_eval_work
            || request.max_eval_matches > authorized_limits.max_eval_matches
            || request.max_output_rows > authorized_limits.max_output_rows
        {
            return Err(WorldError::InvalidSchema(
                "named query read budget is invalid or exceeds the host maximum".into(),
            ));
        }
        let loaded;
        let program = if let Some(scoped) = self.bound_scoped_program() {
            &scoped.program
        } else {
            loaded = self.load_linked_program()?;
            &loaded
        };
        let query = program
            .root_items
            .iter()
            .find_map(|item| {
                let item = match item {
                    brix_syntax::ast::Item::Export(inner) => inner.as_ref(),
                    other => other,
                };
                match item {
                    brix_syntax::ast::Item::Query(query) if query.name == request.query_name => {
                        Some(query)
                    }
                    _ => None,
                }
            })
            .ok_or_else(|| {
                WorldError::InvalidSchema(format!("unknown named query '{}'", request.query_name))
            })?;
        let args_digest = request
            .arguments
            .validate(query)
            .map_err(scope_world_error)?;
        let query_identity = named_query_identity_v1(self.manifest.program_digest, &query.name);
        let decoded_cursor = request
            .cursor
            .as_deref()
            .map(ScopedQueryCursorV1::decode_token)
            .transpose()
            .map_err(scope_world_error)?;
        let revision_seq = request
            .revision
            .or_else(|| decoded_cursor.as_ref().map(|c| c.revision_seq()))
            .unwrap_or(self.current_revision);
        if decoded_cursor
            .as_ref()
            .is_some_and(|c| c.revision_seq() != revision_seq)
        {
            return Err(WorldError::InvalidCursor(
                "cursor revision differs from requested revision".into(),
            ));
        }
        let snapshot = self.pin_revision(revision_seq)?;
        if snapshot
            .revision
            .program_digest
            .is_some_and(|program| program != self.manifest.program_digest)
        {
            return Err(WorldError::InvalidSchema(
                "named queries require a revision bound to the active program".into(),
            ));
        }
        scope
            .check_execution_bindings(
                &snapshot.world_id,
                revision_seq,
                snapshot.revision_digest(),
                self.manifest.program_digest,
            )
            .map_err(scope_world_error)?;
        let bindings = ScopedCursorBindingsV1 {
            query_identity,
            program_identity: self.manifest.program_digest,
            typed_arguments: args_digest,
            scope_identity: scope.identity(),
            context_identity: scope.context_id(),
            world_identity: snapshot.world_id.clone(),
            revision_seq,
            revision_digest: snapshot.revision_digest(),
            ordering_version: SCOPED_QUERY_ORDERING_V2,
        };
        let position = match request.cursor.as_deref() {
            Some(token) => ScopedQueryCursorV1::from_token(token, &bindings)
                .map_err(scope_world_error)?
                .position(),
            None => 0,
        };

        let lowered =
            brix_lower::lower_named_query_v1(program, query, &request.arguments.lower_scalars())
                .map_err(|e| {
                    WorldError::InvalidSchema(format!("named query admission failed: {e}"))
                })?;
        let output_schema = lowered
            .dag
            .relation_schemas
            .get(&lowered.output_relation)
            .cloned()
            .ok_or_else(|| {
                WorldError::InvalidSchema("named query result schema is unavailable".into())
            })?;
        let inputs = scoped_query_input_relations(&lowered.program, query)?;
        let profile = scope.profile();
        for relation in &inputs {
            let partition = profile.partition_fields.get(relation);
            let global = profile.global_relations.contains(relation);
            if partition.is_none() && !global {
                return Err(WorldError::InvalidSchema(format!(
                    "scope profile does not authorize query input relation '{relation}'"
                )));
            }
            if let Some(field) = partition {
                let ty = lowered
                    .dag
                    .relation_schemas
                    .get(relation)
                    .and_then(|schema| schema.get(field));
                if !matches!(ty, Some(brix_syntax::ast::Ty::Named(name)) if name == "Str") {
                    return Err(WorldError::InvalidSchema(format!(
                        "partition field '{relation}.{field}' must be declared Str"
                    )));
                }
            }
        }
        let mut ops = Vec::new();
        let mut input_rows = 0usize;
        let mut input_bytes = 0usize;
        for relation in inputs {
            let trie = snapshot
                .relations
                .get(&relation)
                .ok_or_else(|| WorldError::UnknownRelation(relation.clone()))?;
            let partition_field = profile.partition_fields.get(&relation);
            let mut cursor: Option<([u8; 32], WorldKey)> = None;
            loop {
                let page_cursor = cursor.as_ref().map(|(hash, key)| (hash, key));
                // Pull one tuple at a time so no uncharged prefetched page can sit
                // beyond a caller's row/byte budget.
                let (entries, next) =
                    trie.iter_page_with_store(page_cursor, 1, &snapshot.node_store)?;
                if entries.is_empty() {
                    break;
                }
                for (key, tuple) in entries {
                    input_rows = input_rows.checked_add(1).ok_or_else(|| {
                        WorldError::InvalidSchema("query input row budget overflow".into())
                    })?;
                    input_bytes = input_bytes
                        .checked_add(key.as_bytes().len() + tuple.as_bytes().len())
                        .ok_or_else(|| {
                            WorldError::InvalidSchema("query input byte budget overflow".into())
                        })?;
                    if input_rows > request.max_input_rows || input_bytes > request.max_input_bytes
                    {
                        return Err(WorldError::InvalidSchema(
                            "named query input budget exceeded".into(),
                        ));
                    }
                    let include = if let Some(field) = partition_field {
                        let record = TupleRecord::from_tuple(&tuple)?;
                        let value = record.get_str(field).ok_or_else(|| {
                            WorldError::InvalidSchema(format!(
                                "partition field '{relation}.{field}' is absent or not UTF-8"
                            ))
                        })?;
                        value == scope.tenant()
                    } else {
                        true
                    };
                    if include {
                        ops.push(WorldBatchOp::Upsert {
                            relation: relation.clone(),
                            key,
                            tuple,
                        });
                    }
                }
                match next {
                    Some((hash, key)) => cursor = Some((hash, key)),
                    None => break,
                }
            }
        }
        let mut network = WorldNetwork::from_lowered_program(
            &lowered.program,
            lowered.dag,
            CollectOrdering::TypedKeyV1,
        )?;
        let evaluation_report = network.apply_ops_bounded(
            &ops,
            Some(&NetworkLimits {
                max_work: Some(request.max_eval_work),
                max_matches: Some(request.max_eval_matches),
                max_expressions: Some(request.max_eval_work),
                max_queued_deltas: Some(request.max_input_rows.min(1_000_000)),
            }),
        )?;
        let all_rows = network
            .get_derived_tuples(&lowered.output_relation)?
            .ok_or_else(|| {
                WorldError::InvalidSchema("named query result relation was not evaluated".into())
            })?;
        if all_rows.len() > request.max_output_rows {
            return Err(WorldError::InvalidSchema(
                "named query output budget exceeded".into(),
            ));
        }
        let start = usize::try_from(position)
            .map_err(|_| WorldError::InvalidCursor("cursor offset is too large".into()))?;
        if start > all_rows.len() {
            return Err(WorldError::InvalidCursor(
                "cursor offset exceeds result size".into(),
            ));
        }
        let end = start.saturating_add(request.limit).min(all_rows.len());
        let page = &all_rows[start..end];
        let nominal_schemas =
            brix_lower::world_expr::build_nominal_schemas(&lowered.program.available_configs)
                .map_err(WorldError::NetworkError)?;
        let typed_rows = page
            .iter()
            .map(|record| {
                let mut object = serde_json::Map::new();
                for (name, ty) in &output_schema {
                    let bytes = record.get(name).ok_or_else(|| {
                        WorldError::InvalidSchema(format!("result field '{name}' is absent"))
                    })?;
                    let value = Value::from_typed_bytes_with_schemas(bytes, ty, &nominal_schemas)?;
                    object.insert(name.clone(), value.to_query_json());
                }
                Ok(serde_json::Value::Object(object))
            })
            .collect::<Result<Vec<_>, WorldError>>()?;
        let has_more = end < all_rows.len();
        let next_cursor =
            has_more.then(|| ScopedQueryCursorV1::new(bindings, end as u64).to_token());
        Ok(ScopedQueryPageV1 {
            query_identity,
            revision_seq,
            revision_digest: snapshot.revision_digest(),
            rows: page.iter().map(TupleRecord::to_tuple).collect(),
            result_schema: output_schema,
            typed_rows,
            next_cursor,
            has_more,
            work_units: evaluation_report.diagnostics.work_units,
            matches: evaluation_report.diagnostics.matches,
            expressions_evaluated: evaluation_report.diagnostics.expressions_evaluated,
        })
    }

    fn selected_collect_ordering(
        &self,
        program: &LinkedProgram,
    ) -> Result<CollectOrdering, WorldError> {
        if let Some(profile) = &self.exec_profile {
            return profile.collect_ordering();
        }
        if let Some(network) = &self.network {
            return Ok(network.collect_ordering());
        }
        default_collect_ordering(program)
    }

    /// Initialize or open a world session bound to a linked program.
    pub fn from_program(
        root: impl AsRef<Path>,
        program: &LinkedProgram,
    ) -> Result<Self, WorldError> {
        Self::from_program_ordering(root, program, None)
    }

    /// Create a world under an explicit supported semantic profile. Existing
    /// worlds cannot switch their historical semantics through this API.
    pub fn from_program_with_collect_ordering(
        root: impl AsRef<Path>,
        program: &LinkedProgram,
        ordering: CollectOrdering,
    ) -> Result<Self, WorldError> {
        Self::from_program_ordering(root, program, Some(ordering))
    }

    fn from_program_ordering(
        root: impl AsRef<Path>,
        program: &LinkedProgram,
        requested: Option<CollectOrdering>,
    ) -> Result<Self, WorldError> {
        let root = root.as_ref();
        if has_existing_world(root) {
            let mut session = Self::open(root)?;
            session.check_or_set_linked_program(program, requested)?;
            Ok(session)
        } else {
            Self::create_from_linked_program(root, program, requested)
        }
    }

    fn check_or_set_linked_program(
        &mut self,
        program: &LinkedProgram,
        requested: Option<CollectOrdering>,
    ) -> Result<(), WorldError> {
        let ordering = self.selected_collect_ordering(program)?;
        if requested.is_some_and(|requested| requested != ordering) {
            return Err(WorldError::InvalidSchema(
                "cannot change an existing world's collection execution profile".into(),
            ));
        }
        let network = WorldNetwork::from_program_with_collect_ordering(program, ordering)?;
        validate_program_relations(&self.manifest, &network)?;
        match &self.network {
            Some(existing) if existing.fingerprint() != network.fingerprint() => {
                Err(WorldError::InvalidSchema(
                    "program differs from the program this world is bound to".into(),
                ))
            }
            Some(_) => Ok(()),
            None => self.set_network(network),
        }
    }

    fn create_from_linked_program(
        root: &Path,
        program: &LinkedProgram,
        requested: Option<CollectOrdering>,
    ) -> Result<Self, WorldError> {
        let dag = lower_relations(program)?;
        let mut relations = Vec::new();
        for node in &dag.nodes {
            if let OperatorNode::Scan {
                relation,
                schema,
                key_fields,
            } = node
            {
                let all_fields: Vec<String> = match schema {
                    brix_syntax::ast::Ty::Record(fields) => {
                        fields.iter().map(|f| f.name.clone()).collect()
                    }
                    _ => vec![],
                };
                let value_fields: Vec<String> = all_fields
                    .iter()
                    .filter(|f| !key_fields.contains(f))
                    .cloned()
                    .collect();
                relations.push(RelationDecl::new(
                    relation.clone(),
                    key_fields.clone(),
                    value_fields,
                    vec![],
                ));
            }
        }

        let manifest = WorldManifest::new(
            "world-1",
            iso_now(),
            Digest::of(Domain::Value, program.root_module.as_bytes()),
            relations,
        );
        let mut manifest = manifest;
        manifest.program_required = true;
        brix_lower::relation_dag::admit_named_queries_v1(program).map_err(|error| {
            WorldError::InvalidSchema(format!("named query admission failed: {error}"))
        })?;
        let ordering = match requested {
            Some(ordering) => ordering,
            None => default_collect_ordering(program)?,
        };
        let network = WorldNetwork::from_program_with_collect_ordering(program, ordering)?;
        let mut session = Self::create(root, manifest)?;
        session.set_network(network)?;
        Ok(session)
    }

    /// Initialize or open a world from its source closure, verifying the full graph binding.
    pub fn from_program_with_sources(
        root: impl AsRef<Path>,
        root_module: &str,
        sources: &BTreeMap<String, String>,
    ) -> Result<Self, WorldError> {
        let root = root.as_ref();
        let existing = if has_existing_world(root) {
            let session = Self::open_with_options(
                root,
                OpenPolicy::default(),
                SessionAccess::Writer,
                Some(SourceProgram {
                    root_module,
                    sources,
                }),
            )?;
            if session.current_revision > 0 && session.network.is_some() {
                return Ok(session);
            }
            Some(session)
        } else {
            None
        };
        let (linked, _, _) = link_closure(root_module, sources)?;
        let mut session = match existing {
            Some(mut session) => {
                session.check_or_set_linked_program(&linked, None)?;
                session
            }
            None => Self::create_from_linked_program(root, &linked, None)?,
        };
        session.save_program_closure(root_module, sources)?;
        Ok(session)
    }

    /// Verify differential correctness between incremental network state and oracle full recompute.
    ///
    /// A restored network keeps no base facts of its own, so it is checked against a fresh
    /// replay of the session's relations instead ([`Self::verify_state`]).
    pub fn verify_oracle(&self) -> Result<(), WorldError> {
        if let Some(ref net) = self.network {
            if net.base_resident() {
                net.verify_differential_correctness()?;
            } else {
                // A cold-restored network keeps no base copy: confirm the persisted roots
                // against a full replay, then run the same incremental-vs-recompute
                // comparison on that replay so the oracle check is not just a root match.
                self.verify_state()?;
                self.replay_network()?.verify_differential_correctness()?;
            }
        }
        Ok(())
    }

    /// A fresh in-memory network rebuilt by replaying every base fact the session holds.
    /// Reads no persisted operator state.
    pub fn replay_network(&self) -> Result<WorldNetwork, WorldError> {
        let net = self
            .network
            .as_ref()
            .ok_or_else(|| WorldError::NetworkError("world has no network".into()))?;
        let mut fresh = net.clear_data();
        fresh.attach_state_store(StateStore::memory(self.node_cache_budget()));
        self.apply_base_facts(&mut fresh)?;
        fresh.current_revision = self.current_revision;
        Ok(fresh)
    }

    /// Recompute the network state from the base facts and require every persisted root
    /// (operator indexes, derived, frontier, decisions) to equal what this session holds.
    pub fn verify_state(&self) -> Result<(), WorldError> {
        let Some(net) = self.network.as_ref() else {
            return Ok(());
        };
        let fresh = self.replay_network()?;
        let key = self.validity_key_for(net);
        let (have, want) = (net.state_header(key.clone()), fresh.state_header(key));
        if have != want {
            return Err(WorldError::StateMismatch(format!(
                "session={have:?} replay={want:?}"
            )));
        }
        Ok(())
    }

    /// Paginate diff events between two revisions without scanning or serializing the entire world.
    pub fn diff_page(
        &self,
        relation: &str,
        from_rev: u64,
        to_rev: u64,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<DiffPage, WorldError> {
        if from_rev == to_rev {
            return Ok(DiffPage {
                relation: relation.to_string(),
                from_revision: from_rev,
                to_revision: to_rev,
                events: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }

        let snap_from = self.pin_revision(from_rev)?;
        let snap_to = self.pin_revision(to_rev)?;

        let from_root = snap_from
            .revision
            .relation_roots
            .get(relation)
            .copied()
            .unwrap_or_else(|| Digest::of(brix_canon::Domain::Value, b"brix:trie:empty:v1"));
        let to_root = snap_to
            .revision
            .relation_roots
            .get(relation)
            .copied()
            .unwrap_or_else(|| Digest::of(brix_canon::Domain::Value, b"brix:trie:empty:v1"));

        // O(1) fast path: equal Merkle roots imply identical relation state!
        if from_root == to_root {
            return Ok(DiffPage {
                relation: relation.to_string(),
                from_revision: from_rev,
                to_revision: to_rev,
                events: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }

        // Collect changed keys from revision journal
        let (min_rev, max_rev) = if from_rev < to_rev {
            (from_rev + 1, to_rev)
        } else {
            (to_rev + 1, from_rev)
        };

        let mut affected_keys = BTreeMap::new();
        for r in min_rev..=max_rev {
            if let Ok(snap) = self.pin_revision(r) {
                if let Some(keys) = snap.revision.changed_keys.get(relation) {
                    for k in keys {
                        affected_keys.insert(k.clone(), ());
                    }
                }
            }
        }

        let page_limit = if limit == 0 { 100 } else { limit };
        let start_key = match cursor {
            Some(token) => {
                if token.contains(':') {
                    Some(WorldCursor::from_token(token)?.key)
                } else {
                    Some(WorldKey::from_hex(token)?)
                }
            }
            None => None,
        };

        let mut events = Vec::new();
        let mut next_cursor = None;
        let mut has_more = false;

        let iter: Box<dyn Iterator<Item = (&WorldKey, &())>> = match &start_key {
            Some(sk) => Box::new(
                affected_keys.range((std::ops::Bound::Excluded(sk), std::ops::Bound::Unbounded)),
            ),
            None => Box::new(affected_keys.iter()),
        };

        for (k, _) in iter {
            let val_from = snap_from.get(relation, k)?;
            let val_to = snap_to.get(relation, k)?;

            let event = match (val_from, val_to) {
                (None, Some(t)) => Some(DiffEvent::Upserted {
                    key: k.clone(),
                    tuple: t,
                }),
                (Some(_), Some(t)) => Some(DiffEvent::Upserted {
                    key: k.clone(),
                    tuple: t,
                }),
                (Some(_), None) => Some(DiffEvent::Removed { key: k.clone() }),
                (None, None) => None,
            };

            if let Some(ev) = event {
                if events.len() < page_limit {
                    events.push(ev);
                } else {
                    has_more = true;
                    break;
                }
            }
        }

        if has_more {
            if let Some(last_ev) = events.last() {
                next_cursor = Some(last_ev.key().to_hex());
            }
        }

        Ok(DiffPage {
            relation: relation.to_string(),
            from_revision: from_rev,
            to_revision: to_rev,
            events,
            next_cursor,
            has_more,
        })
    }

    /// Stage a chunk for bulk ingestion.
    pub fn stage_chunk(
        &mut self,
        upload_id: &str,
        chunk_seq: u64,
        batch: &WorldBatch,
    ) -> Result<(), WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        StagingManager::stage_chunk(
            self.paths.staging_dir().as_path(),
            upload_id,
            chunk_seq,
            batch,
        )
    }

    /// Consolidate staged chunks and atomically publish as a world revision.
    pub fn commit_staged(
        &mut self,
        upload_id: &str,
        expected_chunks: u64,
        idempotency_key: &str,
    ) -> Result<RevisionReceipt, WorldError> {
        if self.read_only {
            return Err(WorldError::ReadOnlySession);
        }
        require_legacy_manifest(&self.paths.world_json())?;
        let consolidated_batch = StagingManager::consolidate(
            self.paths.staging_dir().as_path(),
            upload_id,
            expected_chunks,
            self.current_revision,
            idempotency_key,
        )?;
        let receipt = self.apply_batch(consolidated_batch)?;
        StagingManager::cleanup_upload(self.paths.staging_dir().as_path(), upload_id)?;
        Ok(receipt)
    }

    /// Close the session.
    pub fn close(self) -> Result<(), WorldError> {
        durable::flush(&self.node_store)?;
        Ok(())
    }

    /// Reopen the session from disk.
    pub fn reopen(root: impl AsRef<Path>) -> Result<Self, WorldError> {
        Self::open(root)
    }
}

fn iso_now() -> String {
    "2026-10-04T00:00:00Z".to_string()
}

#[cfg(test)]
#[path = "session/managed_tests.rs"]
mod managed_tests;
