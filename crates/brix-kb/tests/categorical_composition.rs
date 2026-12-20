//! Lane M: composition of concrete Rule2 sequences and independence proofs.
//!
//! The differential at the bottom uses production `apply_rule2` and the
//! independent oracle crate as references for the two concrete orders.

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::Digest;
use brix_kb::world::categorical::compose::{
    compose_sequence, rows_digest, verify_composition, Composition, FailStage, Guard, NetEffect,
    ReplayError,
};
use brix_kb::world::categorical::independence::ProofError;
use brix_kb::world::categorical::{
    apply_rule2, independent, independent_checked, independent_rows, prove_independence,
    qualify_sequence, verify_independence_proof, verify_sequence_proof, Catalogue, PinnedStore,
    SequenceVerdict,
};
use brix_kb::world::transition_contract::*;
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Schema};

fn s(x: &str) -> String {
    x.to_string()
}

fn fields(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
    kv.iter().map(|(a, b)| (s(a), s(b))).collect()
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
                s("R"),
                Relation {
                    key_field: s("id"),
                    attributes: BTreeMap::from([(s("n"), AttrType::Int)]),
                    arrows: BTreeMap::new(),
                },
            ),
            (
                s("L"),
                Relation {
                    key_field: s("id"),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::from([(s("r"), s("R"))]),
                },
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}

fn row(rel: &str, k: &str, kv: &[(&str, &str)]) -> Row {
    Row {
        id: rid(rel, k),
        fields: fields(kv),
    }
}

fn add_r(k: &str, n: &str) -> Rule2 {
    Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![row("R", k, &[("n", n)])],
    }
}

fn del_r(k: &str, n: &str) -> Rule2 {
    Rule2 {
        left: vec![row("R", k, &[("n", n)])],
        interface: vec![],
        right: vec![],
    }
}

fn count_r(rows: &Rows) -> usize {
    rows.keys().filter(|i| i.relation == "R").count()
}

fn all_r(rows: &Rows) -> BTreeSet<Id> {
    rows.keys().filter(|i| i.relation == "R").cloned().collect()
}

/// Joint integrity cap: at most two `R` rows may exist after any prefix.
fn cap_two() -> Guard {
    Guard::new("cap_two_r", |_, after| {
        if count_r(after) > 2 {
            Err(all_r(after))
        } else {
            Ok(())
        }
    })
}

/// Net budget: a sequence may add at most two `R` rows relative to its start.
/// Each single step adds one, so only the cumulative check can catch it.
fn net_budget_two() -> Guard {
    Guard::new("net_add_budget_two", |before, after| {
        let added: BTreeSet<Id> = after
            .keys()
            .filter(|i| i.relation == "R" && !before.contains_key(*i))
            .cloned()
            .collect();
        if added.len() > 2 {
            Err(added)
        } else {
            Ok(())
        }
    })
}

#[test]
fn sequential_swap_rejects_reuse_of_freed_key() {
    let sc = schema();
    let mut rows = Rows::new();
    rows.insert(rid("R", "k"), fields(&[("n", "1")]));
    let delete_k = del_r("k", "1");
    let insert_k = add_r("k", "9");

    // The original order is a checked sequence.
    let Composition::Composed(unit) =
        compose_sequence(&sc, &rows, &[delete_k.clone(), insert_k.clone()], &[], None).unwrap()
    else {
        panic!("delete then reinsert is a valid sequence")
    };
    assert_eq!(unit.result[&rid("R", "k")], fields(&[("n", "9")]));
    assert_eq!(unit.net.updated, BTreeSet::from([rid("R", "k")]));

    // The new classifier refuses the swap and preserves the original order.
    let proof = prove_independence(
        &sc,
        &rows,
        &delete_k,
        &insert_k,
        OrderMode::Sequential,
        &[],
        None,
    )
    .unwrap();
    match &proof.verdict {
        Indep::Conflict { reason, rows } => {
            assert_eq!(reason, "freed_key_reuse");
            assert!(rows.contains(&rid("R", "k")));
        }
        o => panic!("{o:?}"),
    }
    assert!(!proof.swap_permitted());
    assert_eq!(proof.original, [delete_k.clone(), insert_k.clone()]);
    // original order traced completely, reverse order stopped at its first step
    assert_eq!(proof.order_ab.len(), 2);
    assert!(proof.order_ba.is_empty());
    // the legacy entry points agree
    assert!(matches!(
        independent_rows(&sc, &rows, &delete_k, &insert_k, OrderMode::Sequential),
        Indep::Conflict { reason, .. } if reason == "freed_key_reuse"
    ));
}

