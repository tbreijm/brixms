//! Claim inventories, per-key impact, edge reports and `recheck_at` (F6).
//!
//! Core rules, enforced here and attacked by `tests/impact_transport.rs`:
//!
//! * dependencies and claim coverage are verified at BOTH endpoints;
//! * missing, divergent or tampered evidence is `Unknown` with a name, never
//!   a silent pass;
//! * an unchanged value never transfers a grade: the destination grade comes
//!   only from evidence verified at the destination point;
//! * a receipt is exact-pin: `receipt_valid_at` names the pin it was
//!   verified at and never the destination;
//! * only a verified RegisteredWorld inventory supports a registry-wide
//!   statement; an Explicit scope covers exactly its named keys.
use super::super::categorical::PinnedStore;
use super::super::transition_contract::{
    decode_doc_canonical, digest_hex, doc_digest_of_bytes, doc_ref, encode_doc, pin_strict,
    DepError, Id, Limit, Meter, Pin, Point, Ref, Run, Set, WireDoc, WireLimits, D,
};
use super::super::transition_preview::proof_publication::v2::{self, Site};
use super::super::transition_preview::PreviewError;
use super::super::transition_preview::{Rows, Rule};
use super::classify::{
    classify, extract, extract_metered, jkey_public, ClaimKey, ClaimKind, Deps, Evaluated,
    Extractors, Locus, ValueImpact, FORMAT_DEPENDENCIES,
};
use super::delta::{
    identity_changes, rows_of, unfinished, Delta, Edge, EdgeProvenance, VerifiedDelta, VerifiedEdge,
};
use super::eligibility::{self, RowAuth};
use brix_canon::{CanonWriter, Domain};
use brix_kernel::Budget;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const FORMAT_IMPACT: &str = "brix.world.impact@1";
pub const FORMAT_EDGE_IMPACT: &str = "brix.world.edge-impact@1";
/// Grade string of a claim re-derived by a registered, trusted evaluator.
pub const GRADE_REPLAYED: &str = "replayed";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRef {
    pub key: ClaimKey,
    pub origin: Point,
    #[serde(with = "digest_hex")]
    pub target_id: D,
    pub evidence: Option<Ref>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    deny_unknown_fields,
    try_from = "InventoryScopeWire"
)]
pub enum InventoryScope {
    RegisteredWorld,
    Explicit {
        /// A non-Id set: canonical member byte order on the wire (F0 247, F1
        /// 306), duplicates refused at admission.
        #[serde(with = "super::super::transition_contract::wire_set_json")]
        keys: Set<ClaimKey>,
    },
}

/// Strict decoding of [`InventoryScope`]: serde's internally tagged unit
/// variant silently drops sibling fields, so each variant's exact field set is
/// checked here (an unknown or missing field is an error naming the field).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InventoryScopeWire {
    kind: String,
    #[serde(default, with = "scope_keys_opt")]
    keys: Option<Set<ClaimKey>>,
}

mod scope_keys_opt {
    use super::*;
    use serde::{Deserialize, Deserializer};
    pub fn deserialize<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<Option<Set<ClaimKey>>, D::Error> {
        #[derive(Deserialize)]
        struct W(
            #[serde(with = "super::super::super::transition_contract::wire_set_json")]
            Set<ClaimKey>,
        );
        Ok(Some(W::deserialize(de)?.0))
    }
}

