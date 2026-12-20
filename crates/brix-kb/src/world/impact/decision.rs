//! Impact on REAL pinned world decisions (lane I0's whole-base footprint).
//!
//! I0's `DecisionDeps` is a conservative superset: every persisted base
//! relation is read in every mode and every persisted row is listed. It is
//! adapted into the F6 [`Deps`] harness here, verified by I0's own
//! independent replay (`verify_decision_deps`), and classified against the
//! exact delta of the two pinned revisions. Because the footprint is the whole
//! base, any edit to a base relation is a hit: this adapter can report
//! `MayChange`/`Changed` or `Unknown`, never `Stable`, for an edit-bearing
//! pair. An unchanged-value decision is still reported with its exact-pin
//! receipt expired and the destination `Pending`.
use super::super::decision_deps::{
    record_decision_deps, static_footprint, verify_decision_deps, DecisionDepError,
    DecisionDepRequest, DecisionDeps, DecisionReadMode, VerifiedDecisionDeps,
};
use super::super::transition_contract::{
    doc_ref, DepError, Extent, Id, Limit, Map, Meter, Pin, Point, ReadMode, Ref, Run, D,
};
use super::super::{WorldError, WorldSession};
use super::classify::{
    classify, ClaimKey, ClaimKind, DepIdentity, Deps, Locus, ReadRow, ReadSide, ScanRead,
    ValueImpact,
};
use super::delta::{unfinished, IdChange, VerifiedDelta};
use super::transport::{
    AtGrade, ClaimImpact, ClaimRef, Destination, EvidenceValidity, Membership, GRADE_REPLAYED,
};
use brix_canon::{CanonWriter, Domain};
use serde::{Deserialize, Serialize};
use std::path::Path;

fn map_err(e: DecisionDepError) -> DepError {
    match e {
        DecisionDepError::Unsupported(r) => DepError::Incompatible { dimension: r },
        DecisionDepError::Mismatch(r) => DepError::Invalid { reason: r },
        DecisionDepError::World(w) => DepError::Store {
            reason: w.to_string(),
        },
    }
}

fn werr(e: WorldError) -> DepError {
    DepError::Store {
        reason: e.to_string(),
    }
}

/// Adapt a VERIFIED I0 record into the F6 footprint at its pin (whole base).
pub fn adapt(v: &VerifiedDecisionDeps) -> Deps {
    adapt_with(v, None)
}

/// As [`adapt`], narrowed to the persisted relations the decision can read
/// (`Precision::Relation`). Caller-supplied omissions leave the record
/// incomplete. The checked closure is derived internally by `decision_impact`.
pub fn adapt_precise(
    v: &VerifiedDecisionDeps,
    footprint: Option<&std::collections::BTreeSet<String>>,
) -> Deps {
    let mut deps = adapt_with(v, footprint);
    let rec = v.record();
    if footprint.is_some_and(|relations| {
        rec.rows
            .iter()
            .map(|r| r.relation.as_str())
            .chain(rec.scans.iter().map(|s| s.relation.as_str()))
            .any(|relation| relation != "@decision-index" && !relations.contains(relation))
    }) {
        deps.complete = false;
        deps.gaps.push("unverified_relation_footprint".into());
        deps.normalize();
    }
    deps
}