#[test]
fn three_pairwise_valid_adds_fail_joint_integrity() {
    let sc = schema();
    let rows = Rows::new();
    let (x, y, z) = (add_r("x", "1"), add_r("y", "2"), add_r("z", "3"));
    for guard in [cap_two, net_budget_two] {
        // every pair is independent under the guard, in both modes
        for (p, q) in [(&x, &y), (&x, &z), (&y, &z)] {
            let g = [guard()];
            let proof =
                prove_independence(&sc, &rows, p, q, OrderMode::Sequential, &g, None).unwrap();
            assert_eq!(proof.verdict, Indep::Confirmed, "{p:?} {q:?}");
        }
        // the whole sequence is not
        let g = [guard()];
        let out =
            compose_sequence(&sc, &rows, &[x.clone(), y.clone(), z.clone()], &g, None).unwrap();
        let Composition::Failed { trace, failure } = out else {
            panic!("three adds must fail the joint guard")
        };
        assert_eq!(failure.step, 2);
        assert_eq!(trace.len(), 2, "two steps passed before the breach");
        assert!(failure.reason.starts_with("guard:"));
        assert_eq!(failure.rows.len(), 3);
    }
    // the cumulative guard is what catches it in the net-budget case
    let g = [net_budget_two()];
    let Composition::Failed { failure, .. } =
        compose_sequence(&sc, &rows, &[x.clone(), y.clone(), z.clone()], &g, None).unwrap()
    else {
        panic!()
    };
    assert_eq!(failure.stage, FailStage::Net);
    // without guards the sequence composes and reports its net effect
    let Composition::Composed(u) = compose_sequence(&sc, &rows, &[x, y, z], &[], None).unwrap()
    else {
        panic!()
    };
    assert_eq!(u.net.added.len(), 3);
    assert_eq!(u.trace.len(), 3);
    assert_eq!(u.trace[0].before, u.base);
    assert_eq!(u.trace[0].after, u.trace[1].before);
    assert_eq!(u.trace[2].after, rows_digest(&u.result));
    assert_eq!(u.net, NetEffect::between(&rows, &u.result));
}

#[test]
fn parallel_confirmation_required() {
    let sc = schema();
    let rows = Rows::new();
    let (a, b) = (add_r("a", "1"), add_r("b", "2"));
    // Disjoint footprints are only a filter: both orders must still be
    // executed and pass. Here the footprints are disjoint, yet `b` may only
    // exist once `a` does, so the swapped order breaks the guard.
    let g = [Guard::new("b_needs_a", |_, after| {
        if after.contains_key(&rid("R", "b")) && !after.contains_key(&rid("R", "a")) {
            Err(BTreeSet::from([rid("R", "b")]))
        } else {
            Ok(())
        }
    })];
    let p = prove_independence(&sc, &rows, &a, &b, OrderMode::Parallel, &g, None).unwrap();
    assert!(
        matches!(&p.verdict, Indep::Conflict { reason, .. } if reason == "ba_guard_failed:b_needs_a"),
        "{:?}",
        p.verdict
    );
    assert!(!p.swap_permitted());
    assert_eq!(p.original, [a.clone(), b.clone()]);
    // Disjoint footprints with different rows per order: an update of one key
    // and ... a joint cap breach in only the cumulative result.
    let cap = [cap_two()];
    let mut three = Rows::new();
    three.insert(rid("R", "p"), fields(&[("n", "1")]));
    three.insert(rid("R", "q"), fields(&[("n", "1")]));
    let p = prove_independence(&sc, &three, &a, &b, OrderMode::Parallel, &cap, None).unwrap();
    assert!(matches!(p.verdict, Indep::Conflict { .. }));
    assert!(!p.swap_permitted());
    // With both orders passing, Parallel confirms.
    let p = prove_independence(&sc, &rows, &a, &b, OrderMode::Parallel, &[], None).unwrap();
    assert_eq!(p.verdict, Indep::Confirmed);
    assert_eq!(p.order_ab.len(), 2);
    assert_eq!(p.order_ba.len(), 2);
    // Overlapping footprints conflict even when both orders would run.
    let a2 = add_r("a", "5");
    let p = prove_independence(&sc, &rows, &a, &a2, OrderMode::Parallel, &[], None).unwrap();
    assert!(matches!(p.verdict, Indep::Conflict { .. }));
}

