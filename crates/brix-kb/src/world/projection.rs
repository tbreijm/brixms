//! Beta 1 lane P: the public pinned-row reader (Studio gap G3) and the F8
//! cross-world projection (Studio gap G5): `ProjectionReceipt`,
//! `ProjectionTarget`, `verify_projection`.
//!
//! * **Reader.** [`read_managed_rows`] / [`read_program_rows`] return the
//!   logical rows of an EXACT pin through the authenticated store. The pin
//!   is checked against the world's own journal (manifest digest, revision
//!   digest, chain back from HEAD); HEAD is never consulted for content, and
//!   an unknown or forged pin is refused.
//! * **Projection.** A [`ProjectionMap`] declares the relation/field
//!   correspondence between a managed (source) world and a program (Studio)
//!   world, including every explicit exclusion. A [`ProjectionReceipt`] binds
//!   the source edge, both program pins, the map, the source/mapped/program
//!   row digests and both deltas. [`verify_projection`] recomputes all of it
//!   from the rows the reader returns; the receipt is a claim, never evidence.
//! * **Partial maps.** What a map does not cover is `Unknown` (V-2): a claim
//!   whose footprint leaves the covered relations, or touches a relation with
//!   an unexplained change, is never `Stable`. A projection receipt alone
//!   cannot justify stability: only the private [`VerifiedProjection`]
//!   capability reaches the classifier ([`projected_impact`]).
use super::categorical::PinnedStore;
use super::impact::classify::{extract, extract_metered, ClaimKey, Extractors, ValueImpact};
use super::impact::delta::{diff_edits, unfinished, Edge, Edit, VerifiedDelta};
use super::impact::eligibility::RowAuth;
use super::impact::transport::{
    impact_rows, verify_inventory_rows_metered, ClaimSource, ImpactReport, Inventory,
    InventoryScope,
};
use super::transition_contract::{
    digest_hex, doc_ref, pin_strict, DepError, Extent, Id, Limit, Meter, Pin, Point, Ref, Run,
    WireDoc, D,
};
use super::transition_preview::Rows;
use super::{WorldError, WorldSession};
use brix_canon::{CanonReader, CanonWriter, Domain};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const FORMAT_PROJECTION_RECEIPT: &str = "brix.world.projection-receipt@1";
pub const FORMAT_PROJECTION_MAP: &str = "brix.world.projection-map@1";

fn store_err(e: impl std::fmt::Display) -> DepError {
    DepError::Store {
        reason: e.to_string(),
    }
}
fn invalid(reason: impl Into<String>) -> DepError {
    DepError::Invalid {
        reason: reason.into(),
    }
}

// ---------------------------------------------------------------------------
// G3: the public pinned-row reader
// ---------------------------------------------------------------------------

/// The logical rows of one exact pin. Constructed only by the readers below.
#[derive(Clone, Debug)]
pub struct PinnedRows {
    pin: Pin,
    rows: Rows,
}
impl PinnedRows {
    pub fn pin(&self) -> Pin {
        self.pin
    }
    pub fn rows(&self) -> &Rows {
        &self.rows
    }
    pub fn into_rows(self) -> Rows {
        self.rows
    }
    /// Canonical digest of the rows (the same one a receipt binds).
    pub fn digest(&self) -> D {
        rows_digest(&self.rows)
    }
}

/// Read the logical rows of a managed (policy @2) world at exactly `pin`,
/// through its authenticated proof store. The pin must lie on the world's
/// journal; HEAD may have advanced arbitrarily. Read-only: no writer lock.
pub fn read_managed_rows(
    root: &Path,
    pin: Pin,
    m: &mut Meter,
) -> Result<Run<PinnedRows>, DepError> {
    let (store, _ids) = PinnedStore::open_proof_world(root).map_err(store_err)?;
    match store
        .verify_proof_history(pin, pin, m)
        .map_err(|e| invalid(e.to_string()))?
    {
        Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        Run::Finished(()) => {}
    }
    match store.rows_at(&pin, m).map_err(store_err)? {
        Ok((rows, _lease)) => Ok(Run::Finished(PinnedRows { pin, rows })),
        Err(l) => unfinished(l),
    }
}

fn text_of(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => {
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            format!("hex:{hex}")
        }
    }
}

/// Check that `pin` lies on the program world's own journal: manifest digest,
/// existing revision, and the digest chain from HEAD back to it. `Err(limit)`
/// when the meter ran out mid-walk.
pub(crate) fn check_program_pin(
    world: &WorldSession,
    pin: &Pin,
    m: &mut Meter,
) -> Result<Result<(), Limit>, DepError> {
    if world.manifest().digest() != pin.manifest_digest {
        return Err(invalid("manifest pin"));
    }
    let head = world.current_revision();
    if pin.revision_seq > head {
        return Err(invalid("pin is beyond the world's journal"));
    }
    let mut next = world.current_revision_digest();
    for seq in (pin.revision_seq..=head).rev() {
        if let Err(l) = m.charge(Limit::Work, 1) {
            return Ok(Err(l));
        }
        let rev = world.pin_revision(seq).map_err(store_err)?.revision;
        if next != Some(rev.revision_digest)
            || (seq == pin.revision_seq && rev.revision_digest != pin.revision_digest)
        {
            return Err(invalid("pin is not on the authenticated journal"));
        }
        next = rev.previous_revision_digest;
    }
    Ok(Ok(()))
}