fn adapt_with(
    v: &VerifiedDecisionDeps,
    footprint: Option<&std::collections::BTreeSet<String>>,
) -> Deps {
    let rec = v.record();
    let keep = |relation: &str| {
        footprint.is_none_or(|f| f.contains(relation)) || relation == "@decision-index"
    };
    let at = Point::Published(rec.request.pin);
    let locus = Locus {
        side: ReadSide::Source,
        at,
    };
    let mode = |m: DecisionReadMode| match m {
        DecisionReadMode::Positive => ReadMode::Positive,
        DecisionReadMode::Negative => ReadMode::Negative,
        DecisionReadMode::Aggregate => ReadMode::Aggregate,
    };
    let mut deps = Deps {
        subject: rec.subject.digest,
        loci: vec![locus.clone()],
        extractor: rec.extractor.clone(),
        rows: rec
            .rows
            .iter()
            .chain(std::iter::once(&rec.decision_lookup))
            .filter(|r| keep(&r.relation))
            .map(|r| ReadRow {
                locus: locus.clone(),
                row: Id {
                    relation: r.relation.clone(),
                    key: r.key_hex.clone(),
                },
            })
            .collect(),
        scans: rec
            .scans
            .iter()
            .filter(|s| keep(&s.relation))
            .map(|s| ScanRead {
                locus: locus.clone(),
                extent: Extent::All {
                    relation: s.relation.clone(),
                },
                mode: mode(s.mode),
            })
            .collect(),
        idents: vec![
            DepIdentity {
                dimension: "program".into(),
                name: "program".into(),
                value: rec.request.program,
            },
            DepIdentity {
                dimension: "profile".into(),
                name: "exec_profile".into(),
                value: super::super::transition_contract::parse_digest_hex(
                    &rec.request.exec_profile,
                )
                .unwrap_or(D::from_bytes([0; 32])),
            },
        ],
        gaps: vec![],
        complete: true,
    };
    deps.normalize();
    deps
}

fn outcome_digest(rec: &DecisionDeps) -> D {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.decision-outcome@1");
    match &rec.outcome {
        None => w.write_bool(false),
        Some(o) => {
            w.write_bool(true);
            w.write_str(&o.candidate);
            w.write_uint(o.priority);
            w.write_uint(o.phase);
            w.write_bytes(&o.value);
        }
    }
    w.digest(Domain::Value)
}

