//! Lane I: impact and proof transport (F6) acceptance.
use std::collections::{BTreeMap, BTreeSet};

use brix_canon::{CanonWriter, Digest, Domain};
use brix_kb::world::categorical::{Catalogue, PinnedStore};
use brix_kb::world::impact::classify::{
    classify, extract, ClaimEvaluator, ClaimKey, ClaimKind, Deps, Evaluated, Extractors, Precision,
    ReadView, ValueImpact,
};
use brix_kb::world::impact::delta::{verify_delta, VerifiedEdge};
use brix_kb::world::impact::transport::{
    default_scope, impact, impact_edge, preview_with_impact, recheck_at, record_deps, ClaimRef,
    ClaimSource, Destination, EvidenceValidity, Inventory, InventoryScope, Membership, Recheck,
    RecheckTarget, ScopeChoice,
};
use brix_kb::world::transition_contract::{
    doc_ref, encode_doc, Limit, Meter, MeterLimits, Pin, Point, ReadMode, Ref, Run, WorldIds,
};
use brix_kb::world::transition_preview::proof_publication::v2::Site;
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Rule, Schema};

fn d(b: u8) -> Digest {
    Digest::from_bytes([b; 32])
}
fn s(x: &str) -> String {
    x.to_string()
}
fn rid(r: &str, k: &str) -> RowId {
    RowId {
        relation: s(r),
        key: s(k),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                s("item"),
                Relation {
                    key_field: s("id"),
                    attributes: BTreeMap::from([(s("n"), AttrType::Int)]),
                    arrows: BTreeMap::new(),
                },
            ),
            (
                s("link"),
                Relation {
                    key_field: s("id"),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::from([(s("to"), s("item"))]),
                },
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn item(k: &str, n: &str) -> (RowId, BTreeMap<String, String>) {
    (rid("item", k), BTreeMap::from([(s("n"), s(n))]))
}
fn link(k: &str, to: &str) -> (RowId, BTreeMap<String, String>) {
    (rid("link", k), BTreeMap::from([(s("to"), s(to))]))
}
fn rows(v: &[(RowId, BTreeMap<String, String>)]) -> Rows {
    v.iter().cloned().collect()
}
fn pin(i: u64) -> Pin {
    Pin {
        manifest_digest: d(1),
        revision_seq: i,
        revision_digest: d(10 + i as u8),
    }
}
fn store(worlds: Vec<Rows>) -> PinnedStore {
    let cat = Catalogue::new(schema()).unwrap();
    let ids = WorldIds {
        schema: cat.digest(),
        policy: d(2),
        program: d(3),
        profile: d(4),
    };
    let pins = worlds
        .into_iter()
        .enumerate()
        .map(|(i, r)| (pin(i as u64), r))
        .collect();
    PinnedStore::trusted_memory(cat, pins, ids).unwrap()
}
fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 50_000_000,
        rows: 1_000_000,
        ..MeterLimits::default()
    })
}
fn fin<T>(r: Result<Run<T>, brix_kb::world::transition_contract::DepError>) -> T {
    match r.unwrap() {
        Run::Finished(v) => v,
        Run::Unfinished(_) => panic!("unfinished"),
    }
}

/// Decision-like claim: the value of entity `e` is (its `n`, how many links
/// point at it). Reads only through the instrumented view.
struct CountIn;
impl ClaimEvaluator for CountIn {
    fn kind(&self) -> ClaimKind {
        ClaimKind::Decision
    }
    fn identity(&self) -> Digest {
        d(77)
    }
    fn enumerate(&self, rows: &Rows) -> Option<Vec<ClaimKey>> {
        Some(
            rows.keys()
                .filter(|id| id.relation == "item")
                .map(|id| key(&id.key))
                .collect(),
        )
    }
    fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
        let Some(row) = view.get("item", &k.entity) else {
            return Evaluated::Absent;
        };
        let c = view
            .incoming("link", "to", &k.entity, ReadMode::Aggregate)
            .len();
        let mut w = CanonWriter::new();
        w.write_tag("test.count-in");
        w.write_str(&row["n"]);
        w.write_uint(c as u64);
        Evaluated::Value(w.digest(Domain::Value))
    }
}
fn key(e: &str) -> ClaimKey {
    ClaimKey {
        kind: ClaimKind::Decision,
        name: s("count_in"),
        entity: s(e),
        params: d(0),
    }
}
fn ex() -> Extractors {
    let mut e = Extractors::new();
    e.register(Box::new(CountIn));
    e
}

#[derive(Default)]
struct Hints {
    blobs: BTreeMap<Ref, Vec<u8>>,
    inv: BTreeMap<String, Inventory>,
}
impl Hints {
    fn retain(&mut self, ex: &Extractors, rows: &Rows, at: &Point) {
        let mut claims = Vec::new();
        for k in CountIn.enumerate(rows).unwrap() {
            let r = record_deps(ex, &k, rows, at).unwrap().unwrap();
            self.blobs.insert(r.reference.clone(), r.bytes);
            claims.push(r.claim);
        }
        self.inv.insert(
            serde_json::to_string(at).unwrap(),
            Inventory {
                scope: InventoryScope::RegisteredWorld,
                claims,
                complete: true,
                missing_scopes: BTreeSet::new(),
            },
        );
    }
}
impl ClaimSource for Hints {
    fn inventory(&self, at: &Point) -> Inventory {
        self.inv
            .get(&serde_json::to_string(at).unwrap())
            .cloned()
            .unwrap_or(Inventory {
                scope: InventoryScope::RegisteredWorld,
                claims: vec![],
                complete: false,
                missing_scopes: BTreeSet::new(),
            })
    }
    fn retained_deps(&self, c: &ClaimRef) -> Option<Ref> {
        c.evidence.clone()
    }
    fn blob(&self, r: &Ref) -> Option<Vec<u8>> {
        self.blobs.get(r).cloned()
    }
}

