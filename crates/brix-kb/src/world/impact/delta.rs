//! Exact deltas and verified edge replay.
use super::super::categorical::pattern::stop_with;
use super::super::categorical::PinnedStore;
use super::super::transition_contract::*;
use super::super::transition_preview::{stage_rows, Rows, Rule};
use brix_canon::{CanonWriter, Domain};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One row edit. `old`/`new` are `None` for an insertion/deletion; an edit with
/// the same key and different fields has both.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub id: Id,
    pub old: Option<Map<String>>,
    pub new: Option<Map<String>>,
}

/// Change of a semantic identity coordinate (lowercase hex of the digest).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdChange {
    pub dimension: String,
    pub name: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delta {
    pub from: Point,
    pub to: Point,
    pub edits: Vec<Edit>,
    pub identities: Vec<IdChange>,
}

/// A delta reconstructed from the rows of both endpoints. It cannot be built
/// outside this crate, so a caller cannot hand the classifier an invented or
/// truncated edit list.
#[derive(Clone, Debug)]
pub struct VerifiedDelta {
    delta: Delta,
    /// Whether the identity coordinates of both endpoints were attested. When
    /// false, an identity dependency can never be shown stable.
    identities_attested: bool,
}

impl VerifiedDelta {
    pub fn delta(&self) -> &Delta {
        &self.delta
    }
    pub fn identities_attested(&self) -> bool {
        self.identities_attested
    }
    /// Same as `between` for row maps keyed by opaque ids (real worlds).
    pub(crate) fn between_maps(
        from: Point,
        to: Point,
        before: &BTreeMap<Id, Map<String>>,
        after: &BTreeMap<Id, Map<String>>,
        identities: Option<Vec<IdChange>>,
    ) -> VerifiedDelta {
        VerifiedDelta {
            delta: Delta {
                from,
                to,
                edits: diff_edits(before, after),
                identities: identities.clone().unwrap_or_default(),
            },
            identities_attested: identities.is_some(),
        }
    }
    pub(crate) fn between(
        from: Point,
        to: Point,
        before: &Rows,
        after: &Rows,
        identities: Option<Vec<IdChange>>,
    ) -> VerifiedDelta {
        VerifiedDelta {
            delta: Delta {
                from,
                to,
                edits: diff_edits(before, after),
                identities: identities.clone().unwrap_or_default(),
            },
            identities_attested: identities.is_some(),
        }
    }
}