fn base_rows(
    world: &WorldSession,
    seq: u64,
) -> Result<std::collections::BTreeMap<Id, Map<String>>, DepError> {
    let snap = world.pin_revision(seq).map_err(werr)?;
    let mut out = std::collections::BTreeMap::new();
    for relation in snap.relations.keys() {
        let mut cursor: Option<String> = None;
        loop {
            let page = snap
                .query_page(relation, cursor.as_deref(), 128)
                .map_err(werr)?;
            for (key, tuple) in page.entries {
                out.insert(
                    Id {
                        relation: relation.clone(),
                        key: key.to_hex(),
                    },
                    Map::from([("tuple".to_string(), hex(tuple.as_bytes()))]),
                );
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    Ok(out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn managed_world_delta(root: &Path, from: Pin, to: Pin) -> Result<VerifiedDelta, DepError> {
    use super::super::categorical::PinnedStore;
    use super::super::transition_contract::MeterLimits;
    let (store, _ids) = PinnedStore::open_proof_world(root).map_err(|e| DepError::Store {
        reason: e.to_string(),
    })?;
    // The command has no caller meter: bound the scan-diff generously.
    let mut m = Meter::new(MeterLimits {
        work: 1 << 30,
        bytes: 1 << 32,
        rows: 1 << 24,
        depth: 256,
        ..MeterLimits::default()
    });
    match super::delta::verify_delta(&store, from, to, &mut m)? {
        Run::Finished(d) => Ok(d),
        Run::Unfinished(_) => Err(DepError::Invalid {
            reason: "managed-world delta exceeds the internal allowance".into(),
        }),
    }
}

/// Exact delta between two pinned revisions of a real world. Program and
/// execution-profile coordinates are attested by each revision.
pub fn world_delta(root: &Path, from: Pin, to: Pin) -> Result<VerifiedDelta, DepError> {
    let world = match WorldSession::open_for_views(root) {
        Ok(world) => world,
        // A managed (policy @2) world is read through its authenticated proof
        // store: the same exact scan-diff, never a writer.
        Err(WorldError::TransitionWriteRequired) => return managed_world_delta(root, from, to),
        Err(e) => return Err(werr(e)),
    };
    if world.manifest().digest() != from.manifest_digest
        || from.manifest_digest != to.manifest_digest
    {
        return Err(DepError::Invalid {
            reason: "manifest pin".into(),
        });
    }
    let check = |p: &Pin| -> Result<_, DepError> {
        let s = world.pin_revision(p.revision_seq).map_err(werr)?;
        if s.revision_digest() != p.revision_digest {
            return Err(DepError::Invalid {
                reason: "revision pin".into(),
            });
        }
        Ok((s.revision.program_digest, s.revision.exec_profile_digest))
    };
    let (pa, ea) = check(&from)?;
    let (pb, eb) = check(&to)?;
    let a = base_rows(&world, from.revision_seq)?;
    let b = base_rows(&world, to.revision_seq)?;
    let mut ids = Vec::new();
    let change =
        |dimension: &str, name: &str, x: Option<D>, y: Option<D>, ids: &mut Vec<IdChange>| {
            if x != y {
                ids.push(IdChange {
                    dimension: dimension.into(),
                    name: name.into(),
                    old: x.map(|d| d.to_hex()),
                    new: y.map(|d| d.to_hex()),
                });
            }
        };
    change("program", "program", pa, pb, &mut ids);
    change("profile", "exec_profile", ea, eb, &mut ids);
    Ok(VerifiedDelta::between_maps(
        Point::Published(from),
        Point::Published(to),
        &a,
        &b,
        Some(ids),
    ))
}

fn claim_ref(req: &DecisionDepRequest, rec: &DecisionDeps, evidence: Option<Ref>) -> ClaimRef {
    ClaimRef {
        key: ClaimKey {
            kind: ClaimKind::Decision,
            name: req.decide.clone(),
            entity: req.entity.clone(),
            params: D::from_bytes([0; 32]),
        },
        origin: Point::Published(req.pin),
        target_id: outcome_digest(rec),
        evidence,
    }
}

/// Impact of the transition `source.pin -> to` on one real decision.
///
/// `retained_source` / `retained_destination` are provider-supplied I0
/// records (hints). Each is trusted only after `verify_decision_deps`
/// independently replays it at its own pin; missing or tampered evidence is a
/// named `Unknown` (source) or `Pending` (destination).
pub fn decision_impact(
    root: &Path,
    source: &DecisionDepRequest,
    to: Pin,
    retained_source: Option<&DecisionDeps>,
    retained_destination: Option<&DecisionDeps>,
    m: &mut Meter,
) -> Result<Run<ClaimImpact>, DepError> {
    let delta = world_delta(root, source.pin, to)?;
    if let Err(l) = m.charge(Limit::Work, delta.delta().edits.len() as u64 + 1) {
        return unfinished(l);
    }
    let dest_req = DecisionDepRequest {
        pin: to,
        ..source.clone()
    };
    // Source endpoint.
    let (mut value_impact, src_verified) = match retained_source {
        None => (ValueImpact::unknown("missing_deps"), None),
        Some(r) => match verify_decision_deps(root, source, r, m) {
            Err(e) => (
                ValueImpact::unknown(format!("invalid_deps:{:?}", map_err(e))),
                None,
            ),
            Ok(Run::Unfinished(s)) => return Ok(Run::Unfinished(s)),
            Ok(Run::Finished(v)) => {
                // Narrow to the relations the decision can read when the
                // lowered graph closes soundly; otherwise keep the whole base.
                let precise = static_footprint(root, source).ok().flatten();
                (classify(&adapt_with(&v, precise.as_ref()), &delta), Some(v))
            }
        },
    };
    // Independent recomputation at the destination decides Changed.
    let dest_rec = match record_decision_deps(root, &dest_req, m).map_err(map_err)? {
        Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        Run::Finished(r) => r,
    };
    let after_target = outcome_digest(&dest_rec);
    // Safety net for the narrowed footprint: a `Stable` verdict contradicted
    // by the independent destination recomputation means the static closure
    // missed a read. Never report it.
    if let (ValueImpact::Stable, Some(v)) = (&value_impact, &src_verified) {
        if outcome_digest(v.record()) != after_target {
            value_impact = ValueImpact::unknown("footprint_contradicted_by_recomputation");
        }
    }
    if let (ValueImpact::MayChange { .. }, Some(v)) = (&value_impact, &src_verified) {
        let before = outcome_digest(v.record());
        if before != after_target {
            let mut w = CanonWriter::new();
            w.write_tag("brix.world.impact-comparison@1");
            w.write_str(&before.to_hex());
            w.write_str(&after_target.to_hex());
            value_impact = ValueImpact::Changed {
                at: to,
                comparison: Ref {
                    format: "brix.world.impact-comparison@1".into(),
                    digest: w.digest(Domain::Value),
                },
            };
        }
    }
    let src_settlement = src_verified
        .as_ref()
        .filter(|v| v.record().outcome.is_some());
    let source_grade = src_settlement
        .map(|v| {
            let evidence = doc_ref(v.record()).map_err(|e| DepError::Invalid {
                reason: e.to_string(),
            })?;
            Ok::<_, DepError>(AtGrade {
                at: source.pin,
                target: outcome_digest(v.record()),
                issuer: v.record().extractor.digest.to_hex(),
                grade: GRADE_REPLAYED.into(),
                evidence,
            })
        })
        .transpose()?;
    let before = src_settlement.map(|v| {
        claim_ref(
            source,
            v.record(),
            source_grade.as_ref().map(|grade| grade.evidence.clone()),
        )
    });
    // Destination: only I0 evidence verified AT the destination pin counts.
    let dest_verified = retained_destination
        .map(|r| verify_decision_deps(root, &dest_req, r, m))
        .transpose()
        .map_err(map_err);
    let destination = match dest_verified {
        Err(e) => Destination::Pending {
            reason: format!("destination_evidence_unverified:{e:?}"),
        },
        Ok(None | Some(Run::Finished(_))) if dest_rec.outcome.is_none() => Destination::Pending {
            reason: "decision_absent".into(),
        },
        Ok(None) => Destination::Pending {
            reason: "destination_check_required".into(),
        },
        Ok(Some(Run::Unfinished(s))) => return Ok(Run::Unfinished(s)),
        Ok(Some(Run::Finished(v))) => {
            let ev = doc_ref(v.record()).map_err(|e| DepError::Invalid {
                reason: e.to_string(),
            })?;
            let grade = AtGrade {
                at: to,
                target: outcome_digest(v.record()),
                issuer: v.record().extractor.digest.to_hex(),
                grade: GRADE_REPLAYED.into(),
                evidence: ev,
            };
            if src_verified
                .as_ref()
                .is_some_and(|s| outcome_digest(s.record()) == grade.target)
            {
                Destination::Rechecked { grade }
            } else {
                Destination::Established { grade }
            }
        }
    };
    let after = claim_ref(&dest_req, &dest_rec, None);
    let dest_present = dest_rec.outcome.is_some();
    let membership = match (
        src_verified.as_ref().map(|v| v.record().outcome.is_some()),
        dest_present,
    ) {
        (Some(true), true) => Membership::PresentBoth,
        (Some(false), true) => Membership::Appeared,
        (Some(true), false) => Membership::Disappeared,
        _ => Membership::Unknown,
    };
    Ok(Run::Finished(ClaimImpact {
        key: after.key.clone(),
        before,
        after: dest_present.then_some(after),
        membership,
        value_impact,
        receipt_valid_at: match &src_verified {
            Some(_) => EvidenceValidity::ExactPin { value: source.pin },
            None => EvidenceValidity::Unverified {
                reason: "source_decision_deps_unverified".into(),
            },
        },
        source_grade,
        source_violation: None,
        destination,
    }))
}

// ---------------------------------------------------------------------------
// Lane P: how a program's decision targets moved between two exact pins
// (Studio acceptance, step 3). Reads only; every pin is checked against the
// world's own journal.
// ---------------------------------------------------------------------------

/// One decision claim named by the caller: `decide` over `entity`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionSubject {
    pub decide: String,
    pub entity: String,
}

/// What a decision settled to at one pin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionSettlement {
    pub candidate: String,
    /// Rendered settled value (display only).
    pub value: String,
    /// Support count of the winning candidate.
    pub supports: usize,
    /// Contributing facts grouped by base relation.
    pub support_groups: std::collections::BTreeMap<String, usize>,
    /// The exact pin this settlement is evidence for. Evidence for it is
    /// valid at this pin only.
    #[serde(with = "super::super::transition_contract::pin_strict")]
    pub evidence_pin: Pin,
}

/// The movement of one decision claim between two pins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionChange {
    pub subject: DecisionSubject,
    pub before: Option<DecisionSettlement>,
    pub after: Option<DecisionSettlement>,
    /// `Disappeared`: an old target with no winner now. `Appeared`: a new
    /// target. `PresentBoth`: settled at both pins.
    pub membership: Membership,
    pub candidate_changed: bool,
    pub support_changed: bool,
    /// The evidence pin differs between the two sides (always so for a
    /// claim present at both: evidence never transfers).
    pub evidence_pin_changed: bool,
}

fn settlement(
    world: &WorldSession,
    pin: Pin,
    subject: &DecisionSubject,
) -> Result<Option<DecisionSettlement>, DepError> {
    let Some(e) = world
        .historical_explain_decision_for(pin.revision_seq, &subject.decide, &subject.entity)
        .map_err(werr)?
    else {
        return Ok(None);
    };
    let Some(candidate) = e.winning_candidate.clone() else {
        return Ok(None);
    };
    let mut groups = std::collections::BTreeMap::new();
    for (relation, _) in &e.contributing_facts {
        *groups.entry(relation.clone()).or_insert(0usize) += 1;
    }
    let supports = e
        .candidates
        .iter()
        .find(|c| c.winning)
        .map_or(0, |c| c.supports_count);
    Ok(Some(DecisionSettlement {
        candidate,
        value: format!("{:?}", e.value),
        supports,
        support_groups: groups,
        evidence_pin: pin,
    }))
}

/// Report how each named decision claim moved from `from` to `to` in the
/// program world at `root`. Disappeared old membership targets, new targets,
/// grouped support and evidence-pin changes are all surfaced per subject.
pub fn decision_changes(
    root: &Path,
    from: Pin,
    to: Pin,
    subjects: &[DecisionSubject],
    m: &mut Meter,
) -> Result<Run<Vec<DecisionChange>>, DepError> {
    let world = WorldSession::open_for_views(root).map_err(werr)?;
    for pin in [&from, &to] {
        if let Err(l) = super::super::projection::check_program_pin(&world, pin, m)? {
            return unfinished(l);
        }
    }
    if from.revision_seq >= to.revision_seq {
        return Err(DepError::Invalid {
            reason: "pins are not a forward pair".into(),
        });
    }
    let mut out = Vec::new();
    for s in subjects {
        if let Err(l) = m.charge(Limit::Work, 1) {
            return unfinished(l);
        }
        let before = settlement(&world, from, s)?;
        let after = settlement(&world, to, s)?;
        let membership = match (&before, &after) {
            (Some(_), Some(_)) => Membership::PresentBoth,
            (None, Some(_)) => Membership::Appeared,
            (Some(_), None) => Membership::Disappeared,
            (None, None) => Membership::Unknown,
        };
        let candidate_changed = match (&before, &after) {
            (Some(b), Some(a)) => b.candidate != a.candidate || b.value != a.value,
            _ => false,
        };
        let support_changed = match (&before, &after) {
            (Some(b), Some(a)) => b.supports != a.supports || b.support_groups != a.support_groups,
            _ => false,
        };
        out.push(DecisionChange {
            subject: s.clone(),
            evidence_pin_changed: before.is_some() && after.is_some(),
            before,
            after,
            membership,
            candidate_changed,
            support_changed,
        });
    }
    Ok(Run::Finished(out))
}