fn p(i: u64) -> Point {
    Point::Published(pin(i))
}
fn claim<'a>(
    r: &'a brix_kb::world::impact::transport::ImpactReport,
    e: &str,
) -> &'a brix_kb::world::impact::transport::ClaimImpact {
    r.claims.iter().find(|c| c.key.entity == e).unwrap()
}
const REG: InventoryScope = InventoryScope::RegisteredWorld;

fn run_impact(
    st: &PinnedStore,
    hints: &Hints,
    scope: &InventoryScope,
) -> brix_kb::world::impact::transport::ImpactReport {
    let delta = fin(verify_delta(st, pin(0), pin(1), &mut meter()));
    fin(impact(st, &ex(), &delta, hints, scope, &mut meter()))
}

// ---------------------------------------------------------------------------

#[test]
fn unrelated_row_preserves_decision_but_expires_exact_pin_receipt() {
    let w0 = rows(&[item("a", "1"), item("b", "2"), link("l1", "a")]);
    let w1 = rows(&[
        item("a", "1"),
        item("b", "2"),
        item("c", "3"),
        link("l1", "a"),
    ]);
    let st = store(vec![w0.clone(), w1]);
    let mut hints = Hints::default();
    hints.retain(&ex(), &w0, &p(0));
    let r = run_impact(&st, &hints, &REG);
    for e in ["a", "b"] {
        let c = claim(&r, e);
        assert_eq!(c.value_impact, ValueImpact::Stable, "{e}");
        assert_eq!(
            c.receipt_valid_at,
            EvidenceValidity::ExactPin { value: pin(0) }
        );
        assert_ne!(
            c.receipt_valid_at,
            EvidenceValidity::ExactPin { value: pin(1) }
        );
        assert!(
            matches!(c.destination, Destination::Pending { ref reason } if reason == "destination_check_required")
        );
        assert!(c.source_grade.as_ref().unwrap().at == pin(0));
    }
    assert_eq!(claim(&r, "c").membership, Membership::Appeared);
    // Mutation: dropping the destination-evidence requirement in
    // `impact_rows` (treating Stable as Rechecked) fails the Pending assert.
}

#[test]
fn changed_arrow_hits_both_incoming_extents() {
    let w0 = rows(&[
        item("a", "1"),
        item("b", "1"),
        item("c", "1"),
        link("l1", "a"),
    ]);
    let w1 = rows(&[
        item("a", "1"),
        item("b", "1"),
        item("c", "1"),
        link("l1", "b"),
    ]);
    let st = store(vec![w0.clone(), w1]);
    let delta = fin(verify_delta(&st, pin(0), pin(1), &mut meter()));
    for (e, expect_hit) in [("a", true), ("b", true), ("c", false)] {
        let (_, deps) = extract(&ex(), &key(e), &w0, &p(0)).unwrap();
        let v = classify(&deps, &delta);
        match (&v, expect_hit) {
            (ValueImpact::MayChange { hits }, true) => {
                assert!(hits.iter().any(|h| h.precision == Precision::Extent), "{e}")
            }
            (ValueImpact::Stable, false) => {}
            other => panic!("{e}: {other:?}"),
        }
    }
    let mut hints = Hints::default();
    hints.retain(&ex(), &w0, &p(0));
    let r = run_impact(&st, &hints, &REG);
    assert!(matches!(
        claim(&r, "a").value_impact,
        ValueImpact::Changed { .. }
    ));
    assert!(matches!(
        claim(&r, "b").value_impact,
        ValueImpact::Changed { .. }
    ));
    assert_eq!(claim(&r, "c").value_impact, ValueImpact::Stable);
    // Mutation: checking only `new` in `field_is` misses extent `a`.
}

#[test]
fn tampered_or_missing_deps_are_unknown() {
    let w0 = rows(&[item("a", "1"), item("b", "2")]);
    let w1 = rows(&[item("a", "1"), item("b", "2"), item("c", "3")]);
    let st = store(vec![w0.clone(), w1]);
    let mut good = Hints::default();
    good.retain(&ex(), &w0, &p(0));
    assert_eq!(
        claim(&run_impact(&st, &good, &REG), "a").value_impact,
        ValueImpact::Stable
    );
    let a_ref = good.inv[&serde_json::to_string(&p(0)).unwrap()]
        .claims
        .iter()
        .find(|c| c.key.entity == "a")
        .unwrap()
        .evidence
        .clone()
        .unwrap();
    let is_unknown = |h: &Hints| {
        matches!(
            claim(&run_impact(&st, h, &REG), "a").value_impact,
            ValueImpact::Unknown { .. }
        )
    };
    // missing blob
    let mut m = Hints {
        blobs: good.blobs.clone(),
        inv: good.inv.clone(),
    };
    m.blobs.remove(&a_ref);
    assert!(is_unknown(&m));
    // byte flipped under the same reference
    let mut t = Hints {
        blobs: good.blobs.clone(),
        inv: good.inv.clone(),
    };
    let blob = t.blobs.get_mut(&a_ref).unwrap();
    let i = blob.len() / 2;
    blob[i] ^= 1;
    assert!(is_unknown(&t));
    // rehashed record that dropped a read: validly encoded, new reference
    let mut r = Hints {
        blobs: good.blobs.clone(),
        inv: good.inv.clone(),
    };
    let mut deps: Deps = brix_kb::world::transition_contract::decode_doc_canonical(
        &good.blobs[&a_ref],
        &brix_kb::world::transition_contract::WireLimits::V1,
    )
    .unwrap();
    deps.scans.clear();
    let forged = doc_ref(&deps).unwrap();
    r.blobs.insert(forged.clone(), encode_doc(&deps).unwrap());
    for inv in r.inv.values_mut() {
        for c in &mut inv.claims {
            if c.key.entity == "a" {
                c.evidence = Some(forged.clone());
            }
        }
    }
    assert!(is_unknown(&r));
    // no evidence at all
    let mut n = Hints {
        blobs: good.blobs.clone(),
        inv: good.inv.clone(),
    };
    for inv in n.inv.values_mut() {
        for c in &mut inv.claims {
            c.evidence = None;
        }
    }
    assert!(is_unknown(&n));
    // incomplete record (extractor gap) is Unknown, never Stable
    let mut deps2: Deps = brix_kb::world::transition_contract::decode_doc_canonical(
        &good.blobs[&a_ref],
        &brix_kb::world::transition_contract::WireLimits::V1,
    )
    .unwrap();
    deps2.complete = false;
    deps2.gaps.push("external_channel".into());
    let delta = fin(verify_delta(&st, pin(0), pin(1), &mut meter()));
    assert!(matches!(
        classify(&deps2, &delta),
        ValueImpact::Unknown { .. }
    ));
}

