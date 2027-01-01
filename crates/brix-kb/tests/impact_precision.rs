//! Lane P: relation-level precision for REAL decision impact. The I0 footprint
//! is the whole persisted base, so no edit could ever leave a decision
//! `Stable`; `decision_impact` now narrows it to the relations the lowered
//! relation graph can reach from the decide's source relation, and cross-checks
//! every `Stable` verdict against the independent destination recomputation.
mod oracle_ops_support;
use brix_kb::world::decision_deps::{
    record_decision_deps, static_footprint, DecisionDepRequest, DecisionDeps,
};
use brix_kb::world::impact::classify::ValueImpact;
use brix_kb::world::impact::decision::decision_impact;
use brix_kb::world::impact::transport::{ClaimImpact, Destination, EvidenceValidity};
use brix_kb::world::transition_contract::{Meter, MeterLimits, Pin, Run};
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const PROGRAM: &str = r#"
rel input candidates: { id: Str, owner: Str, score: Int } key id
rel input blocked: { id: Str } key id
rel input weights: { id: Str, owner: Str, amount: Int } key id
rel input notes: { id: Str, about: Str } key id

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

fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 1 << 28,
        rows: 1 << 22,
        depth: 256,
        ..MeterLimits::default()
    })
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn upsert(rel: &str, id: &str, extra: &[(&str, &str)]) -> WorldBatchOp {
    let mut row = TupleRecord::new();
    row.set_str("id", id);
    for (k, v) in extra {
        row.set_str(*k, v);
    }
    WorldBatchOp::Upsert {
        relation: rel.into(),
        key: WorldKey::from_str(id),
        tuple: row.to_tuple(),
    }
}
fn remove(rel: &str, id: &str) -> WorldBatchOp {
    WorldBatchOp::Remove {
        relation: rel.into(),
        key: WorldKey::from_str(id),
    }
}
fn request(world: &WorldSession, rev: u64, entity: &str) -> DecisionDepRequest {
    let pinned = world.pin_revision(rev).unwrap();
    DecisionDepRequest {
        pin: Pin {
            manifest_digest: world.manifest().digest(),
            revision_seq: rev,
            revision_digest: pinned.revision_digest(),
        },
        program: world.manifest().program_digest,
        exec_profile: pinned.revision.exec_profile_digest.unwrap().to_hex(),
        decide: "root::choose".into(),
        entity: entity.into(),
    }
}
fn record(root: &Path, r: &DecisionDepRequest) -> DecisionDeps {
    match record_decision_deps(root, r, &mut meter()).unwrap() {
        Run::Finished(v) => v,
        _ => panic!("unfinished"),
    }
}
fn impact(root: &Path, from: &DecisionDepRequest, to: Pin, rec: &DecisionDeps) -> ClaimImpact {
    match decision_impact(root, from, to, Some(rec), None, &mut meter()).unwrap() {
        Run::Finished(c) => c,
        _ => panic!("unfinished"),
    }
}