/// Read the base rows of an ordinary (non-managed) program world at exactly
/// `pin`. A tuple relation decodes to its named fields (UTF-8 text, else
/// `hex:`-prefixed); a key decodes to its text. A managed world is refused
/// (use [`read_managed_rows`]).
pub fn read_program_rows(
    root: &Path,
    pin: Pin,
    m: &mut Meter,
) -> Result<Run<PinnedRows>, DepError> {
    let world = match WorldSession::open_for_views(root) {
        Ok(w) => w,
        Err(WorldError::TransitionWriteRequired) => {
            return Err(DepError::Incompatible {
                dimension: "managed_world_is_not_a_program_world".into(),
            })
        }
        Err(e) => return Err(store_err(e)),
    };
    if let Err(l) = check_program_pin(&world, &pin, m)? {
        return unfinished(l);
    }
    let snap = world.pin_revision(pin.revision_seq).map_err(store_err)?;
    let mut rows = Rows::new();
    for relation in snap.relations.keys() {
        let mut cursor: Option<String> = None;
        loop {
            let page = snap
                .query_page(relation, cursor.as_deref(), 128)
                .map_err(store_err)?;
            if let Err(l) = m.charge(Limit::Rows, page.entries.len() as u64) {
                return unfinished(l);
            }
            if let Err(l) = m.charge(Limit::Work, page.entries.len() as u64 + 1) {
                return unfinished(l);
            }
            for (key, tuple) in page.entries {
                let mut r = CanonReader::new(key.as_bytes());
                let key_text = match r.read_bytes() {
                    Ok(b) if r.is_empty() => text_of(b),
                    _ => format!("hex:{}", key.to_hex()),
                };
                let fields: BTreeMap<String, String> = match super::TupleRecord::from_tuple(&tuple)
                {
                    Ok(rec) => rec
                        .fields
                        .iter()
                        .map(|(k, v)| (k.clone(), text_of(v)))
                        .collect(),
                    Err(_) => BTreeMap::from([(
                        "tuple".to_string(),
                        tuple
                            .as_bytes()
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect(),
                    )]),
                };
                rows.insert(
                    Id {
                        relation: relation.clone(),
                        key: key_text,
                    },
                    fields,
                );
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    Ok(Run::Finished(PinnedRows { pin, rows }))
}

/// Proof that a [`ProgramReader`] reads rows through the authenticated
/// journal of the program world. The field is private: only this module can
/// mint one, so a caller-supplied reader cannot claim it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthenticatedPinToken(());

/// Where a program reader's rows came from. Checked by [`verify_projection`]
/// and carried on the [`VerifiedProjection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// Rows read at an exact pin on the program world's own journal.
    AuthenticatedPin(AuthenticatedPinToken),
    /// Rows the caller supplied (tests, replay). Never authenticated pin
    /// evidence.
    CallerAttested,
}

/// What a verified projection reports about its program rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramEvidence {
    AuthenticatedPin,
    CallerAttested,
}

/// The rows of one program pin together with how they were obtained. The
/// authenticated form can only be built inside this module, by the checked
/// journal reader ([`read_program_rows`]); the rows and the pin are bound to
/// the label, so a reader cannot attach authentication to rows it chose.
#[derive(Clone, Debug)]
pub struct ProgramSnapshot {
    rows: Rows,
    pin: Pin,
    authenticated: bool,
}
impl ProgramSnapshot {
    /// Rows a caller supplied. Never authenticated pin evidence.
    pub fn caller_attested(pin: Pin, rows: Rows) -> Self {
        ProgramSnapshot {
            rows,
            pin,
            authenticated: false,
        }
    }
    fn authenticated(p: PinnedRows) -> Self {
        ProgramSnapshot {
            pin: p.pin,
            rows: p.rows,
            authenticated: true,
        }
    }
    pub fn pin(&self) -> Pin {
        self.pin
    }
    pub fn rows(&self) -> &Rows {
        &self.rows
    }
    pub fn is_authenticated(&self) -> bool {
        self.authenticated
    }
}

/// Where the destination (program) side's rows come from.
pub trait ProgramReader {
    fn rows_at(&self, pin: &Pin, m: &mut Meter) -> Result<Run<Rows>, DepError>;
    /// What this reader CLAIMS about its rows. Informational only: the
    /// verifier never trusts it; authentication comes from the sealed
    /// [`ProgramSnapshot`] that [`ProgramReader::snapshot_at`] returns.
    fn provenance(&self) -> Provenance;
    /// The rows at `pin`, labeled by how they were obtained. The default is
    /// caller-attested; only the checked journal reader seals an
    /// authenticated snapshot.
    fn snapshot_at(&self, pin: &Pin, m: &mut Meter) -> Result<Run<ProgramSnapshot>, DepError> {
        Ok(match self.rows_at(pin, m)? {
            Run::Finished(rows) => Run::Finished(ProgramSnapshot::caller_attested(*pin, rows)),
            Run::Unfinished(s) => Run::Unfinished(s),
        })
    }
}

/// A program world on disk, read through [`read_program_rows`].
pub struct WorldProgram {
    pub root: PathBuf,
}
impl ProgramReader for WorldProgram {
    fn rows_at(&self, pin: &Pin, m: &mut Meter) -> Result<Run<Rows>, DepError> {
        Ok(match read_program_rows(&self.root, *pin, m)? {
            Run::Finished(p) => Run::Finished(p.into_rows()),
            Run::Unfinished(s) => Run::Unfinished(s),
        })
    }
    fn provenance(&self) -> Provenance {
        Provenance::AuthenticatedPin(AuthenticatedPinToken(()))
    }
    fn snapshot_at(&self, pin: &Pin, m: &mut Meter) -> Result<Run<ProgramSnapshot>, DepError> {
        Ok(match read_program_rows(&self.root, *pin, m)? {
            Run::Finished(p) => Run::Finished(ProgramSnapshot::authenticated(p)),
            Run::Unfinished(s) => Run::Unfinished(s),
        })
    }
}

/// Caller-attested snapshots (tests, replay). Not durable provenance.
pub struct MemoryProgram(pub Vec<(Pin, Rows)>);
impl ProgramReader for MemoryProgram {
    fn rows_at(&self, pin: &Pin, m: &mut Meter) -> Result<Run<Rows>, DepError> {
        let rows = self
            .0
            .iter()
            .find(|(p, _)| p == pin)
            .map(|(_, r)| r)
            .ok_or_else(|| invalid("pin is not retained by the program reader"))?;
        if let Err(l) = m.charge(Limit::Work, rows.len() as u64 + 1) {
            return unfinished(l);
        }
        Ok(Run::Finished(rows.clone()))
    }
    fn provenance(&self) -> Provenance {
        Provenance::CallerAttested
    }
}

// ---------------------------------------------------------------------------
// Digests
// ---------------------------------------------------------------------------

/// Canonical digest of a row map.
pub fn rows_digest(rows: &Rows) -> D {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.projection-rows@1");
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

fn write_fields(w: &mut CanonWriter, f: &Option<BTreeMap<String, String>>) {
    match f {
        None => w.write_bool(false),
        Some(f) => {
            w.write_bool(true);
            w.write_uint(f.len() as u64);
            for (k, v) in f {
                w.write_str(k);
                w.write_str(v);
            }
        }
    }
}

fn edits_digest(tag: &str, edits: &[Edit]) -> D {
    let mut w = CanonWriter::new();
    w.write_tag(tag);
    w.write_uint(edits.len() as u64);
    for e in edits {
        w.write_str(&e.id.relation);
        w.write_str(&e.id.key);
        write_fields(&mut w, &e.old);
        write_fields(&mut w, &e.new);
    }
    w.digest(Domain::Value)
}

// ---------------------------------------------------------------------------
// The map
// ---------------------------------------------------------------------------

/// One mapped relation. Every source attribute of the relation is either
/// mapped to a destination field or explicitly dropped; anything else is a
/// named gap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationMap {
    pub source: String,
    pub dest: String,
    /// Destination field carrying the source key.
    pub key_field: String,
    /// Source attribute (or arrow field) to destination field.
    pub fields: BTreeMap<String, String>,
    /// Source attributes explicitly declared to have no destination form.
    #[serde(with = "super::transition_contract::wire_set_json")]
    pub dropped_fields: BTreeSet<String>,
}

/// The declared relation/field correspondence. Partial by construction: what
/// it neither maps nor excludes is a gap, and what it excludes is declared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionMap {
    pub relations: Vec<RelationMap>,
    /// Source relations explicitly declared to have no destination form.
    #[serde(with = "super::transition_contract::wire_set_json")]
    pub excluded_relations: BTreeSet<String>,
}
impl WireDoc for ProjectionMap {
    const FORMAT: &'static str = FORMAT_PROJECTION_MAP;
}