/// Every difference between two row maps, sorted by row id.
pub fn diff_edits(
    before: &BTreeMap<Id, Map<String>>,
    after: &BTreeMap<Id, Map<String>>,
) -> Vec<Edit> {
    let mut out = Vec::new();
    for (id, fields) in before {
        match after.get(id) {
            Some(f) if f == fields => {}
            other => out.push(Edit {
                id: id.clone(),
                old: Some(fields.clone()),
                new: other.cloned(),
            }),
        }
    }
    for (id, fields) in after {
        if !before.contains_key(id) {
            out.push(Edit {
                id: id.clone(),
                old: None,
                new: Some(fields.clone()),
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub(crate) fn identity_changes(store: &PinnedStore) -> Option<Vec<IdChange>> {
    // One store attests one coordinate set for every pin it can open, so no
    // coordinate differs between two of its pins. A store that attests
    // nothing yields `None`: identity dependencies are then unknown.
    store.attested_ids().map(|_| Vec::new())
}

pub(crate) fn unfinished<T>(limit: Limit) -> Result<Run<T>, DepError> {
    Ok(Run::Unfinished(stop_with(limit, Vec::new(), Vec::new())))
}

pub(crate) fn rows_of(
    store: &PinnedStore,
    pin: &Pin,
    m: &mut Meter,
) -> Result<Result<(Rows, Lease), Limit>, DepError> {
    store
        .rows_at(pin, m)
        .map_err(|reason| DepError::Store { reason })
}

/// Reconstruct the exact delta between two pins by scanning both endpoints
/// (a full scan-diff is exact for adjacent and nonadjacent pairs alike).
pub fn verify_delta(
    store: &PinnedStore,
    from: Pin,
    to: Pin,
    m: &mut Meter,
) -> Result<Run<VerifiedDelta>, DepError> {
    let (a, _la) = match rows_of(store, &from, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    let (b, _lb) = match rows_of(store, &to, m)? {
        Ok(v) => v,
        Err(l) => return unfinished(l),
    };
    if let Err(l) = m.charge(Limit::Work, (a.len() + b.len()) as u64 + 1) {
        return unfinished(l);
    }
    Ok(Run::Finished(VerifiedDelta::between(
        Point::Published(from),
        Point::Published(to),
        &a,
        &b,
        identity_changes(store),
    )))
}

/// Digest naming an unpublished intermediate state. Candidate points are
/// namespaced by parent, step and exact rows, so two steps with the same
/// RowIds stay distinguishable.
pub(crate) fn candidate_point(parent: Pin, step: Option<u32>, rows: &Rows) -> Point {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.impact-candidate@1");
    w.write_str(&parent.manifest_digest.to_hex());
    w.write_uint(parent.revision_seq);
    w.write_str(&parent.revision_digest.to_hex());
    w.write_uint(step.map_or(u64::MAX, u64::from));
    for (id, fields) in rows {
        w.write_str(&id.relation);
        w.write_str(&id.key);
        for (k, v) in fields {
            w.write_str(k);
            w.write_str(v);
        }
        w.write_tag("row-end");
    }
    Point::Candidate {
        parent,
        logical: w.digest(Domain::Value),
        step,
    }
}

/// How the intermediate states of an edge were established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeProvenance {
    /// Re-derived from the retained record's verified steps on an
    /// authenticated world.
    PublishedTrace,
    /// The caller supplied the steps and the store retains none to check them
    /// against: a published child pin does not make the trace published.
    CallerAttested,
    /// An unpublished preview: the child lives only in the candidate namespace.
    #[default]
    Preview,
}
impl EdgeProvenance {
    pub fn is_preview(&self) -> bool {
        *self == EdgeProvenance::Preview
    }
}

/// A published edge `parent -> child` (or a previewed unpublished one) whose
/// every intermediate map was replayed from its steps against the parent's
/// pinned rows. The last replayed map is compared with the child's rows.
#[derive(Clone, Debug)]
pub struct VerifiedEdge {
    parent: Pin,
    child: Point,
    /// `maps[0]` is the parent; `maps[i + 1]` the result of step `i`.
    maps: Vec<Rows>,
    points: Vec<Point>,
    provenance: EdgeProvenance,
}

/// Published edge coordinates (a `RecheckTarget` names an edge by these).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    #[serde(with = "pin_strict")]
    pub parent: Pin,
    #[serde(with = "pin_strict")]
    pub child: Pin,
}

impl VerifiedEdge {
    /// Replay `steps` on the rows of `parent`. With `child`, the result must
    /// equal the rows of that published pin; without it the edge is a preview
    /// whose child lives only in the candidate namespace.
    pub fn replay(
        store: &PinnedStore,
        parent: Pin,
        child: Option<Pin>,
        steps: &[Rule],
        m: &mut Meter,
    ) -> Result<Run<VerifiedEdge>, DepError> {
        if steps.is_empty() {
            return Err(DepError::Invalid {
                reason: "an edge needs at least one step".into(),
            });
        }
        let (parent_rows, _lease) = match rows_of(store, &parent, m)? {
            Ok(v) => v,
            Err(l) => return unfinished(l),
        };
        let schema = store.catalogue().schema();
        schema
            .validate_rows(&parent_rows)
            .map_err(|e| DepError::Invalid {
                reason: format!("parent rows invalid: {e:?}"),
            })?;
        let mut maps = vec![parent_rows];
        for (i, step) in steps.iter().enumerate() {
            let cur = maps.last().cloned().unwrap_or_default();
            if let Err(l) = m.charge(Limit::Work, cur.len() as u64 + 1) {
                return unfinished(l);
            }
            let staged = stage_rows(cur, schema, step).map_err(|e| DepError::Invalid {
                reason: format!("step {i} does not replay: {e:?}"),
            })?;
            maps.push(staged.after);
        }
        // A published child on an authenticated world: the intermediate
        // states must be the ones the retained record's verified steps pass
        // through. Freely supplied steps that reach the same endpoint stay
        // out of the published namespace.
        if let (Some(pin), Some(root)) = (child, store.world_root()) {
            if store.is_proof_world() {
                let trace =
                    crate::world::transition_preview::proof_publication::v2::published_trace(
                        root, parent, pin, &maps[0],
                    )
                    .map_err(|e| DepError::Invalid {
                        reason: format!("published steps do not verify: {e}"),
                    })?;
                if trace[..] != maps[1..] {
                    return Err(DepError::Invalid {
                        reason: "supplied steps are not the published steps of the edge".into(),
                    });
                }
            }
        }
        let provenance = match child {
            None => EdgeProvenance::Preview,
            Some(_) if store.is_proof_world() => EdgeProvenance::PublishedTrace,
            Some(_) => EdgeProvenance::CallerAttested,
        };
        Self::assemble(store, parent, child, maps, provenance, m)
    }

    /// The impact edge of a PUBLISHED unit, built from the retained record's
    /// verified steps (Rule or Rule2) staged one by one from the parent's
    /// rows. Nothing the caller supplies enters the published namespace.
    pub fn published(
        store: &PinnedStore,
        parent: Pin,
        child: Pin,
        m: &mut Meter,
    ) -> Result<Run<VerifiedEdge>, DepError> {
        let Some(root) = store.world_root().filter(|_| store.is_proof_world()) else {
            return Err(DepError::Incompatible {
                dimension: "published_edge_needs_an_authenticated_managed_world".into(),
            });
        };
        let (parent_rows, _lease) = match rows_of(store, &parent, m)? {
            Ok(v) => v,
            Err(l) => return unfinished(l),
        };
        let trace = match crate::world::transition_preview::proof_publication::v2::published_trace(
            root,
            parent,
            child,
            &parent_rows,
        ) {
            Ok(t) => t,
            // A spent replay allowance is an interruption, never invalidity.
            Err(crate::world::transition_preview::PreviewError::BudgetExceeded) => {
                return unfinished(Limit::Work)
            }
            Err(e) => {
                return Err(DepError::Invalid {
                    reason: format!("published steps do not verify: {e}"),
                })
            }
        };
        if trace.is_empty() {
            return Err(DepError::Invalid {
                reason: "an edge needs at least one step".into(),
            });
        }
        if let Err(l) = m.charge(Limit::Work, parent_rows.len() as u64 + trace.len() as u64) {
            return unfinished(l);
        }
        let mut maps = vec![parent_rows];
        maps.extend(trace);
        Self::assemble(
            store,
            parent,
            Some(child),
            maps,
            EdgeProvenance::PublishedTrace,
            m,
        )
    }

    fn assemble(
        store: &PinnedStore,
        parent: Pin,
        child: Option<Pin>,
        maps: Vec<Rows>,
        provenance: EdgeProvenance,
        m: &mut Meter,
    ) -> Result<Run<VerifiedEdge>, DepError> {
        let last = maps.last().cloned().unwrap_or_default();
        let child_point = match child {
            Some(pin) => {
                let (child_rows, _l) = match rows_of(store, &pin, m)? {
                    Ok(v) => v,
                    Err(l) => return unfinished(l),
                };
                if child_rows != last {
                    return Err(DepError::Invalid {
                        reason: "replayed steps do not produce the child's rows".into(),
                    });
                }
                Point::Published(pin)
            }
            None => candidate_point(parent, None, &last),
        };
        let mut points = vec![Point::Published(parent)];
        for (i, rows) in maps.iter().enumerate().skip(1) {
            if i == maps.len() - 1 {
                points.push(child_point.clone());
            } else {
                points.push(candidate_point(parent, Some((i - 1) as u32), rows));
            }
        }
        Ok(Run::Finished(VerifiedEdge {
            parent,
            child: child_point,
            maps,
            points,
            provenance,
        }))
    }

    /// How this edge's intermediate states were established.
    pub fn provenance(&self) -> EdgeProvenance {
        self.provenance
    }

    /// Build an edge from retained verified step maps (`maps[0]` the parent,
    /// `maps[i + 1]` the rows after step `i`), for either rule form. The
    /// parent map and, for a published `child`, the last map are compared with
    /// the pinned rows; nothing else is trusted.
    pub fn from_maps(
        store: &PinnedStore,
        parent: Pin,
        child: Option<Pin>,
        maps: Vec<Rows>,
        m: &mut Meter,
    ) -> Result<Run<VerifiedEdge>, DepError> {
        if maps.len() < 2 {
            return Err(DepError::Invalid {
                reason: "an edge needs at least one step".into(),
            });
        }
        let (parent_rows, _lease) = match rows_of(store, &parent, m)? {
            Ok(v) => v,
            Err(l) => return unfinished(l),
        };
        if parent_rows != maps[0] {
            return Err(DepError::Invalid {
                reason: "the first step map is not the parent's rows".into(),
            });
        }
        let last = &maps[maps.len() - 1];
        let child_point = match child {
            Some(pin) => {
                let (child_rows, _l) = match rows_of(store, &pin, m)? {
                    Ok(v) => v,
                    Err(l) => return unfinished(l),
                };
                if &child_rows != last {
                    return Err(DepError::Invalid {
                        reason: "the step maps do not produce the child's rows".into(),
                    });
                }
                Point::Published(pin)
            }
            None => candidate_point(parent, None, last),
        };
        let mut points = vec![Point::Published(parent)];
        for (i, rows) in maps.iter().enumerate().skip(1) {
            if i == maps.len() - 1 {
                points.push(child_point.clone());
            } else {
                points.push(candidate_point(parent, Some((i - 1) as u32), rows));
            }
        }
        Ok(Run::Finished(VerifiedEdge {
            parent,
            child: child_point,
            maps,
            points,
            // Supplied maps: a published child is only caller-attested here;
            // published edges come from `VerifiedEdge::published` (B11).
            provenance: if child.is_some() {
                EdgeProvenance::CallerAttested
            } else {
                EdgeProvenance::Preview
            },
        }))
    }

    /// R06: this edge's endpoint rows are the consuming store's rows at its
    /// pins (the child only when published). Intermediate maps stay in the
    /// candidate namespace either way.
    pub(crate) fn check_bound_to(
        &self,
        store: &PinnedStore,
        m: &mut Meter,
    ) -> Result<Result<(), Limit>, DepError> {
        let (parent_rows, _l) = match rows_of(store, &self.parent, m)? {
            Ok(v) => v,
            Err(l) => return Ok(Err(l)),
        };
        if parent_rows != self.maps[0] {
            return Err(DepError::Invalid {
                reason: "edge parent rows are not this store's rows at the parent pin".into(),
            });
        }
        if let Point::Published(pin) = &self.child {
            let (child_rows, _l) = match rows_of(store, pin, m)? {
                Ok(v) => v,
                Err(l) => return Ok(Err(l)),
            };
            if child_rows != self.maps[self.maps.len() - 1] {
                return Err(DepError::Invalid {
                    reason: "edge child rows are not this store's rows at the child pin".into(),
                });
            }
        }
        Ok(Ok(()))
    }

    pub fn parent(&self) -> Pin {
        self.parent
    }
    pub fn child(&self) -> &Point {
        &self.child
    }
    pub fn steps(&self) -> usize {
        self.maps.len() - 1
    }
    /// Point of map `i` (0 = parent, `steps()` = child).
    pub fn point(&self, i: usize) -> &Point {
        &self.points[i]
    }
    pub fn rows(&self, i: usize) -> &Rows {
        &self.maps[i]
    }
}