#[test]
fn foreach_pairwise_confirmed_still_requires_whole_sequence() {
    let sc = schema();
    let rows = Rows::new();
    let rules = [add_r("x", "1"), add_r("y", "2"), add_r("z", "3")];
    let g = [cap_two()];
    // every pair is Confirmed...
    for (i, j) in [(0, 1), (0, 2), (1, 2)] {
        let p = prove_independence(
            &sc,
            &rows,
            &rules[i],
            &rules[j],
            OrderMode::Sequential,
            &g,
            None,
        )
        .unwrap();
        assert_eq!(p.verdict, Indep::Confirmed);
    }
    // ...but the whole sequence does not qualify, so the canonical order stays.
    let proof = qualify_sequence(&sc, &rows, &rules, &[2, 1, 0], &g, None).unwrap();
    assert!(matches!(
        &proof.verdict,
        SequenceVerdict::CanonicalOnly { reason, .. } if reason == "canonical_failed"
    ));
    assert!(!proof.reorder_permitted());
    assert_eq!(proof.canonical, rules.to_vec());
    verify_sequence_proof(&sc, &rows, &proof, &g, None).unwrap();
    // Without the joint obligation the permutation qualifies.
    let ok = qualify_sequence(&sc, &rows, &rules, &[2, 0, 1], &[], None).unwrap();
    assert!(ok.reorder_permitted());
    assert_eq!(ok.candidate_trace.len(), 3);
    verify_sequence_proof(&sc, &rows, &ok, &[], None).unwrap();
    // a forged qualification does not replay under the guard
    assert_eq!(
        verify_sequence_proof(&sc, &rows, &ok, &g, None),
        Err(ProofError::Mismatch)
    );
    // a permutation that is invalid or order-dependent stays canonical
    let bad = qualify_sequence(&sc, &rows, &rules, &[0, 0, 1], &[], None).unwrap();
    assert!(!bad.reorder_permitted());
    let mut base = Rows::new();
    base.insert(rid("R", "x"), fields(&[("n", "1")]));
    let dep = [
        Rule2 {
            left: vec![row("R", "x", &[("n", "1")])],
            interface: vec![row("R", "x", &[])],
            right: vec![row("R", "x", &[("n", "2")])],
        },
        Rule2 {
            left: vec![row("R", "x", &[("n", "2")])],
            interface: vec![row("R", "x", &[])],
            right: vec![row("R", "x", &[("n", "3")])],
        },
    ];
    let p = qualify_sequence(&sc, &base, &dep, &[1, 0], &[], None).unwrap();
    assert!(!p.reorder_permitted());
    assert!(p.candidate_trace.is_empty());
}