/// A source snapshot seen through a map.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MappedRows {
    /// Destination-coordinate rows.
    pub rows: Rows,
    /// Excluded source relations that had rows (declared, not gaps).
    pub excluded: BTreeSet<String>,
    /// Source relations or fields the map neither maps nor excludes.
    pub gaps: BTreeSet<String>,
}

impl ProjectionMap {
    /// An empty or inconsistent map covers nothing and is refused.
    pub fn validate(&self) -> Result<(), String> {
        if self.relations.is_empty() {
            return Err("empty_map".into());
        }
        let mut sources = BTreeSet::new();
        let mut dests = BTreeSet::new();
        for r in &self.relations {
            if r.source.is_empty() || r.dest.is_empty() || r.key_field.is_empty() {
                return Err("blank_name".into());
            }
            if !sources.insert(&r.source) || !dests.insert(&r.dest) {
                return Err(format!("duplicate_relation:{}", r.source));
            }
            if self.excluded_relations.contains(&r.source) {
                return Err(format!("mapped_and_excluded:{}", r.source));
            }
            let mut d: BTreeSet<&String> = BTreeSet::from([&r.key_field]);
            for (s, t) in &r.fields {
                if t.is_empty() || !d.insert(t) {
                    return Err(format!("duplicate_destination_field:{}.{t}", r.dest));
                }
                if r.dropped_fields.contains(s) {
                    return Err(format!("mapped_and_dropped:{}.{s}", r.source));
                }
            }
        }
        Ok(())
    }