fn world(label: &str) -> (Dir, WorldSession) {
    let dir = std::env::temp_dir().join(format!("brix-prec-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sources = BTreeMap::from([("root".to_string(), PROGRAM.to_string())]);
    let mut w = WorldSession::from_program_with_sources(&dir, "root", &sources).unwrap();
    w.apply_batch(WorldBatch::new(
        0,
        "seed",
        vec![
            upsert(
                "root::candidates",
                "c1",
                &[("owner", "e1"), ("score", "10")],
            ),
            upsert("root::weights", "w1", &[("owner", "e1"), ("amount", "3")]),
            upsert("root::candidates", "c2", &[("owner", "e2"), ("score", "0")]),
            upsert("root::weights", "w2", &[("owner", "e2"), ("amount", "1")]),
        ],
    ))
    .unwrap();
    (Dir(dir), w)
}

#[test]
fn the_static_footprint_is_exactly_the_reachable_base_relations() {
    let (dir, w) = world("closure");
    let r = request(&w, 1, "e1");
    let fp = static_footprint(&dir.0, &r).unwrap().expect("closes");
    assert_eq!(
        fp,
        BTreeSet::from([
            "root::blocked".to_string(),
            "root::candidates".to_string(),
            "root::weights".to_string()
        ]),
        "notes is unreachable; derived relations are not base relations"
    );
    // A request that does not name the pin's program is refused, not guessed.
    let mut bad = r.clone();
    bad.program = brix_canon::Digest::from_bytes([1; 32]);
    assert!(static_footprint(&dir.0, &bad).is_err());
}

#[test]
fn an_edit_outside_the_reachable_relations_leaves_the_decision_stable() {
    let (dir, mut w) = world("stable");
    w.apply_batch(WorldBatch::new(
        1,
        "unrelated",
        vec![upsert("root::notes", "n1", &[("about", "e1")])],
    ))
    .unwrap();
    let (r1, r2) = (request(&w, 1, "e1"), request(&w, 2, "e1"));
    let rec = record(&dir.0, &r1);
    let c = impact(&dir.0, &r1, r2.pin, &rec);
    assert_eq!(c.value_impact, ValueImpact::Stable, "{:?}", c.value_impact);
    // Stable is about the VALUE: the exact-pin receipt still expires and the
    // destination is not rechecked.
    assert_eq!(
        c.receipt_valid_at,
        EvidenceValidity::ExactPin { value: r1.pin }
    );
    assert!(
        matches!(c.destination, Destination::Pending { ref reason } if reason == "destination_check_required")
    );
    // The independent recomputation agrees (the safety net did not fire).
    assert_eq!(c.before.unwrap().target_id, c.after.unwrap().target_id);
}

#[test]
fn an_edit_inside_the_reachable_relations_is_never_stable() {
    let (dir, mut w) = world("reachable");
    // rev2: block ANOTHER owner (value of e1 kept, but `blocked` is read).
    w.apply_batch(WorldBatch::new(
        1,
        "other-block",
        vec![upsert("root::blocked", "someone", &[])],
    ))
    .unwrap();
    // rev3: block e1 itself (value really changes).
    w.apply_batch(WorldBatch::new(
        2,
        "block-e1",
        vec![upsert("root::blocked", "e1", &[])],
    ))
    .unwrap();
    let (r1, r2, r3) = (
        request(&w, 1, "e1"),
        request(&w, 2, "e1"),
        request(&w, 3, "e1"),
    );
    let rec = record(&dir.0, &r1);
    let kept = impact(&dir.0, &r1, r2.pin, &rec);
    assert!(
        matches!(kept.value_impact, ValueImpact::MayChange { .. }),
        "{:?}",
        kept.value_impact
    );
    let changed = impact(&dir.0, &r1, r3.pin, &rec);
    assert!(matches!(changed.value_impact, ValueImpact::Changed { at, .. } if at == r3.pin));
}

#[test]
fn stable_is_sound_against_independent_recomputation_over_random_edits() {
    // Deterministic pseudo-random walk over all four relations. Whenever the
    // classification says Stable, an independent recomputation at the
    // destination must give the same outcome; a changed outcome must never be
    // Stable. Both entities are checked over every forward pair.
    let (dir, mut w) = world("brute");
    let mut state = 0x9e3779b97f4a7c15u64;
    let mut next = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let owners = ["e1", "e2", "e3"];
    let mut revs = 1u64;
    for step in 0..24 {
        let o = owners[next(3) as usize];
        let id = format!("r{}", next(4));
        let op = match next(8) {
            0 => upsert(
                "root::candidates",
                &id,
                &[("owner", o), ("score", &next(3).to_string())],
            ),
            1 => upsert(
                "root::weights",
                &id,
                &[("owner", o), ("amount", &next(5).to_string())],
            ),
            2 => upsert("root::blocked", o, &[]),
            3 => remove("root::blocked", o),
            4 => upsert("root::notes", &id, &[("about", o)]),
            5 => remove("root::candidates", &id),
            6 => remove("root::weights", &id),
            _ => remove("root::notes", &id),
        };
        // A remove of an absent key is a no-op batch error; skip those steps.
        if w.apply_batch(WorldBatch::new(revs, format!("s{step}"), vec![op]))
            .is_ok()
        {
            revs += 1;
        }
    }
    assert!(revs > 8, "the walk must actually move the world");
    let (mut stable, mut moved) = (0, 0);
    for entity in ["e1", "e2", "e3"] {
        let endpoints: Vec<_> = (1..=revs)
            .map(|rev| {
                let req = request(&w, rev, entity);
                let record = record(&dir.0, &req);
                (req, record)
            })
            .collect();
        for (i, (rf, rec)) in endpoints.iter().enumerate() {
            for (rt, dest) in &endpoints[i + 1..] {
                let c = impact(&dir.0, rf, rt.pin, rec);
                assert_eq!(c.before.is_some(), rec.outcome.is_some());
                assert_eq!(c.after.is_some(), dest.outcome.is_some());
                let b = c.before.as_ref().map(|r| r.target_id);
                let a = c.after.as_ref().map(|r| r.target_id);
                match c.value_impact {
                    ValueImpact::Stable => {
                        stable += 1;
                        assert_eq!(b, a, "{entity}: {:?} -> {:?}", rf.pin, rt.pin);
                    }
                    ValueImpact::Changed { .. } => {
                        moved += 1;
                        assert_ne!(b, a);
                    }
                    ValueImpact::MayChange { .. } => {}
                    ValueImpact::Unknown { ref reasons } => {
                        panic!(
                            "{entity}: {:?} -> {:?}: unexpected Unknown {reasons:?}",
                            rf.pin, rt.pin
                        )
                    }
                }
            }
        }
    }
    assert!(stable > 0, "the walk never produced a Stable verdict");
    assert!(moved > 0, "the walk never changed a decision");
}

// ---------------------------------------------------------------------------
// Oracle impact on the relation-level decision footprint (B30)
// ---------------------------------------------------------------------------

/// The production footprint of `from`, the edited rows and the production
/// target values, classified by the oracle; compared with `decision_impact`.
#[allow(clippy::too_many_arguments)]
fn oracle_decision_impact(
    footprint: &BTreeSet<String>,
    from: Pin,
    to: Pin,
    edited: &[(&str, &str)],
    prod: &ClaimImpact,
) -> serde_json::Value {
    use serde_json::json;
    let point = |p: Pin| {
        serde_json::to_value(brix_kb::world::transition_contract::Point::Published(p)).unwrap()
    };
    let locus = json!({"side": "source", "at": point(from)});
    let deps = json!({
        "loci": [locus.clone()], "rows": [], "idents": [], "gaps": [], "complete": true,
        "scans": footprint.iter().map(|r| json!({
            "locus": locus.clone(), "extent": {"kind": "all", "relation": r},
            "mode": "positive"})).collect::<Vec<_>>()});
    let after_rows = json!({"rows": edited.iter().map(|(rel, key)| json!({
        "id": {"relation": rel, "key": key}, "fields": {}})).collect::<Vec<_>>()});
    let target = |c: &Option<brix_kb::world::impact::transport::ClaimRef>| {
        c.as_ref()
            .map(|c| json!({"target_id": serde_json::to_value(c).unwrap()["target_id"].clone()}))
    };
    let after_value = match &prod.after {
        Some(after) => after.target_id,
        None => {
            use brix_canon::{CanonWriter, Domain};
            let mut writer = CanonWriter::new();
            writer.write_tag("brix.world.decision-outcome@1");
            writer.write_bool(false);
            writer.digest(Domain::Value)
        }
    };
    let claims = json!({
        "from": point(from), "to": point(to), "identities": [],
        "identities_attested": true, "before_complete": true, "after_complete": true,
        "claims": [{"key": serde_json::to_value(&prod.key).unwrap(),
            "before": target(&prod.before), "after": target(&prod.after),
            "deps": deps,
            "after_value": after_value.to_hex()}]});
    let (a, code) = oracle_ops_support::oracle(
        "impact",
        &[
            ("before", "brix.oracle.rows@1", json!({"rows": []})),
            ("after", "brix.oracle.rows@1", after_rows),
            ("claims", "brix.oracle.impact@1", claims),
        ],
    );
    assert_eq!(code, 0, "{a}");
    oracle_ops_support::result_of(&a)["claims"][0]["value_impact"].clone()
}

#[test]
fn oracle_impact_agrees_with_the_relation_level_decision_footprint() {
    let (dir, mut w) = world("oracle");
    w.apply_batch(WorldBatch::new(
        1,
        "unrelated",
        vec![upsert("root::notes", "n1", &[("about", "e1")])],
    ))
    .unwrap();
    w.apply_batch(WorldBatch::new(
        2,
        "other-block",
        vec![upsert("root::blocked", "someone", &[])],
    ))
    .unwrap();
    w.apply_batch(WorldBatch::new(
        3,
        "block-e1",
        vec![upsert("root::blocked", "e1", &[])],
    ))
    .unwrap();
    let r: Vec<_> = (1..=4).map(|i| request(&w, i, "e1")).collect();
    let fp = static_footprint(&dir.0, &r[0]).unwrap().expect("closes");
    let rec = record(&dir.0, &r[0]);
    // (destination revision, rows edited on the way, production kind)
    let cases = [
        (1usize, vec![("root::notes", "n1")], "stable"),
        (
            2,
            vec![("root::notes", "n1"), ("root::blocked", "someone")],
            "may_change",
        ),
        (
            3,
            vec![
                ("root::notes", "n1"),
                ("root::blocked", "someone"),
                ("root::blocked", "e1"),
            ],
            "changed",
        ),
    ];
    for (to, edited, kind) in cases {
        let c = impact(&dir.0, &r[0], r[to].pin, &rec);
        let want = serde_json::to_value(&c.value_impact).unwrap();
        assert_eq!(want["kind"], kind, "production, revision {}", to + 1);
        let got = oracle_decision_impact(&fp, r[0].pin, r[to].pin, &edited, &c);
        assert_eq!(got["kind"], want["kind"], "oracle, revision {}", to + 1);
        if kind == "may_change" {
            // The edit hit the whole-relation scan of `blocked`, nothing else.
            let rels: BTreeSet<String> = got["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["row"]["relation"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(rels, BTreeSet::from(["root::blocked".to_string()]));
        }
    }
}

#[test]
fn review5_lost_decision_has_one_membership_across_pinned_reports() {
    use brix_kb::world::impact::decision::{decision_changes, DecisionSubject};
    use brix_kb::world::impact::transport::Membership;
    let (dir, mut w) = world("review5membership");
    w.apply_batch(WorldBatch::new(
        1,
        "block",
        vec![upsert("root::blocked", "e1", &[])],
    ))
    .unwrap();
    let (p, q) = (request(&w, 1, "e1"), request(&w, 2, "e1"));
    let (a, b) = (record(&dir.0, &p), record(&dir.0, &q));
    assert!(a.outcome.is_some() && b.outcome.is_none());
    let subject = DecisionSubject {
        decide: p.decide.clone(),
        entity: p.entity.clone(),
    };
    let Run::Finished(changes) =
        decision_changes(&dir.0, p.pin, q.pin, &[subject], &mut meter()).unwrap()
    else {
        panic!()
    };
    assert_eq!(changes[0].membership, Membership::Disappeared);
    let Run::Finished(c) =
        decision_impact(&dir.0, &p, q.pin, Some(&a), Some(&b), &mut meter()).unwrap()
    else {
        panic!()
    };
    eprintln!(
        "decision_impact: membership={:?}, refs=({:?},{:?}), destination={:?}",
        c.membership,
        c.before.is_some(),
        c.after.is_some(),
        c.destination
    );
    assert_eq!(c.membership, changes[0].membership);
    assert!(c.after.is_none());
    assert!(matches!(c.destination, Destination::Pending { .. }));
}

#[test]
fn review5_no_source_record_does_not_assert_both_members() {
    use brix_kb::world::impact::transport::Membership;
    let (dir, mut w) = world("review5missing");
    w.apply_batch(WorldBatch::new(
        1,
        "block",
        vec![upsert("root::blocked", "e1", &[])],
    ))
    .unwrap();
    let (p, q) = (request(&w, 1, "e1"), request(&w, 2, "e1"));
    let Run::Finished(c) = decision_impact(&dir.0, &p, q.pin, None, None, &mut meter()).unwrap()
    else {
        panic!()
    };
    assert!(
        !(c.membership == Membership::PresentBoth && c.before.is_none()),
        "neither source record nor source ClaimRef"
    );
}

#[test]
fn review5_uncertified_precision_must_not_erase_a_real_hit() {
    use brix_kb::world::decision_deps::verify_decision_deps;
    use brix_kb::world::impact::classify::classify;
    use brix_kb::world::impact::decision::{adapt_precise, world_delta};
    let (dir, mut w) = world("review5narrow");
    w.apply_batch(WorldBatch::new(
        1,
        "block",
        vec![upsert("root::blocked", "e1", &[])],
    ))
    .unwrap();
    let (p, q) = (request(&w, 1, "e1"), request(&w, 2, "e1"));
    let a = record(&dir.0, &p);
    let Run::Finished(v) = verify_decision_deps(&dir.0, &p, &a, &mut meter()).unwrap() else {
        panic!()
    };
    let d = world_delta(&dir.0, p.pin, q.pin).unwrap();
    let c = impact(&dir.0, &p, q.pin, &a);
    assert!(matches!(c.value_impact, ValueImpact::Changed { .. }));
    let footprint = BTreeSet::from(["root::candidates".to_owned(), "root::weights".to_owned()]);
    let narrowed = adapt_precise(&v, Some(&footprint));
    assert_ne!(classify(&narrowed, &d), ValueImpact::Stable);
}