#[test]
fn unchanged_value_never_transfers_grade() {
    let w0 = rows(&[item("a", "1")]);
    let w1 = rows(&[item("a", "1"), item("z", "9")]);
    let st = store(vec![w0.clone(), w1.clone()]);
    let mut hints = Hints::default();
    hints.retain(&ex(), &w0, &p(0));
    // No evidence at the destination: Pending, even though the value is Stable.
    let r = run_impact(&st, &hints, &REG);
    let c = claim(&r, "a");
    assert_eq!(c.value_impact, ValueImpact::Stable);
    assert!(matches!(c.destination, Destination::Pending { .. }));
    assert_eq!(
        c.before.as_ref().unwrap().target_id,
        c.after.as_ref().unwrap().target_id
    );
    // Tampered evidence at the destination: still Pending, named.
    let mut bad = Hints {
        blobs: hints.blobs.clone(),
        inv: hints.inv.clone(),
    };
    bad.retain(&ex(), &w1, &p(1));
    let q_ref = bad.inv[&serde_json::to_string(&p(1)).unwrap()]
        .claims
        .iter()
        .find(|c| c.key.entity == "a")
        .unwrap()
        .evidence
        .clone()
        .unwrap();
    let good = Hints {
        blobs: bad.blobs.clone(),
        inv: bad.inv.clone(),
    };
    bad.blobs.get_mut(&q_ref).unwrap()[10] ^= 1;
    let c = claim(&run_impact(&st, &bad, &REG), "a").clone();
    assert!(
        matches!(c.destination, Destination::Pending { ref reason } if reason.starts_with("destination_evidence_unverified"))
    );
    // Evidence verified at q: graded AT q with its own evidence.
    let c = claim(&run_impact(&st, &good, &REG), "a").clone();
    match c.destination {
        Destination::Rechecked { grade } => {
            assert_eq!(grade.at, pin(1));
            assert_ne!(
                Some(&grade.evidence),
                c.source_grade.as_ref().map(|g| &g.evidence)
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(c.source_grade.unwrap().at, pin(0));
}

fn rule(
    left: &[(RowId, BTreeMap<String, String>)],
    right: &[(RowId, BTreeMap<String, String>)],
) -> Rule {
    Rule {
        left: rows(left),
        interface: Rows::new(),
        right: rows(right),
    }
}

#[test]
fn edge_reports_intermediate_churn_and_net() {
    let w0 = rows(&[item("a", "1"), item("b", "2")]);
    let steps = vec![rule(&[item("b", "2")], &[]), rule(&[], &[item("b", "2")])];
    let st = store(vec![w0.clone(), w0.clone()]);
    let edge = match VerifiedEdge::replay(&st, pin(0), Some(pin(1)), &steps, &mut meter()).unwrap()
    {
        Run::Finished(e) => e,
        _ => panic!(),
    };
    assert_eq!(edge.steps(), 2);
    let mut hints = Hints::default();
    for i in 0..=edge.steps() {
        hints.retain(&ex(), edge.rows(i), edge.point(i));
    }
    let r = fin(impact_edge(&st, &ex(), &edge, &hints, &REG, &mut meter()));
    assert_eq!(r.sites.len(), 3);
    assert_eq!(r.sites[0].site, Site::Step { index: 0 });
    assert_eq!(r.sites[1].site, Site::Step { index: 1 });
    assert_eq!(r.sites[2].site, Site::Net);
    assert_eq!(
        claim(&r.sites[0].report, "b").membership,
        Membership::Disappeared
    );
    assert_eq!(
        claim(&r.sites[1].report, "b").membership,
        Membership::Appeared
    );
    let net = claim(&r.sites[2].report, "b");
    assert_eq!(net.membership, Membership::PresentBoth);
    assert_eq!(net.value_impact, ValueImpact::Stable);
    assert!(r.sites[2].report.delta.edits.is_empty());
    // Intermediate candidate points are distinct from each other and the parent.
    assert_ne!(r.sites[0].report.to, r.sites[1].report.to);
    assert!(matches!(
        r.sites[0].report.to,
        Point::Candidate { step: Some(0), .. }
    ));
    // Both inventories are carried per site and the step inventory is
    // verified in the candidate namespace.
    assert!(r.sites[0].report.after_inventory.claims.len() == 1);
    assert!(r.sites[0].report.after_inventory.complete);
    // A child that differs from the replayed steps is refused.
    let st2 = store(vec![w0.clone(), rows(&[item("a", "1")])]);
    assert!(VerifiedEdge::replay(&st2, pin(0), Some(pin(1)), &steps, &mut meter()).is_err());
}

fn all_worlds() -> Vec<Rows> {
    let mut out = Vec::new();
    for a in [None, Some("1"), Some("2")] {
        for b in [None, Some("1"), Some("2")] {
            for l in [None, Some("a"), Some("b")] {
                let mut v = Vec::new();
                if let Some(n) = a {
                    v.push(item("a", n));
                }
                if let Some(n) = b {
                    v.push(item("b", n));
                }
                match l {
                    Some("a") if a.is_some() => v.push(link("l1", "a")),
                    Some("b") if b.is_some() => v.push(link("l1", "b")),
                    Some(_) => continue,
                    None => {}
                }
                out.push(rows(&v));
            }
        }
    }
    out
}

#[test]
fn brute_force_source_destination_comparisons() {
    let worlds = all_worlds();
    assert!(worlds.len() > 20);
    let st = store(worlds.clone());
    let e = ex();
    let mut hints = Hints::default();
    for (i, w) in worlds.iter().enumerate() {
        hints.retain(&e, w, &p(i as u64));
    }
    let naive = |w: &Rows, k: &ClaimKey| -> Option<Digest> {
        match extract(&e, k, w, &p(0)).unwrap().0 {
            Evaluated::Value(v) => Some(v),
            _ => None,
        }
    };
    let (mut stable, mut changed) = (0, 0);
    for i in 0..worlds.len() {
        for j in 0..worlds.len() {
            let delta = fin(verify_delta(
                &st,
                pin(i as u64),
                pin(j as u64),
                &mut meter(),
            ));
            let r = fin(impact(&st, &e, &delta, &hints, &REG, &mut meter()));
            let names: BTreeSet<String> = ["a", "b"].iter().map(|x| s(x)).collect();
            for n in &names {
                let k = key(n);
                let (b, a) = (naive(&worlds[i], &k), naive(&worlds[j], &k));
                let Some(c) = r.claims.iter().find(|c| c.key == k) else {
                    assert!(b.is_none() && a.is_none());
                    continue;
                };
                match (b, a) {
                    (Some(_), None) => assert_eq!(c.membership, Membership::Disappeared),
                    (None, Some(_)) => assert_eq!(c.membership, Membership::Appeared),
                    (Some(x), Some(y)) => {
                        assert_eq!(c.membership, Membership::PresentBoth);
                        match &c.value_impact {
                            ValueImpact::Stable => {
                                stable += 1;
                                assert_eq!(x, y, "Stable but value differs {i}->{j} {n}");
                            }
                            ValueImpact::Changed { .. } => {
                                changed += 1;
                                assert_ne!(x, y, "Changed but value equal {i}->{j} {n}");
                            }
                            ValueImpact::MayChange { .. } => {}
                            ValueImpact::Unknown { reasons } => {
                                panic!("complete evidence gave Unknown {reasons:?}")
                            }
                        }
                        if x != y {
                            assert!(!matches!(c.value_impact, ValueImpact::Stable));
                        }
                    }
                    (None, None) => panic!("claim in report but absent in both"),
                }
            }
        }
    }
    assert!(stable > 100 && changed > 50, "{stable} {changed}");
}

#[test]
fn empty_explicit_inventory_cannot_certify_registered_world() {
    let w0 = rows(&[item("a", "1")]);
    let w1 = rows(&[item("a", "1"), item("c", "3")]);
    let st = store(vec![w0.clone(), w1]);
    let mut hints = Hints::default();
    hints.retain(&ex(), &w0, &p(0));
    let reg = run_impact(&st, &hints, &REG).summary();
    let explicit_scope = InventoryScope::Explicit {
        keys: BTreeSet::new(),
    };
    let exp = run_impact(&st, &hints, &explicit_scope).summary();
    assert_eq!(reg.appeared, 1);
    assert_eq!((reg.before_claims, reg.after_claims), (1, 2));
    assert!(reg.registry_wide && !reg.all_stable);
    assert_eq!(
        (exp.before_claims, exp.after_claims, exp.appeared),
        (0, 0, 0)
    );
    assert!(
        !exp.registry_wide,
        "explicit scope made a registry-wide statement"
    );
    assert!(!exp.all_stable);
    assert_ne!(reg.coverage_digest(), exp.coverage_digest());
    // An explicit scope naming `c` sees the appearance only for that key.
    let named = InventoryScope::Explicit {
        keys: BTreeSet::from([key("c")]),
    };
    let n = run_impact(&st, &hints, &named).summary();
    assert_eq!(n.appeared, 1);
    assert!(!n.registry_wide);
}

#[test]
fn provider_inventory_cannot_assert_completeness_and_scope_defaults_are_named() {
    let w0 = rows(&[item("a", "1")]);
    let w1 = rows(&[item("a", "1"), item("c", "3")]);
    let st = store(vec![w0.clone(), w1.clone()]);
    let hints = Hints::default();
    // No registered extractors: named Unknown, never RegisteredWorld.
    match fin(default_scope(
        &st,
        &Extractors::new(),
        pin(0),
        &hints,
        &mut meter(),
    )) {
        ScopeChoice::Unknown { missing_scopes } => {
            assert!(missing_scopes.contains("no_registered_extractors"))
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        fin(default_scope(&st, &ex(), pin(0), &hints, &mut meter())),
        ScopeChoice::RegisteredWorld
    );
    // A provider-claimed claim the registry does not list is a named gap.
    let mut lying = Hints::default();
    lying.retain(&ex(), &w1, &p(0)); // claims `c` at pin 0, where it does not exist
    let v = fin(brix_kb::world::impact::transport::verify_inventory(
        &st,
        &ex(),
        &p(0),
        &REG,
        &lying,
        &mut meter(),
    ));
    assert!(!v.inventory().complete);
    assert!(v
        .inventory()
        .missing_scopes
        .iter()
        .any(|m| m.starts_with("unregistered_claim")));
}

#[test]
fn preview_recheck_and_budget() {
    let w0 = rows(&[item("a", "1"), item("b", "2")]);
    let st = store(vec![w0.clone()]);
    let mut hints = Hints::default();
    hints.retain(&ex(), &w0, &p(0));
    let steps = vec![rule(&[item("b", "2")], &[])];
    let r = fin(preview_with_impact(
        &st,
        &ex(),
        pin(0),
        &steps,
        &hints,
        &REG,
        &mut meter(),
    ));
    assert!(matches!(r.child, Point::Candidate { step: None, .. }));
    assert_eq!(r.sites.len(), 2);
    assert_eq!(
        claim(&r.sites[1].report, "b").membership,
        Membership::Disappeared
    );
    assert_eq!(
        claim(&r.sites[1].report, "a").value_impact,
        ValueImpact::Stable
    );
    // Candidate destinations never issue a published grade.
    assert!(matches!(
        claim(&r.sites[1].report, "a").destination,
        Destination::Pending { .. }
    ));
    // recheck_at
    let ok = fin(recheck_at(
        &st,
        &ex(),
        &RecheckTarget::Claim {
            at: pin(0),
            key: key("a"),
        },
        &mut meter(),
    ));
    assert!(matches!(ok, Recheck::Established(_)));
    let gone = fin(recheck_at(
        &st,
        &ex(),
        &RecheckTarget::Claim {
            at: pin(0),
            key: key("zz"),
        },
        &mut meter(),
    ));
    assert!(matches!(gone, Recheck::Pending { .. }));
    let gate = fin(recheck_at(
        &st,
        &ex(),
        &RecheckTarget::ReadFinish {
            target: pin(0),
            intent: brix_kb::world::impact::transport::BoundIntent {
                intent: Ref {
                    format: s("x"),
                    digest: d(1),
                },
            },
            gate: s("g"),
        },
        &mut meter(),
    ));
    assert!(matches!(gate, Recheck::Pending { .. }));
    // An exhausted meter is Unfinished, not a verdict.
    let mut tiny = Meter::new(MeterLimits {
        work: 1,
        bytes: 10,
        rows: 1_000,
        ..MeterLimits::default()
    });
    let delta = verify_delta(&st, pin(0), pin(0), &mut tiny).unwrap();
    assert!(matches!(delta, Run::Unfinished(ref st) if st.limit == Limit::Work));
}

// ---------------------------------------------------------------------------
// AR-1: an authorizing judgment at an empty parent never certifies the child.
// ---------------------------------------------------------------------------
mod ar1 {
    use super::*;
    use brix_kb::world::transition_preview::proof_gate::instantiate::{self, FormulaInput};
    use brix_kb::world::transition_preview::proof_gate::prop::{
        Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
    };
    use brix_kb::world::transition_preview::proof_gate::wire::{GateEvidence, Side};
    use brix_kb::world::transition_preview::proof_gate::{ProofGatePolarity, ProofGateRole};
    use brix_kb::world::transition_preview::proof_publication as proof;
    use brix_kb::world::transition_preview::proof_publication::v2::{
        self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RecordV2, RelationActions,
    };
    use brix_kb::world::transition_preview::PreviewError;
    use brix_kernel::Budget;
    use std::fs;
    use std::path::Path;

    fn budget() -> Budget {
        Budget::new(5_000_000, 64)
    }
    fn limits() -> ProofLimits {
        ProofLimits {
            nodes: 4096,
            extent_rows: 256,
            bytes: 65536,
            steps: 100_000,
            depth: 64,
        }
    }
    fn sch() -> Schema {
        let rel = |attrs: &[(&str, AttrType)]| Relation {
            key_field: s("id"),
            attributes: attrs.iter().map(|(k, v)| (s(k), *v)).collect(),
            arrows: BTreeMap::new(),
        };
        Schema {
            relations: BTreeMap::from([
                (s("motif"), rel(&[])),
                (s("lock"), rel(&[("for_motif", AttrType::Str)])),
            ]),
            equations: Vec::new(),
            gates: BTreeMap::new(),
        }
    }
    fn lit(v: &str) -> PropTerm {
        PropTerm::Lit {
            value: PropScalar::Str { value: s(v) },
        }
    }
    fn field(var: VarRef, f: &str) -> PropTerm {
        PropTerm::Field {
            var,
            arrows: vec![],
            field: s(f),
        }
    }
    /// Authorization of retiring motif m1: no lock names m1 (holds vacuously
    /// when the lock extent is empty).
    fn no_lock() -> Formula {
        Formula::ForAll {
            var: s("l"),
            scope: Scope::All {
                relation: s("lock"),
            },
            body: Box::new(Formula::Cmp {
                op: PropOp::Ne,
                lhs: field(VarRef::Bound { name: s("l") }, "for_motif"),
                rhs: lit("m1"),
            }),
        }
    }
    /// Integrity of a lock add: its motif exists in the step result.
    fn motif_exists() -> Formula {
        Formula::Exists {
            var: s("m"),
            scope: Scope::All {
                relation: s("motif"),
            },
            body: Box::new(Formula::Cmp {
                op: PropOp::Eq,
                lhs: field(VarRef::Bound { name: s("m") }, "id"),
                rhs: field(VarRef::Subject, "for_motif"),
            }),
        }
    }
    fn policy() -> ProofPolicyV2 {
        ProofPolicyV2::new(
            sch(),
            BTreeMap::from([
                (
                    s("motif"),
                    RelationActions {
                        add: Grant::Permit,
                        remove: Grant::RequireProof,
                        update: Grant::Deny,
                    },
                ),
                (
                    s("lock"),
                    RelationActions {
                        add: Grant::RequireProof,
                        remove: Grant::Permit,
                        update: Grant::Deny,
                    },
                ),
            ]),
            BTreeMap::from([
                (
                    s("no-lock"),
                    GateV2::kernel(
                        GateOn::Row {
                            relation: s("motif"),
                            change: Change::Remove,
                        },
                        ProofGateRole::Authorization,
                        no_lock(),
                        limits(),
                    ),
                ),
                (
                    s("lock-add-auth"),
                    GateV2::kernel(
                        GateOn::Row {
                            relation: s("lock"),
                            change: Change::Add,
                        },
                        ProofGateRole::Authorization,
                        Formula::True,
                        limits(),
                    ),
                ),
                (
                    s("lock-has-motif"),
                    GateV2::kernel(
                        GateOn::Row {
                            relation: s("lock"),
                            change: Change::Add,
                        },
                        ProofGateRole::Integrity,
                        motif_exists(),
                        limits(),
                    ),
                ),
            ]),
            vec![],
        )
    }
    fn r(
        left: &[(RowId, BTreeMap<String, String>)],
        right: &[(RowId, BTreeMap<String, String>)],
    ) -> Rule {
        rule(left, right)
    }
    fn motif(k: &str) -> (RowId, BTreeMap<String, String>) {
        (rid("motif", k), BTreeMap::new())
    }
    fn lock(k: &str, m: &str) -> (RowId, BTreeMap<String, String>) {
        (rid("lock", k), BTreeMap::from([(s("for_motif"), s(m))]))
    }

    #[test]
    fn authorizing_empty_parent_does_not_certify_nonempty_child() {
        let dir = std::env::temp_dir().join(format!("brix-impact-ar1-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let root = dir.join("world");
        let pol = policy();
        let base = v2::init(&root, "w", &pol).unwrap();
        let seed = v2::preview_unit(
            &root,
            base,
            vec![r(&[], &[motif("m1")])],
            "seed",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let seeded = v2::apply_unit(&root, &seed, budget()).unwrap();

        // Step 0 adds a lock on m1 (integrity holds at the step-0 result);
        // step 1 retires m1, authorized by the EMPTY parent's lock extent.
        let steps = vec![r(&[], &[lock("l1", "m1")]), r(&[motif("m1")], &[])];
        let req = v2::preview_unit(
            &root,
            seeded.child,
            steps,
            "retire",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let receipt = v2::apply_unit(&root, &req, budget()).unwrap();
        // Independent replay of the published edge.
        let verified = proof::verify(&root, &receipt, budget()).unwrap();
        assert_eq!(verified.receipt(), &receipt);

        let bytes = fs::read(
            root.join("revisions")
                .join(format!("{}.transition", receipt.child.revision_seq)),
        )
        .unwrap();
        let record = RecordV2::from_json(&bytes).unwrap();
        let report_at = |site: Site, gate: &str| {
            record
                .sites
                .iter()
                .find(|s| s.site == site)
                .unwrap()
                .reports
                .iter()
                .find(|r| r.target.gate == gate)
                .unwrap_or_else(|| panic!("no report {gate}"))
                .clone()
        };
        // Positive PARENT judgment.
        let kernel =
            |r: &brix_kb::world::transition_preview::proof_gate::wire::GateReport2| match &r
                .evidence
            {
                GateEvidence::Kernel { proof } => proof.clone(),
                other => panic!("expected kernel evidence: {other:?}"),
            };
        let auth = report_at(Site::Step { index: 1 }, "no-lock");
        assert!(auth.is_positive());
        let ap = kernel(&auth);
        assert_eq!(ap.polarity, ProofGatePolarity::Holds);
        assert_eq!(ap.grade.as_deref(), Some("proven"));
        assert_eq!(auth.judged_at.side, Side::Parent);
        assert_eq!(auth.judged_at.parent, receipt.parent);
        assert_eq!(auth.target.parent, receipt.parent);

        // Step integrity at index 0 passed, judged at that step's result.
        let integ = report_at(Site::Step { index: 0 }, "lock-has-motif");
        assert!(integ.is_positive());
        assert_eq!(kernel(&integ).polarity, ProofGatePolarity::Holds);
        assert_eq!(integ.judged_at.side, Side::Result);
        let step0 = record
            .sites
            .iter()
            .find(|s| s.site == Site::Step { index: 0 })
            .unwrap();
        assert_eq!(integ.judged_at.rows, step0.after);

        // Independently obtain a VIOLATION of the same predicate at the
        // (nonempty) child: same authenticated binding and formula, child rows.
        let child_rows = rows(&[lock("l1", "m1")]);
        let schema = sch();
        let gate = pol.gates.get("no-lock").unwrap();
        let brix_kb::world::transition_preview::proof_publication::v2::Requirement::KernelHolds {
            prop,
            limits: gate_limits,
        } = &gate.requirement
        else {
            panic!("kernel gate")
        };
        let child_in = FormulaInput {
            schema: &schema,
            binding: &auth.target,
            formula: prop,
            limits: *gate_limits,
            rows: &child_rows,
        };
        let violation = instantiate::judge(&child_in, &mut budget()).unwrap();
        assert!(!violation.holds());
        assert_eq!(violation.proof.polarity, ProofGatePolarity::DualHolds);
        assert_eq!(violation.proof.grade, None);
        // The honest parent report re-verifies at the PARENT world (empty
        // lock extent) but its evidence is not the child's.
        assert_ne!(violation.proof, ap);
        assert_ne!(violation.locus.rows, auth.judged_at.rows);

        // A copy of the parent report relabelled to the child (locus rows
        // rewritten to the child's world) does not verify at the child.
        let mut relabelled = auth.judged_at.clone();
        relabelled.rows = violation.locus.rows;
        assert!(
            instantiate::verify(&child_in, &ap, &relabelled, &auth.reads, &mut budget()).is_err()
        );
        // The verbatim parent evidence does not verify against the child's rows either.
        assert!(
            instantiate::verify(&child_in, &ap, &auth.judged_at, &auth.reads, &mut budget())
                .is_err()
        );
        // ... and a retained record carrying it fails whole-edge replay.
        let forged_root = dir.join("forged");
        let ok = std::process::Command::new("cp")
            .arg("-R")
            .arg(&root)
            .arg(&forged_root)
            .status()
            .unwrap();
        assert!(ok.success());
        let mut forged = record.clone();
        for site in &mut forged.sites {
            for rep in &mut site.reports {
                if rep.target.gate == "no-lock" {
                    rep.judged_at = relabelled.clone();
                }
            }
        }
        let path = forged_root
            .join("revisions")
            .join(format!("{}.transition", receipt.child.revision_seq));
        fs::write(&path, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(proof::verify(Path::new(&forged_root), &receipt, budget()).is_err());

        // Falsify the step-integrity predicate at index 1: step 0 still
        // passes, step 1 adds a lock whose motif does not exist.
        let bad = vec![r(&[], &[lock("l2", "m1")]), r(&[], &[lock("l3", "ghost")])];
        let head = fs::read(root.join("HEAD")).unwrap();
        // m1 no longer exists after the retirement, so even index 0 fails:
        // first re-add the motif on a fresh parent.
        let readd = v2::preview_unit(
            &root,
            receipt.child,
            vec![r(&[], &[motif("m1")])],
            "readd",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let readded = v2::apply_unit(&root, &readd, budget()).unwrap();
        let head2 = fs::read(root.join("HEAD")).unwrap();
        assert_ne!(head, head2);
        let refused = v2::preview_unit(
            &root,
            readded.child,
            bad.clone(),
            "bad",
            Purpose::Direct,
            budget(),
        );
        assert!(
            matches!(refused, Err(PreviewError::ProofViolated { ref gate, ref subject }) if gate == "lock-has-motif" && subject.key == "l3"),
            "{refused:?}"
        );
        // The refusal path retains a dual that replays independently
        // (D-REFUTE: a violation, never a grade).
        let unchecked =
            v2::unchecked_request(&root, readded.child, bad.clone(), "bad2", Purpose::Direct)
                .unwrap();
        let refusal = match v2::apply2(&root, &unchecked, budget()) {
            Err(v2::ApplyError::Refused(r)) => r,
            other => panic!("{other:?}"),
        };
        assert_eq!(refusal.kind, v2::FailureKind::ProofViolated);
        let evidence = refusal.evidence.clone().expect("retained violation dual");
        let verified_violation = v2::verify_violation(
            &root,
            &unchecked,
            &Site::Step { index: 1 },
            &evidence,
            budget(),
        )
        .unwrap();
        assert_eq!(verified_violation.gate(), "lock-has-motif");
        // The same dual does not verify at index 0.
        assert!(v2::verify_violation(
            &root,
            &unchecked,
            &Site::Step { index: 0 },
            &evidence,
            budget()
        )
        .is_err());
        // Index 0 alone passes.
        v2::preview_unit(
            &root,
            readded.child,
            vec![bad[0].clone()],
            "ok0",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        // A refusal leaves HEAD unchanged.
        assert_eq!(fs::read(root.join("HEAD")).unwrap(), head2);
        let _ = fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// Slice 2: impact on REAL finite decisions through lane I0's whole-base deps.
// ---------------------------------------------------------------------------
mod real_decision {
    use super::*;
    use brix_kb::world::decision_deps::{record_decision_deps, DecisionDepRequest, DecisionDeps};
    use brix_kb::world::impact::decision::{adapt, decision_impact};
    use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};

    const PROGRAM: &str = r#"
rel input candidates: { id: Str, owner: Str, score: Int } key id
rel input blocked: { id: Str } key id
rel input weights: { id: Str, owner: Str, amount: Int } key id

rel derived totals = select { id: w.owner, n: count() }
    from w in weights group by w.owner
rel derived eligible = select { id: c.owner, score: c.score, n: t.n }
    from c in candidates, t in totals
    where c.owner == t.id && t.n > 0 && not exists b in blocked where b.id == c.owner

decide choose for p in eligible per id {
    propose preferred priority 1 when p.score > 0 = p.score
    propose fallback priority 2 when p.score == 0 = p.score
}
"#;

    fn upsert(rel: &str, id: &str, owner: &str, extra: Option<(&str, i64)>) -> WorldBatchOp {
        let mut row = TupleRecord::new();
        row.set_str("id", id);
        if rel != "root::blocked" {
            row.set_str("owner", owner);
        }
        if let Some((n, v)) = extra {
            row.set_str(n, &v.to_string());
        }
        WorldBatchOp::Upsert {
            relation: rel.into(),
            key: WorldKey::from_str(id),
            tuple: row.to_tuple(),
        }
    }
    fn req(world: &WorldSession, rev: u64) -> DecisionDepRequest {
        let pinned = world.pin_revision(rev).unwrap();
        DecisionDepRequest {
            pin: Pin {
                manifest_digest: world.manifest().digest(),
                revision_seq: rev,
                revision_digest: pinned.revision_digest(),
            },
            program: world.manifest().program_digest,
            exec_profile: pinned.revision.exec_profile_digest.unwrap().to_hex(),
            decide: s("root::choose"),
            entity: s("entity-1"),
        }
    }
    fn record(root: &std::path::Path, r: &DecisionDepRequest) -> DecisionDeps {
        match record_decision_deps(root, r, &mut meter()).unwrap() {
            Run::Finished(v) => v,
            _ => panic!(),
        }
    }

    #[test]
    fn real_decision_impact_value_kept_receipt_expired_and_rederived() {
        let dir = std::env::temp_dir().join(format!("brix-impact-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sources = BTreeMap::from([(s("root"), s(PROGRAM))]);
        let mut world = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
        world
            .apply_batch(brix_kb::world::WorldBatch::new(
                0,
                "seed",
                vec![
                    upsert("root::candidates", "first", "entity-1", Some(("score", 10))),
                    upsert("root::weights", "first", "entity-1", Some(("amount", 3))),
                ],
            ))
            .unwrap();
        // rev2: a blocked row for ANOTHER owner (no effect on entity-1's value).
        world
            .apply_batch(WorldBatch::new(
                1,
                "unrelated",
                vec![upsert("root::blocked", "someone-else", "", None)],
            ))
            .unwrap();
        // rev3: block entity-1 itself (the decision must be re-derived).
        world
            .apply_batch(WorldBatch::new(
                2,
                "block",
                vec![upsert("root::blocked", "entity-1", "", None)],
            ))
            .unwrap();
        let (r1, r2, r3) = (req(&world, 1), req(&world, 2), req(&world, 3));
        drop(world);
        let rec1 = record(&dir, &r1);

        // The adapted footprint is the I0 whole-base record, verified.
        assert!(
            adapt(&match brix_kb::world::decision_deps::verify_decision_deps(
                &dir,
                &r1,
                &rec1,
                &mut meter()
            )
            .unwrap()
            {
                Run::Finished(v) => v,
                _ => panic!(),
            })
            .complete
        );

        // Unrelated row: value kept, exact-pin receipt expired.
        let c = match decision_impact(&dir, &r1, r2.pin, Some(&rec1), None, &mut meter()).unwrap() {
            Run::Finished(c) => c,
            _ => panic!(),
        };
        // Whole-base footprint: conservative MayChange, never Stable.
        assert!(
            matches!(c.value_impact, ValueImpact::MayChange { .. }),
            "{:?}",
            c.value_impact
        );
        assert_eq!(
            c.receipt_valid_at,
            EvidenceValidity::ExactPin { value: r1.pin }
        );
        assert_ne!(
            c.receipt_valid_at,
            EvidenceValidity::ExactPin { value: r2.pin }
        );
        assert!(
            matches!(c.destination, Destination::Pending { ref reason } if reason == "destination_check_required")
        );
        assert_eq!(
            c.before.as_ref().unwrap().target_id,
            c.after.as_ref().unwrap().target_id,
            "value kept"
        );
        // Destination evidence verified AT rev2 re-establishes it there.
        let rec2 = record(&dir, &r2);
        let c = match decision_impact(&dir, &r1, r2.pin, Some(&rec1), Some(&rec2), &mut meter())
            .unwrap()
        {
            Run::Finished(c) => c,
            _ => panic!(),
        };
        assert!(
            matches!(c.destination, Destination::Rechecked { ref grade } if grade.at == r2.pin)
        );
        // Rev1 evidence presented as destination evidence is refused.
        let c = match decision_impact(&dir, &r1, r2.pin, Some(&rec1), Some(&rec1), &mut meter())
            .unwrap()
        {
            Run::Finished(c) => c,
            _ => panic!(),
        };
        assert!(matches!(c.destination, Destination::Pending { .. }));

        // Depended-on row: re-derived, value really changes.
        let c = match decision_impact(&dir, &r1, r3.pin, Some(&rec1), None, &mut meter()).unwrap() {
            Run::Finished(c) => c,
            _ => panic!(),
        };
        assert!(matches!(c.value_impact, ValueImpact::Changed { at, .. } if at == r3.pin));
        assert_ne!(
            c.before.as_ref().unwrap().target_id,
            c.after.as_ref().unwrap().target_id
        );

        // Missing and tampered I0 evidence: Unknown, never a pass.
        let unknown = |rec: Option<&DecisionDeps>| match decision_impact(
            &dir,
            &r1,
            r2.pin,
            rec,
            None,
            &mut meter(),
        )
        .unwrap()
        {
            Run::Finished(c) => {
                matches!(c.value_impact, ValueImpact::Unknown { .. })
                    && matches!(c.receipt_valid_at, EvidenceValidity::Unverified { .. })
                    && c.source_grade.is_none()
            }
            _ => false,
        };
        assert!(unknown(None));
        let mut t = rec1.clone();
        t.rows.pop();
        assert!(unknown(Some(&t)));
        let mut t = rec1.clone();
        t.scans.pop();
        assert!(unknown(Some(&t)));
        let mut t = rec1.clone();
        t.outcome = None;
        assert!(unknown(Some(&t)));
        // Evidence recorded for a different pin does not verify for r1.
        assert!(unknown(Some(&record(&dir, &r2))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn review2_violated_source_has_no_grade() {
    struct Denied;
    impl ClaimEvaluator for Denied {
        fn kind(&self) -> ClaimKind {
            ClaimKind::Decision
        }
        fn identity(&self) -> Digest {
            d(123)
        }
        fn enumerate(&self, r: &Rows) -> Option<Vec<ClaimKey>> {
            CountIn.enumerate(r)
        }
        fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
            if view.get("item", &k.entity).is_some() {
                Evaluated::Violated(d(23))
            } else {
                Evaluated::Absent
            }
        }
    }
    let mut ex = Extractors::new();
    ex.register(Box::new(Denied));
    let before = rows(&[item("a", "1")]);
    let st = store(vec![before.clone(), before.clone()]);
    let mut hints = Hints::default();
    for at in [p(0), p(1)] {
        hints.retain(&ex, &before, &at);
    }
    let delta = fin(verify_delta(&st, pin(0), pin(1), &mut meter()));
    let r = fin(impact(&st, &ex, &delta, &hints, &REG, &mut meter()));
    let c = claim(&r, "a");
    assert!(matches!(c.destination, Destination::Violated { .. }));
    assert!(
        c.source_grade.is_none(),
        "same violation acquired a source grade: {:?}",
        c.source_grade
    );
}

#[test]
fn review2_incomplete_deps_do_not_establish() {
    struct Partial;
    impl ClaimEvaluator for Partial {
        fn kind(&self) -> ClaimKind {
            ClaimKind::Decision
        }
        fn identity(&self) -> Digest {
            d(88)
        }
        fn exhaustive(&self) -> bool {
            false
        }
        fn enumerate(&self, r: &Rows) -> Option<Vec<ClaimKey>> {
            CountIn.enumerate(r)
        }
        fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
            CountIn.evaluate(k, view)
        }
    }
    let mut ex = Extractors::new();
    ex.register(Box::new(Partial));
    let before = rows(&[item("a", "1")]);
    let after = rows(&[item("a", "2")]);
    let st = store(vec![before.clone(), after.clone()]);
    let mut hints = Hints::default();
    hints.retain(&ex, &before, &p(0));
    hints.retain(&ex, &after, &p(1));
    let delta = fin(verify_delta(&st, pin(0), pin(1), &mut meter()));
    let report = fin(impact(&st, &ex, &delta, &hints, &REG, &mut meter()));
    let c = claim(&report, "a");
    eprintln!(
        "value {:?}, destination {:?}",
        c.value_impact, c.destination
    );
    assert!(
        matches!(c.value_impact, ValueImpact::Unknown { .. }),
        "extraction is incomplete"
    );
}
