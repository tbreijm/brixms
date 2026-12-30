//! Dependency records, the trusted extraction harness and the stability rule.
//!
//! A [`Deps`] record is what a claim's evaluation read. It is never trusted
//! because it exists: [`super::transport::verify_deps`] replays an
//! independent extractor and requires exact equality before a record can
//! contribute a `Stable` verdict here.
use super::super::transition_contract::{
    canonical_json, digest_hex, pin_strict, wire_set_members, Extent, Id, InputError, Limit, Map,
    Meter, MeterLimits, Pin, Point, ReadMode, Ref, WireDoc, D,
};
use super::super::transition_preview::Rows;
use super::delta::VerifiedDelta;
use brix_canon::{CanonWriter, Domain};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const FORMAT_DEPENDENCIES: &str = "brix.world.dependencies@1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadSide {
    Source,
    Parent,
    SiteBefore,
    SiteAfter,
    Result,
    World,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locus {
    pub side: ReadSide,
    pub at: Point,
}

/// Includes an attempted lookup of a missing key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRow {
    pub locus: Locus,
    pub row: Id,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanRead {
    pub locus: Locus,
    pub extent: Extent,
    pub mode: ReadMode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepIdentity {
    pub dimension: String,
    pub name: String,
    #[serde(with = "digest_hex")]
    pub value: D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    Decision,
    DecisionReceipt,
    DecisionGate,
    ProofGate,
    Typing,
    Kernel,
    DataClaim,
    Plan,
    View,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimKey {
    pub kind: ClaimKind,
    pub name: String,
    pub entity: String,
    #[serde(with = "digest_hex")]
    pub params: D,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deps {
    #[serde(with = "digest_hex")]
    pub subject: D,
    #[serde(with = "wire_set_members")]
    pub loci: Vec<Locus>,
    pub extractor: Ref,
    #[serde(with = "wire_set_members")]
    pub rows: Vec<ReadRow>,
    #[serde(with = "wire_set_members")]
    pub scans: Vec<ScanRead>,
    #[serde(with = "wire_set_members")]
    pub idents: Vec<DepIdentity>,
    #[serde(with = "wire_set_members")]
    pub gaps: Vec<String>,
    pub complete: bool,
}

impl WireDoc for Deps {
    const FORMAT: &'static str = FORMAT_DEPENDENCIES;
}

fn jkey<T: Serialize>(t: &T) -> String {
    serde_json::to_string(t).unwrap_or_default()
}

fn norm<T: Serialize + PartialEq>(v: &mut Vec<T>) {
    v.sort_by_cached_key(|x| canonical_json(x).expect("dependency members encode as JSON"));
    v.dedup();
}

impl Deps {
    /// Sort and deduplicate repeated reads before they cross the wire.
    pub fn normalize(&mut self) {
        norm(&mut self.loci);
        norm(&mut self.rows);
        norm(&mut self.scans);
        norm(&mut self.idents);
        norm(&mut self.gaps);
    }

    /// Conservative reads for a categorical operation. Bind the subject to
    /// the semantic request, never the serialized result or the search engine.
    /// A symbolic instance without a pin cannot attest a published read.
    pub(crate) fn for_relations(
        operation: &str,
        request: &impl Serialize,
        pin: Option<Pin>,
        catalogue: D,
        reads: impl IntoIterator<Item = (String, ReadMode)>,
        mut gaps: Vec<String>,
    ) -> Result<Self, InputError> {
        let mut extractor = CanonWriter::new();
        extractor.write_tag("brix.world.categorical-extractor@1");
        extractor.write_str(operation);
        let mut subject = CanonWriter::new();
        subject.write_tag("brix.world.dependencies-subject@1");
        subject.write_bytes(&canonical_json(&(
            operation,
            catalogue.to_hex(),
            pin,
            request,
        ))?);
        let mut loci = Vec::new();
        let mut scans = Vec::new();
        if let Some(pin) = pin {
            let locus = Locus {
                side: ReadSide::Source,
                at: Point::Published(pin),
            };
            scans.extend(reads.into_iter().map(|(relation, mode)| ScanRead {
                locus: locus.clone(),
                extent: Extent::All { relation },
                mode,
            }));
            loci.push(locus);
        } else {
            gaps.push("unpinned_instance".into());
        }
        let mut result = Self {
            subject: subject.digest(Domain::Value),
            loci,
            extractor: Ref {
                format: "brix.world.extractor@1".into(),
                digest: extractor.digest(Domain::Value),
            },
            rows: Vec::new(),
            scans,
            idents: vec![DepIdentity {
                dimension: "schema".into(),
                name: String::new(),
                value: catalogue,
            }],
            complete: gaps.is_empty(),
            gaps,
        };
        result.normalize();
        Ok(result)
    }
}

/// What an evaluator concluded about one claim at one point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Evaluated {
    /// The claim does not exist at this point (its entity is absent).
    Absent,
    /// The claim's value, as a digest.
    Value(D),
    /// The proposition is false: carries the witness digest. Never a grade.
    Violated(D),
    /// The evaluator could not decide (named, never silent).
    Failed(String),
}

/// Instrumented read access. Every row lookup, extent enumeration and
/// incoming-extent query an evaluator makes is logged, so an evaluator that
/// reads only through a view yields a complete footprint by construction.
pub struct ReadView<'a> {
    rows: &'a Rows,
    locus: Locus,
    reads: Vec<ReadRow>,
    scans: Vec<ScanRead>,
    gaps: Vec<String>,
}

impl<'a> ReadView<'a> {
    pub fn new(rows: &'a Rows, at: Point) -> Self {
        ReadView {
            rows,
            locus: Locus {
                side: ReadSide::Source,
                at,
            },
            reads: Vec::new(),
            scans: Vec::new(),
            gaps: Vec::new(),
        }
    }
    /// The judged rows, for an evaluator that runs a checker over them and
    /// then replays every read of that run through this view.
    pub(crate) fn rows(&self) -> &'a Rows {
        self.rows
    }
    /// Positive row lookup; a missing key is logged as the lookup it was.
    pub fn get(&mut self, relation: &str, key: &str) -> Option<&'a Map<String>> {
        let id = Id {
            relation: relation.into(),
            key: key.into(),
        };
        self.reads.push(ReadRow {
            locus: self.locus.clone(),
            row: id.clone(),
        });
        self.rows.get(&id)
    }
    /// Enumerate a whole relation.
    pub fn scan(&mut self, relation: &str, mode: ReadMode) -> Vec<(&'a Id, &'a Map<String>)> {
        self.scans.push(ScanRead {
            locus: self.locus.clone(),
            extent: Extent::All {
                relation: relation.into(),
            },
            mode,
        });
        self.rows
            .iter()
            .filter(|(id, _)| id.relation == relation)
            .collect()
    }
    /// Rows of `relation` whose `arrow` field names `key`.
    pub fn incoming(
        &mut self,
        relation: &str,
        arrow: &str,
        key: &str,
        mode: ReadMode,
    ) -> Vec<(&'a Id, &'a Map<String>)> {
        self.scans.push(ScanRead {
            locus: self.locus.clone(),
            extent: Extent::Incoming {
                relation: relation.into(),
                arrow: arrow.into(),
                key: key.into(),
            },
            mode,
        });
        self.rows
            .iter()
            .filter(|(id, f)| id.relation == relation && f.get(arrow).is_some_and(|v| v == key))
            .collect()
    }
    /// Record a read the view cannot capture. The record is then incomplete.
    pub fn gap(&mut self, why: &str) {
        self.gaps.push(why.into());
    }
}