#[test]
fn both_concrete_orders_and_their_guards_are_verified() {
    let sc = schema();
    let rows = Rows::new();
    let (a, b) = (add_r("a", "1"), add_r("b", "2"));
    // A guard that holds for a;b but fails for b;a: `b` may only exist once `a` does.
    let guard = || {
        Guard::new("b_needs_a", |_, after| {
            if after.contains_key(&rid("R", "b")) && !after.contains_key(&rid("R", "a")) {
                Err(BTreeSet::from([rid("R", "b")]))
            } else {
                Ok(())
            }
        })
    };
    // without guards the pair commutes
    assert_eq!(
        independent_rows(&sc, &rows, &a, &b, OrderMode::Sequential),
        Indep::Confirmed
    );
    let g = [guard()];
    let p = prove_independence(&sc, &rows, &a, &b, OrderMode::Sequential, &g, None).unwrap();
    assert!(
        matches!(&p.verdict, Indep::Conflict { reason, .. } if reason == "ba_guard_failed:b_needs_a")
    );
    assert!(!p.swap_permitted());
    assert_eq!(p.original, [a.clone(), b.clone()]);
    assert_eq!(p.order_ab.len(), 2, "the original order passes");
    assert!(p.order_ba.is_empty());
    // and the original order itself still composes under the guard
    assert!(matches!(
        compose_sequence(&sc, &rows, &[a, b], &g, None).unwrap(),
        Composition::Composed(_)
    ));
}

#[test]
fn proof_replays_from_retained_data_and_rejects_forgery() {
    let sc = schema();
    let rows = Rows::new();
    let (a, b) = (add_r("a", "1"), add_r("b", "2"));
    let g = [cap_two()];
    let proof = prove_independence(&sc, &rows, &a, &b, OrderMode::Sequential, &g, None).unwrap();
    assert_eq!(proof.verdict, Indep::Confirmed);
    verify_independence_proof(&sc, &rows, &proof, &g, None).unwrap();

    // flipping the verdict is detected by re-derivation
    let mut forged = proof.clone();
    forged.verdict = Indep::Conflict {
        reason: s("order_dependent"),
        rows: BTreeSet::new(),
    };
    assert_eq!(
        verify_independence_proof(&sc, &rows, &forged, &g, None),
        Err(ProofError::Mismatch)
    );
    // a forged Confirmed on a conflicting pair is detected
    let mut base2 = Rows::new();
    base2.insert(rid("R", "a"), fields(&[("n", "1")]));
    let conflicting = prove_independence(
        &sc,
        &base2,
        &del_r("a", "1"),
        &add_r("a", "7"),
        OrderMode::Sequential,
        &[],
        None,
    )
    .unwrap();
    let mut lie = conflicting.clone();
    lie.verdict = Indep::Confirmed;
    assert_eq!(
        verify_independence_proof(&sc, &base2, &lie, &[], None),
        Err(ProofError::Mismatch)
    );
    // a tampered trace is detected
    let mut t = proof.clone();
    t.order_ba[0].after = Digest::from_bytes([9; 32]);
    assert_eq!(
        verify_independence_proof(&sc, &rows, &t, &g, None),
        Err(ProofError::Mismatch)
    );
    // wrong base rows
    assert_eq!(
        verify_independence_proof(&sc, &base2, &proof, &g, None),
        Err(ProofError::BaseMismatch)
    );
    // a verifier with stricter guards re-derives a different result
    let strict = [Guard::new("no_rows", |_, after| {
        if after.is_empty() {
            Ok(())
        } else {
            Err(all_r(after))
        }
    })];
    assert_eq!(
        verify_independence_proof(&sc, &rows, &proof, &strict, None),
        Err(ProofError::Mismatch)
    );
    // composition replay
    let steps = [a, b];
    let comp = compose_sequence(&sc, &rows, &steps, &g, None).unwrap();
    verify_composition(&sc, &rows, &comp, &steps, &g, None).unwrap();
    let Composition::Composed(mut u) = comp else {
        panic!()
    };
    u.net.added.clear();
    assert_eq!(
        verify_composition(&sc, &rows, &Composition::Composed(u), &steps, &g, None),
        Err(ReplayError::Mismatch)
    );
}