impl TryFrom<InventoryScopeWire> for InventoryScope {
    type Error = String;
    fn try_from(w: InventoryScopeWire) -> Result<Self, String> {
        match (w.kind.as_str(), w.keys) {
            ("registered_world", None) => Ok(Self::RegisteredWorld),
            ("registered_world", Some(_)) => {
                Err("$.scope.keys: unknown field `keys` for scope kind `registered_world`".into())
            }
            ("explicit", Some(keys)) => Ok(Self::Explicit { keys }),
            ("explicit", None) => {
                Err("$.scope.keys: missing field `keys` for scope kind `explicit`".into())
            }
            (other, _) => Err(format!("$.scope.kind: unknown scope kind `{other}`")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub scope: InventoryScope,
    pub claims: Vec<ClaimRef>,
    pub complete: bool,
    #[serde(with = "super::super::transition_contract::wire_set_json")]
    pub missing_scopes: BTreeSet<String>,
}

/// A checked inventory: declared scope, checked members, coverage gaps. Only
/// this type can contribute a completeness finding.
#[derive(Clone, Debug)]
pub struct VerifiedInventory {
    at: Point,
    inventory: Inventory,
}
impl VerifiedInventory {
    pub fn at(&self) -> &Point {
        &self.at
    }
    pub fn inventory(&self) -> &Inventory {
        &self.inventory
    }
}

/// A dependency record that matched an independent extraction.
#[derive(Clone, Debug)]
pub struct VerifiedDeps {
    claim: ClaimRef,
    deps: Deps,
    violated: bool,
    reference: Ref,
}
impl VerifiedDeps {
    pub fn claim(&self) -> &ClaimRef {
        &self.claim
    }
    pub fn deps(&self) -> &Deps {
        &self.deps
    }
    pub fn violated(&self) -> bool {
        self.violated
    }
    pub fn reference(&self) -> &Ref {
        &self.reference
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceValidity {
    ExactPin {
        #[serde(with = "pin_strict")]
        value: Pin,
    },
    ExactEdge {
        value: Edge,
    },
    ContextBound {
        #[serde(with = "digest_hex")]
        ctx: D,
    },
    Unverified {
        reason: String,
    },
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtGrade {
    #[serde(with = "pin_strict")]
    pub at: Pin,
    #[serde(with = "digest_hex")]
    pub target: D,
    pub issuer: String,
    pub grade: String,
    pub evidence: Ref,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Destination {
    Pending { reason: String },
    Rechecked { grade: AtGrade },
    Established { grade: AtGrade },
    Violated { target: Ref, evidence: Ref },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Membership {
    PresentBoth,
    Appeared,
    Disappeared,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimImpact {
    pub key: ClaimKey,
    pub before: Option<ClaimRef>,
    pub after: Option<ClaimRef>,
    pub membership: Membership,
    pub value_impact: ValueImpact,
    pub receipt_valid_at: EvidenceValidity,
    pub source_grade: Option<AtGrade>,
    /// A verified VIOLATED judgment at the source: negative evidence, never a
    /// grade (D-REFUTE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_violation: Option<SourceViolation>,
    pub destination: Destination,
}

/// Verified negative evidence at the source endpoint of an impact claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceViolation {
    #[serde(with = "pin_strict")]
    pub at: Pin,
    pub witness: Ref,
    /// The verified dependency record the violation was re-derived from.
    pub evidence: Ref,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpactReport {
    pub from: Point,
    pub to: Point,
    pub delta: Delta,
    pub claims: Vec<ClaimImpact>,
    pub before_inventory: Inventory,
    pub after_inventory: Inventory,
    pub with_verified_deps: u64,
}
impl WireDoc for ImpactReport {
    const FORMAT: &'static str = FORMAT_IMPACT;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteImpact {
    pub site: Site,
    pub report: ImpactReport,
}

/// `child` is a published pin for a published edge, a candidate point for a
/// preview (the contract's `Edge` has no preview form).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeImpact {
    #[serde(with = "pin_strict")]
    pub parent: Pin,
    pub child: Point,
    pub sites: Vec<SiteImpact>,
    /// How the intermediate states were established. Omitted for a preview;
    /// `caller_attested` means the trace is NOT an authenticated published one.
    #[serde(default, skip_serializing_if = "EdgeProvenance::is_preview")]
    pub provenance: EdgeProvenance,
}
impl WireDoc for EdgeImpact {
    const FORMAT: &'static str = FORMAT_EDGE_IMPACT;
}

/// Canonically hashed read-only finish intent (opaque here).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundIntent {
    pub intent: Ref,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecheckTarget {
    Claim {
        #[serde(with = "pin_strict")]
        at: Pin,
        key: ClaimKey,
    },
    AppliedGate {
        edge: Edge,
        site: Site,
        gate: String,
        subject: Option<Id>,
    },
    ProposedGate {
        request: Ref,
        site: Site,
        gate: String,
        subject: Option<Id>,
    },
    ReadFinish {
        #[serde(with = "pin_strict")]
        target: Pin,
        intent: BoundIntent,
        gate: String,
    },
}

/// Opaque result of a re-derivation at one pin.
#[derive(Clone, Debug)]
pub struct VerifiedJudgment {
    grade: AtGrade,
}
impl VerifiedJudgment {
    pub fn at_grade(&self) -> &AtGrade {
        &self.grade
    }
}

/// A gate judgment at its semantic read point. A publication child, if any,
/// identifies the verified edge independently of the read locus.
#[derive(Clone, Debug, Serialize)]
pub struct VerifiedGateJudgment {
    at: Point,
    published_child: Option<Pin>,
    #[serde(flatten)]
    judgment: v2::GateJudgment,
}

impl VerifiedGateJudgment {
    pub fn at(&self) -> &Point {
        &self.at
    }

    pub fn judgment(&self) -> &v2::GateJudgment {
        &self.judgment
    }
}

/// A verified denial: checked binding, read locus, witness and polarity; no
/// lattice grade.
#[derive(Clone, Debug)]
pub struct VerifiedViolation {
    binding: ClaimKey,
    locus: Locus,
    witness: Ref,
    polarity: &'static str,
    gate: Option<Box<VerifiedGateJudgment>>,
}
impl VerifiedViolation {
    pub fn binding(&self) -> &ClaimKey {
        &self.binding
    }
    pub fn locus(&self) -> &Locus {
        &self.locus
    }
    pub fn witness(&self) -> &Ref {
        &self.witness
    }
    pub fn polarity(&self) -> &str {
        self.polarity
    }

    pub fn gate(&self) -> Option<&VerifiedGateJudgment> {
        self.gate.as_deref()
    }
}

#[derive(Clone, Debug)]
pub enum Recheck {
    Established(VerifiedJudgment),
    EstablishedGate(Box<VerifiedGateJudgment>),
    Violated(VerifiedViolation),
    Pending { reason: String },
}

/// Provider hints. Nothing it returns is trusted: inventories are rebuilt
/// from the pinned rows and evidence is re-derived before it counts.
pub trait ClaimSource {
    fn inventory(&self, at: &Point) -> Inventory;
    fn retained_deps(&self, c: &ClaimRef) -> Option<Ref>;
    /// Bytes behind a retained reference (a sidecar cache; may be missing or
    /// attacker-edited).
    fn blob(&self, r: &Ref) -> Option<Vec<u8>>;
}

// ---------------------------------------------------------------------------
// Dependency verification
// ---------------------------------------------------------------------------

pub(crate) fn target_ref(d: &D) -> Ref {
    Ref {
        format: "brix.world.claim-target@1".into(),
        digest: *d,
    }
}

fn short(e: &DepError) -> String {
    match e {
        DepError::Missing { .. } => "missing_deps".into(),
        DepError::Incompatible { dimension } => format!("incompatible:{dimension}"),
        DepError::Invalid { reason } => format!("invalid_deps:{reason}"),
        DepError::Store { reason } => format!("store:{reason}"),
    }
}

pub(crate) fn verify_deps_rows_metered(
    ex: &Extractors,
    claims: &dyn ClaimSource,
    claim: &ClaimRef,
    retained: &Ref,
    rows: &Rows,
    meter: &mut Meter,
) -> Result<Result<VerifiedDeps, Limit>, DepError> {
    if retained.format != FORMAT_DEPENDENCIES {
        return Err(DepError::Invalid {
            reason: "evidence is not a dependency record".into(),
        });
    }
    let bytes = claims.blob(retained).ok_or_else(|| DepError::Missing {
        artifact: retained.clone(),
    })?;
    if let Err(l) = meter.charge(Limit::Bytes, bytes.len() as u64) {
        return Ok(Err(l));
    }
    if doc_digest_of_bytes(FORMAT_DEPENDENCIES, &bytes) != retained.digest {
        return Err(DepError::Invalid {
            reason: "retained bytes do not match their reference".into(),
        });
    }
    let proposed: Deps =
        decode_doc_canonical(&bytes, &WireLimits::V1).map_err(|e| DepError::Invalid {
            reason: format!("record does not decode: {e:?}"),
        })?;
    let extracted = match extract_metered(ex, &claim.key, rows, &claim.origin, meter) {
        Ok(v) => v,
        Err(l) => return Ok(Err(l)),
    };
    let (out, derived) = extracted.ok_or_else(|| DepError::Incompatible {
        dimension: "no_evaluator_for_claim_kind".into(),
    })?;
    let (target, violated) = match out {
        Evaluated::Value(d) => (d, false),
        Evaluated::Violated(d) => (d, true),
        Evaluated::Absent => {
            return Err(DepError::Invalid {
                reason: "claim does not exist at its origin".into(),
            })
        }
        Evaluated::Failed(why) => {
            return Err(DepError::Invalid {
                reason: format!("independent evaluation failed: {why}"),
            })
        }
    };
    if target != claim.target_id {
        return Err(DepError::Invalid {
            reason: "claimed target differs from independent evaluation".into(),
        });
    }
    if proposed != derived {
        return Err(DepError::Invalid {
            reason: "record diverges from independent extraction".into(),
        });
    }
    Ok(Ok(VerifiedDeps {
        claim: claim.clone(),
        deps: derived,
        violated,
        reference: retained.clone(),
    }))
}

fn published(p: &Point) -> Result<Pin, DepError> {
    match p {
        Point::Published(pin) => Ok(*pin),
        Point::Simulated { .. } => Err(DepError::Incompatible {
            dimension: "simulated_point_has_no_published_pin".into(),
        }),
        Point::Candidate { .. } => Err(DepError::Incompatible {
            dimension: "candidate_point_needs_a_verified_edge".into(),
        }),
    }
}

/// Verify the retained dependency record of `claim` at its origin pin.
pub fn verify_deps(
    store: &PinnedStore,
    ex: &Extractors,
    claims: &dyn ClaimSource,
    claim: &ClaimRef,
    retained: &Ref,
    m: &mut Meter,
) -> Result<Run<VerifiedDeps>, DepError> {
    let pin = published(&claim.origin)?;
    let (rows, _lease) = match rows_of(store, &pin, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    match verify_deps_rows_metered(ex, claims, claim, retained, &rows, m)? {
        Ok(v) => Ok(Run::Finished(v)),
        Err(l) => unfinished(l),
    }
}

/// A freshly derived dependency record with its bytes, for a provider to
/// retain. The caller keeps the bytes; verification never trusts them.
#[derive(Clone, Debug)]
pub struct RetainedDeps {
    pub claim: ClaimRef,
    pub bytes: Vec<u8>,
    pub reference: Ref,
}

/// Derive and encode the record for `key` at `rows`/`at` (trusted recorder).
pub fn record_deps(
    ex: &Extractors,
    key: &ClaimKey,
    rows: &Rows,
    at: &Point,
) -> Result<Option<RetainedDeps>, DepError> {
    let Some((out, deps)) = extract(ex, key, rows, at) else {
        return Err(DepError::Incompatible {
            dimension: "no_evaluator_for_claim_kind".into(),
        });
    };
    let target = match out {
        Evaluated::Value(d) | Evaluated::Violated(d) => d,
        Evaluated::Absent => return Ok(None),
        Evaluated::Failed(why) => return Err(DepError::Invalid { reason: why }),
    };
    let bytes = encode_doc(&deps).map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    let reference = doc_ref(&deps).map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    Ok(Some(RetainedDeps {
        claim: ClaimRef {
            key: key.clone(),
            origin: at.clone(),
            target_id: target,
            evidence: Some(reference.clone()),
        },
        bytes,
        reference,
    }))
}

pub fn record_deps_metered(
    ex: &Extractors,
    key: &ClaimKey,
    rows: &Rows,
    at: &Point,
    meter: &mut Meter,
) -> Result<Result<Option<RetainedDeps>, Limit>, DepError> {
    let extracted = match extract_metered(ex, key, rows, at, meter) {
        Ok(v) => v,
        Err(l) => return Ok(Err(l)),
    };
    let Some((out, deps)) = extracted else {
        return Err(DepError::Incompatible {
            dimension: "no_evaluator_for_claim_kind".into(),
        });
    };
    let target = match out {
        Evaluated::Value(d) | Evaluated::Violated(d) => d,
        Evaluated::Absent => return Ok(Ok(None)),
        Evaluated::Failed(why) => return Err(DepError::Invalid { reason: why }),
    };
    let bytes = encode_doc(&deps).map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    if let Err(l) = meter.charge(Limit::Bytes, bytes.len() as u64) {
        return Ok(Err(l));
    }
    let reference = doc_ref(&deps).map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    Ok(Ok(Some(RetainedDeps {
        claim: ClaimRef {
            key: key.clone(),
            origin: at.clone(),
            target_id: target,
            evidence: Some(reference.clone()),
        },
        bytes,
        reference,
    })))
}

/// [`record_deps`] over the authenticated rows of a published pin.
pub fn record_deps_at(
    store: &PinnedStore,
    ex: &Extractors,
    key: &ClaimKey,
    pin: &Pin,
    m: &mut Meter,
) -> Result<Run<Option<RetainedDeps>>, DepError> {
    let (rows, _lease) = match rows_of(store, pin, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    if let Err(l) = m.charge(Limit::Work, rows.len() as u64 + 1) {
        return unfinished(l);
    }
    match record_deps_metered(ex, key, &rows, &Point::Published(*pin), m)? {
        Ok(v) => Ok(Run::Finished(v)),
        Err(l) => unfinished(l),
    }
}

// ---------------------------------------------------------------------------
// Inventories
// ---------------------------------------------------------------------------

fn member_metered(
    ex: &Extractors,
    key: &ClaimKey,
    rows: &Rows,
    at: &Point,
    hinted: &BTreeMap<ClaimKey, Ref>,
    missing: &mut BTreeSet<String>,
    meter: &mut Meter,
) -> Result<Option<ClaimRef>, Limit> {
    match extract_metered(ex, key, rows, at, meter)? {
        None => {
            missing.insert(format!("kind_unregistered:{:?}", key.kind).to_lowercase());
            Ok(None)
        }
        Some((Evaluated::Value(d) | Evaluated::Violated(d), _)) => Ok(Some(ClaimRef {
            key: key.clone(),
            origin: at.clone(),
            target_id: d,
            evidence: hinted.get(key).cloned(),
        })),
        Some((Evaluated::Absent, _)) => Ok(None),
        Some((Evaluated::Failed(why), _)) => {
            missing.insert(format!("evaluation_failed:{}:{why}", key.name));
            Ok(None)
        }
    }
}

pub(crate) fn verify_inventory_rows_metered(
    ex: &Extractors,
    at: &Point,
    rows: &Rows,
    scope: &InventoryScope,
    hints: &dyn ClaimSource,
    meter: &mut Meter,
) -> Result<VerifiedInventory, Limit> {
    let hint_inv = hints.inventory(at);
    let mut hinted: BTreeMap<ClaimKey, Ref> = BTreeMap::new();
    for c in hint_inv.claims.iter().filter(|c| c.origin == *at) {
        if let Some(r) = c.evidence.clone().or_else(|| hints.retained_deps(c)) {
            hinted.insert(c.key.clone(), r);
        }
    }
    let mut missing = BTreeSet::new();
    let mut claims = Vec::new();
    match scope {
        InventoryScope::RegisteredWorld => {
            let mut keys: BTreeSet<ClaimKey> = BTreeSet::new();
            let mut enumerable: BTreeSet<ClaimKind> = BTreeSet::new();
            let mut any = false;
            for e in ex.all() {
                any = true;
                missing.extend(e.uncovered());
                match e.enumerate(rows) {
                    Some(ks) => {
                        enumerable.insert(e.kind());
                        keys.extend(ks);
                    }
                    None => {
                        missing
                            .insert(format!("kind_not_enumerable:{:?}", e.kind()).to_lowercase());
                    }
                }
            }
            if !any {
                missing.insert("no_registered_extractors".to_string());
            }
            // A provider directory may name claims the registry does not
            // list; it cannot assert completeness, and an unknown member is a
            // named coverage gap rather than a silent inclusion.
            for k in hinted.keys() {
                if enumerable.contains(&k.kind) && !keys.contains(k) {
                    missing.insert(format!("unregistered_claim:{}/{}", k.name, k.entity));
                }
            }
            for k in &keys {
                if let Some(c) = member_metered(ex, k, rows, at, &hinted, &mut missing, meter)? {
                    claims.push(c);
                }
            }
        }
        InventoryScope::Explicit { keys } => {
            for k in keys {
                if let Some(c) = member_metered(ex, k, rows, at, &hinted, &mut missing, meter)? {
                    claims.push(c);
                }
            }
        }
    }
    claims.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(VerifiedInventory {
        at: at.clone(),
        inventory: Inventory {
            scope: scope.clone(),
            claims,
            complete: missing.is_empty(),
            missing_scopes: missing,
        },
    })
}

/// Verify the claim inventory of one published point for `scope`.
pub fn verify_inventory(
    store: &PinnedStore,
    ex: &Extractors,
    at: &Point,
    scope: &InventoryScope,
    hints: &dyn ClaimSource,
    m: &mut Meter,
) -> Result<Run<VerifiedInventory>, DepError> {
    let pin = published(at)?;
    let (rows, _lease) = match rows_of(store, &pin, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    if let Err(l) = m.charge(Limit::Work, rows.len() as u64 + 1) {
        return unfinished(l);
    }
    match verify_inventory_rows_metered(ex, at, &rows, scope, hints, m) {
        Ok(inv) => Ok(Run::Finished(inv)),
        Err(l) => unfinished(l),
    }
}

/// What a CLI should use when the user named no scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeChoice {
    RegisteredWorld,
    /// The registry could not be verified: named, never an implicit pass.
    Unknown {
        missing_scopes: BTreeSet<String>,
    },
}

/// Default CLI scope: RegisteredWorld only when its inventory verifies as
/// complete at `at`, otherwise named Unknown coverage.
pub fn default_scope(
    store: &PinnedStore,
    ex: &Extractors,
    at: Pin,
    hints: &dyn ClaimSource,
    m: &mut Meter,
) -> Result<Run<ScopeChoice>, DepError> {
    match verify_inventory(
        store,
        ex,
        &Point::Published(at),
        &InventoryScope::RegisteredWorld,
        hints,
        m,
    )? {
        Run::Unfinished(s) => Ok(Run::Unfinished(s)),
        Run::Finished(v) => Ok(Run::Finished(if v.inventory.complete {
            ScopeChoice::RegisteredWorld
        } else {
            ScopeChoice::Unknown {
                missing_scopes: v.inventory.missing_scopes.clone(),
            }
        })),
    }
}

// ---------------------------------------------------------------------------
// Impact
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(crate) fn impact_rows(
    auth: RowAuth,
    ex: &Extractors,
    delta: &VerifiedDelta,
    from_rows: &Rows,
    to_rows: &Rows,
    claims: &dyn ClaimSource,
    scope: &InventoryScope,
    m: &mut Meter,
) -> Result<Run<ImpactReport>, DepError> {
    let d = delta.delta();
    if let Err(l) = m.charge(Limit::Work, (from_rows.len() + to_rows.len()) as u64 + 1) {
        return unfinished(l);
    }
    let bi = match verify_inventory_rows_metered(ex, &d.from, from_rows, scope, claims, m) {
        Ok(inv) => inv,
        Err(l) => return unfinished(l),
    };
    let ai = match verify_inventory_rows_metered(ex, &d.to, to_rows, scope, claims, m) {
        Ok(inv) => inv,
        Err(l) => return unfinished(l),
    };
    let b_map: BTreeMap<&ClaimKey, &ClaimRef> =
        bi.inventory.claims.iter().map(|c| (&c.key, c)).collect();
    let a_map: BTreeMap<&ClaimKey, &ClaimRef> =
        ai.inventory.claims.iter().map(|c| (&c.key, c)).collect();
    let keys: BTreeSet<&ClaimKey> = b_map.keys().chain(a_map.keys()).copied().collect();
    let mut out = Vec::new();
    let mut verified = 0u64;
    for key in keys {
        if let Err(l) = m.charge(Limit::Work, 1) {
            return unfinished(l);
        }
        let before = b_map.get(key).map(|c| (*c).clone());
        let after = a_map.get(key).map(|c| (*c).clone());
        let membership = match (&before, &after) {
            (Some(_), Some(_)) => Membership::PresentBoth,
            (None, Some(_)) if bi.inventory.complete => Membership::Appeared,
            (Some(_), None) if ai.inventory.complete => Membership::Disappeared,
            _ => Membership::Unknown,
        };
        // Source endpoint: verified dependency record, or a named Unknown.
        let (mut value_impact, source_deps, mut receipt) = match &before {
            None => (
                ValueImpact::unknown("no_source_claim"),
                Option::None,
                EvidenceValidity::None,
            ),
            Some(b) => match &b.evidence {
                Option::None => (
                    ValueImpact::unknown("missing_deps"),
                    Option::None,
                    EvidenceValidity::None,
                ),
                Some(r) => match verify_deps_rows_metered(ex, claims, b, r, from_rows, m) {
                    Err(e) => (
                        ValueImpact::unknown(short(&e)),
                        Option::None,
                        EvidenceValidity::Unverified { reason: short(&e) },
                    ),
                    Ok(Err(l)) => return unfinished(l),
                    Ok(Ok(v)) => {
                        if auth.is_authenticated() {
                            verified += 1;
                        }
                        let validity = eligibility::source_receipt(auth, &d.from);
                        let impact = if auth.is_authenticated() {
                            classify(&v.deps, delta)
                        } else {
                            ValueImpact::unknown(eligibility::CALLER_ROWS)
                        };
                        (impact, Some(v), validity)
                    }
                },
            },
        };
        if membership == Membership::Disappeared && value_impact == ValueImpact::Stable {
            value_impact = ValueImpact::unknown("disappeared_without_dependency_hit");
        }
        // Exact recomputation at the destination upgrades MayChange to
        // Changed only when the trusted evaluator really disagrees.
        if let (ValueImpact::MayChange { .. }, Some(b), Point::Published(q)) =
            (&value_impact, &before, &d.to)
        {
            let extracted = match extract_metered(ex, key, to_rows, &d.to, m) {
                Ok(v) => v,
                Err(l) => return unfinished(l),
            };
            if let Some((Evaluated::Value(v) | Evaluated::Violated(v), _)) = extracted {
                if v != b.target_id {
                    let mut w = CanonWriter::new();
                    w.write_tag("brix.world.impact-comparison@1");
                    w.write_str(&b.target_id.to_hex());
                    w.write_str(&v.to_hex());
                    value_impact = ValueImpact::Changed {
                        at: *q,
                        comparison: Ref {
                            format: "brix.world.impact-comparison@1".into(),
                            digest: w.digest(Domain::Value),
                        },
                    };
                }
            }
        }
        if let (Some(_), Some(v)) = (&before, &source_deps) {
            // keep `receipt` as computed
            let _ = v;
        }
        // Grades belong to positive judgments over complete extraction only
        // (D-REFUTE): a violated source, or a partial record, gets none.
        let source_grade = source_deps
            .as_ref()
            .and_then(|v| eligibility::source_grade(auth, &d.from, v));
        if source_deps.is_none() && matches!(receipt, EvidenceValidity::ExactPin { .. }) {
            receipt = EvidenceValidity::None;
        }
        // Destination: only evidence verified AT the destination counts.
        let destination = match &after {
            Option::None => Destination::Pending {
                reason: if membership == Membership::Disappeared {
                    "claim_absent_at_destination".into()
                } else {
                    "destination_inventory_incomplete".into()
                },
            },
            Some(a) => match &a.evidence {
                Option::None => Destination::Pending {
                    reason: "destination_check_required".into(),
                },
                Some(r) => match verify_deps_rows_metered(ex, claims, a, r, to_rows, m) {
                    Err(e) => Destination::Pending {
                        reason: format!("destination_evidence_unverified:{}", short(&e)),
                    },
                    Ok(Err(l)) => return unfinished(l),
                    Ok(Ok(v))
                        if !v.violated()
                            && ex
                                .for_kind(key.kind)
                                .is_some_and(|e| !e.grades_destination()) =>
                    {
                        Destination::Pending {
                            reason: "standing_value_issues_no_grade".into(),
                        }
                    }
                    Ok(Ok(v)) => eligibility::destination(auth, &d.to, &v, r, source_deps.as_ref()),
                },
            },
        };
        let source_violation = match &source_deps {
            Some(v) if eligibility::source_violation_eligible(auth, &d.from, v) => {
                let Point::Published(p) = &d.from else {
                    unreachable!("eligibility requires a published point")
                };
                Some(SourceViolation {
                    at: *p,
                    witness: target_ref(&v.claim.target_id),
                    evidence: v.reference.clone(),
                })
            }
            _ => Option::None,
        };
        out.push(ClaimImpact {
            key: key.clone(),
            before,
            after,
            membership,
            value_impact,
            receipt_valid_at: receipt,
            source_grade,
            source_violation,
            destination,
        });
    }
    Ok(Run::Finished(ImpactReport {
        from: d.from.clone(),
        to: d.to.clone(),
        delta: d.clone(),
        claims: out,
        before_inventory: bi.inventory,
        after_inventory: ai.inventory,
        with_verified_deps: verified,
    }))
}

/// F6 `impact`: classify every claim of `expected_scope` across a verified
/// delta between two published points.
pub fn impact(
    store: &PinnedStore,
    ex: &Extractors,
    delta: &VerifiedDelta,
    claims: &dyn ClaimSource,
    expected_scope: &InventoryScope,
    m: &mut Meter,
) -> Result<Run<ImpactReport>, DepError> {
    let d = delta.delta();
    let (from, to) = (published(&d.from)?, published(&d.to)?);
    let (a, _la) = match rows_of(store, &from, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    let (b, _lb) = match rows_of(store, &to, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    // The delta must be the one these rows induce; a stale or foreign delta
    // would otherwise transport a verdict between the wrong states.
    if super::delta::diff_edits(&a, &b) != d.edits {
        return Err(DepError::Invalid {
            reason: "delta does not match the endpoint rows".into(),
        });
    }
    impact_rows(
        RowAuth::Authenticated,
        ex,
        delta,
        &a,
        &b,
        claims,
        expected_scope,
        m,
    )
}

/// F6 `impact_edge`: one `SiteImpact` per replayed step (candidate
/// namespace) and one for the net edge.
pub fn impact_edge(
    store: &PinnedStore,
    ex: &Extractors,
    edge: &VerifiedEdge,
    claims: &dyn ClaimSource,
    expected_scope: &InventoryScope,
    m: &mut Meter,
) -> Result<Run<EdgeImpact>, DepError> {
    // R06: the edge's endpoint rows must be exactly the consuming store's
    // rows at its pins; an edge built over another store's rows is refused.
    if let Err(l) = edge.check_bound_to(store, m)? {
        return unfinished(l);
    }
    let ids = identity_changes(store);
    let mut sites = Vec::new();
    for i in 0..edge.steps() {
        let delta = VerifiedDelta::between(
            edge.point(i).clone(),
            edge.point(i + 1).clone(),
            edge.rows(i),
            edge.rows(i + 1),
            ids.clone(),
        );
        match impact_rows(
            RowAuth::Authenticated,
            ex,
            &delta,
            edge.rows(i),
            edge.rows(i + 1),
            claims,
            expected_scope,
            m,
        )? {
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
            Run::Finished(report) => sites.push(SiteImpact {
                site: Site::Step { index: i as u32 },
                report,
            }),
        }
    }
    let net = VerifiedDelta::between(
        edge.point(0).clone(),
        edge.child().clone(),
        edge.rows(0),
        edge.rows(edge.steps()),
        ids,
    );
    match impact_rows(
        RowAuth::Authenticated,
        ex,
        &net,
        edge.rows(0),
        edge.rows(edge.steps()),
        claims,
        expected_scope,
        m,
    )? {
        Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        Run::Finished(report) => sites.push(SiteImpact {
            site: Site::Net,
            report,
        }),
    }
    Ok(Run::Finished(EdgeImpact {
        parent: edge.parent(),
        child: edge.child().clone(),
        sites,
        provenance: edge.provenance(),
    }))
}

/// Preview a unit and report its impact before anything is published: the
/// steps are replayed against the pinned parent, the child exists only in the
/// candidate namespace, and claims are read through the same authenticated
/// source and expected scope as a published edge.
pub fn preview_with_impact(
    store: &PinnedStore,
    ex: &Extractors,
    parent: Pin,
    steps: &[Rule],
    claims: &dyn ClaimSource,
    expected_scope: &InventoryScope,
    m: &mut Meter,
) -> Result<Run<EdgeImpact>, DepError> {
    match VerifiedEdge::replay(store, parent, Option::None, steps, m)? {
        Run::Unfinished(s) => Ok(Run::Unfinished(s)),
        Run::Finished(edge) => impact_edge(store, ex, &edge, claims, expected_scope, m),
    }
}

// ---------------------------------------------------------------------------
// Summaries
// ---------------------------------------------------------------------------

/// Counts and coverage of one report, quantified over its declared scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ImpactSummary {
    pub scope: InventoryScope,
    /// Only a verified complete RegisteredWorld supports registry-wide claims.
    pub registry_wide: bool,
    pub before_claims: usize,
    pub after_claims: usize,
    pub present_both: usize,
    pub appeared: usize,
    pub disappeared: usize,
    pub membership_unknown: usize,
    pub stable: usize,
    pub may_change: usize,
    pub changed: usize,
    pub unknown: usize,
    /// Claims with a source receipt valid at its own earlier pin and no
    /// verified judgment at the destination.
    pub source_only_receipts: usize,
    /// Claims whose destination judgment is pending.
    pub pending_destinations: usize,
    /// Claims with evidence newly verified at the destination.
    pub newly_established: usize,
    pub before_complete: bool,
    pub after_complete: bool,
    #[serde(with = "super::super::transition_contract::wire_set_json")]
    pub missing_scopes: BTreeSet<String>,
    /// All values stable: complete scope at both pins, equal verified key
    /// sets and `Stable` for each common key. False for an Explicit scope's
    /// registry-wide reading even if its named keys are all stable.
    pub all_stable: bool,
}

fn newly_verified(c: &ClaimImpact) -> bool {
    matches!(
        c.destination,
        Destination::Rechecked { .. } | Destination::Established { .. }
    )
}

impl ImpactReport {
    pub fn summary(&self) -> ImpactSummary {
        let count = |f: &dyn Fn(&ClaimImpact) -> bool| self.claims.iter().filter(|c| f(c)).count();
        let registered = self.before_inventory.scope == InventoryScope::RegisteredWorld
            && self.after_inventory.scope == InventoryScope::RegisteredWorld;
        let both_complete = self.before_inventory.complete && self.after_inventory.complete;
        let present = count(&|c| c.membership == Membership::PresentBoth);
        let stable = count(&|c| c.value_impact == ValueImpact::Stable);
        let mut missing = self.before_inventory.missing_scopes.clone();
        missing.extend(self.after_inventory.missing_scopes.iter().cloned());
        ImpactSummary {
            scope: self.before_inventory.scope.clone(),
            registry_wide: registered && both_complete,
            before_claims: self.before_inventory.claims.len(),
            after_claims: self.after_inventory.claims.len(),
            present_both: present,
            appeared: count(&|c| c.membership == Membership::Appeared),
            disappeared: count(&|c| c.membership == Membership::Disappeared),
            membership_unknown: count(&|c| c.membership == Membership::Unknown),
            stable,
            may_change: count(&|c| matches!(c.value_impact, ValueImpact::MayChange { .. })),
            changed: count(&|c| matches!(c.value_impact, ValueImpact::Changed { .. })),
            unknown: count(&|c| matches!(c.value_impact, ValueImpact::Unknown { .. })),
            source_only_receipts: count(&|c| {
                matches!(c.receipt_valid_at, EvidenceValidity::ExactPin { .. })
                    && !newly_verified(c)
            }),
            pending_destinations: count(&|c| matches!(c.destination, Destination::Pending { .. })),
            newly_established: count(&newly_verified),
            before_complete: self.before_inventory.complete,
            after_complete: self.after_inventory.complete,
            missing_scopes: missing,
            all_stable: registered
                && both_complete
                && present == self.claims.len()
                && stable == self.claims.len(),
        }
    }
}

impl ImpactSummary {
    /// Canonical identity of the coverage statement: scope, completeness and
    /// named gaps. Two reports with different scopes never share it.
    pub fn coverage_digest(&self) -> D {
        let mut w = CanonWriter::new();
        w.write_tag("brix.world.impact-coverage@1");
        w.write_str(&jkey_public(&self.scope));
        w.write_bool(self.registry_wide);
        w.write_bool(self.before_complete);
        w.write_bool(self.after_complete);
        for s in &self.missing_scopes {
            w.write_str(s);
        }
        w.digest(Domain::Value)
    }
}

// ---------------------------------------------------------------------------
// recheck_at
// ---------------------------------------------------------------------------

/// F6 `recheck_at`. A `Claim` target is re-derived at its pin by the
/// registered evaluator. An `AppliedGate` target replays the published unit's
/// retained record and reports the named gate's judgment at the named site.
/// A `ProposedGate` needs the request document ([`recheck_proposed_gate_at`]);
/// a `ReadFinish` intent cannot be resolved from a bare reference (see
/// [`recheck_read_finish_at`]), so both
/// stay `Pending` here, never a grade.
pub fn recheck_at(
    store: &PinnedStore,
    ex: &Extractors,
    target: &RecheckTarget,
    m: &mut Meter,
) -> Result<Run<Recheck>, DepError> {
    recheck_at_with(
        store,
        ex,
        target,
        Budget::new(GATE_BUDGET.0, GATE_BUDGET.1),
        m,
    )
}

/// [`recheck_at`] with the caller's kernel/replay budget for gate targets. An
/// exhausted budget is an interruption (`Unfinished`), never a verdict.
pub fn recheck_at_with(
    store: &PinnedStore,
    ex: &Extractors,
    target: &RecheckTarget,
    budget: Budget,
    m: &mut Meter,
) -> Result<Run<Recheck>, DepError> {
    let (at, key) = match target {
        RecheckTarget::Claim { at, key } => (at, key),
        RecheckTarget::AppliedGate {
            edge,
            site,
            gate,
            subject,
        } => return recheck_applied(store, edge, site, gate, subject.as_ref(), budget, m),
        RecheckTarget::ProposedGate { .. } => {
            return Ok(Run::Finished(Recheck::Pending {
                reason: "proposed_request_document_not_supplied".into(),
            }))
        }
        RecheckTarget::ReadFinish { .. } => {
            return Ok(Run::Finished(Recheck::Pending {
                reason: "read_finish_intent_document_not_supplied".into(),
            }))
        }
    };
    let (rows, _lease) = match rows_of(store, at, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    if let Err(l) = m.charge(Limit::Work, rows.len() as u64 + 1) {
        return unfinished(l);
    }
    let point = Point::Published(*at);
    let extracted = match extract_metered(ex, key, &rows, &point, m) {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    let Some((out, deps)) = extracted else {
        return Ok(Run::Finished(Recheck::Pending {
            reason: "no_evaluator_for_claim_kind".into(),
        }));
    };
    let evidence = doc_ref(&deps).map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    // One eligibility rule for impact and recheck (R17).
    let verdict = match &out {
        Evaluated::Value(_) => eligibility::recheck(false, deps.complete),
        Evaluated::Violated(_) => eligibility::recheck(true, deps.complete),
        _ => eligibility::recheck(false, true),
    };
    Ok(Run::Finished(match out {
        Evaluated::Absent => Recheck::Pending {
            reason: "claim_absent_at_pin".into(),
        },
        Evaluated::Failed(why) => Recheck::Pending {
            reason: format!("evaluation_failed:{why}"),
        },
        Evaluated::Value(_) if matches!(verdict, eligibility::RecheckVerdict::Pending(_)) => {
            let eligibility::RecheckVerdict::Pending(reason) = verdict else {
                unreachable!()
            };
            Recheck::Pending {
                reason: reason.into(),
            }
        }
        Evaluated::Value(d) => Recheck::Established(VerifiedJudgment {
            grade: AtGrade {
                at: *at,
                target: d,
                issuer: deps.extractor.digest.to_hex(),
                grade: GRADE_REPLAYED.into(),
                evidence,
            },
        }),
        Evaluated::Violated(w) => Recheck::Violated(VerifiedViolation {
            binding: key.clone(),
            locus: deps.loci.first().cloned().unwrap_or(Locus {
                side: super::classify::ReadSide::Source,
                at: point,
            }),
            witness: target_ref(&w),
            polarity: "dual_holds",
            gate: None,
        }),
    }))
}

const GATE_BUDGET: (usize, usize) = (5_000_000, 64);

fn gate_key(gate: &str, subject: Option<&Id>) -> ClaimKey {
    ClaimKey {
        kind: ClaimKind::ProofGate,
        name: gate.to_owned(),
        entity: subject
            .map(|s| format!("{}/{}", s.relation, s.key))
            .unwrap_or_default(),
        params: D::from_bytes([0; 32]),
    }
}

fn gate_outcome(judgment: v2::GateJudgment, published_child: Option<Pin>) -> Recheck {
    gate_outcome_at(judgment, published_child, None)
}

/// `gate_outcome`; `read_at` is the published pin a read-only finish gate was
/// judged on (its locus is that pin, not a candidate).
fn gate_outcome_at(
    judgment: v2::GateJudgment,
    published_child: Option<Pin>,
    read_at: Option<Pin>,
) -> Recheck {
    use super::super::transition_preview::proof_gate::wire::Side;
    use super::classify::ReadSide;
    let (side, at) = match (judgment.judged_at.side, read_at) {
        (_, Some(pin)) => (ReadSide::Result, Point::Published(pin)),
        (Side::Parent, None) => (
            ReadSide::Parent,
            Point::Published(judgment.judged_at.parent),
        ),
        (Side::Result, None) => (
            ReadSide::Result,
            Point::Candidate {
                parent: judgment.judged_at.parent,
                logical: judgment.judged_at.rows,
                step: match judgment.site {
                    Site::Step { index } => Some(index),
                    Site::Net | Site::Finish => None,
                },
            },
        ),
    };
    let gate = Box::new(VerifiedGateJudgment {
        at: at.clone(),
        published_child,
        judgment,
    });
    if gate.judgment.positive {
        Recheck::EstablishedGate(gate)
    } else {
        Recheck::Violated(VerifiedViolation {
            binding: gate_key(&gate.judgment.gate, gate.judgment.subject.as_ref()),
            locus: Locus { side, at },
            witness: gate.judgment.evidence.clone(),
            polarity: if gate.judgment.proposition.is_some() {
                "dual_holds"
            } else {
                "decision_denied"
            },
            gate: Some(gate),
        })
    }
}

fn gate_error(e: PreviewError) -> Result<Run<Recheck>, DepError> {
    match e {
        PreviewError::BudgetExceeded => unfinished(Limit::Work),
        // A policy cap (gate limits) is not a dependency error and not a
        // verdict: the recheck is Pending with the cap and its scope named.
        PreviewError::GateInconclusive { gate, reason } => Ok(Run::Finished(Recheck::Pending {
            reason: format!("gate_inconclusive:{gate}:{reason}"),
        })),
        other => Err(DepError::Invalid {
            reason: format!("gate recheck refused: {other}"),
        }),
    }
}

fn recheck_applied(
    store: &PinnedStore,
    edge: &Edge,
    site: &Site,
    gate: &str,
    subject: Option<&Id>,
    budget: Budget,
    m: &mut Meter,
) -> Result<Run<Recheck>, DepError> {
    let Some(root) = store.world_root() else {
        return Ok(Run::Finished(Recheck::Pending {
            reason: "gate_recheck_needs_an_authenticated_managed_world".into(),
        }));
    };
    if edge.parent.manifest_digest != edge.child.manifest_digest
        || edge.parent.revision_seq.checked_add(1) != Some(edge.child.revision_seq)
    {
        return Ok(Run::Finished(Recheck::Pending {
            reason: "edge_is_not_one_published_unit".into(),
        }));
    }
    if let Err(l) = m.charge(Limit::Work, 1) {
        return unfinished(l);
    }
    match v2::recheck_applied_gate(root, edge.parent, edge.child, site, gate, subject, budget) {
        Ok(None) => Ok(Run::Finished(Recheck::Pending {
            reason: "no_such_gate_at_site".into(),
        })),
        Ok(Some(j)) => Ok(Run::Finished(gate_outcome(j, Some(edge.child)))),
        Err(e) => gate_error(e),
    }
}

/// `recheck_at` for a `ReadFinish` whose exact bound intent the caller holds.
/// The document must hash to the reference the target names. The named
/// policy `FinishIntegrity` gate is replayed on the authenticated rows at the
/// exact published target by the one shared finish-gate verifier
/// (`v2::recheck_finish_gates`, also behind plot/finish/verify-completion);
/// the judgment's locus is that published target. Nothing is published.
pub fn recheck_read_finish_at(
    store: &PinnedStore,
    intent: &super::super::categorical::execute::BoundIntent,
    target: &RecheckTarget,
    budget: Budget,
    m: &mut Meter,
) -> Result<Run<Recheck>, DepError> {
    let RecheckTarget::ReadFinish {
        target: at,
        intent: named,
        gate,
    } = target
    else {
        return Err(DepError::Invalid {
            reason: "not a read-finish target".into(),
        });
    };
    let digest = intent.intent_ref().map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    if named.intent != digest {
        return Err(DepError::Invalid {
            reason: "intent document does not match the named reference".into(),
        });
    }
    let Some(root) = store.world_root() else {
        return Ok(Run::Finished(Recheck::Pending {
            reason: "gate_recheck_needs_an_authenticated_managed_world".into(),
        }));
    };
    if let Err(l) = m.charge(Limit::Work, 1) {
        return unfinished(l);
    }
    let finish = v2::FinishIntent::new(
        intent.goal.clone(),
        *at,
        &intent.bindings,
        &intent.adoptions,
    );
    let mut budget = budget;
    match v2::recheck_finish_gates(root, &finish, Some(gate), &mut budget) {
        Ok(v2::FinishGates::Holds(js)) => Ok(Run::Finished(match js.into_iter().next() {
            Some(j) => gate_outcome_at(j, None, Some(*at)),
            None => Recheck::Pending {
                reason: "no_such_finish_gate".into(),
            },
        })),
        Ok(v2::FinishGates::Violated(j)) => Ok(Run::Finished(gate_outcome_at(*j, None, Some(*at)))),
        Err(e) => gate_error(e),
    }
}

/// `recheck_at` for a `ProposedGate` whose request document the caller holds.
/// The document must hash to the reference named by the target; the unit is
/// re-derived at its pinned parent and nothing is published.
pub fn recheck_proposed_gate_at(
    store: &PinnedStore,
    request: &v2::UnitRequest,
    target: &RecheckTarget,
    budget: Budget,
    m: &mut Meter,
) -> Result<Run<Recheck>, DepError> {
    let RecheckTarget::ProposedGate {
        request: named,
        site,
        gate,
        subject,
    } = target
    else {
        return Err(DepError::Invalid {
            reason: "not a proposed-gate target".into(),
        });
    };
    let digest = request.digest().map_err(|e| DepError::Invalid {
        reason: e.to_string(),
    })?;
    if named.format != "brix.world.transition.request@2" || named.digest != digest {
        return Err(DepError::Invalid {
            reason: "request document does not match the named reference".into(),
        });
    }
    let Some(root) = store.world_root() else {
        return Ok(Run::Finished(Recheck::Pending {
            reason: "gate_recheck_needs_an_authenticated_managed_world".into(),
        }));
    };
    if let Err(l) = m.charge(Limit::Work, 1) {
        return unfinished(l);
    }
    match v2::recheck_proposed_gate(root, request, site, gate, subject.as_ref(), budget) {
        Ok(v2::ProposedGate::Holds(j)) | Ok(v2::ProposedGate::Violated(j)) => {
            Ok(Run::Finished(gate_outcome(j, None)))
        }
        Ok(v2::ProposedGate::Unresolved(reason)) => Ok(Run::Finished(Recheck::Pending { reason })),
        Err(e) => gate_error(e),
    }
}

#[cfg(test)]
mod simulated_point_tests {
    //! A simulated point names no published revision, so nothing verified at
    //! one may be read as evidence about its base pin.
    use super::*;
    use brix_canon::Digest;

    fn simulated() -> Point {
        let d = Digest::from_bytes([1; 32]);
        Point::Simulated {
            base: Pin {
                manifest_digest: d,
                revision_seq: 1,
                revision_digest: d,
            },
            unit: 0,
            step: None,
            logical: d,
        }
    }

    fn verified(violated: bool) -> VerifiedDeps {
        let d = Digest::from_bytes([2; 32]);
        let reference = Ref {
            format: FORMAT_DEPENDENCIES.into(),
            digest: d,
        };
        VerifiedDeps {
            claim: ClaimRef {
                key: ClaimKey {
                    kind: ClaimKind::Decision,
                    name: "claim".into(),
                    entity: "e".into(),
                    params: d,
                },
                origin: simulated(),
                target_id: d,
                evidence: Some(reference.clone()),
            },
            deps: Deps {
                subject: d,
                loci: vec![],
                extractor: reference.clone(),
                rows: vec![],
                scans: vec![],
                idents: vec![],
                gaps: vec![],
                complete: true,
            },
            violated,
            reference,
        }
    }

    #[test]
    fn a_simulated_point_has_no_published_pin() {
        assert!(matches!(
            published(&simulated()),
            Err(DepError::Incompatible { dimension })
                if dimension == "simulated_point_has_no_published_pin"
        ));
    }

    #[test]
    fn a_source_record_at_a_simulated_point_is_not_an_exact_pin_receipt() {
        assert_eq!(
            eligibility::source_receipt(RowAuth::Authenticated, &simulated()),
            EvidenceValidity::Unverified {
                reason: "simulated_namespace_only".into()
            }
        );
    }

    #[test]
    fn no_verdict_is_issued_at_a_simulated_destination() {
        // A violation must not be reported as established about the base.
        for violated in [false, true] {
            let v = verified(violated);
            assert_eq!(
                eligibility::destination(
                    RowAuth::Authenticated,
                    &simulated(),
                    &v,
                    v.reference(),
                    Some(&v),
                ),
                Destination::Pending {
                    reason: "simulated_namespace_only".into()
                },
                "violated: {violated}"
            );
        }
    }
}