/// A trusted, registered evaluator for one claim kind. It stands for the
/// "trusted exhaustive extractor" of F6: it must read only through the view.
pub trait ClaimEvaluator {
    fn kind(&self) -> ClaimKind;
    /// Semantic identity of the evaluator (program/profile), independent of
    /// any runtime engine.
    fn identity(&self) -> D;
    /// False if the evaluator cannot establish the coverage law; its records
    /// are then never complete.
    fn exhaustive(&self) -> bool {
        true
    }
    /// Every claim key that exists at these rows, or `None` when the claim
    /// space cannot be enumerated (no registry-wide statement is possible).
    fn enumerate(&self, rows: &Rows) -> Option<Vec<ClaimKey>>;
    /// Named scopes of registered claims this evaluator does not cover. A
    /// RegisteredWorld inventory is incomplete while any is named.
    fn uncovered(&self) -> Vec<String> {
        Vec::new()
    }
    /// False when a value of this evaluator is a standing fact that must never
    /// be issued as a grade at a destination.
    fn grades_destination(&self) -> bool {
        true
    }
    fn evaluate(&self, key: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated;
    /// Metered evaluation charging the shared F0 `Meter` before/during work.
    fn evaluate_metered(
        &self,
        key: &ClaimKey,
        view: &mut ReadView<'_>,
        meter: &mut Meter,
    ) -> Result<Evaluated, Limit> {
        meter.charge(Limit::Work, 1)?;
        Ok(self.evaluate(key, view))
    }
    /// Identity coordinates the evaluation depends on (program, policy...).
    fn idents(&self) -> Vec<DepIdentity> {
        Vec::new()
    }
}

/// The set of registered evaluators: the trusted extraction environment.
#[derive(Default)]
pub struct Extractors {
    evals: Vec<Box<dyn ClaimEvaluator>>,
}

impl Extractors {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn register(&mut self, e: Box<dyn ClaimEvaluator>) {
        self.evals.push(e);
    }
    pub fn for_kind(&self, k: ClaimKind) -> Option<&dyn ClaimEvaluator> {
        self.evals
            .iter()
            .find(|e| e.kind() == k)
            .map(|b| b.as_ref())
    }
    pub fn all(&self) -> impl Iterator<Item = &dyn ClaimEvaluator> {
        self.evals.iter().map(|b| b.as_ref())
    }
}

pub fn extractor_ref(e: &dyn ClaimEvaluator) -> Ref {
    Ref {
        format: "brix.world.extractor@1".into(),
        digest: e.identity(),
    }
}

/// `Deps.subject`: the canonical evaluation request (key, point, target). It
/// never depends on the container that embeds the record.
pub fn subject_of(key: &ClaimKey, at: &Point, target: &D) -> D {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.dependencies-subject@1");
    w.write_str(&jkey(key));
    w.write_str(&jkey(at));
    w.write_str(&target.to_hex());
    w.digest(Domain::Value)
}

/// Run the evaluator for `key` at `rows` and build its footprint, charging `meter`.
pub fn extract_metered(
    ex: &Extractors,
    key: &ClaimKey,
    rows: &Rows,
    at: &Point,
    meter: &mut Meter,
) -> Result<Option<(Evaluated, Deps)>, Limit> {
    let Some(e) = ex.for_kind(key.kind) else {
        return Ok(None);
    };
    let mut view = ReadView::new(rows, at.clone());
    let out = e.evaluate_metered(key, &mut view, meter)?;
    let mut gaps = view.gaps;
    if !e.exhaustive() {
        gaps.push("extractor_not_exhaustive".into());
    }
    if let Evaluated::Failed(why) = &out {
        gaps.push(format!("evaluation_failed:{why}"));
    }
    let target = match &out {
        Evaluated::Value(d) | Evaluated::Violated(d) => *d,
        _ => D::from_bytes([0; 32]),
    };
    let mut deps = Deps {
        subject: subject_of(key, at, &target),
        loci: vec![view.locus],
        extractor: extractor_ref(e),
        rows: view.reads,
        scans: view.scans,
        idents: e.idents(),
        complete: gaps.is_empty(),
        gaps,
    };
    deps.normalize();
    Ok(Some((out, deps)))
}

/// Run the evaluator for `key` at `rows` and build its footprint. `None` when
/// no evaluator is registered for the kind.
pub fn extract(
    ex: &Extractors,
    key: &ClaimKey,
    rows: &Rows,
    at: &Point,
) -> Option<(Evaluated, Deps)> {
    let mut meter = Meter::new(MeterLimits {
        work: u64::MAX / 2,
        bytes: u64::MAX / 2,
        firings: u64::MAX / 2,
        unions: u64::MAX / 2,
        rows: u64::MAX / 2,
        nulls: u64::MAX / 2,
        depth: u32::MAX / 2,
        matches: u64::MAX / 2,
        attempts: u64::MAX / 2,
    });
    extract_metered(ex, key, rows, at, &mut meter)
        .ok()
        .flatten()
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Precision {
    Row,
    Extent,
    Relation,
    Identity,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hit {
    pub precision: Precision,
    pub row: Option<Id>,
    pub extent: Option<Extent>,
    pub dimension: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValueImpact {
    Stable,
    MayChange {
        hits: Vec<Hit>,
    },
    Changed {
        #[serde(with = "pin_strict")]
        at: Pin,
        comparison: Ref,
    },
    Unknown {
        #[serde(with = "super::super::transition_contract::wire_set_json")]
        reasons: BTreeSet<String>,
    },
}

impl ValueImpact {
    pub fn unknown(reason: impl Into<String>) -> Self {
        ValueImpact::Unknown {
            reasons: BTreeSet::from([reason.into()]),
        }
    }
}

fn field_is(f: &Option<Map<String>>, arrow: &str, key: &str) -> bool {
    f.as_ref()
        .and_then(|m| m.get(arrow))
        .is_some_and(|v| v == key)
}

/// Every place `deps` intersects the delta. A keyed incoming extent is hit by
/// a member insertion/deletion, a membership-changing update, and (since the
/// edit's old and new rows are both inspected) a relink hits the old AND the
/// new extent. A whole-relation scan is hit by any edit in the relation.
pub fn hits(deps: &Deps, delta: &VerifiedDelta) -> Vec<Hit> {
    let mut out = Vec::new();
    for edit in &delta.delta().edits {
        for r in &deps.rows {
            if r.row == edit.id {
                out.push(Hit {
                    precision: Precision::Row,
                    row: Some(edit.id.clone()),
                    extent: None,
                    dimension: None,
                });
            }
        }
        for s in &deps.scans {
            let hit = match &s.extent {
                Extent::All { relation } => *relation == edit.id.relation,
                Extent::Incoming {
                    relation,
                    arrow,
                    key,
                } => {
                    *relation == edit.id.relation
                        && (field_is(&edit.old, arrow, key) || field_is(&edit.new, arrow, key))
                }
            };
            if hit {
                out.push(Hit {
                    precision: match s.extent {
                        Extent::All { .. } => Precision::Relation,
                        Extent::Incoming { .. } => Precision::Extent,
                    },
                    row: Some(edit.id.clone()),
                    extent: Some(s.extent.clone()),
                    dimension: None,
                });
            }
        }
    }
    for id in &deps.idents {
        for c in &delta.delta().identities {
            if c.dimension == id.dimension && c.name == id.name && c.old != c.new {
                out.push(Hit {
                    precision: Precision::Identity,
                    row: None,
                    extent: None,
                    dimension: Some(id.dimension.clone()),
                });
            }
        }
    }
    out.sort_by_cached_key(jkey);
    out.dedup_by(|a, b| jkey(a) == jkey(b));
    out
}

/// Classify a VERIFIED record against an exact delta. `Stable` requires:
/// every locus is the delta's source point, the record is complete, no
/// identity is unattested, and nothing the record read is edited. Any hit on
/// a complete record is `MayChange`; an incomplete record is always `Unknown`.
pub fn classify(deps: &Deps, delta: &VerifiedDelta) -> ValueImpact {
    let mut reasons = BTreeSet::new();
    for l in &deps.loci {
        if l.side != ReadSide::Source {
            reasons.insert(format!("unaligned_locus:{:?}", l.side).to_lowercase());
        } else if l.at != delta.delta().from {
            reasons.insert("deps_point_is_not_delta_source".to_string());
        }
    }
    if deps.loci.is_empty() {
        reasons.insert("no_locus".to_string());
    }
    if !reasons.is_empty() {
        return ValueImpact::Unknown { reasons };
    }
    // A partial extraction cannot support any settled verdict, not even a
    // hit: what the record missed could be what changed. A hit stays
    // diagnostic, named in the reasons.
    if !deps.complete {
        let mut r: BTreeSet<String> = deps.gaps.iter().cloned().collect();
        r.insert("incomplete_dependency_record".to_string());
        if !hits(deps, delta).is_empty() {
            r.insert("hit_on_incomplete_record".to_string());
        }
        return ValueImpact::Unknown { reasons: r };
    }
    let found = hits(deps, delta);
    if !found.is_empty() {
        return ValueImpact::MayChange { hits: found };
    }
    if !deps.idents.is_empty() && !delta.identities_attested() {
        return ValueImpact::unknown("identity_coordinates_unattested");
    }
    ValueImpact::Stable
}

/// Canonical JSON text of any wire value, used as a stable sort/identity key.
pub fn jkey_public<T: Serialize>(t: &T) -> String {
    jkey(t)
}