#[test]
fn store_entry_points_charge_the_meter_and_replay() {
    let sc = schema();
    let cat = Catalogue::new(sc.clone()).unwrap();
    let mut rows = Rows::new();
    rows.insert(rid("R", "k"), fields(&[("n", "1")]));
    let d = |b| Digest::from_bytes([b; 32]);
    let pin = Pin {
        manifest_digest: d(1),
        revision_seq: 3,
        revision_digest: d(2),
    };
    let store = PinnedStore::in_memory(cat, vec![(pin, rows.clone())]);
    let limits = MeterLimits {
        work: 1 << 30,
        bytes: 1 << 30,
        firings: 1 << 30,
        unions: 1 << 30,
        rows: 1 << 30,
        nulls: 1 << 30,
        depth: 64,
        matches: 1 << 30,
        attempts: 1 << 30,
    };
    let (a, b) = (del_r("k", "1"), add_r("k", "9"));
    let run = independent_checked(
        &store,
        pin,
        &a,
        &b,
        OrderMode::Sequential,
        &[],
        &mut Meter::new(limits),
    )
    .unwrap();
    let Run::Finished(proof) = run else { panic!() };
    assert!(!proof.swap_permitted());
    verify_independence_proof(&sc, &rows, &proof, &[], None).unwrap();
    let mut tight = limits;
    tight.work = 1;
    assert!(matches!(
        independent_checked(
            &store,
            pin,
            &a,
            &b,
            OrderMode::Sequential,
            &[],
            &mut Meter::new(tight)
        )
        .unwrap(),
        Run::Unfinished(_)
    ));
    assert!(matches!(
        independent(
            &store,
            pin,
            &a,
            &b,
            OrderMode::Sequential,
            &mut Meter::new(limits)
        )
        .unwrap(),
        Run::Finished(Indep::Conflict { .. })
    ));
}

// ---------------------------------------------------------------------------
// Brute-force differential over a tiny catalogue
// ---------------------------------------------------------------------------

struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

fn gen_base(g: &mut Lcg) -> Rows {
    let mut rows = Rows::new();
    for k in ["r0", "r1", "r2"] {
        if g.next(2) == 0 {
            rows.insert(rid("R", k), fields(&[("n", &(1 + g.next(2)).to_string())]));
        }
    }
    for k in ["l0", "l1"] {
        let targets: Vec<_> = rows.keys().filter(|i| i.relation == "R").cloned().collect();
        if !targets.is_empty() && g.next(2) == 0 {
            let t = &targets[g.next(targets.len() as u64) as usize];
            rows.insert(rid("L", k), fields(&[("r", &t.key)]));
        }
    }
    rows
}

fn gen_rule(g: &mut Lcg, base: &Rows) -> Rule2 {
    let mut left = BTreeMap::new();
    let mut iface = BTreeMap::new();
    let mut right = BTreeMap::new();
    for _ in 0..1 + g.next(2) {
        let k = ["r0", "r1", "r2"][g.next(3) as usize];
        let id = rid("R", k);
        let n_now = base
            .get(&id)
            .map(|f| f["n"].clone())
            .unwrap_or_else(|| s("1"));
        let n_new = (1 + g.next(2)).to_string();
        match g.next(4) {
            0 => {
                right.insert(id, fields(&[("n", &n_new)]));
            }
            1 => {
                left.insert(id, fields(&[("n", &n_now)]));
            }
            2 => {
                left.insert(id.clone(), fields(&[("n", &n_now)]));
                iface.insert(id.clone(), BTreeMap::new());
                right.insert(id, fields(&[("n", &n_new)]));
            }
            _ => {
                let l = ["l0", "l1"][g.next(2) as usize];
                let lid = rid("L", l);
                if g.next(2) == 0 {
                    right.insert(lid, fields(&[("r", k)]));
                } else if let Some(f) = base.get(&lid) {
                    left.insert(lid, f.clone());
                }
            }
        }
    }
    let rows = |m: BTreeMap<RowId, BTreeMap<String, String>>| {
        m.into_iter()
            .map(|(id, fields)| Row { id, fields })
            .collect::<Vec<_>>()
    };
    Rule2 {
        left: rows(left),
        interface: rows(iface),
        right: rows(right),
    }
}