    /// Destination relations this map covers.
    pub fn covered_relations(&self) -> BTreeSet<String> {
        self.relations.iter().map(|r| r.dest.clone()).collect()
    }

    fn declared_fields(&self, dest: &str) -> Option<BTreeSet<&str>> {
        self.relations.iter().find(|r| r.dest == dest).map(|r| {
            std::iter::once(r.key_field.as_str())
                .chain(r.fields.values().map(String::as_str))
                .collect()
        })
    }

    /// Map a source snapshot to destination coordinates.
    pub fn apply(&self, source: &Rows) -> MappedRows {
        let mut out = MappedRows::default();
        for (id, fields) in source {
            match self.relations.iter().find(|r| r.source == id.relation) {
                Some(rm) => {
                    let mut dest: BTreeMap<String, String> =
                        BTreeMap::from([(rm.key_field.clone(), id.key.clone())]);
                    for (k, v) in fields {
                        if let Some(t) = rm.fields.get(k) {
                            dest.insert(t.clone(), v.clone());
                        } else if !rm.dropped_fields.contains(k) {
                            out.gaps
                                .insert(format!("unmapped_field:{}.{k}", id.relation));
                        }
                    }
                    out.rows.insert(
                        Id {
                            relation: rm.dest.clone(),
                            key: id.key.clone(),
                        },
                        dest,
                    );
                }
                None if self.excluded_relations.contains(&id.relation) => {
                    out.excluded.insert(id.relation.clone());
                }
                None => {
                    out.gaps
                        .insert(format!("unmapped_relation:{}", id.relation));
                }
            }
        }
        out
    }

    /// The destination edits a source change induces (the producer's view).
    pub fn mapped_edits(&self, before: &Rows, after: &Rows) -> Vec<Edit> {
        diff_edits(&self.apply(before).rows, &self.apply(after).rows)
    }