fn oracle_rule(r: &Rule2) -> brix_csets_oracle::model::Rule2 {
    let conv = |rows: &[Row]| -> Vec<brix_csets_oracle::model::Row> {
        rows.iter()
            .map(|x| brix_csets_oracle::model::Row {
                relation: x.id.relation.clone(),
                key: x.id.key.clone(),
                fields: x.fields.clone(),
            })
            .collect()
    };
    brix_csets_oracle::model::Rule2 {
        left: conv(&r.left),
        interface: conv(&r.interface),
        right: conv(&r.right),
    }
}

#[test]
fn differential_confirmed_means_identical_rows_and_guarded_orders() {
    let sc = schema();
    let osc =
        brix_csets_oracle::dpo::OSchema::from_json(&serde_json::to_vec(&sc).unwrap()).unwrap();
    let guards = || [cap_two()];
    let mut g = Lcg(0x5eed);
    let (mut confirmed, mut conflicts, mut guard_blocked) = (0, 0, 0);
    for _ in 0..3000 {
        let base = gen_base(&mut g);
        let a = gen_rule(&mut g, &base);
        let b = gen_rule(&mut g, &base);
        let step = |rows: &Rows, r: &Rule2| {
            let prod = apply_rule2(&sc, rows, r);
            // oracle reference for every single application
            let orows: brix_csets_oracle::dpo::GRows = rows
                .iter()
                .map(|(i, f)| ((i.relation.clone(), i.key.clone()), f.clone()))
                .collect();
            let o = brix_csets_oracle::dpo::apply(&osc, &orows, &oracle_rule(r));
            match (&prod, &o) {
                (Ok(p), Ok(o)) => {
                    let p: brix_csets_oracle::dpo::GRows = p
                        .iter()
                        .map(|(i, f)| ((i.relation.clone(), i.key.clone()), f.clone()))
                        .collect();
                    assert_eq!(&p, o, "oracle and production disagree on rows");
                }
                (Err(_), Err(_)) => {}
                (p, o) => panic!("oracle/production disagree: {p:?} vs {o:?}"),
            }
            prod.ok()
        };
        let seq = |first: &Rule2, second: &Rule2| {
            let mid = step(&base, first)?;
            let end = step(&mid, second)?;
            Some((mid, end))
        };
        let ab = seq(&a, &b);
        let ba = seq(&b, &a);
        let g1 = guards();
        let proof =
            prove_independence(&sc, &base, &a, &b, OrderMode::Sequential, &g1, None).unwrap();
        // replayable by a fresh verifier
        verify_independence_proof(&sc, &base, &proof, &guards(), None).unwrap();
        let guard_ok = |rows: &Rows| count_r(rows) <= 2;
        match &proof.verdict {
            Indep::Confirmed => {
                confirmed += 1;
                let (amid, aend) = ab.expect("Confirmed requires a;b to apply");
                let (bmid, bend) = ba.expect("Confirmed requires b;a to apply");
                assert_eq!(aend, bend, "byte-identical rows in both orders");
                for r in [&amid, &aend, &bmid, &bend] {
                    assert!(guard_ok(r), "every prefix passes the guards");
                }
                assert_eq!(proof.order_ab.len(), 2);
                assert_eq!(proof.order_ba.len(), 2);
                assert_eq!(proof.order_ab[1].after, proof.order_ba[1].after);
                assert!(proof.swap_permitted());
                // Parallel is the same two-order execution plus a footprint filter.
                let par =
                    prove_independence(&sc, &base, &a, &b, OrderMode::Parallel, &g1, None).unwrap();
                if par.verdict == Indep::Confirmed {
                    assert_eq!(aend, bend);
                }
            }
            Indep::Conflict { .. } => {
                conflicts += 1;
                assert!(!proof.swap_permitted());
                assert_eq!(proof.original, [a.clone(), b.clone()]);
                // soundness of refusal without guards: conflict iff some order
                // fails or they differ, or the guard rejects a prefix
                let commute = matches!((&ab, &ba), (Some((_, e1)), Some((_, e2))) if e1 == e2);
                let guards_ok = [&ab, &ba].iter().all(|o| match o {
                    Some((m, e)) => guard_ok(m) && guard_ok(e),
                    None => true,
                });
                if commute && guards_ok {
                    panic!("refused a commuting, guard-clean pair: {a:?} {b:?} {base:?}");
                }
                if commute && !guards_ok {
                    guard_blocked += 1;
                }
            }
        }
    }
    assert!(confirmed > 50 && conflicts > 50, "{confirmed} {conflicts}");
    assert!(guard_blocked > 0, "the guard case was never exercised");
}

#[test]
fn review6_composition_and_replay_cannot_finish_at_zero_work() {
    let schema = schema();
    let rows = Rows::new();
    let rules = [add_r("a", "1"), add_r("b", "2")];
    let proof = compose_sequence(&schema, &rows, &rules, &[], None).unwrap();
    assert!(matches!(&proof, Composition::Composed(unit) if unit.result.len() == 2));
    verify_composition(&schema, &rows, &proof, &rules, &[], None).unwrap();
    let limits = MeterLimits {
        work: 0,
        bytes: 1 << 20,
        firings: 100,
        unions: 100,
        rows: 100,
        nulls: 100,
        depth: 100,
        matches: 100,
        attempts: 100,
    };
    let apply = compose_sequence(&schema, &rows, &rules, &[], Some(&mut Meter::new(limits)));
    let replay = verify_composition(
        &schema,
        &rows,
        &proof,
        &rules,
        &[],
        Some(&mut Meter::new(limits)),
    );
    assert!(
        matches!(apply, Err(Limit::Work)) && replay == Err(ReplayError::Limit(Limit::Work)),
        "completed at zero work: compose={}, replay={replay:?}",
        matches!(apply, Ok(Composition::Composed(_))),
    );
}

#[test]
fn review7_composition_and_replay_charge_bytes_before_materializing_rows() {
    let schema = schema();
    let rows = Rows::new();
    let steps = [add_r("a", "1"), add_r("b", "2")];
    let mut ample = Meter::new(MeterLimits {
        work: 100_000,
        bytes: 10_000,
        firings: 100,
        unions: 100,
        rows: 100,
        nulls: 100,
        depth: 100,
        matches: 100,
        attempts: 100,
    });
    let checked = compose_sequence(&schema, &rows, &steps, &[], Some(&mut ample)).unwrap();
    assert!(matches!(&checked, Composition::Composed(unit) if unit.result.len() == 2));
    assert!(ample.used().bytes > 0);
    for (bytes, complete) in [
        (0, false),
        (ample.used().bytes - 1, false),
        (ample.used().bytes, true),
    ] {
        let limits = MeterLimits {
            bytes,
            ..*ample.limits()
        };
        let compose = compose_sequence(&schema, &rows, &steps, &[], Some(&mut Meter::new(limits)));
        let replay = verify_composition(
            &schema,
            &rows,
            &checked,
            &steps,
            &[],
            Some(&mut Meter::new(limits)),
        );
        if complete {
            assert_eq!(compose.unwrap(), checked);
            replay.unwrap();
        } else {
            assert_eq!(compose, Err(Limit::Bytes));
            assert_eq!(replay, Err(ReplayError::Limit(Limit::Bytes)));
        }
    }
}