    /// Destination rows restricted to the declared relations and fields, and
    /// to `coords` when given.
    fn declared_view(&self, dest: &Rows, coords: &BTreeSet<Id>) -> Rows {
        let mut out = Rows::new();
        for id in coords {
            let (Some(fields), Some(decl)) = (dest.get(id), self.declared_fields(&id.relation))
            else {
                continue;
            };
            out.insert(
                id.clone(),
                fields
                    .iter()
                    .filter(|(k, _)| decl.contains(k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Receipt, target, verification
// ---------------------------------------------------------------------------

/// Body of `brix.world.projection-receipt@1`. A claim about a correspondence,
/// never evidence by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionReceipt {
    pub source: Edge,
    #[serde(with = "pin_strict")]
    pub program_before: Pin,
    #[serde(with = "pin_strict")]
    pub program_after: Pin,
    pub mapping: Ref,
    /// Digest of the full source row delta of `source`.
    #[serde(with = "digest_hex")]
    pub source_delta: D,
    /// Digest of the mapped (destination-coordinate) delta.
    #[serde(with = "digest_hex")]
    pub projected_delta: D,
    #[serde(with = "digest_hex")]
    pub source_before_rows: D,
    #[serde(with = "digest_hex")]
    pub source_after_rows: D,
    /// The mapped before/after inputs.
    #[serde(with = "digest_hex")]
    pub mapped_before: D,
    #[serde(with = "digest_hex")]
    pub mapped_after: D,
    /// Destination rows at the program pins, on the declared coordinates.
    #[serde(with = "digest_hex")]
    pub program_before_rows: D,
    #[serde(with = "digest_hex")]
    pub program_after_rows: D,
}
impl WireDoc for ProjectionReceipt {
    const FORMAT: &'static str = FORMAT_PROJECTION_RECEIPT;
}

/// What the consumer's bridge configuration expects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionTarget {
    pub source: Edge,
    #[serde(with = "pin_strict")]
    pub program_before: Pin,
    #[serde(with = "pin_strict")]
    pub program_after: Pin,
    pub mapping: Ref,
    pub required_scope: InventoryScope,
}

struct Snapshots {
    src_before: Rows,
    src_after: Rows,
    dest_before: Rows,
    dest_after: Rows,
    /// Both program snapshots came sealed from the checked journal reader.
    authenticated: bool,
}

macro_rules! fin {
    ($e:expr) => {
        match $e {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        }
    };
}

fn read_snapshots(
    store: &PinnedStore,
    program: &dyn ProgramReader,
    source: &Edge,
    before: &Pin,
    after: &Pin,
    m: &mut Meter,
) -> Result<Run<Snapshots>, DepError> {
    if source.parent.manifest_digest != source.child.manifest_digest
        || source.parent.revision_seq >= source.child.revision_seq
    {
        return Err(invalid("source edge is not a forward edge of one world"));
    }
    if before.manifest_digest != after.manifest_digest || before.revision_seq >= after.revision_seq
    {
        return Err(invalid("program pins are not a forward pair of one world"));
    }
    if store.is_proof_world() {
        fin!(store
            .verify_proof_history(source.parent, source.child, m)
            .map_err(|e| invalid(e.to_string()))?);
    }
    let mut read = |p: &Pin| -> Result<Run<Rows>, DepError> {
        Ok(match store.rows_at(p, m).map_err(store_err)? {
            Ok((rows, _l)) => Run::Finished(rows),
            Err(l) => return unfinished(l),
        })
    };
    let src_before = fin!(read(&source.parent)?);
    let src_after = fin!(read(&source.child)?);
    let dest_before = fin!(program.snapshot_at(before, m)?);
    let dest_after = fin!(program.snapshot_at(after, m)?);
    // The sealed label must describe THESE pins.
    if dest_before.pin != *before || dest_after.pin != *after {
        return Err(invalid("program_snapshot_pin_mismatch"));
    }
    let authenticated = dest_before.authenticated && dest_after.authenticated;
    Ok(Run::Finished(Snapshots {
        src_before,
        src_after,
        dest_before: dest_before.rows,
        dest_after: dest_after.rows,
        authenticated,
    }))
}

fn coordinates(a: &MappedRows, b: &MappedRows) -> BTreeSet<Id> {
    a.rows.keys().chain(b.rows.keys()).cloned().collect()
}

fn derive_receipt(
    map: &ProjectionMap,
    source: Edge,
    before: Pin,
    after: Pin,
    s: &Snapshots,
) -> Result<ProjectionReceipt, DepError> {
    let mb = map.apply(&s.src_before);
    let ma = map.apply(&s.src_after);
    let coords = coordinates(&mb, &ma);
    Ok(ProjectionReceipt {
        source,
        program_before: before,
        program_after: after,
        mapping: doc_ref(map).map_err(|e| invalid(e.to_string()))?,
        source_delta: edits_digest(
            "brix.world.projection-source-delta@1",
            &diff_edits(&s.src_before, &s.src_after),
        ),
        projected_delta: edits_digest(
            "brix.world.projection-mapped-delta@1",
            &diff_edits(&mb.rows, &ma.rows),
        ),
        source_before_rows: rows_digest(&s.src_before),
        source_after_rows: rows_digest(&s.src_after),
        mapped_before: rows_digest(&mb.rows),
        mapped_after: rows_digest(&ma.rows),
        program_before_rows: rows_digest(&map.declared_view(&s.dest_before, &coords)),
        program_after_rows: rows_digest(&map.declared_view(&s.dest_after, &coords)),
    })
}

/// Producer side: compute the receipt for what the two worlds actually hold.
/// It asserts nothing: [`verify_projection`] recomputes and compares.
pub fn build_projection_receipt(
    store: &PinnedStore,
    program: &dyn ProgramReader,
    map: &ProjectionMap,
    source: Edge,
    program_before: Pin,
    program_after: Pin,
    m: &mut Meter,
) -> Result<Run<ProjectionReceipt>, DepError> {
    let s = fin!(read_snapshots(
        store,
        program,
        &source,
        &program_before,
        &program_after,
        m
    )?);
    derive_receipt(map, source, program_before, program_after, &s).map(Run::Finished)
}

/// A projection that was recomputed from both worlds' rows at the named pins.
/// Private fields: only [`verify_projection`] constructs one.
#[derive(Clone, Debug)]
pub struct VerifiedProjection {
    target: ProjectionTarget,
    receipt: Ref,
    covered: BTreeSet<String>,
    excluded: BTreeSet<String>,
    source_gaps: BTreeSet<String>,
    dest_gaps: BTreeSet<String>,
    mapped_delta: Vec<Edit>,
    dest_before: Rows,
    dest_after: Rows,
    /// Destination fields (outside the map's declared fields) that changed on
    /// a mapped row between the program pins.
    field_gaps: BTreeSet<String>,
    /// Program rows in a covered relation that the map does not account for
    /// (no mapped source row), at each endpoint.
    extra_before: Rows,
    extra_after: Rows,
    /// The mapped source snapshots (destination coordinates) at each endpoint.
    mapped_before: Rows,
    mapped_after: Rows,
    evidence: ProgramEvidence,
}

/// Stability of a claim footprint across a verified projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FootprintImpact {
    Stable,
    MayChange { hits: Vec<Id> },
    Unknown { reasons: BTreeSet<String> },
}

impl VerifiedProjection {
    pub fn target(&self) -> &ProjectionTarget {
        &self.target
    }
    /// Reference of the receipt that was verified.
    pub fn receipt(&self) -> &Ref {
        &self.receipt
    }
    /// Destination relations the map covers.
    pub fn covered_relations(&self) -> &BTreeSet<String> {
        &self.covered
    }
    /// Source relations declared excluded that actually held rows.
    pub fn excluded_relations(&self) -> &BTreeSet<String> {
        &self.excluded
    }
    /// Source relations/fields the map neither maps nor excludes.
    pub fn source_gaps(&self) -> &BTreeSet<String> {
        &self.source_gaps
    }
    /// Destination relations that changed in ways the source edge does not
    /// explain.
    pub fn destination_gaps(&self) -> &BTreeSet<String> {
        &self.dest_gaps
    }
    /// Undeclared destination fields that changed on mapped rows.
    pub fn destination_field_gaps(&self) -> &BTreeSet<String> {
        &self.field_gaps
    }
    /// Program rows (either endpoint) in covered relations that no mapped
    /// source row accounts for.
    pub fn unaccounted_members(&self) -> BTreeSet<Id> {
        self.extra_before
            .keys()
            .chain(self.extra_after.keys())
            .cloned()
            .collect()
    }
    /// Provenance of the program rows this projection was verified against.
    pub fn program_evidence(&self) -> ProgramEvidence {
        self.evidence
    }
    /// True only when the program rows were read through the authenticated
    /// pin journal.
    pub fn authenticated_pin_evidence(&self) -> bool {
        self.evidence == ProgramEvidence::AuthenticatedPin
    }
    /// The verified destination-coordinate delta.
    pub fn mapped_delta(&self) -> &[Edit] {
        &self.mapped_delta
    }

    /// Classify a claim whose read footprint is `relations` (destination
    /// relation names). A claim outside the map, or reading a relation with
    /// an unexplained change, is Unknown (V-2).
    ///
    /// Without knowing how the claim reads, every relation is treated as
    /// scanned in full: a program member the map does not account for makes
    /// it Unknown.
    pub fn footprint(&self, relations: &BTreeSet<String>) -> FootprintImpact {
        let scans: Vec<Extent> = relations
            .iter()
            .map(|r| Extent::All {
                relation: r.clone(),
            })
            .collect();
        self.classify(relations, &[], &scans)
    }

    /// Classify a claim by its exact reads: the rows it looks up and the
    /// extents (selections) it scans.
    pub fn classify_reads(&self, rows: &[Id], scans: &[Extent]) -> FootprintImpact {
        let mut relations: BTreeSet<String> = rows.iter().map(|r| r.relation.clone()).collect();
        for e in scans {
            let (Extent::All { relation } | Extent::Incoming { relation, .. }) = e;
            relations.insert(relation.clone());
        }
        self.classify(&relations, rows, scans)
    }

    /// Does a program row the map does not account for fall in this extent
    /// (at either endpoint)?
    fn extent_has_unaccounted(&self, extent: &Extent) -> bool {
        let rows = self.extra_before.iter().chain(self.extra_after.iter());
        match extent {
            Extent::All { relation } => rows.into_iter().any(|(id, _)| &id.relation == relation),
            Extent::Incoming {
                relation,
                arrow,
                key,
            } => {
                if rows.into_iter().any(|(id, f)| {
                    &id.relation == relation && f.get(arrow).is_some_and(|v| v == key)
                }) {
                    return true;
                }
                // The selection on the rows the map DOES account for: a
                // predicate input the map does not carry (an undeclared
                // field) can select differently in the actual snapshot than
                // in the mapped one. Compare membership at BOTH endpoints.
                let select = |rows: &Rows| -> BTreeSet<Id> {
                    rows.iter()
                        .filter(|(id, f)| {
                            &id.relation == relation && f.get(arrow).is_some_and(|v| v == key)
                        })
                        .map(|(id, _)| id.clone())
                        .collect()
                };
                select(&self.dest_before) != select(&self.mapped_before)
                    || select(&self.dest_after) != select(&self.mapped_after)
            }
        }
    }

    /// Classify a claim by what it reads: relations, the specific rows it
    /// looks up, and the extents (selections) it scans.
    fn classify(
        &self,
        relations: &BTreeSet<String>,
        row_reads: &[Id],
        scans: &[Extent],
    ) -> FootprintImpact {
        let mut reasons = BTreeSet::new();
        for id in row_reads {
            if self.extra_before.contains_key(id) || self.extra_after.contains_key(id) {
                reasons.insert(format!("unaccounted_member:{}", id.relation));
            }
        }
        for e in scans {
            if self.extent_has_unaccounted(e) {
                let (Extent::All { relation } | Extent::Incoming { relation, .. }) = e;
                reasons.insert(format!("unaccounted_member:{relation}"));
            }
        }
        for r in relations {
            if !self.covered.contains(r) {
                reasons.insert(format!("outside_projection:{r}"));
            }
            if self.dest_gaps.contains(r) {
                reasons.insert(format!("unexplained_destination_change:{r}"));
            }
        }
        if relations.is_empty() {
            reasons.insert("empty_footprint".into());
        }
        if !reasons.is_empty() {
            return FootprintImpact::Unknown { reasons };
        }
        let hits: Vec<Id> = self
            .mapped_delta
            .iter()
            .filter(|e| relations.contains(&e.id.relation))
            .map(|e| e.id.clone())
            .collect();
        if hits.is_empty() {
            FootprintImpact::Stable
        } else {
            FootprintImpact::MayChange { hits }
        }
    }
}

/// F8 `verify_projection`. Checks every binding of the receipt against the
/// consumer's expectation, then recomputes both mapped snapshots and deltas
/// from the rows at the named pins and compares them with the program
/// world's actual rows on the declared coordinates.
pub fn verify_projection(
    store: &PinnedStore,
    program: &dyn ProgramReader,
    expected: &ProjectionTarget,
    receipt: &ProjectionReceipt,
    map: &ProjectionMap,
    m: &mut Meter,
) -> Result<Run<VerifiedProjection>, DepError> {
    if receipt.source != expected.source {
        return Err(invalid("source_edge_mismatch"));
    }
    if receipt.program_before != expected.program_before {
        return Err(invalid("program_before_pin_mismatch"));
    }
    if receipt.program_after != expected.program_after {
        return Err(invalid("program_after_pin_mismatch"));
    }
    if receipt.mapping != expected.mapping {
        return Err(invalid("mapping_reference_mismatch"));
    }
    let named = doc_ref(map).map_err(|e| invalid(e.to_string()))?;
    if named != expected.mapping {
        return Err(invalid("mapping_document_mismatch"));
    }
    map.validate().map_err(invalid)?;
    let s = fin!(read_snapshots(
        store,
        program,
        &expected.source,
        &expected.program_before,
        &expected.program_after,
        m
    )?);
    if let Err(l) = m.charge(
        Limit::Work,
        (s.src_before.len() + s.src_after.len() + s.dest_before.len() + s.dest_after.len()) as u64
            + 1,
    ) {
        return unfinished(l);
    }
    // Independent recomputation: the receipt must equal what the rows say.
    let derived = derive_receipt(
        map,
        expected.source,
        expected.program_before,
        expected.program_after,
        &s,
    )?;
    macro_rules! same {
        ($f:ident) => {
            if derived.$f != receipt.$f {
                return Err(invalid(concat!(stringify!($f), "_mismatch")));
            }
        };
    }
    same!(source_before_rows);
    same!(source_after_rows);
    same!(source_delta);
    same!(mapped_before);
    same!(mapped_after);
    same!(projected_delta);
    same!(program_before_rows);
    same!(program_after_rows);

    let mb = map.apply(&s.src_before);
    let ma = map.apply(&s.src_after);
    let coords = coordinates(&mb, &ma);
    // Equality with the mapped source snapshots on the declared coordinates,
    // at EACH endpoint: presence and every declared field.
    let dest_b = map.declared_view(&s.dest_before, &coords);
    let dest_a = map.declared_view(&s.dest_after, &coords);
    if dest_b != mb.rows {
        return Err(invalid("program_before_differs_from_mapped_source"));
    }
    if dest_a != ma.rows {
        return Err(invalid("program_after_differs_from_mapped_source"));
    }
    // Destination changes the source edge does not explain become gaps.
    let mut dest_gaps = BTreeSet::new();
    for e in diff_edits(&s.dest_before, &s.dest_after) {
        if !coords.contains(&e.id) {
            dest_gaps.insert(e.id.relation);
        }
    }
    // Fields outside the declared set that changed on a mapped row: the source
    // edge cannot explain them.
    let mut field_gaps = BTreeSet::new();
    for id in &coords {
        let Some(decl) = map.declared_fields(&id.relation) else {
            continue;
        };
        let undeclared = |rows: &Rows| -> BTreeMap<String, String> {
            rows.get(id)
                .map(|f| {
                    f.iter()
                        .filter(|(k, _)| !decl.contains(k.as_str()))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let (b, a) = (undeclared(&s.dest_before), undeclared(&s.dest_after));
        for k in b.keys().chain(a.keys()).collect::<BTreeSet<_>>() {
            if b.get(k) != a.get(k) {
                field_gaps.insert(format!("unmapped_destination_field:{}.{k}", id.relation));
                dest_gaps.insert(id.relation.clone());
            }
        }
    }
    // Program members of a covered relation that no mapped source row
    // accounts for, at EACH endpoint (stable extras included).
    let covered = map.covered_relations();
    let extras = |rows: &Rows| -> Rows {
        rows.iter()
            .filter(|(id, _)| covered.contains(&id.relation) && !coords.contains(id))
            .map(|(id, f)| (id.clone(), f.clone()))
            .collect()
    };
    let extra_before = extras(&s.dest_before);
    let extra_after = extras(&s.dest_after);
    let mut source_gaps = mb.gaps;
    source_gaps.extend(ma.gaps);
    // A mapped relation with an unmapped field is partial on that relation.
    for g in &source_gaps {
        if let Some(rest) = g.strip_prefix("unmapped_field:") {
            if let Some((rel, _)) = rest.split_once('.') {
                if let Some(rm) = map.relations.iter().find(|r| r.source == rel) {
                    dest_gaps.insert(rm.dest.clone());
                }
            }
        }
    }
    let mut excluded = mb.excluded;
    excluded.extend(ma.excluded);
    Ok(Run::Finished(VerifiedProjection {
        target: expected.clone(),
        receipt: doc_ref(receipt).map_err(|e| invalid(e.to_string()))?,
        covered: map.covered_relations(),
        excluded,
        source_gaps,
        dest_gaps,
        mapped_delta: diff_edits(&mb.rows, &ma.rows),
        dest_before: s.dest_before,
        dest_after: s.dest_after,
        field_gaps,
        extra_before,
        extra_after,
        mapped_before: mb.rows,
        mapped_after: ma.rows,
        evidence: if s.authenticated {
            ProgramEvidence::AuthenticatedPin
        } else {
            ProgramEvidence::CallerAttested
        },
    }))
}

fn footprint_of(deps: &super::impact::classify::Deps) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = deps.rows.iter().map(|r| r.row.relation.clone()).collect();
    for s in &deps.scans {
        out.insert(match &s.extent {
            Extent::All { relation } | Extent::Incoming { relation, .. } => relation.clone(),
        });
    }
    out
}

/// Classify a claim's exact reads (rows looked up, extents scanned).
fn classify_deps(vp: &VerifiedProjection, deps: &super::impact::classify::Deps) -> FootprintImpact {
    let rows: Vec<Id> = deps.rows.iter().map(|r| r.row.clone()).collect();
    let scans: Vec<Extent> = deps.scans.iter().map(|s| s.extent.clone()).collect();
    vp.classify_reads(&rows, &scans)
}

/// Impact of the verified projection on the PROGRAM world's claims, across
/// the program pins. `required_scope` is the one the projection was verified
/// for. Claim keys are compared per key at both endpoints (membership
/// Appeared/Disappeared/PresentBoth/Unknown); a `Stable` verdict whose read
/// footprint leaves the verified projection's coverage is downgraded to
/// `Unknown`.
pub fn projected_impact(
    vp: &VerifiedProjection,
    ex: &Extractors,
    claims: &dyn ClaimSource,
    m: &mut Meter,
) -> Result<Run<ImpactReport>, DepError> {
    let from = Point::Published(vp.target.program_before);
    let to = Point::Published(vp.target.program_after);
    // Program-world identity coordinates are not attested by a row reader:
    // identity-bearing claims stay Unknown.
    let delta = VerifiedDelta::between(from.clone(), to, &vp.dest_before, &vp.dest_after, None);
    let mut report = match impact_rows(
        RowAuth::from_flag(vp.authenticated_pin_evidence()),
        ex,
        &delta,
        &vp.dest_before,
        &vp.dest_after,
        claims,
        &vp.target.required_scope,
        m,
    )? {
        Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        Run::Finished(r) => r,
    };
    for c in &mut report.claims {
        // Caller-attested rows are never authenticated pin evidence: no
        // settled impact (Stable, MayChange or Changed) may be reported.
        if !vp.authenticated_pin_evidence()
            && !matches!(c.value_impact, ValueImpact::Unknown { .. })
        {
            c.value_impact = ValueImpact::Unknown {
                reasons: BTreeSet::from(["caller_attested".to_string()]),
            };
            continue;
        }
        if c.value_impact != ValueImpact::Stable {
            continue;
        }
        let deps = match extract_metered(ex, &c.key, &vp.dest_before, &from, m) {
            Ok(Some((_, deps))) => deps,
            Ok(None) => continue,
            Err(limit) => return unfinished(limit),
        };
        if let FootprintImpact::Unknown { reasons } = classify_deps(vp, &deps) {
            c.value_impact = ValueImpact::Unknown { reasons };
        }
    }
    Ok(Run::Finished(report))
}

/// The footprint relations of one claim at the projection's before endpoint.
pub fn claim_footprint(
    vp: &VerifiedProjection,
    ex: &Extractors,
    key: &ClaimKey,
) -> Option<BTreeSet<String>> {
    let at = Point::Published(vp.target.program_before);
    extract(ex, key, &vp.dest_before, &at).map(|(_, d)| footprint_of(&d))
}

/// The expected inventory of the projection's required scope, resolved at
/// BOTH program endpoints from the verified program rows. Empty gap sets do
/// not make coverage complete: the scope must resolve complete at each
/// endpoint.
pub fn resolve_projection_inventory(
    vp: &VerifiedProjection,
    ex: &Extractors,
    claims: &dyn ClaimSource,
    meter: &mut Meter,
) -> Result<Run<(Inventory, Inventory)>, DepError> {
    let mut resolve = |pin, rows: &Rows| {
        verify_inventory_rows_metered(
            ex,
            &Point::Published(pin),
            rows,
            &vp.target.required_scope,
            claims,
            meter,
        )
    };
    let before = match resolve(vp.target.program_before, &vp.dest_before) {
        Ok(v) => v,
        Err(limit) => return unfinished(limit),
    };
    let after = match resolve(vp.target.program_after, &vp.dest_after) {
        Ok(v) => v,
        Err(limit) => return unfinished(limit),
    };
    Ok(Run::Finished((
        before.inventory().clone(),
        after.inventory().clone(),
    )))
}
