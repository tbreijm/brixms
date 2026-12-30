//! Lane E acceptance: general plot / verify / execute / replan (F3).
mod oracle_ops_support;
use brix_kb::world::categorical::execute::{
    check_goal, drive, execute_next, plot, verify_completion, verify_plan, BoundIntent,
    DriveOutcome, Finish, Plan, Plot,
};
use brix_kb::world::categorical::plot::{heights, Blocker, Goal, MigrationSpec, Rewire};
use brix_kb::world::transition_contract::{
    canonical_json, decode_canonical, doc_ref, Atom, Head, Limit, Meter, MeterLimits, Obligation,
    Pin, RowKey, Run, SourceRow, Stop, Term, Value, WireLimits,
};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{
    current_base, AttrType, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fx(PathBuf);
impl Fx {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "brix-cat-mig-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn root(&self) -> PathBuf {
        let root = self.0.join("world");
        oracle_ops_support::note_root(&root);
        root
    }
}
impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn id(r: &str, k: &str) -> RowId {
    RowId {
        relation: r.into(),
        key: k.into(),
    }
}
fn fields(f: &[(&str, &str)]) -> BTreeMap<String, String> {
    f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}
fn rel(arrows: &[(&str, &str)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: BTreeMap::<String, AttrType>::new(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[])),
            ("song".into(), rel(&[])),
            ("use".into(), rel(&[("motif", "motif"), ("song", "song")])),
            ("grant".into(), {
                let mut r = rel(&[]);
                r.attributes.insert("for_row".into(), AttrType::Str);
                r
            }),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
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
fn permissive() -> ProofPolicyV2 {
    let a = |add, remove| RelationActions {
        add,
        remove,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        schema(),
        BTreeMap::from([
            ("motif".into(), a(Grant::Permit, Grant::Permit)),
            ("song".into(), a(Grant::Permit, Grant::Permit)),
            ("use".into(), a(Grant::Permit, Grant::Permit)),
            ("grant".into(), a(Grant::Permit, Grant::Permit)),
        ]),
        BTreeMap::new(),
        vec![],
    )
}
/// Removing a motif needs a grant row naming it at the unit PARENT.
fn grant_gated() -> ProofPolicyV2 {
    let granted = Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "g".into() },
                arrows: vec![],
                field: "for_row".into(),
            },
            rhs: PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        }),
    };
    let mut p = permissive();
    p.actions.get_mut("motif").unwrap().remove = Grant::RequireProof;
    p.gates.insert(
        "needs-grant".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            ProofGateRole::Authorization,
            granted,
            limits(),
        ),
    );
    p
}

fn meter(work: u64) -> Meter {
    Meter::new(MeterLimits {
        work,
        bytes: 10_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls: 1000,
        depth: 256,
        matches: 100_000,
        attempts: 100_000,
    })
}
fn big() -> Meter {
    meter(10_000_000)
}
fn fin<T>(r: Run<T>) -> T {
    match r {
        Run::Finished(v) => v,
        Run::Unfinished(s) => panic!("unfinished: {s:?}"),
    }
}

fn add_rule(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.iter().cloned().collect(),
    }
}
fn del_rule(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: rows.iter().cloned().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }
}
fn ctx_of(motif: &str, song: &str) -> Rows {
    Rows::from([
        (id("motif", motif), fields(&[])),
        (id("song", song), fields(&[])),
    ])
}
fn add_use(key: &str, motif: &str, song: &str) -> Rule {
    let c = ctx_of(motif, song);
    let mut r = c.clone();
    r.insert(id("use", key), use_row(motif, song));
    Rule {
        left: c.clone(),
        interface: c,
        right: r,
    }
}
fn del_use(key: &str, motif: &str, song: &str) -> Rule {
    let c = ctx_of(motif, song);
    let mut l = c.clone();
    l.insert(id("use", key), use_row(motif, song));
    Rule {
        left: l,
        interface: c.clone(),
        right: c,
    }
}
fn publish(root: &std::path::Path, base: Pin, rules: Vec<Rule>, key: &str) -> Pin {
    let req = v2::preview_unit(root, base, rules, key, Purpose::Direct, budget()).unwrap();
    v2::apply_unit(root, &req, budget()).unwrap().child
}

fn use_row(motif: &str, song: &str) -> BTreeMap<String, String> {
    fields(&[("motif", motif), ("song", song)])
}
fn base_rows(uses: &[(&str, &str, &str)]) -> Vec<(RowId, BTreeMap<String, String>)> {
    let mut v = vec![
        (id("motif", "draft"), fields(&[])),
        (id("motif", "canonical"), fields(&[])),
        (id("song", "one"), fields(&[])),
        (id("song", "two"), fields(&[])),
        (id("use", "unrelated"), use_row("canonical", "one")),
    ];
    for (k, m, s) in uses {
        v.push((id("use", k), use_row(m, s)));
    }
    v
}
struct World {
    fx: Fx,
    goal: Goal,
    genesis_seeded: Pin,
}
fn seeded(policy: &ProofPolicyV2, uses: &[(&str, &str, &str)]) -> World {
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "w", policy).unwrap();
    let p = publish(&root, g, vec![add_rule(&base_rows(uses))], "seed");
    let goal = Goal {
        origin: p,
        dest_origin: p,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            revise: vec![],
            retire: vec![],
            target_tgds: vec![],
            egds: vec![],
            denials: vec![],
            st: vec![],
            rewires: vec![Rewire {
                victim: id("motif", "draft"),
                into: id("motif", "canonical"),
            }],
        },
    };
    World {
        fx,
        goal,
        genesis_seeded: p,
    }
}
fn intent(goal: &Goal) -> BoundIntent {
    BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    }
}
fn ready(w: &World, now: Pin) -> Plan {
    match fin(plot(&w.fx.root(), &w.goal, now, &[], &mut big(), budget()).unwrap()) {
        Plot::Ready(p) => p,
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn drive_completes_and_is_independently_satisfied() {
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    let DriveOutcome::Satisfied(c) = rep.outcome else {
        panic!("{:?}", rep.outcome)
    };
    assert!(!rep.committed.is_empty());
    let head = current_base(&root).unwrap();
    assert_eq!(c.target, head);
    fin(verify_completion(&root, &w.goal, &intent(&w.goal), head, &c, &mut big()).unwrap());
    // Successors exist, victim gone.
    assert!(matches!(
        fin(check_goal(&root, &w.goal, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
}

#[test]
fn identical_rows_different_parent_requires_replan() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let plan = ready(&w, w.genesis_seeded);
    // A rows-neutral foreign revision moves HEAD (unrelated add, then remove).
    let p1 = publish(
        &root,
        w.genesis_seeded,
        vec![add_rule(&[(id("song", "tmp"), fields(&[]))])],
        "t1",
    );
    let p2 = publish(
        &root,
        p1,
        vec![del_rule(&[(id("song", "tmp"), fields(&[]))])],
        "t2",
    );
    let head = current_base(&root).unwrap();
    assert_eq!(head, p2);
    // The old plan is refused at the new parent and at its old one; HEAD unchanged.
    let e = execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        head,
        &plan,
        &mut big(),
        budget(),
    );
    assert!(e.is_err());
    assert_eq!(current_base(&root).unwrap(), head);
    // The replan differs (distinct pin, hence plan id and request key) and executes.
    let again = ready(&w, head);
    assert_ne!(again.id().unwrap(), plan.id().unwrap());
    fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        head,
        &again,
        &mut big(),
        budget(),
    )
    .unwrap());
}

#[test]
fn stale_plan_after_head_moves_is_refused_with_unchanged_head() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let plan = ready(&w, w.genesis_seeded);
    let p1 = publish(
        &root,
        w.genesis_seeded,
        vec![add_rule(&[(id("song", "x"), fields(&[]))])],
        "t1",
    );
    let r = execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        w.genesis_seeded,
        &plan,
        &mut big(),
        budget(),
    );
    assert!(r.is_err(), "stale parent must not publish");
    assert_eq!(current_base(&root).unwrap(), p1);
}

#[test]
fn substituted_valid_plan_cannot_choose_other_operator_key() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    // Goal B: same victim, different replacement (alternate).
    let head = w.genesis_seeded;
    let alt = publish(
        &root,
        head,
        vec![add_rule(&[(id("motif", "alternate"), fields(&[]))])],
        "alt",
    );
    let a = Goal {
        origin: alt,
        dest_origin: alt,
        ..w.goal.clone()
    };
    let b = Goal {
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            revise: vec![],
            retire: vec![],
            target_tgds: vec![],
            egds: vec![],
            denials: vec![],
            st: vec![],
            rewires: vec![Rewire {
                victim: id("motif", "draft"),
                into: id("motif", "alternate"),
            }],
        },
        ..a.clone()
    };
    let plan_b = match fin(plot(&root, &b, alt, &[], &mut big(), budget()).unwrap()) {
        Plot::Ready(p) => p,
        o => panic!("{o:?}"),
    };
    // B's plan is valid for B, but the operator intends A.
    let before = current_base(&root).unwrap();
    let r = execute_next(&root, &a, &intent(&a), alt, &plan_b, &mut big(), budget());
    assert!(r.is_err());
    assert!(verify_plan(&root, &a, &intent(&a), alt, &plan_b, &mut big(), budget()).is_err());
    assert_eq!(current_base(&root).unwrap(), before);
    // A executes to completion.
    let rep = drive(&root, &a, &intent(&a), &mut big(), budget(), 8).unwrap();
    let DriveOutcome::Satisfied(c_a) = rep.outcome else {
        panic!()
    };
    let head = current_base(&root).unwrap();
    // B's own genuine completion (if it could exist) is rejected against A's intent;
    // here B's goal is unsatisfied at head, so its check is not Satisfied, and A's
    // completion is rejected against B's intent.
    assert!(verify_completion(&root, &b, &intent(&b), head, &c_a, &mut big()).is_err());
    assert!(!matches!(
        fin(check_goal(&root, &b, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
}

#[test]
fn zero_step_goal_requires_full_satisfaction_check() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    let DriveOutcome::Satisfied(c) = rep.outcome else {
        panic!()
    };
    let head = current_base(&root).unwrap();
    // Zero-step plot at the satisfied pin still runs the check (charges work).
    let mut m = big();
    let p = fin(plot(&root, &w.goal, head, &[], &mut m, budget()).unwrap());
    assert!(matches!(p, Plot::Satisfied(_)));
    let used_zero = m.used().work;
    let mut m2 = big();
    let _ = fin(check_goal(&root, &w.goal, head, &[], &mut m2).unwrap());
    assert!(used_zero > m2.used().work, "plot must include the check");
    // A foreign deletion of the successor makes the same completion invalid.
    let succ = fin(check_goal(&root, &w.goal, head, &[], &mut big()).unwrap());
    assert!(matches!(succ, Finish::Satisfied(_)));
    let rows = brix_kb::world::categorical::plot::rows_digest(&Rows::new());
    let _ = rows;
    let moved = publish(
        &root,
        head,
        vec![add_use("late", "canonical", "one")],
        "late",
    );
    // Completion for `head` is not accepted at the moved pin.
    assert!(verify_completion(&root, &w.goal, &intent(&w.goal), moved, &c, &mut big()).is_err());
}

#[test]
fn later_use_is_named_blocker_until_enrolled() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let late = publish(
        &root,
        w.genesis_seeded,
        vec![add_use("late", "draft", "two")],
        "late",
    );
    let p = fin(plot(&root, &w.goal, late, &[], &mut big(), budget()).unwrap());
    let Plot::Blocked { residual } = p else {
        panic!("{p:?}")
    };
    assert!(residual
        .iter()
        .any(|b| matches!(b, Blocker::ForeignReference { source, .. } if source.key == "late")));
    // Explicit enrollment extends the goal; a new goal identity.
    let g2 = Goal {
        enrolled: vec![late],
        ..w.goal.clone()
    };
    assert_ne!(doc_ref(&g2).unwrap(), doc_ref(&w.goal).unwrap());
    let rep = drive(&root, &g2, &intent(&g2), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
}

#[test]
fn retired_source_cannot_erase_st_obligation() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    // The source use is deleted by someone else (retired) before any rewire.
    let gone = publish(
        &root,
        w.genesis_seeded,
        vec![del_use("a", "draft", "one")],
        "del",
    );
    // Satisfaction does not hold: the retained directive still demands a successor.
    let f = fin(check_goal(&root, &w.goal, gone, &[], &mut big()).unwrap());
    assert!(matches!(f, Finish::Remaining(_)));
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    let DriveOutcome::Satisfied(_) = rep.outcome else {
        panic!("{:?}", rep.outcome)
    };
    let head = current_base(&root).unwrap();
    let f = fin(check_goal(&root, &w.goal, head, &[], &mut big()).unwrap());
    assert!(matches!(f, Finish::Satisfied(_)));
}

#[test]
fn two_old_uses_for_one_song_keep_distinct_successors() {
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "one")],
    );
    let root = w.fx.root();
    let plan = ready(&w, w.genesis_seeded);
    let adds: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| format!("{:?}", s.body.kind) == "Add")
        .collect();
    let rows: usize = adds
        .iter()
        .map(|s| s.body.rule.right.len() - s.body.rule.interface.len())
        .sum();
    assert_eq!(rows, 2, "one successor per old use");
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
}

#[test]
fn completed_plan_bytes_ignore_sufficient_match_budget() {
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let p1 = plot(
        &root,
        &w.goal,
        w.genesis_seeded,
        &[],
        &mut meter(1_000_000),
        budget(),
    )
    .unwrap();
    let p2 = plot(
        &root,
        &w.goal,
        w.genesis_seeded,
        &[],
        &mut meter(50_000_000),
        budget(),
    )
    .unwrap();
    let (Plot::Ready(a), Plot::Ready(b)) = (fin(p1), fin(p2)) else {
        panic!()
    };
    assert_eq!(a.canonical_bytes().unwrap(), b.canonical_bytes().unwrap());
    assert_eq!(a.id().unwrap(), b.id().unwrap());
    assert!(!a.units.is_empty());
    // Too small: Unfinished with a nonempty frontier.
    match plot(
        &root,
        &w.goal,
        w.genesis_seeded,
        &[],
        &mut meter(3),
        budget(),
    )
    .unwrap()
    {
        Run::Unfinished(s) => assert!(!s.unsearched.is_empty()),
        Run::Finished(_) => panic!("must not finish"),
    }
}

#[test]
fn replans_share_the_original_meter() {
    // Gated policy forces two units: grant first, then the retire.
    let w = seeded(&grant_gated(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let mut m = big();
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut m, budget(), 8);
    // Without a grant the retire is blocked (not Satisfied); the driver reports it.
    let rep = rep.unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Blocked(_)));
    // Now a driver with a tight meter: committed prefix + frontier on exhaustion.
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let mut m = big();
    let ok = drive(&root, &w.goal, &intent(&w.goal), &mut m, budget(), 8).unwrap();
    let total = m.used().work;
    assert!(
        ok.allowance.windows(2).all(|p| p[1] < p[0]),
        "allowance decreases"
    );
    assert!(ok.allowance.len() >= 2);
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let mut small = meter(total - 1);
    let cut = drive(&root, &w.goal, &intent(&w.goal), &mut small, budget(), 8).unwrap();
    let DriveOutcome::Unfinished(stop) = cut.outcome else {
        panic!("{:?}", cut.outcome)
    };
    assert!(!stop.unsearched.is_empty());
    assert_eq!(stop.limit, Limit::Work);
}

#[test]
fn empty_scan_replans_still_charge_meter() {
    let w = seeded(&permissive(), &[]);
    let root = w.fx.root();
    let rep0 = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep0.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    let mut m = big();
    let before = m.used().work;
    let _ = fin(plot(&root, &w.goal, head, &[], &mut m, budget()).unwrap());
    assert!(
        m.used().work > before,
        "a replan with nothing to do still charges"
    );
}

#[test]
fn valid_dpo_continue_off_verified_diff_cannot_publish() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let mut plan = ready(&w, w.genesis_seeded);
    // Pad the plan with an extra, individually valid step and re-hash nothing.
    let extra = plan.steps.last().unwrap().clone();
    plan.steps.push(extra);
    let before = current_base(&root).unwrap();
    assert!(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        before,
        &plan,
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(current_base(&root).unwrap(), before);
    // The genuine plan publishes.
    let genuine = ready(&w, before);
    fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        before,
        &genuine,
        &mut big(),
        budget(),
    )
    .unwrap());
}

#[test]
fn strict_height_descends_every_arrow_in_diamond_with_shortcut() {
    let mut s = schema();
    // d -> {b, c}, b -> a, c -> a, d -> a (shortcut)
    s.relations.insert("a".into(), rel(&[]));
    s.relations.insert("b".into(), rel(&[("a", "a")]));
    s.relations.insert("c".into(), rel(&[("a", "a")]));
    s.relations
        .insert("d".into(), rel(&[("b", "b"), ("c", "c"), ("a", "a")]));
    let h = heights(&s).unwrap();
    assert_eq!((h["a"], h["b"], h["c"], h["d"]), (0, 1, 1, 2));
    for (name, r) in &s.relations {
        for t in r.arrows.values() {
            assert!(h[name] > h[t], "{name} -> {t}");
        }
    }
    // Cycles are rejected before ranking.
    s.relations.insert("a".into(), rel(&[("d", "d")]));
    assert!(heights(&s).is_err());
}

// ---------------------------------------------------------------------------
// Joint permission packing (V-17, AR-4)
// ---------------------------------------------------------------------------

fn gate_motif_removal(formula: Formula) -> ProofPolicyV2 {
    let mut p = permissive();
    p.actions.get_mut("motif").unwrap().remove = Grant::RequireProof;
    p.gates.insert(
        "motif-removal".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            ProofGateRole::Authorization,
            formula,
            limits(),
        ),
    );
    p
}
fn use_motif_id() -> PropTerm {
    PropTerm::Field {
        var: VarRef::Bound { name: "u".into() },
        arrows: vec!["motif".into()],
        field: "id".into(),
    }
}
fn use_song_id() -> PropTerm {
    PropTerm::Field {
        var: VarRef::Bound { name: "u".into() },
        arrows: vec!["song".into()],
        field: "id".into(),
    }
}
fn lit(s: &str) -> PropTerm {
    PropTerm::Lit {
        value: PropScalar::Str { value: s.into() },
    }
}
fn cmp_eq(a: PropTerm, b: PropTerm) -> Formula {
    Formula::Cmp {
        op: PropOp::Eq,
        lhs: a,
        rhs: b,
    }
}
/// The motif may be removed only while some use still names it at the parent.
fn needs_a_use_at_parent() -> Formula {
    Formula::Exists {
        var: "u".into(),
        scope: Scope::All {
            relation: "use".into(),
        },
        body: Box::new(cmp_eq(
            use_motif_id(),
            PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        )),
    }
}
/// The motif may be removed only once a (canonical, two) use exists at the parent.
fn needs_successor_at_parent() -> Formula {
    Formula::Exists {
        var: "u".into(),
        scope: Scope::All {
            relation: "use".into(),
        },
        body: Box::new(Formula::And {
            a: Box::new(cmp_eq(use_motif_id(), lit("canonical"))),
            b: Box::new(cmp_eq(use_song_id(), lit("two"))),
        }),
    }
}

#[test]
fn parent_permissions_can_authorize_joint_consumption() {
    let w = seeded(
        &gate_motif_removal(needs_a_use_at_parent()),
        &[("a", "draft", "one")],
    );
    let root = w.fx.root();
    let plan = ready(&w, w.genesis_seeded);
    // The retirement is authorized by the uses present at the unit PARENT, so
    // consuming them in the same unit is legal: one unit.
    assert_eq!(plan.units.len(), 1);
    let r = fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        w.genesis_seeded,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    let head = current_base(&root).unwrap();
    assert_eq!(r.child, head);
    // Replay of the committed unit.
    brix_kb::world::transition_preview::proof_publication::verify(&root, &r, budget()).unwrap();
    assert!(matches!(
        fin(check_goal(&root, &w.goal, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    // The split (uses first, motif later) is refused: the permission is gone.
    let w2 = seeded(
        &gate_motif_removal(needs_a_use_at_parent()),
        &[("a", "draft", "one")],
    );
    let r2 = w2.fx.root();
    let p = publish(
        &r2,
        w2.genesis_seeded,
        vec![del_use("a", "draft", "one")],
        "split",
    );
    let denied = v2::preview_unit(
        &r2,
        p,
        vec![Rule {
            left: Rows::from([(id("motif", "draft"), fields(&[]))]),
            interface: Rows::new(),
            right: Rows::new(),
        }],
        "m",
        Purpose::Direct,
        budget(),
    );
    assert!(denied.is_err());
}

#[test]
fn two_writes_jointly_consume_permission() {
    let w = seeded(
        &gate_motif_removal(needs_a_use_at_parent()),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let plan = ready(&w, w.genesis_seeded);
    assert_eq!(
        plan.units.len(),
        1,
        "both source removals and the retirement share one parent"
    );
    let r = fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        w.genesis_seeded,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    brix_kb::world::transition_preview::proof_publication::verify(&root, &r, budget()).unwrap();
    let head = current_base(&root).unwrap();
    assert!(matches!(
        fin(check_goal(&root, &w.goal, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
}

#[test]
fn enabling_cut_preserves_future_permission() {
    let w = seeded(
        &gate_motif_removal(needs_successor_at_parent()),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let plan = ready(&w, w.genesis_seeded);
    // One unit cannot authorize: the (canonical, two) successor is not at the
    // parent. A strict cut publishes the successors first.
    assert_eq!(plan.units.len(), 2);
    let last = plan.units.last().unwrap();
    let removes_motif = last.steps.iter().any(|sid| {
        let st = plan.steps.iter().find(|s| s.id == sid.0).unwrap();
        st.body.rule.left.contains_key(&id("motif", "draft"))
            && !st.body.rule.interface.contains_key(&id("motif", "draft"))
    });
    assert!(removes_motif, "retirement is in the later unit");
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    assert_eq!(rep.committed.len(), 2);
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    for r in &rep.committed {
        brix_kb::world::transition_preview::proof_publication::verify(&root, r, budget()).unwrap();
    }
}

// ---------------------------------------------------------------------------
// Ordering, closure and canonical bytes (V-4, AR-5)
// ---------------------------------------------------------------------------
use brix_kb::world::categorical::plot::{
    diff_steps, schedule, EdgeKind, GroundTarget, Schedule, SimError, Simulator, StepKind,
    StepOwner, Trial,
};
use brix_kb::world::transition_contract::doc_digest;
use std::collections::BTreeSet;

struct AcceptAll;
impl Simulator for AcceptAll {
    type Node = ();
    fn root(&mut self) {}
    fn trial(
        &mut self,
        _: &(),
        _: &[brix_kb::world::transition_preview::proof_publication::v2::StepDto],
        _: bool,
    ) -> Result<Trial<()>, SimError> {
        Ok(Trial::Accept(Some(())))
    }
}

fn pc_schema() -> Schema {
    let mut attrs = rel(&[]);
    attrs.attributes.insert("label".into(), AttrType::Str);
    Schema {
        relations: BTreeMap::from([
            ("parent".into(), attrs),
            ("child".into(), rel(&[("parent", "parent")])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}

#[test]
fn closure_attribute_update_precedes_reference_add() {
    let s = pc_schema();
    let now: Rows = Rows::from([(id("parent", "p"), fields(&[("label", "old")]))]);
    let mut t = now.clone();
    t.insert(id("parent", "p"), fields(&[("label", "new")]));
    t.insert(id("child", "c"), fields(&[("parent", "p")]));
    let g = diff_steps(
        &s,
        &now,
        &GroundTarget {
            rows: t,
            producers: BTreeMap::new(),
        },
        &mut big(),
    )
    .unwrap()
    .unwrap();
    let upd = g
        .steps
        .iter()
        .find(|s| s.body.kind == StepKind::Update)
        .unwrap();
    let add = g
        .steps
        .iter()
        .find(|s| s.body.kind == StepKind::Add)
        .unwrap();
    assert!(g
        .edges
        .iter()
        .any(|e| e.from == upd.id && e.to == add.id && e.kind == EdgeKind::Arrow));
    // The add's context carries the NEW parent version.
    assert_eq!(
        add.body.rule.interface[&id("parent", "p")],
        fields(&[("label", "new")])
    );
    // Search places the update strictly before the add, in the same or an earlier unit.
    let Schedule::Found(units) = schedule(&g, &mut AcceptAll, &mut big()) else {
        panic!()
    };
    assert_eq!(units.len(), 1);
    let pos = |sid| units[0].iter().position(|i| g.steps[*i].id == sid).unwrap();
    assert!(pos(upd.id) < pos(add.id));
}

#[test]
fn two_firings_one_quotient_row_has_one_step_owner() {
    let s = pc_schema();
    let now = Rows::new();
    let rows = Rows::from([(id("parent", "q"), fields(&[("label", "x")]))]);
    let mut bytes = Vec::new();
    for order in [[0u64, 1], [1, 0]] {
        let producers = BTreeMap::from([(
            id("parent", "q"),
            order.iter().copied().collect::<BTreeSet<_>>(),
        )]);
        let g = diff_steps(
            &s,
            &now,
            &GroundTarget {
                rows: rows.clone(),
                producers,
            },
            &mut big(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(g.steps.len(), 1);
        assert_eq!(g.steps[0].body.owner, StepOwner::Event(0));
        assert_eq!(g.steps[0].body.origins, BTreeSet::from([0, 1]));
        bytes.push(serde_json::to_vec(&g.steps[0]).unwrap());
    }
    assert_eq!(bytes[0], bytes[1]);
}

#[test]
fn rewire_add_is_emitted_once_and_all_rule_sides_are_canonical() {
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "one")],
    );
    let plan = ready(&w, w.genesis_seeded);
    let mut added = BTreeSet::new();
    for st in &plan.steps {
        // Step identity is the digest of exactly Doc<StepBody>.
        assert_eq!(st.id, doc_digest(&st.body).unwrap());
        for (rid, _) in st
            .body
            .rule
            .right
            .iter()
            .filter(|(r, _)| !st.body.rule.interface.contains_key(*r))
        {
            assert!(added.insert(rid.clone()), "{rid:?} emitted twice");
        }
    }
    assert_eq!(added.len(), 2);
    let order: Vec<_> = plan
        .steps
        .iter()
        .map(|s| (s.body.kind.rank(), s.id))
        .collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted);
    let mut edges = plan.edges.clone();
    edges.sort();
    edges.dedup();
    assert_eq!(edges, plan.edges);
}

#[test]
fn cross_world_frame_survives_foreign_delete() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let p = w.genesis_seeded;
    // A foreign actor deletes a frame row after origin.
    let q = publish(
        &root,
        p,
        vec![del_use("unrelated", "canonical", "one")],
        "foreign",
    );
    // G: destination frame derived at origin: the deletion is a named ForeignEdit.
    let blocked = fin(plot(&root, &w.goal, q, &[], &mut big(), budget()).unwrap());
    let Plot::Blocked { residual } = blocked else {
        panic!("{blocked:?}")
    };
    assert!(residual
        .iter()
        .any(|b| matches!(b, Blocker::ForeignEdit { row } if row.key == "unrelated")));
    // H: in place the destination frame may not start later than the origin
    // (F3 contract line 465, Astra r2 B06): such a goal is not admitted, so the
    // foreign deletion cannot be absorbed into a smaller frame.
    let h = Goal {
        dest_origin: q,
        ..w.goal.clone()
    };
    assert_ne!(doc_ref(&h).unwrap(), doc_ref(&w.goal).unwrap());
    assert!(h.validate().is_err());
    assert!(drive(&root, &h, &intent(&h), &mut big(), budget(), 8).is_err());
    let head = current_base(&root).unwrap();
    assert!(matches!(
        fin(plot(&root, &w.goal, head, &[], &mut big(), budget()).unwrap()),
        Plot::Blocked { .. }
    ));
}

// ---------------------------------------------------------------------------
// Slice 2: Finish at commit (V-10)
// ---------------------------------------------------------------------------
use brix_kb::world::categorical::execute::finish_spec;

#[test]
fn final_unit_goal_check_runs_before_head_advances() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let p = w.genesis_seeded;
    let spec = fin(finish_spec(&root, &w.goal, p, &mut big()).unwrap());
    let head = fs::read(root.join("HEAD")).unwrap();
    // A unit that is perfectly legal under policy but does not complete the goal.
    let bad = v2::preview_unit(
        &root,
        p,
        vec![add_rule(&[(id("song", "other"), fields(&[]))])],
        "bad",
        Purpose::Finish {
            spec: spec.clone(),
            goal: Default::default(),
        },
        budget(),
    );
    assert!(bad.is_err(), "unsatisfied goal must refuse before commit");
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    // The planned unit sequence passes the same recomputed check at its end.
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    for r in &rep.committed {
        brix_kb::world::transition_preview::proof_publication::verify(&root, r, budget()).unwrap();
    }
}

fn find_record(dir: &std::path::Path, name: &str) -> Option<PathBuf> {
    for e in fs::read_dir(dir).ok()? {
        let p = e.ok()?.path();
        if p.is_dir() {
            if let Some(f) = find_record(&p, name) {
                return Some(f);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

#[test]
fn only_the_claimed_final_unit_carries_a_finish_record() {
    let w = seeded(
        &gate_motif_removal(needs_successor_at_parent()),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let rep = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    assert_eq!(rep.committed.len(), 2);
    let rec = |seq: u64| {
        let path = find_record(&root, &format!("{seq}.transition")).expect("record file");
        v2::RecordV2::from_json(&fs::read(path).unwrap()).unwrap()
    };
    assert!(rec(rep.committed[0].child.revision_seq).finish.is_none());
    assert!(rec(rep.committed[1].child.revision_seq).finish.is_some());
}

// ---------------------------------------------------------------------------
// Slice 2: net-only units, forced replans, budget prefix, Rule2 update
// ---------------------------------------------------------------------------

fn bound_id(var: &str, arrow: &str) -> PropTerm {
    PropTerm::Field {
        var: VarRef::Bound { name: var.into() },
        arrows: vec![arrow.into()],
        field: "id".into(),
    }
}
fn exists_use(var: &str, motif: &str, song: &str) -> Formula {
    Formula::Exists {
        var: var.into(),
        scope: Scope::All {
            relation: "use".into(),
        },
        body: Box::new(Formula::And {
            a: Box::new(cmp_eq(bound_id(var, "motif"), lit(motif))),
            b: Box::new(cmp_eq(bound_id(var, "song"), lit(song))),
        }),
    }
}
fn no_use(var: &str, motif: &str, song: &str) -> Formula {
    Formula::ForAll {
        var: var.into(),
        scope: Scope::All {
            relation: "use".into(),
        },
        body: Box::new(Formula::Or {
            a: Box::new(Formula::Cmp {
                op: PropOp::Ne,
                lhs: bound_id(var, "motif"),
                rhs: lit(motif),
            }),
            b: Box::new(Formula::Cmp {
                op: PropOp::Ne,
                lhs: bound_id(var, "song"),
                rhs: lit(song),
            }),
        }),
    }
}
fn and(a: Formula, b: Formula) -> Formula {
    Formula::And {
        a: Box::new(a),
        b: Box::new(b),
    }
}
fn or(a: Formula, b: Formula) -> Formula {
    Formula::Or {
        a: Box::new(a),
        b: Box::new(b),
    }
}
/// Net-only invariant: exactly one of use(draft,two) / use(canonical,two) exists.
fn xor_policy() -> ProofPolicyV2 {
    let mut p = permissive();
    let inv = or(
        and(
            exists_use("a1", "draft", "two"),
            no_use("a2", "canonical", "two"),
        ),
        and(
            no_use("a3", "draft", "two"),
            exists_use("a4", "canonical", "two"),
        ),
    );
    p.gates.insert(
        "xor".into(),
        GateV2::kernel(GateOn::EveryUnit, ProofGateRole::Integrity, inv, limits()),
    );
    p
}

#[test]
fn every_unit_equality_accepts_pair_with_no_valid_singleton() {
    let w = seeded(&xor_policy(), &[("b", "draft", "two")]);
    let root = w.fx.root();
    let p = w.genesis_seeded;
    let plan = ready(&w, p);
    // No proper subset is a valid unit: the search must pick the full unit.
    assert_eq!(plan.units.len(), 1);
    assert_eq!(plan.units[0].steps.len(), plan.steps.len());
    assert!(plan.steps.len() >= 3);
    // Every singleton step, previewed alone at the parent, is refused.
    for st in &plan.steps {
        let alone = v2::preview_unit(
            &root,
            p,
            brix_kb::world::categorical::plot::lower(st),
            "single",
            Purpose::Direct,
            budget(),
        );
        assert!(
            alone.is_err(),
            "{:?} alone must violate the net check",
            st.body.kind
        );
    }
    // The full unit publishes and replays from a fresh read.
    let r = fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        p,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    brix_kb::world::transition_preview::proof_publication::verify(&root, &r, budget()).unwrap();
    // Exhaustive tiny reference over every nonempty step subset at the real parent:
    // no singleton is valid, yet some pair is, and the full unit is.
    let n = plan.steps.len();
    let fresh = seeded(&xor_policy(), &[("b", "draft", "two")]);
    let froot = fresh.fx.root();
    let mut valid_pairs = 0;
    for mask in 1u32..(1 << n) {
        let rules: Vec<Rule> = (0..n)
            .filter(|i| mask & (1 << i) != 0)
            .flat_map(|i| brix_kb::world::categorical::plot::lower(&plan.steps[i]))
            .collect();
        let ok = v2::preview_unit(
            &froot,
            fresh.genesis_seeded,
            rules,
            "subset",
            Purpose::Direct,
            budget(),
        )
        .is_ok();
        match mask.count_ones() {
            1 => assert!(!ok),
            2 if ok => valid_pairs += 1,
            _ => {}
        }
    }
    assert!(
        valid_pairs >= 1,
        "a pair with no valid singleton is accepted"
    );
}

#[test]
fn replans_share_the_original_meter_across_two_forced_replans() {
    let mk = || {
        seeded(
            &gate_motif_removal(needs_successor_at_parent()),
            &[("a", "draft", "one"), ("b", "draft", "two")],
        )
    };
    let w = mk();
    let mut m = big();
    let ok = drive(&w.fx.root(), &w.goal, &intent(&w.goal), &mut m, budget(), 8).unwrap();
    // plot, execute(unit 1), replot, execute(unit 2), final zero-step replot: three plots.
    assert_eq!(ok.committed.len(), 2);
    assert!(ok.allowance.len() >= 3);
    assert!(ok.allowance.windows(2).all(|p| p[1] < p[0]));
    let total = m.used().work;
    assert!(matches!(ok.outcome, DriveOutcome::Satisfied(_)));
    // The same meter, exhausted in the LAST replan: prefix of two commits stays.
    let w = mk();
    let cut = drive(
        &w.fx.root(),
        &w.goal,
        &intent(&w.goal),
        &mut meter(total - 1),
        budget(),
        8,
    )
    .unwrap();
    let DriveOutcome::Unfinished(stop) = cut.outcome else {
        panic!("{:?}", cut.outcome)
    };
    assert_eq!(stop.limit, Limit::Work);
    assert!(!stop.unsearched.is_empty());
    assert!(!cut.committed.is_empty());
}

#[test]
fn budget_after_unit_keeps_prefix_and_frontier() {
    let mk = || {
        seeded(
            &gate_motif_removal(needs_successor_at_parent()),
            &[("a", "draft", "one"), ("b", "draft", "two")],
        )
    };
    // Find the smallest budget that commits exactly one unit then stops.
    let mut seen_one = None;
    for work in (200..40_000u64).step_by(200) {
        let w = mk();
        let rep = drive(
            &w.fx.root(),
            &w.goal,
            &intent(&w.goal),
            &mut meter(work),
            budget(),
            8,
        )
        .unwrap();
        if rep.committed.len() == 1 {
            if let DriveOutcome::Unfinished(stop) = &rep.outcome {
                seen_one = Some((work, stop.clone(), rep, w));
                break;
            }
        }
    }
    let (_, stop, rep, w) = seen_one.expect("some budget stops after exactly one unit");
    assert!(!stop.unsearched.is_empty(), "honest unexamined frontier");
    // The committed unit is durable and verifies; HEAD is exactly its child.
    let root = w.fx.root();
    brix_kb::world::transition_preview::proof_publication::verify(
        &root,
        &rep.committed[0],
        budget(),
    )
    .unwrap();
    assert_eq!(current_base(&root).unwrap(), rep.committed[0].child);
    // A fresh meter resumes from the prefix to completion with one more unit.
    let more = drive(&root, &w.goal, &intent(&w.goal), &mut big(), budget(), 8).unwrap();
    assert_eq!(more.committed.len(), 1);
    assert!(matches!(more.outcome, DriveOutcome::Satisfied(_)));
}

#[test]
fn same_key_update_with_surviving_incoming_reference_needs_rule2() {
    use brix_kb::world::categorical::dpo::apply_rule2;
    use brix_kb::world::transition_contract::{Row, Rule2};
    // parent p (label) referenced by child c; update p.label in place.
    let s = pc_schema();
    let now = Rows::from([
        (id("parent", "p"), fields(&[("label", "old")])),
        (id("child", "c"), fields(&[("parent", "p")])),
    ]);
    let row = |i: RowId, f: &[(&str, &str)]| Row {
        id: i,
        fields: fields(f),
    };
    let rule2 = Rule2 {
        left: vec![row(id("parent", "p"), &[("label", "old")])],
        interface: vec![row(id("parent", "p"), &[])],
        right: vec![row(id("parent", "p"), &[("label", "new")])],
    };
    let out = apply_rule2(&s, &now, &rule2).expect("Rule2 updates in place");
    assert_eq!(out[&id("parent", "p")], fields(&[("label", "new")]));
    // The legacy lowering (delete + add) cannot: the complement dangles.
    let upd = {
        let mut t = now.clone();
        t.insert(id("parent", "p"), fields(&[("label", "new")]));
        let g = diff_steps(
            &s,
            &now,
            &GroundTarget {
                rows: t,
                producers: BTreeMap::new(),
            },
            &mut big(),
        )
        .unwrap()
        .unwrap();
        g.steps
            .into_iter()
            .find(|s| s.body.kind == StepKind::Update)
            .unwrap()
    };
    let lowered = brix_kb::world::categorical::plot::lower(&upd);
    let mut rows = now.clone();
    let first = &lowered[0];
    for id in first
        .left
        .keys()
        .filter(|i| !first.interface.contains_key(*i))
    {
        rows.remove(id);
    }
    assert!(
        !rows.contains_key(&id("parent", "p")) && rows.contains_key(&id("child", "c")),
        "legacy delete+add dangles the child"
    );
}

/// Policy over `pc_schema` where parents may ONLY be updated in place:
/// add and remove are denied, so a delete+add lowering is judged and refused.
fn pc_update_only(update: Grant) -> ProofPolicyV2 {
    let a = |add, remove, update| RelationActions {
        add,
        remove,
        update,
    };
    ProofPolicyV2::new(
        pc_schema(),
        BTreeMap::from([
            ("parent".into(), a(Grant::Deny, Grant::Deny, update)),
            (
                "child".into(),
                a(Grant::Permit, Grant::Permit, Grant::Permit),
            ),
        ]),
        BTreeMap::new(),
        vec![],
    )
}

fn scan_rows(root: &std::path::Path, pin: Pin) -> Rows {
    fin(brix_kb::world::categorical::execute::rows_at(root, pin, &mut big()).unwrap())
}

fn pc_world(update: Grant) -> (Fx, Goal, Pin) {
    let fx = Fx::new();
    let root = fx.root();
    // Seed through a permissive policy-free genesis: parents are added by the
    // seed unit under a seeding policy, then the world is re-opened is not
    // possible, so the seed policy itself allows the first add via Permit and
    // the update-only policy is the one in force afterwards.
    let seed_policy = {
        let mut p = pc_update_only(update);
        p.actions.get_mut("parent").unwrap().add = Grant::Permit;
        p
    };
    let g = v2::init(&root, "w", &seed_policy).unwrap();
    let p = publish(
        &root,
        g,
        vec![add_rule(&[
            (id("parent", "p"), fields(&[("label", "old")])),
            (id("parent", "q"), fields(&[("label", "keep")])),
            (id("child", "c"), fields(&[("parent", "p")])),
            (id("child", "d"), fields(&[("parent", "q")])),
        ])],
        "seed",
    );
    let goal = Goal {
        origin: p,
        dest_origin: p,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            retire: vec![],
            target_tgds: vec![],
            egds: vec![],
            denials: vec![],
            revise: vec![brix_kb::world::categorical::plot::Revision {
                row: id("parent", "p"),
                set: fields(&[("label", "new")]),
            }],
            st: vec![],
            rewires: vec![],
        },
    };
    (fx, goal, p)
}

#[test]
fn same_key_update_end_to_end_keeps_the_referencing_row() {
    // The planner emits ONE real Update step; policy @2 judges it under the
    // Update grant (add/remove on parent are denied), the referencing child
    // survives, and the whole chain verifies independently.
    let (fx, goal, p) = pc_world(Grant::Permit);
    let root = fx.root();
    let plan = match fin(plot(&root, &goal, p, &[], &mut big(), budget()).unwrap()) {
        Plot::Ready(plan) => plan,
        other => panic!("expected Ready, got {other:?}"),
    };
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].body.kind, StepKind::Update);
    assert_eq!(plan.units.len(), 1);
    let lowered = brix_kb::world::categorical::plot::lower2(&plan.steps[0]);
    assert!(matches!(
        lowered.as_slice(),
        [v2::StepDto::Rule2(r)] if r.interface.iter().any(|row| row.id == id("parent", "p") && row.fields.is_empty())
    ));
    let before_child = fin(check_goal(&root, &goal, p, &[], &mut big()).unwrap());
    assert!(matches!(before_child, Finish::Remaining(_)));
    let receipt =
        fin(execute_next(&root, &goal, &intent(&goal), p, &plan, &mut big(), budget()).unwrap());
    brix_kb::world::transition_preview::proof_publication::verify(&root, &receipt, budget())
        .unwrap();
    // The retained record carries the Rule2 step, judged as an Update.
    let bytes = fs::read(
        root.join("revisions")
            .join(format!("{}.transition", receipt.child.revision_seq)),
    )
    .unwrap();
    let record = v2::RecordV2::from_json(&bytes).unwrap();
    assert!(matches!(record.request.steps[0], v2::StepDto::Rule2(_)));
    let head = current_base(&root).unwrap();
    let Finish::Satisfied(check) = fin(check_goal(&root, &goal, head, &[], &mut big()).unwrap())
    else {
        panic!("goal must be satisfied at the published pin")
    };
    let completion = brix_kb::world::categorical::execute::Completion {
        target: head,
        check: *check,
        adoption_docs: vec![],
    };
    fin(verify_completion(&root, &goal, &intent(&goal), head, &completion, &mut big()).unwrap());
    // The referencing row survived, the unrelated parent is untouched.
    let rows = scan_rows(&root, head);
    assert_eq!(rows[&id("parent", "p")], fields(&[("label", "new")]));
    assert_eq!(rows[&id("child", "c")], fields(&[("parent", "p")]));
    assert_eq!(rows[&id("parent", "q")], fields(&[("label", "keep")]));
    // A replot at the published pin is already satisfied (zero steps).
    let again = fin(plot(&root, &goal, head, &[], &mut big(), budget()).unwrap());
    assert!(matches!(again, Plot::Satisfied(_)), "{again:?}");
}

#[test]
fn same_key_update_is_judged_under_the_update_grant() {
    // Same goal, Update denied: the only route is refused by the policy (the
    // delete+add lowering is not attempted and would be denied anyway), and
    // HEAD stays unchanged.
    let (fx, goal, p) = pc_world(Grant::Deny);
    let root = fx.root();
    let out = fin(plot(&root, &goal, p, &[], &mut big(), budget()).unwrap());
    assert!(matches!(out, Plot::Blocked { .. }), "{out:?}");
    assert_eq!(current_base(&root).unwrap(), p);
}

// ---------------------------------------------------------------------------
// Slice 3: chase record in the plan (F3 Plan.chase / deps), wrong priority
// ---------------------------------------------------------------------------
use brix_kb::world::categorical::chase::ReadOnlyEvent;

#[test]
fn active_saturated_but_wrong_priority_log_is_rejected() {
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let p = w.genesis_seeded;
    let good = ready(&w, p);
    assert!(good
        .deps
        .iter()
        .any(|d| *d == doc_ref(&good.chase.log).unwrap()));
    let fires: Vec<usize> = good
        .chase
        .log
        .events
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, ReadOnlyEvent::Fire { .. }))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(fires.len(), 2);
    // Swap the two firings: every witness and payload stays individually valid
    // and the log is still saturated, but the unique next event is wrong.
    let mut bad = good.clone();
    bad.chase.log.events.swap(fires[0], fires[1]);
    // Rehash the dependent plan so it is internally consistent.
    bad.deps = vec![good.deps[0].clone(), doc_ref(&bad.chase.log).unwrap()];
    assert_ne!(bad.id().unwrap(), good.id().unwrap());
    let head = fs::read(root.join("HEAD")).unwrap();
    let e = verify_plan(
        &root,
        &w.goal,
        &intent(&w.goal),
        p,
        &bad,
        &mut big(),
        budget(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("chase log rejected"), "{e}");
    assert!(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        p,
        &bad,
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    // A truncated log is rejected the same way.
    let mut cut = good.clone();
    cut.chase.log.events.pop();
    cut.deps = vec![good.deps[0].clone(), doc_ref(&cut.chase.log).unwrap()];
    assert!(verify_plan(
        &root,
        &w.goal,
        &intent(&w.goal),
        p,
        &cut,
        &mut big(),
        budget()
    )
    .is_err());
    // The genuine plan still verifies and executes.
    fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        p,
        &good,
        &mut big(),
        budget(),
    )
    .unwrap());
}

// ---------------------------------------------------------------------------
// Slice 3: (with O) comparisons against the independent oracle DPO engine
// ---------------------------------------------------------------------------
use brix_kb::world::categorical::plot::{lower, Step, StepGraph};

fn oracle_rule(rule: &Rule) -> brix_csets_oracle::model::Rule2 {
    let conv = |rows: &Rows| -> Vec<brix_csets_oracle::model::Row> {
        rows.iter()
            .map(|(i, f)| brix_csets_oracle::model::Row {
                relation: i.relation.clone(),
                key: i.key.clone(),
                fields: f.clone(),
            })
            .collect()
    };
    brix_csets_oracle::model::Rule2 {
        left: conv(&rule.left),
        interface: conv(&rule.interface),
        right: conv(&rule.right),
    }
}
/// Apply every lowered step of every unit, in order, with the oracle engine.
fn oracle_replay(schema: &Schema, start: &Rows, steps: &[&Step]) -> Result<Rows, String> {
    let osc = brix_csets_oracle::dpo::OSchema::from_json(&serde_json::to_vec(schema).unwrap())
        .map_err(|e| format!("{e:?}"))?;
    let mut rows: brix_csets_oracle::dpo::GRows = start
        .iter()
        .map(|(i, f)| ((i.relation.clone(), i.key.clone()), f.clone()))
        .collect();
    for step in steps {
        for rule in lower(step) {
            rows = brix_csets_oracle::dpo::apply(&osc, &rows, &oracle_rule(&rule))
                .map_err(|e| format!("{e:?}"))?;
        }
    }
    Ok(rows
        .into_iter()
        .map(|((r, k), f)| {
            (
                RowId {
                    relation: r,
                    key: k,
                },
                f,
            )
        })
        .collect())
}
fn in_schedule_order<'a>(g: &'a StepGraph, units: &[Vec<usize>]) -> Vec<&'a Step> {
    units.iter().flatten().map(|i| &g.steps[*i]).collect()
}

#[test]
fn oracle_agrees_on_height_closure_and_two_firing_plans() {
    // Diamond with shortcut from empty: oracle accepts the production schedule.
    let mut s = schema();
    s.relations.insert("a".into(), rel(&[]));
    s.relations.insert("b".into(), rel(&[("a", "a")]));
    s.relations.insert("c".into(), rel(&[("a", "a")]));
    s.relations
        .insert("d".into(), rel(&[("b", "b"), ("c", "c"), ("a", "a")]));
    let target = Rows::from([
        (id("a", "1"), fields(&[])),
        (id("b", "1"), fields(&[("a", "1")])),
        (id("c", "1"), fields(&[("a", "1")])),
        (id("d", "1"), fields(&[("a", "1"), ("b", "1"), ("c", "1")])),
    ]);
    let producers: BTreeMap<RowId, BTreeSet<u64>> = target
        .keys()
        .enumerate()
        .map(|(i, k)| (k.clone(), BTreeSet::from([i as u64])))
        .collect();
    let g = diff_steps(
        &s,
        &Rows::new(),
        &GroundTarget {
            rows: target.clone(),
            producers,
        },
        &mut big(),
    )
    .unwrap()
    .unwrap();
    let Schedule::Found(units) = schedule(&g, &mut AcceptAll, &mut big()) else {
        panic!()
    };
    let got = oracle_replay(&s, &Rows::new(), &in_schedule_order(&g, &units)).unwrap();
    assert_eq!(got, target);
    // Every arrow's target step comes strictly earlier than its source's.
    let order: Vec<_> = in_schedule_order(&g, &units)
        .iter()
        .map(|st| st.id)
        .collect();
    for e in g.edges.iter().filter(|e| e.kind == EdgeKind::Arrow) {
        let f = order.iter().position(|x| *x == e.from).unwrap();
        let t = order.iter().position(|x| *x == e.to).unwrap();
        assert!(f < t);
    }

    // Update before dependent reference add, oracle-replayed.
    let s2 = pc_schema();
    let now = Rows::from([(id("parent", "p"), fields(&[("label", "old")]))]);
    let mut t2 = now.clone();
    t2.insert(id("parent", "p"), fields(&[("label", "new")]));
    t2.insert(id("child", "c"), fields(&[("parent", "p")]));
    let g2 = diff_steps(
        &s2,
        &now,
        &GroundTarget {
            rows: t2.clone(),
            producers: BTreeMap::new(),
        },
        &mut big(),
    )
    .unwrap()
    .unwrap();
    let Schedule::Found(u2) = schedule(&g2, &mut AcceptAll, &mut big()) else {
        panic!()
    };
    assert_eq!(
        oracle_replay(&s2, &now, &in_schedule_order(&g2, &u2)).unwrap(),
        t2
    );

    // Two firings, one quotient row: the single Add step replays to the one row.
    let t3 = Rows::from([(id("parent", "q"), fields(&[("label", "x")]))]);
    let p3 = BTreeMap::from([(id("parent", "q"), BTreeSet::from([0u64, 1]))]);
    let g3 = diff_steps(
        &s2,
        &Rows::new(),
        &GroundTarget {
            rows: t3.clone(),
            producers: p3,
        },
        &mut big(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        oracle_replay(&s2, &Rows::new(), &g3.steps.iter().collect::<Vec<_>>()).unwrap(),
        t3
    );
}

#[test]
fn oracle_agrees_on_rewire_and_every_unit_plans() {
    for policy_uses in [
        (
            permissive(),
            vec![("a", "draft", "one"), ("b", "draft", "one")],
        ),
        (xor_policy(), vec![("b", "draft", "two")]),
    ] {
        let w = seeded(&policy_uses.0, &policy_uses.1);
        let plan = ready(&w, w.genesis_seeded);
        let start: Rows = base_rows(&policy_uses.1).into_iter().collect();
        let steps: Vec<&Step> = plan
            .units
            .iter()
            .flat_map(|u| u.steps.iter())
            .map(|sid| plan.steps.iter().find(|s| s.id == sid.0).unwrap())
            .collect();
        let out = oracle_replay(&schema(), &start, &steps).unwrap();
        assert!(!out.contains_key(&id("motif", "draft")));
        for (k, m, _) in &policy_uses.1 {
            assert!(!out.contains_key(&id("use", k)), "{m} source {k} released");
        }
        // Exactly one successor per old use, none referencing the victim.
        let succ: Vec<_> = out
            .iter()
            .filter(|(i, _)| i.key.starts_with("rewire/"))
            .collect();
        assert_eq!(succ.len(), policy_uses.1.len());
        assert!(out
            .values()
            .all(|f| f.get("motif").map(String::as_str) != Some("draft")));
        // Unchanged frame rows survive byte for byte.
        assert_eq!(out[&id("use", "unrelated")], use_row("canonical", "one"));
    }
}

// ---------------------------------------------------------------------------
// Slice 3 (PARTIAL AR-15): shared credit across plan trials
// ---------------------------------------------------------------------------

#[test]
fn admission_and_two_plan_trials_share_final_credit() {
    let w = seeded(
        &permissive(),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let root = w.fx.root();
    let p = w.genesis_seeded;
    // Cost of one full plot, measured on a generous meter.
    let mut probe = big();
    let _ = fin(plot(&root, &w.goal, p, &[], &mut probe, budget()).unwrap());
    let cost = probe.used().work;
    assert!(cost > 2);
    // Inclusive limit finishes; one less is Unfinished with a frontier.
    let mut exact = meter(cost);
    assert!(matches!(
        plot(&root, &w.goal, p, &[], &mut exact, budget()).unwrap(),
        Run::Finished(_)
    ));
    match plot(&root, &w.goal, p, &[], &mut meter(cost - 1), budget()).unwrap() {
        Run::Unfinished(s) => {
            assert_eq!(s.limit, Limit::Work);
            assert!(!s.unsearched.is_empty());
        }
        Run::Finished(_) => panic!("cost-1 must not finish"),
    }
    // Two trials (sibling alternatives) share ONE final credit: the second is
    // refused although each alone would fit; the first result is kept.
    let mut shared = meter(cost + cost / 2);
    let first = plot(&root, &w.goal, p, &[], &mut shared, budget()).unwrap();
    assert!(matches!(first, Run::Finished(Plot::Ready(_))));
    let after_first = shared.used().work;
    assert_eq!(after_first, cost);
    let second = plot(&root, &w.goal, p, &[], &mut shared, budget()).unwrap();
    assert!(matches!(second, Run::Unfinished(_)));
    assert!(
        shared.used().work >= after_first,
        "credit is never refunded"
    );
    // A zero allowance fails admission itself, before any scan.
    assert!(matches!(
        plot(&root, &w.goal, p, &[], &mut meter(0), budget()).unwrap(),
        Run::Unfinished(_)
    ));
}

// ===========================================================================
// Slice 4: F3 migration chase (nulls, adoption) -- source-target TGDs with
// existential heads, goal-stable births, restricted firing, key-induced
// equalities and the adoption rule (AR-9).
// ===========================================================================
use brix_kb::world::categorical::execute::{
    check_goal_with, execute_next as exec_next, plot_with, Bind as MBind, Completion,
};
use brix_kb::world::categorical::migrate_chase::{
    birth_of, AdoptionDoc, HeadVal, KeyPolicy, MEvent, Mode, StTgd,
};
use brix_kb::world::transition_contract::{Const, Null, Ref, Sort};

fn mc_schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("track".into(), rel(&[])),
            ("credit".into(), {
                let mut r = rel(&[("track", "track")]);
                r.attributes.insert("role".into(), AttrType::Str);
                r
            }),
            ("label".into(), {
                let mut r = rel(&[]);
                r.attributes.insert("name".into(), AttrType::Str);
                r
            }),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn mc_policy() -> ProofPolicyV2 {
    let a = || RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        mc_schema(),
        BTreeMap::from([
            ("track".into(), a()),
            ("credit".into(), a()),
            ("label".into(), a()),
        ]),
        BTreeMap::new(),
        vec![],
    )
}
fn credit_tgd(key: KeyPolicy) -> StTgd {
    StTgd {
        name: "credit".into(),
        source_relation: "track".into(),
        head_relation: "credit".into(),
        slot: "k".into(),
        key,
        fields: BTreeMap::from([
            (
                "role".into(),
                HeadVal::Const {
                    value: "mix".into(),
                },
            ),
            ("track".into(), HeadVal::SourceKey),
        ]),
    }
}
fn label_tgd(key: KeyPolicy) -> StTgd {
    StTgd {
        name: "label".into(),
        source_relation: "track".into(),
        head_relation: "label".into(),
        slot: "k".into(),
        key,
        fields: BTreeMap::from([("name".into(), HeadVal::Const { value: "x".into() })]),
    }
}
fn track_row(k: &str) -> (RowId, BTreeMap<String, String>) {
    (id("track", k), fields(&[]))
}
fn add_credit(key: &str, track: &str, role: &str) -> Rule {
    let c = Rows::from([track_row(track)]);
    let mut r = c.clone();
    r.insert(
        id("credit", key),
        fields(&[("role", role), ("track", track)]),
    );
    Rule {
        left: c.clone(),
        interface: c,
        right: r,
    }
}
fn add_label(key: &str, name: &str) -> Rule {
    add_rule(&[(id("label", key), fields(&[("name", name)]))])
}
struct MWorld {
    fx: Fx,
    p0: Pin,
}
fn mworld(tracks: &[&str]) -> MWorld {
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "w", &mc_policy()).unwrap();
    let rows: Vec<_> = tracks.iter().map(|t| track_row(t)).collect();
    let p0 = publish(&root, g, vec![add_rule(&rows)], "seed");
    MWorld { fx, p0 }
}
fn mgoal(w: &MWorld, st: Vec<StTgd>) -> Goal {
    Goal {
        origin: w.p0,
        dest_origin: w.p0,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            revise: vec![],
            retire: vec![],
            target_tgds: vec![],
            egds: vec![],
            denials: vec![],
            rewires: vec![],
            st,
        },
    }
}
fn bind_to(rel: &str, birth: brix_kb::world::transition_contract::D, v: &str) -> MBind {
    MBind {
        null: Null {
            sort: Sort::Key {
                relation: rel.into(),
            },
            birth,
        },
        value: Const::new(
            Sort::Key {
                relation: rel.into(),
            },
            v.to_owned(),
        )
        .unwrap(),
    }
}
fn mintent(goal: &Goal, bindings: Vec<MBind>, adoptions: Vec<Ref>) -> BoundIntent {
    BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings,
        adoptions,
    }
}
fn mplan(
    root: &std::path::Path,
    goal: &Goal,
    now: Pin,
    it: &BoundIntent,
    docs: &[AdoptionDoc],
) -> Plot {
    fin(plot_with(root, goal, now, it, docs, &mut big(), budget()).unwrap())
}
fn rule_of(
    goal: &Goal,
    track: &str,
) -> (
    brix_kb::world::transition_contract::D,
    brix_kb::world::transition_contract::D,
) {
    let tgd = &goal.spec.st[0];
    let rule = tgd.id().unwrap();
    (
        rule,
        birth_of(rule, &tgd.slot, &id("track", track)).unwrap(),
    )
}

#[test]
fn migration_chase_births_are_goal_stable_and_keys_are_skolem() {
    let w = mworld(&["t1", "t2"]);
    let root = w.fx.root();
    let goal = mgoal(
        &w,
        vec![credit_tgd(KeyPolicy::Skolem {
            prefix: "credit/".into(),
        })],
    );
    let it = mintent(&goal, vec![], vec![]);
    let Plot::Ready(plan) = mplan(&root, &goal, w.p0, &it, &[]) else {
        panic!("expected Ready")
    };
    let rec = plan.migration.clone().expect("migration record");
    assert_eq!(rec.log.events.len(), 2);
    for (ev, t) in rec.log.events.iter().zip(["t1", "t2"]) {
        let (rule, birth) = rule_of(&goal, t);
        let want = id("credit", &format!("credit/{}", birth.to_hex()));
        match ev {
            MEvent::Fire {
                rule: r,
                birth: b,
                row,
                mode,
                ..
            } => {
                assert_eq!((*r, *b, row, *mode), (rule, birth, &want, Mode::Generated));
            }
            other => panic!("expected Fire, got {other:?}"),
        }
    }
    // A later, unrelated publication does not change any birth or key.
    let p1 = publish(
        &root,
        w.p0,
        vec![add_rule(&[(id("track", "other"), fields(&[]))])],
        "unrelated",
    );
    let Plot::Ready(later) = mplan(&root, &goal, p1, &it, &[]) else {
        panic!()
    };
    let events =
        |p: &brix_kb::world::categorical::execute::Plan| p.migration.clone().unwrap().log.events;
    assert_eq!(events(&later), events(&plan));
    // Production drive: keys materialize, then the replot is zero-step
    // satisfied (the engine's own rows are witnesses).
    let rep = drive(&root, &goal, &it, &mut big(), budget(), 4).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    assert_eq!(rep.committed.len(), 1);
}

#[test]
fn migration_log_is_replayed_and_a_tampered_log_is_refused_with_unchanged_head() {
    let w = mworld(&["t1", "t2"]);
    let root = w.fx.root();
    let goal = mgoal(
        &w,
        vec![credit_tgd(KeyPolicy::Skolem {
            prefix: "credit/".into(),
        })],
    );
    let it = mintent(&goal, vec![], vec![]);
    let Plot::Ready(plan) = mplan(&root, &goal, w.p0, &it, &[]) else {
        panic!()
    };
    // Genuine plan verifies.
    fin(verify_plan(&root, &goal, &it, w.p0, &plan, &mut big(), budget()).unwrap());
    let refuse = |bad: brix_kb::world::categorical::execute::Plan, why: &str| {
        let e = verify_plan(&root, &goal, &it, w.p0, &bad, &mut big(), budget()).unwrap_err();
        assert!(format!("{e}").contains(why), "{e} should mention {why}");
        let e2 = exec_next(&root, &goal, &it, w.p0, &bad, &mut big(), budget());
        assert!(e2.is_err());
        assert_eq!(current_base(&root).unwrap(), w.p0, "HEAD unchanged");
    };
    // Swapped priority (individually valid events, wrong order).
    let mut swapped = plan.clone();
    swapped.migration.as_mut().unwrap().log.events.swap(0, 1);
    refuse(swapped, "migration log rejected by replay");
    // Truncated: a trigger never accounted for.
    let mut cut = plan.clone();
    cut.migration.as_mut().unwrap().log.events.pop();
    refuse(cut, "migration log rejected by replay");
    // A forged physical key (not prefix+hex(birth)).
    let mut forged = plan.clone();
    if let MEvent::Fire { row, .. } = &mut forged.migration.as_mut().unwrap().log.events[0] {
        row.key = "credit/forged".into();
    }
    refuse(forged, "migration log rejected by replay");
    // Dropping the record entirely for a goal with s-t rules.
    let mut none = plan.clone();
    none.migration = None;
    refuse(none, "does not match the goal");
}

#[test]
fn operator_key_class_needs_a_binding_and_bad_bindings_are_refused() {
    let w = mworld(&["t1"]);
    let root = w.fx.root();
    let goal = mgoal(&w, vec![credit_tgd(KeyPolicy::Operator)]);
    let (_, birth) = rule_of(&goal, "t1");
    let it = mintent(&goal, vec![], vec![]);
    match mplan(&root, &goal, w.p0, &it, &[]) {
        Plot::NeedsBindings { open } => {
            assert_eq!(open.len(), 1);
            assert_eq!(open[0].birth, birth);
        }
        other => panic!("expected NeedsBindings, got {other:?}"),
    }
    let rep = drive(&root, &goal, &it, &mut big(), budget(), 4).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::NeedsBindings(_)));
    assert!(rep.committed.is_empty());
    // A binding produces the row under the operator's key.
    let bound = mintent(&goal, vec![bind_to("credit", birth, "c-1")], vec![]);
    let Plot::Ready(plan) = mplan(&root, &goal, w.p0, &bound, &[]) else {
        panic!()
    };
    assert!(matches!(
        plan.migration.as_ref().unwrap().log.events[0],
        MEvent::Fire {
            mode: Mode::Bound,
            ..
        }
    ));
    fin(verify_plan(&root, &goal, &bound, w.p0, &plan, &mut big(), budget()).unwrap());
    // A binding for a class the goal does not have, or a wrong-sort binding.
    let ghost = mintent(
        &goal,
        vec![bind_to(
            "credit",
            birth_of(rule_of(&goal, "t1").0, "k", &id("track", "nope")).unwrap(),
            "x",
        )],
        vec![],
    );
    assert!(plot_with(&root, &goal, w.p0, &ghost, &[], &mut big(), budget()).is_err());
    let wrong_sort = mintent(&goal, vec![bind_to("track", birth, "c-1")], vec![]);
    assert!(plot_with(&root, &goal, w.p0, &wrong_sort, &[], &mut big(), budget()).is_err());
    // Another operator key is a different plan (ID), not the same plan.
    let other = mintent(&goal, vec![bind_to("credit", birth, "c-2")], vec![]);
    let Plot::Ready(plan2) = mplan(&root, &goal, w.p0, &other, &[]) else {
        panic!()
    };
    assert_ne!(plan.id().unwrap(), plan2.id().unwrap());
    assert!(exec_next(&root, &goal, &other, w.p0, &plan, &mut big(), budget()).is_err());
    assert_eq!(current_base(&root).unwrap(), w.p0);
}

#[test]
fn migration_two_firings_one_quotient_row_has_one_step_owner() {
    // Two source rows fire the same head (a label with no source-specific
    // field). Restricted: the second trigger is satisfied by the first's row,
    // so one row is added, owned by the least event, supported by both.
    let w = mworld(&["t1", "t2"]);
    let root = w.fx.root();
    let goal = mgoal(
        &w,
        vec![label_tgd(KeyPolicy::Skolem {
            prefix: "label/".into(),
        })],
    );
    let it = mintent(&goal, vec![], vec![]);
    let Plot::Ready(plan) = mplan(&root, &goal, w.p0, &it, &[]) else {
        panic!()
    };
    let ev = &plan.migration.as_ref().unwrap().log.events;
    assert!(matches!(ev[0], MEvent::Fire { .. }));
    assert!(matches!(ev[1], MEvent::Satisfied { .. }));
    assert_eq!(plan.steps.len(), 1);
    let step = &plan.steps[0];
    // No rewire obligations: chase event indices start at 0.
    assert_eq!(
        step.body.owner,
        brix_kb::world::categorical::plot::StepOwner::Event(0)
    );
    assert_eq!(step.body.origins, std::collections::BTreeSet::from([0, 1]));
    // The same quotient with the key bound by the operator: both nulls are
    // bound to one key; the second is identified with the first (Merge).
    let goal2 = mgoal(&w, vec![label_tgd(KeyPolicy::Operator)]);
    let tgd = &goal2.spec.st[0];
    let r = tgd.id().unwrap();
    let b1 = birth_of(r, "k", &id("track", "t1")).unwrap();
    let b2 = birth_of(r, "k", &id("track", "t2")).unwrap();
    let mut binds = vec![bind_to("label", b1, "q"), bind_to("label", b2, "q")];
    binds.sort();
    let it2 = mintent(&goal2, binds, vec![]);
    let Plot::Ready(plan2) = mplan(&root, &goal2, w.p0, &it2, &[]) else {
        panic!()
    };
    let ev2 = &plan2.migration.as_ref().unwrap().log.events;
    assert!(ev2.iter().any(|e| matches!(e, MEvent::Merge { .. })));
    assert_eq!(plan2.steps.len(), 1);
    assert_eq!(
        plan2.steps[0].body.origins,
        std::collections::BTreeSet::from([0, 1])
    );
    // Two different keys for one head would be a second row for an already
    // satisfied head: the second binding names a class that did not fire.
    let split = mintent(
        &goal2,
        {
            let mut v = vec![bind_to("label", b1, "q1"), bind_to("label", b2, "q2")];
            v.sort();
            v
        },
        vec![],
    );
    assert!(plot_with(&root, &goal2, w.p0, &split, &[], &mut big(), budget()).is_err());
    // A bound key colliding with an incompatible row is a named conflict.
    let p1 = publish(&root, w.p0, vec![add_label("q", "different")], "occupy");
    match mplan(&root, &goal2, p1, &it2, &[]) {
        Plot::Blocked { residual } => assert!(residual.iter().any(|b| matches!(
            b,
            Blocker::NullConflict { row, .. } if *row == id("label", "q")
        ))),
        other => panic!("expected Blocked, got {other:?}"),
    }
    assert_eq!(current_base(&root).unwrap(), p1);
    // Executing the quotient publishes exactly one label row.
    let rep = drive(&root, &goal, &it, &mut big(), budget(), 4).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
}

fn adoption_doc(
    goal: &Goal,
    base: Pin,
    log: Ref,
    birth: brix_kb::world::transition_contract::D,
    value: &str,
) -> (AdoptionDoc, Ref) {
    let doc = AdoptionDoc {
        goal: doc_ref(goal).unwrap(),
        base,
        prior_bindings: vec![],
        prior_adoptions: vec![],
        log,
        birth,
        requested_value: value.into(),
    };
    let r = doc_ref(&doc).unwrap();
    (doc, r)
}

#[test]
fn foreign_existential_witness_cannot_erase_adopted_materialization() {
    let w = mworld(&["t1"]);
    let root = w.fx.root();
    let goal = mgoal(
        &w,
        vec![credit_tgd(KeyPolicy::Skolem {
            prefix: "credit/".into(),
        })],
    );
    let (_, birth) = rule_of(&goal, "t1");
    // The birth is observed at p1, after dest_origin (p0).
    let p1 = publish(
        &root,
        w.p0,
        vec![add_rule(&[(id("track", "other"), fields(&[]))])],
        "after-dest-origin",
    );
    let plain = mintent(&goal, vec![], vec![]);
    let Plot::Ready(at_p1) = mplan(&root, &goal, p1, &plain, &[]) else {
        panic!()
    };
    let log_ref = doc_ref(&at_p1.migration.as_ref().unwrap().log).unwrap();
    // Adopt "c-a" as the class's materialization at p1.
    let (doc, aref) = adoption_doc(&goal, p1, log_ref.clone(), birth, "c-a");
    let adopt = mintent(&goal, vec![], vec![aref.clone()]);
    let docs = [doc.clone()];
    let Plot::Ready(plan_a) = mplan(&root, &goal, p1, &adopt, &docs) else {
        panic!("adopted plot must be Ready")
    };
    assert!(matches!(
        plan_a.migration.as_ref().unwrap().log.events[0],
        MEvent::Adopted { .. }
    ));
    assert_eq!(plan_a.adoptions, vec![aref.clone()]);
    // The adopted key, not the generated one, is the planned row.
    assert!(plan_a
        .steps
        .iter()
        .any(|s| s.body.rule.right.contains_key(&id("credit", "c-a"))));
    // The migration log alone verifies against the adopted intent (review2
    // r2-cli follow-up): genuine docs accepted, missing or substituted refused.
    {
        use brix_kb::world::categorical::execute::verify_migration_log;
        let log = &plan_a.migration.as_ref().unwrap().log;
        let ok = verify_migration_log(&root, &goal, &adopt, p1, log, &docs, &mut big()).unwrap();
        assert!(matches!(ok, Run::Finished(())));
        assert!(verify_migration_log(&root, &goal, &adopt, p1, log, &[], &mut big()).is_err());
        let (forged, _) = adoption_doc(&goal, p1, log_ref.clone(), birth, "c-evil");
        assert!(
            verify_migration_log(&root, &goal, &adopt, p1, log, &[forged], &mut big()).is_err()
        );
        let extra = AdoptionDoc {
            requested_value: "unreferenced".into(),
            ..doc.clone()
        };
        assert!(verify_migration_log(
            &root,
            &goal,
            &adopt,
            p1,
            log,
            &[doc.clone(), extra],
            &mut big()
        )
        .is_err());
    }
    // A foreign party inserts witness b at q before a is executed.
    let q = publish(&root, p1, vec![add_credit("c-b", "t1", "mix")], "foreign-b");
    // The generic check is satisfied by b: that is the trap.
    let generic = fin(check_goal(&root, &goal, q, &[], &mut big()).unwrap());
    let Finish::Satisfied(generic_check) = generic else {
        panic!("generic witness b satisfies the plain existential")
    };
    // ...but the adopted intent is not satisfied: a named residual for a.
    let Finish::Remaining(items) =
        fin(check_goal_with(&root, &goal, q, &adopt, &docs, &mut big()).unwrap())
    else {
        panic!("adopted materialization is missing: must not be Satisfied")
    };
    assert!(items
        .iter()
        .any(|i| i.item == "adopted:credit/c-a" && !i.satisfied));
    // The generic zero-step completion cannot be replayed against the adopted
    // intent.
    let forged = Completion {
        target: q,
        check: *generic_check,
        adoption_docs: vec![],
    };
    assert!(verify_completion(&root, &goal, &adopt, q, &forged, &mut big()).is_err());
    // Plotting under the adopted intent does not stop at the foreign witness:
    // it plans the adoption's row (correct subsequent execution).
    let Plot::Ready(plan_q) = mplan(&root, &goal, q, &adopt, &docs) else {
        panic!("a foreign witness must not erase the adopted materialization")
    };
    assert_eq!(plan_q.steps.len(), 1);
    // Tampering: the same plan with the adoption doc dropped is refused.
    let mut no_docs = plan_q.clone();
    no_docs.migration.as_mut().unwrap().adoption_docs.clear();
    assert!(verify_plan(&root, &goal, &adopt, q, &no_docs, &mut big(), budget()).is_err());
    fin(verify_plan(&root, &goal, &adopt, q, &plan_q, &mut big(), budget()).unwrap());
    // Tamper the historical binding base.
    //  (a) a base where the class did not fire (p0 predates the world's
    //      second revision but the unbound replay fires there too, so use q,
    //      where the foreign witness satisfies and nothing fires);
    let (bad_base, bad_ref) = adoption_doc(&goal, q, log_ref.clone(), birth, "c-a");
    let it_bad = mintent(&goal, vec![], vec![bad_ref]);
    let e = plot_with(
        &root,
        &goal,
        q,
        &it_bad,
        std::slice::from_ref(&bad_base),
        &mut big(),
        budget(),
    );
    assert!(e.is_err(), "class did not fire at that base");
    //  (b) a base after the target is not an ancestor of it;
    let (late, late_ref) = adoption_doc(&goal, q, log_ref.clone(), birth, "c-a");
    let it_late = mintent(&goal, vec![], vec![late_ref]);
    assert!(plot_with(&root, &goal, p1, &it_late, &[late], &mut big(), budget()).is_err());
    //  (c) a doc whose retained ref does not match the intent's ref;
    let mut edited = doc.clone();
    edited.requested_value = "c-evil".into();
    assert!(plot_with(&root, &goal, q, &adopt, &[edited], &mut big(), budget()).is_err());
    //  (d) a base outside the admitted history;
    let mut fake_pin = p1;
    fake_pin.revision_seq = 99;
    let (fake, fake_ref) = adoption_doc(&goal, fake_pin, log_ref.clone(), birth, "c-a");
    let it_fake = mintent(&goal, vec![], vec![fake_ref]);
    assert!(plot_with(&root, &goal, q, &it_fake, &[fake], &mut big(), budget()).is_err());
    //  (e) a historical log that does not replay.
    let mut other_log = log_ref.clone();
    other_log.digest = doc_ref(&goal).unwrap().digest;
    let (wrong_log, wrong_ref) = adoption_doc(&goal, p1, other_log, birth, "c-a");
    let it_wrong = mintent(&goal, vec![], vec![wrong_ref]);
    assert!(plot_with(
        &root,
        &goal,
        q,
        &it_wrong,
        &[wrong_log],
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(current_base(&root).unwrap(), q, "refusals leave HEAD");
    // Execute the adopted plan, then complete freshly with `a` present.
    let receipt = fin(exec_next(&root, &goal, &adopt, q, &plan_q, &mut big(), budget()).unwrap());
    let done = receipt.child;
    let Plot::Satisfied(c) = mplan(&root, &goal, done, &adopt, &docs) else {
        panic!("a is present: adopted intent is satisfied")
    };
    assert_eq!(c.check.adoptions, vec![aref.clone()]);
    fin(verify_completion(&root, &goal, &adopt, done, &c, &mut big()).unwrap());
    // The completion is not valid for the plain intent either.
    assert!(verify_completion(&root, &goal, &plain, done, &c, &mut big()).is_err());
    // Explicit blocker: the adopted key occupied by an incompatible row.
    let w2 = mworld(&["t1"]);
    let root2 = w2.fx.root();
    let goal2 = mgoal(
        &w2,
        vec![credit_tgd(KeyPolicy::Skolem {
            prefix: "credit/".into(),
        })],
    );
    let (_, birth2) = rule_of(&goal2, "t1");
    let Plot::Ready(base_plan) =
        mplan(&root2, &goal2, w2.p0, &mintent(&goal2, vec![], vec![]), &[])
    else {
        panic!()
    };
    let (d2, r2) = adoption_doc(
        &goal2,
        w2.p0,
        doc_ref(&base_plan.migration.as_ref().unwrap().log).unwrap(),
        birth2,
        "c-a",
    );
    let occupied = publish(
        &root2,
        w2.p0,
        vec![add_credit("c-a", "t1", "other")],
        "squat",
    );
    match mplan(
        &root2,
        &goal2,
        occupied,
        &mintent(&goal2, vec![], vec![r2]),
        &[d2],
    ) {
        Plot::Blocked { residual } => assert!(residual.iter().any(|b| matches!(
            b,
            Blocker::NullConflict { row, .. } if *row == id("credit", "c-a")
        ))),
        other => panic!("expected an explicit blocker, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// AR-14: template Fresh keys derive from the exact current parent only.
// ---------------------------------------------------------------------------
use brix_canon::Digest;
use brix_kb::world::categorical::template_plot::{
    expected_fresh_key, plot_templates, verify_template_plan, ExpansionOrder, TemplateObligation,
    TemplateOp, TemplatePlot,
};
use brix_kb::world::categorical::{check_template, find, Catalogue, Instance};
use brix_kb::world::transition_contract as tcx;

fn fr_schema() -> Schema {
    let mut s = Schema {
        relations: BTreeMap::from([
            ("a".into(), rel(&[])),
            ("flag".into(), rel(&[("of", "a")])),
            ("b".into(), rel(&[("about", "flag")])),
            ("item".into(), {
                let mut r = rel(&[]);
                r.attributes.insert("v".into(), AttrType::Str);
                r
            }),
            ("cfg".into(), {
                let mut r = rel(&[]);
                r.attributes.insert("val".into(), AttrType::Str);
                r
            }),
            ("note".into(), rel(&[("on", "item")])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    s.gates = BTreeMap::new();
    s
}
fn fr_policy() -> ProofPolicyV2 {
    let a = || RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        fr_schema(),
        ["a", "flag", "b", "item", "cfg", "note"]
            .iter()
            .map(|r| ((*r).to_owned(), a()))
            .collect(),
        BTreeMap::new(),
        vec![],
    )
}
fn tatom(relation: &str, key: tcx::Term, f: &[(&str, tcx::Term)]) -> tcx::Atom {
    tcx::Atom {
        relation: relation.into(),
        key,
        fields: f
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    }
}
fn tvar(v: &str) -> tcx::Term {
    tcx::Term::Var(v.into())
}
fn key_sort(r: &str) -> tcx::Sort {
    tcx::Sort::Key { relation: r.into() }
}
fn admit(c: &Catalogue, t: tcx::Template) -> brix_kb::world::categorical::CheckedTemplate {
    match check_template(c, t, &mut big()).unwrap() {
        Run::Finished(t) => t,
        _ => panic!("admission interrupted"),
    }
}
fn all_q() -> tcx::Query {
    tcx::Query {
        mode: tcx::Mode::Monic,
        require: tcx::Require::All,
        seed: BTreeMap::new(),
    }
}
fn op(t: brix_kb::world::categorical::CheckedTemplate, order: ExpansionOrder) -> TemplateOp {
    TemplateOp {
        template: t,
        query: all_q(),
        selection: tcx::Selection::ForEach,
        order,
    }
}
fn scoped_at(c: &Catalogue, pin: Pin, rows: &Rows) -> tcx::Scoped {
    let d = Digest::from_bytes([0x5a; 32]);
    tcx::Scoped {
        at: tcx::At {
            pin,
            logical: brix_kb::world::categorical::plot::rows_digest(rows),
        },
        ids: tcx::WorldIds {
            schema: c.digest(),
            policy: d,
            program: d,
            profile: d,
        },
    }
}
fn to_rule(r: &tcx::Rule2) -> Rule {
    let m = |v: &Vec<tcx::Row>| -> Rows {
        v.iter().map(|x| (x.id.clone(), x.fields.clone())).collect()
    };
    Rule {
        left: m(&r.left),
        interface: m(&r.interface),
        right: m(&r.right),
    }
}
fn enabler() -> tcx::Template {
    tcx::Template {
        left: tcx::Pattern {
            vars: BTreeMap::from([("k".into(), key_sort("a"))]),
            rows: BTreeMap::from([("x".into(), tatom("a", tvar("k"), &[]))]),
            tests: Default::default(),
        },
        keep: ["x".to_owned()].into(),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::from([(
            "f".into(),
            tcx::NewRow {
                relation: "flag".into(),
                key: tcx::KeyExpr::Fresh { slot: "s0".into() },
                fields: BTreeMap::from([("of".into(), tvar("k"))]),
            },
        )]),
        preserved_alias_groups: vec![],
    }
}
fn gated() -> tcx::Template {
    tcx::Template {
        left: tcx::Pattern {
            vars: BTreeMap::from([("fk".into(), key_sort("flag"))]),
            rows: BTreeMap::from([("f".into(), tatom("flag", tvar("fk"), &[]))]),
            tests: Default::default(),
        },
        keep: ["f".to_owned()].into(),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::from([(
            "n".into(),
            tcx::NewRow {
                relation: "b".into(),
                key: tcx::KeyExpr::Fresh { slot: "s1".into() },
                fields: BTreeMap::from([("about".into(), tvar("fk"))]),
            },
        )]),
        preserved_alias_groups: vec![],
    }
}
fn matches_on(
    c: &Catalogue,
    rows: &Rows,
    t: &brix_kb::world::categorical::CheckedTemplate,
) -> Vec<tcx::Match> {
    let inst = Instance::from_rows(c, rows).unwrap();
    match find(&inst, t.left(), &all_q(), tcx::Engine::Indexed, &mut big())
        .unwrap()
        .result
    {
        Run::Finished(tcx::Matches::Exhaustive(v)) => v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn future_template_fresh_never_hashes_a_predicted_parent() {
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "w", &fr_policy()).unwrap();
    let a1 = (id("a", "a1"), fields(&[]));
    let p0 = publish(&root, g, vec![add_rule(std::slice::from_ref(&a1))], "seed");
    let c = Catalogue::new(fr_schema()).unwrap();
    let rows0: Rows = Rows::from([a1]);
    let e = admit(&c, enabler());
    let t2 = admit(&c, gated());
    let at0 = scoped_at(&c, p0, &rows0);
    let ops = [
        op(e.clone(), ExpansionOrder::Canonical),
        op(t2.clone(), ExpansionOrder::Canonical),
    ];
    // (1) A current-parent guarded Fresh passes, hashing exactly p0.
    let TemplatePlot::Ready(only_e) = plot_templates(&at0, &rows0, &ops[..1], &mut big()).unwrap()
    else {
        panic!("the enabler alone is derivable from the actual parent")
    };
    let m_e = matches_on(&c, &rows0, &e);
    assert_eq!(m_e.len(), 1);
    let want_e = expected_fresh_key(p0, &m_e[0], "flag", "s0", e.digest()).unwrap();
    assert_eq!(only_e.fresh.len(), 1);
    assert_eq!(only_e.fresh[0].key, want_e);
    assert_eq!(only_e.fresh[0].base, p0);
    // (2) The later gated Fresh needs the pin of a publication that has not
    // happened: an exact scoped blocker, no publication, no invented pin.
    let before = current_base(&root).unwrap();
    let blocked = plot_templates(&at0, &rows0, &ops, &mut big()).unwrap();
    let TemplatePlot::Blocked(res) = blocked else {
        panic!("a Fresh key that needs a future pin must be a blocker, got {blocked:?}")
    };
    assert_eq!(
        res,
        vec![TemplateObligation::FutureParent {
            template: Ref {
                format: tcx::FORMAT_TEMPLATE.into(),
                digest: t2.digest()
            },
            prerequisite_steps: vec![tcx::doc_digest(&only_e.rules[0]).unwrap()],
            slot: "s1".into(),
        }]
    );
    assert_eq!(current_base(&root).unwrap(), before, "nothing published");
    // (3) Separately execute the enabler; then a valid parent-bound replot.
    let p1 = publish(
        &root,
        p0,
        only_e.rules.iter().map(to_rule).collect(),
        "enabler",
    );
    let rows1 = {
        let mut r = rows0.clone();
        for rule in &only_e.rules {
            r = brix_kb::world::categorical::apply_rule2(c.schema(), &r, rule).unwrap();
        }
        r
    };
    let at1 = scoped_at(&c, p1, &rows1);
    let TemplatePlot::Ready(second) = plot_templates(&at1, &rows1, &ops[1..], &mut big()).unwrap()
    else {
        panic!("after the enabler the gated op is derivable at the actual child")
    };
    let m_t = matches_on(&c, &rows1, &t2);
    assert_eq!(m_t.len(), 1);
    let key1 = expected_fresh_key(p1, &m_t[0], "b", "s1", t2.digest()).unwrap();
    assert_eq!(second.fresh[0].key, key1);
    assert_eq!(second.fresh[0].base, p1);
    // The key is not the one a prediction from the old parent would give.
    let predicted = expected_fresh_key(p0, &m_t[0], "b", "s1", t2.digest()).unwrap();
    assert_ne!(second.fresh[0].key, predicted);
    // The earlier plan (bound to p0) is not valid at p1; the new one is.
    assert!(verify_template_plan(&at1, &rows1, &ops[..1], &only_e, &mut big()).is_err());
    fin(verify_template_plan(&at1, &rows1, &ops[1..], &second, &mut big()).unwrap());
    // It publishes through the checked path, and the row carries the key.
    let p2 = publish(
        &root,
        p1,
        second.rules.iter().map(to_rule).collect(),
        "gated",
    );
    assert_ne!(p2, p1);
    // (4) The ordinary two-unit Studio plan stays Ready and replayable.
    let s = seeded(
        &gate_motif_removal(needs_successor_at_parent()),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let plan = ready(&s, s.genesis_seeded);
    assert_eq!(plan.units.len(), 2);
    fin(verify_plan(
        &s.fx.root(),
        &s.goal,
        &intent(&s.goal),
        s.genesis_seeded,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    let rep = drive(
        &s.fx.root(),
        &s.goal,
        &intent(&s.goal),
        &mut big(),
        budget(),
        8,
    )
    .unwrap();
    assert_eq!(rep.committed.len(), 2);
}

fn foreach_notes() -> tcx::Template {
    tcx::Template {
        left: tcx::Pattern {
            vars: BTreeMap::from([("ik".into(), key_sort("item"))]),
            rows: BTreeMap::from([("i".into(), tatom("item", tvar("ik"), &[]))]),
            tests: Default::default(),
        },
        keep: ["i".to_owned()].into(),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::from([(
            "n".into(),
            tcx::NewRow {
                relation: "note".into(),
                key: tcx::KeyExpr::Fresh { slot: "sn".into() },
                fields: BTreeMap::from([("on".into(), tvar("ik"))]),
            },
        )]),
        preserved_alias_groups: vec![],
    }
}
fn foreach_cfg() -> tcx::Template {
    tcx::Template {
        left: tcx::Pattern {
            vars: BTreeMap::from([
                ("ik".into(), key_sort("item")),
                ("iv".into(), tcx::Sort::Attr { ty: tcx::Attr::Str }),
                ("ck".into(), key_sort("cfg")),
            ]),
            rows: BTreeMap::from([
                ("i".into(), tatom("item", tvar("ik"), &[("v", tvar("iv"))])),
                ("c".into(), tatom("cfg", tvar("ck"), &[])),
            ]),
            tests: Default::default(),
        },
        keep: ["i".to_owned(), "c".to_owned()].into(),
        set_attrs: BTreeMap::from([("c".into(), BTreeMap::from([("val".into(), tvar("iv"))]))]),
        add: BTreeMap::new(),
        preserved_alias_groups: vec![],
    }
}
fn item_rows(n: usize) -> Rows {
    let mut rows = Rows::new();
    for k in 0..n {
        rows.insert(
            id("item", &format!("i{k}")),
            fields(&[("v", &format!("v{k}"))]),
        );
    }
    rows.insert(id("cfg", "c"), fields(&[("val", "init")]));
    rows
}

#[test]
fn foreach_expansion_keeps_canonical_order_unless_the_whole_sequence_qualifies() {
    let c = Catalogue::new(fr_schema()).unwrap();
    let pin = Pin {
        revision_seq: 1,
        revision_digest: Digest::from_bytes([1; 32]),
        manifest_digest: Digest::from_bytes([2; 32]),
    };
    // Independent expansions: any requested order is a fully checked sequence
    // reaching the canonical result, so the reorder is applied.
    let mut reordered = false;
    for n in 3..9 {
        let rows = item_rows(n);
        let at = scoped_at(&c, pin, &rows);
        let o = op(admit(&c, foreach_notes()), ExpansionOrder::ByRuleDigest);
        let TemplatePlot::Ready(plan) = plot_templates(&at, &rows, &[o], &mut big()).unwrap()
        else {
            panic!()
        };
        let (_, used, verdict) = plan.orders[0].clone();
        if let Some(v) = verdict {
            assert_eq!(v, brix_kb::world::categorical::SequenceVerdict::Reorderable);
            assert_ne!(used, (0..used.len()).collect::<Vec<_>>());
            reordered = true;
            // The reordered sequence replays to the same rows as canonical.
            let canon = plot_templates(
                &at,
                &rows,
                &[op(admit(&c, foreach_notes()), ExpansionOrder::Canonical)],
                &mut big(),
            );
            let TemplatePlot::Ready(canon) = canon.unwrap() else {
                panic!()
            };
            let run = |p: &brix_kb::world::categorical::template_plot::TemplatePlan| {
                p.rules.iter().fold(rows.clone(), |r, rule| {
                    brix_kb::world::categorical::apply_rule2(c.schema(), &r, rule).unwrap()
                })
            };
            assert_eq!(run(&plan), run(&canon));
            break;
        }
    }
    assert!(
        reordered,
        "some size must request a non-identity independent order"
    );
    // Order-dependent expansions (every rule rewrites one shared cell): the
    // requested order does not qualify, so the canonical order is kept.
    let mut kept = false;
    for n in 3..9 {
        let rows = item_rows(n);
        let at = scoped_at(&c, pin, &rows);
        let o = op(admit(&c, foreach_cfg()), ExpansionOrder::ByRuleDigest);
        let TemplatePlot::Ready(plan) = plot_templates(&at, &rows, &[o], &mut big()).unwrap()
        else {
            panic!()
        };
        let (_, used, verdict) = plan.orders[0].clone();
        if let Some(v) = verdict {
            assert!(matches!(
                v,
                brix_kb::world::categorical::SequenceVerdict::CanonicalOnly { .. }
            ));
            assert_eq!(
                used,
                (0..used.len()).collect::<Vec<_>>(),
                "canonical order kept"
            );
            let last = plan.rules.iter().fold(rows.clone(), |r, rule| {
                brix_kb::world::categorical::apply_rule2(c.schema(), &r, rule).unwrap()
            });
            assert_eq!(
                last.get(&id("cfg", "c")).unwrap().get("val").unwrap(),
                &format!("v{}", n - 1),
                "canonical order: the last item wins"
            );
            kept = true;
            break;
        }
    }
    assert!(kept);
}

#[test]
fn wire_fanout_boundary_has_one_profile_id() {
    use brix_kb::world::transition_contract::{parse_strict, ReplayProfile, WireLimits};
    // One number: the parser's fan-out bound IS the profile's bound.
    assert_eq!(
        WireLimits::V1.max_fan_out,
        ReplayProfile::BETA1.json_fan_out as usize
    );
    let fan = ReplayProfile::BETA1.json_fan_out as usize;
    let array = |n: usize| format!("[{}]", vec!["0"; n].join(",")).into_bytes();
    // Inclusive at the bound, refused at bound + 1, same error path form.
    assert!(parse_strict(&array(fan), &WireLimits::V1).is_ok());
    let e = parse_strict(&array(fan + 1), &WireLimits::V1).unwrap_err();
    assert!(
        format!("{e}").contains("fan-out"),
        "bound+1 is refused as fan-out, not as another limit: {e}"
    );
    // The profile's identity commits to that same number.
    let id_of = |p: &ReplayProfile| doc_ref(p).unwrap().digest;
    let base = id_of(&ReplayProfile::BETA1);
    let mut moved = ReplayProfile::BETA1;
    moved.json_fan_out += 1;
    assert_ne!(id_of(&moved), base, "profile ID binds the fan-out bound");
    let mut nodes = ReplayProfile::BETA1;
    nodes.json_nodes += 1;
    assert_ne!(id_of(&nodes), base, "and the node bound");
    // Every WireLimits::V1 bound comes from the one profile.
    assert_eq!(
        WireLimits::V1.max_nodes,
        ReplayProfile::BETA1.json_nodes as usize
    );
    assert_eq!(
        WireLimits::V1.max_depth,
        ReplayProfile::BETA1.json_depth as usize
    );
    assert_eq!(
        WireLimits::V1.max_bytes,
        ReplayProfile::BETA1.document_bytes as usize
    );
    // A nested array at the boundary: node bound, not fan-out, trips first
    // only when the totals exceed it; at fan-out exactly the whole doc parses.
    let nested = format!("{{\"a\":{}}}", String::from_utf8(array(fan)).unwrap());
    assert!(parse_strict(nested.as_bytes(), &WireLimits::V1).is_ok());
}

// ---------------------------------------------------------------------------
// AR-15 sub-cases of admission_and_two_plan_trials_share_final_credit: an
// interrupted nested traversal, crash/reopen after reservation, and a
// consumed meter that cannot be cloned. (The inclusive/+1/sibling/zero-
// admission cases are in `admission_and_two_plan_trials_share_final_credit`.)
// ---------------------------------------------------------------------------

#[test]
fn admission_and_two_plan_trials_share_final_credit_nested_and_reopen() {
    // Nested traversal: the migration chase nests triggers inside a scan of
    // the destination inside the plot. Interrupt at every allowance.
    let w = mworld(&["t1", "t2", "t3"]);
    let root = w.fx.root();
    let goal = mgoal(
        &w,
        vec![credit_tgd(KeyPolicy::Skolem {
            prefix: "credit/".into(),
        })],
    );
    let it = mintent(&goal, vec![], vec![]);
    let mut probe = big();
    let Plot::Ready(full) =
        fin(plot_with(&root, &goal, w.p0, &it, &[], &mut probe, budget()).unwrap())
    else {
        panic!()
    };
    let cost = probe.used().work;
    let want = full.canonical_bytes().unwrap();
    let mut first_done = None;
    for work in (0..=cost + 1).step_by(1.max(cost as usize / 60)) {
        match plot_with(&root, &goal, w.p0, &it, &[], &mut meter(work), budget()).unwrap() {
            Run::Unfinished(s) => {
                assert!(
                    first_done.is_none(),
                    "monotone: no Unfinished after a finish"
                );
                assert!(!s.unsearched.is_empty(), "frontier at work={work}");
            }
            Run::Finished(Plot::Ready(p)) => {
                first_done.get_or_insert(work);
                assert_eq!(
                    p.canonical_bytes().unwrap(),
                    want,
                    "bytes ignore the budget"
                );
            }
            Run::Finished(other) => panic!("unexpected {other:?}"),
        }
    }
    assert!(first_done.is_some());
    assert_eq!(
        current_base(&root).unwrap(),
        w.p0,
        "interruptions publish nothing"
    );
    // The nested birth reservation (Limit::Nulls) interrupts inside the chase.
    let mut tiny = MeterLimits {
        work: 10_000_000,
        bytes: 10_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls: 2,
        depth: 256,
        matches: 100_000,
        attempts: 100_000,
    };
    match plot_with(
        &root,
        &goal,
        w.p0,
        &it,
        &[],
        &mut Meter::new(tiny),
        budget(),
    )
    .unwrap()
    {
        Run::Unfinished(s) => assert_eq!(s.limit, Limit::Nulls),
        other => panic!("three births under a 2-null meter must stop: {other:?}"),
    }
    tiny.nulls = 3;
    assert!(matches!(
        plot_with(
            &root,
            &goal,
            w.p0,
            &it,
            &[],
            &mut Meter::new(tiny),
            budget()
        )
        .unwrap(),
        Run::Finished(Plot::Ready(_))
    ));
    // Crash after reservation: a plot interrupted while holding row leases
    // gives them back, so the SAME meter's later run is not poisoned by it.
    let mut m = MeterLimits {
        work: 10_000_000,
        rows: 100,
        ..tiny
    };
    m.work = cost; // enough for one plot, not two
    let mut shared = Meter::new(m);
    let _ = plot_with(&root, &goal, w.p0, &it, &[], &mut shared, budget()).unwrap();
    match plot_with(&root, &goal, w.p0, &it, &[], &mut shared, budget()).unwrap() {
        Run::Unfinished(s) => assert_eq!(s.limit, Limit::Work, "work credit, not leaked rows"),
        other => panic!("second trial shares the first's credit: {other:?}"),
    }
    // Reopen after a crash that left a durable committed prefix: drive until
    // exactly one unit is committed, drop everything, reopen from disk.
    let ww = seeded(
        &gate_motif_removal(needs_successor_at_parent()),
        &[("a", "draft", "one"), ("b", "draft", "two")],
    );
    let mut stopped = None;
    for work in (200..40_000u64).step_by(200) {
        let w2 = seeded(
            &gate_motif_removal(needs_successor_at_parent()),
            &[("a", "draft", "one"), ("b", "draft", "two")],
        );
        let rep = drive(
            &w2.fx.root(),
            &w2.goal,
            &intent(&w2.goal),
            &mut meter(work),
            budget(),
            8,
        )
        .unwrap();
        if rep.committed.len() == 1 && matches!(rep.outcome, DriveOutcome::Unfinished(_)) {
            stopped = Some((w2, rep.committed[0].child));
            break;
        }
    }
    let (w2, child) = stopped.expect("a budget stops after exactly one unit");
    drop(ww);
    // "Reopen": nothing in memory survives; HEAD is the committed child and a
    // fresh meter finishes the job with exactly one more unit.
    assert_eq!(current_base(&w2.fx.root()).unwrap(), child);
    let more = drive(
        &w2.fx.root(),
        &w2.goal,
        &intent(&w2.goal),
        &mut big(),
        budget(),
        8,
    )
    .unwrap();
    assert_eq!(more.committed.len(), 1);
    assert!(matches!(more.outcome, DriveOutcome::Satisfied(_)));
}

/// A consumed meter cannot be cloned: `Meter` has no `Clone`. Detected with
/// the inherent-vs-trait method probe (a negative bound does not compile).
#[test]
fn a_consumed_meter_cannot_be_cloned() {
    use std::marker::PhantomData;
    struct Probe<T>(PhantomData<T>);
    trait No {
        fn is_clone(&self) -> bool {
            false
        }
    }
    impl<T> No for Probe<T> {}
    impl<T: Clone> Probe<T> {
        fn is_clone(&self) -> bool {
            true
        }
    }
    assert!(
        Probe::<String>(PhantomData).is_clone(),
        "probe sees Clone types"
    );
    assert!(
        !Probe::<Meter>(PhantomData).is_clone(),
        "Meter is not Clone"
    );
}

#[test]
fn adoption_of_a_class_that_did_not_fire_at_its_base_is_refused() {
    // Two sources; at the base a foreign row already witnesses t2's head, so
    // only t1's class fires there. The historical log is genuine, but it does
    // not show t2's birth firing: adopting t2's class from it is refused.
    let w = mworld(&["t1", "t2"]);
    let root = w.fx.root();
    let goal = mgoal(
        &w,
        vec![credit_tgd(KeyPolicy::Skolem {
            prefix: "credit/".into(),
        })],
    );
    let p1 = publish(
        &root,
        w.p0,
        vec![add_credit("c-w", "t2", "mix")],
        "witness-t2",
    );
    let plain = mintent(&goal, vec![], vec![]);
    let Plot::Ready(at_p1) = mplan(&root, &goal, p1, &plain, &[]) else {
        panic!()
    };
    let log = doc_ref(&at_p1.migration.as_ref().unwrap().log).unwrap();
    let (_, b1) = rule_of(&goal, "t1");
    let (_, b2) = rule_of(&goal, "t2");
    let (ok, ok_ref) = adoption_doc(&goal, p1, log.clone(), b1, "c-1");
    let it = mintent(&goal, vec![], vec![ok_ref]);
    assert!(matches!(
        mplan(&root, &goal, p1, &it, &[ok]),
        Plot::Ready(_)
    ));
    let (bad, bad_ref) = adoption_doc(&goal, p1, log, b2, "c-2");
    let it_bad = mintent(&goal, vec![], vec![bad_ref]);
    let e = plot_with(&root, &goal, p1, &it_bad, &[bad], &mut big(), budget()).unwrap_err();
    assert!(format!("{e}").contains("did not fire"), "{e}");
}

// ---------------------------------------------------------------------------
// (with O) migration chase vs the independent restricted-chase oracle.
// The oracle's model is arrow-free with identical heads; its null identities
// are hashed over its own constraint document, so firing structure (not
// null digests) is compared.
// ---------------------------------------------------------------------------
mod oracle_cmp {
    use brix_csets_oracle::{
        chase::{self as oc, Rule},
        matcher::Inst,
        model as om,
    };
    pub fn k(rel: &str) -> om::Sort {
        om::Sort::Key(rel.into())
    }
    pub fn tracks(n: usize) -> Inst {
        Inst {
            rows: (1..=n)
                .map(|i| om::SymRow {
                    id: om::RowKey {
                        relation: "track".into(),
                        key: om::Value::Const(om::Const {
                            sort: k("track"),
                            text: format!("t{i}"),
                        }),
                    },
                    fields: Default::default(),
                })
                .collect(),
        }
    }
    pub fn label_rule() -> Rule {
        let body = om::Pattern {
            vars: [("t".to_owned(), k("track"))].into(),
            rows: [(
                "track".to_owned(),
                om::Atom {
                    relation: "track".into(),
                    key: om::Term::Var("t".into()),
                    fields: Default::default(),
                },
            )]
            .into(),
            tests: vec![],
        };
        let head = om::Pattern {
            vars: [("n".to_owned(), k("label"))].into(),
            rows: [(
                "label".to_owned(),
                om::Atom {
                    relation: "label".into(),
                    key: om::Term::Var("n".into()),
                    fields: [(
                        "name".to_owned(),
                        om::Term::Const(om::Const {
                            sort: om::Sort::Attr(om::Attr::Str),
                            text: "x".into(),
                        }),
                    )]
                    .into(),
                },
            )]
            .into(),
            tests: vec![],
        };
        Rule::new(body, head, [("n".to_owned(), k("label"))].into())
    }
    pub fn run(n: usize) -> (usize, usize) {
        let oc::Run::Saturated(t) = oc::chase(&tracks(n), &[label_rule()], 100) else {
            panic!("oracle exhausted")
        };
        let labels = t
            .target
            .rows
            .iter()
            .filter(|r| r.id.relation == "label")
            .count();
        (t.events.len(), labels)
    }
}

#[test]
fn oracle_agrees_on_migration_chase_firing_structure() {
    for n in 1..=4usize {
        let names: Vec<String> = (1..=n).map(|i| format!("t{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let w = mworld(&refs);
        let goal = mgoal(
            &w,
            vec![label_tgd(KeyPolicy::Skolem {
                prefix: "label/".into(),
            })],
        );
        let it = mintent(&goal, vec![], vec![]);
        let Plot::Ready(plan) = mplan(&w.fx.root(), &goal, w.p0, &it, &[]) else {
            panic!()
        };
        let ev = &plan.migration.as_ref().unwrap().log.events;
        let fires = ev
            .iter()
            .filter(|e| matches!(e, MEvent::Fire { .. }))
            .count();
        let sat = ev
            .iter()
            .filter(|e| matches!(e, MEvent::Satisfied { .. }))
            .count();
        let (o_fires, o_labels) = oracle_cmp::run(n);
        // Restricted chase: exactly the oracle's firings; every other trigger
        // is satisfied by the null row.
        assert_eq!(fires, o_fires, "firings for {n} sources");
        assert_eq!(fires + sat, n, "one event per trigger");
        // Production target: one added row per oracle label row.
        let added: usize = plan
            .steps
            .iter()
            .map(|s| {
                s.body
                    .rule
                    .right
                    .keys()
                    .filter(|i| i.relation == "label")
                    .count()
            })
            .sum();
        assert_eq!(added, o_labels, "label rows for {n} sources");
    }
}

// ---------------------------------------------------------------------------
// Direct tests of the standalone migration-log verifier.
// ---------------------------------------------------------------------------
use brix_kb::world::categorical::migrate_chase::{
    migrate_chase, verify_migrate_log, ChaseInput, MigrateLog,
};

fn vml_fixture(
    st: Vec<StTgd>,
    binds: Vec<MBind>,
) -> (Goal, Rows, Pin, Vec<MBind>, MigrateLog, Ref, MWorld) {
    let w = mworld(&["t1", "t2"]);
    let goal = mgoal(&w, st);
    let rows: Rows = ["t1", "t2"].iter().map(|t| track_row(t)).collect();
    let gref = doc_ref(&goal).unwrap();
    let input = ChaseInput {
        refutation_profile: goal.spec.refutation_profile,
        target_births: goal.spec.target_births,
        egd_order: goal.spec.egd_order,
        schema: &mc_schema(),
        st: &goal.spec.st,
        origin: &rows,
        dest: &rows,
        bindings: &binds,
        adoptions: &[],
        goal: gref.clone(),
        current: w.p0,
        constraints: brix_kb::world::categorical::migrate_constraints::Constraints::NONE,
        adoption_refs: &[],
    };
    let log = migrate_chase(&input, &mut big()).unwrap().log;
    let cur = w.p0;
    (goal, rows, cur, binds, log, gref, w)
}

fn vml(
    goal: &Goal,
    rows: &Rows,
    cur: Pin,
    binds: &[MBind],
    adopt: &[Ref],
    gref: &Ref,
    log: &MigrateLog,
) -> bool {
    let input = ChaseInput {
        refutation_profile: goal.spec.refutation_profile,
        target_births: goal.spec.target_births,
        egd_order: goal.spec.egd_order,
        schema: &mc_schema(),
        st: &goal.spec.st,
        origin: rows,
        dest: rows,
        bindings: binds,
        adoptions: &[],
        goal: gref.clone(),
        current: cur,
        constraints: brix_kb::world::categorical::migrate_constraints::Constraints::NONE,
        adoption_refs: adopt,
    };
    verify_migrate_log(&input, log, &mut big()).is_ok()
}

#[test]
fn verify_migrate_log_directly_accepts_genuine_and_rejects_every_tamper() {
    let skolem = credit_tgd(KeyPolicy::Skolem {
        prefix: "credit/".into(),
    });
    let (goal, rows, cur, binds, log, gref, _world) = vml_fixture(vec![skolem], vec![]);
    let ok = |l: &MigrateLog| vml(&goal, &rows, cur, &binds, &[], &gref, l);
    assert!(ok(&log), "genuine log is accepted");
    // Intent mismatches with otherwise identical events.
    let mut l = log.clone();
    l.goal = doc_ref(&goal.spec.st[0]).unwrap();
    assert!(!ok(&l), "goal");
    let mut l = log.clone();
    l.current.revision_seq += 1;
    assert!(!ok(&l), "current");
    let mut l = log.clone();
    l.adoptions = vec![gref.clone()];
    assert!(!ok(&l), "adoptions");
    // Padded, truncated, swapped.
    let mut l = log.clone();
    l.events.push(log.events[0].clone());
    assert!(!ok(&l), "padded past saturation");
    let mut l = log.clone();
    l.events.pop();
    assert!(!ok(&l), "truncated");
    let mut l = log.clone();
    l.events.swap(0, 1);
    assert!(!ok(&l), "swapped");
    // Kind and row tampered.
    let mut l = log.clone();
    if let MEvent::Fire { row, .. } = &mut l.events[0] {
        row.key = "credit/forged".into();
    }
    assert!(!ok(&l), "row");
    let mut l = log.clone();
    if let MEvent::Fire {
        rule,
        source,
        birth,
        row,
        ..
    } = l.events[0].clone()
    {
        l.events[0] = MEvent::Satisfied {
            rule,
            source,
            birth,
            witness: row,
        };
    }
    assert!(!ok(&l), "kind");
    // Bindings: same events, bindings listed in another order than the intent.
    let label = label_tgd(KeyPolicy::Operator);
    let r = label.id().unwrap();
    let b1 = bind_to("label", birth_of(r, "k", &id("track", "t1")).unwrap(), "q");
    let b2 = bind_to("label", birth_of(r, "k", &id("track", "t2")).unwrap(), "q");
    let mut sorted = vec![b1, b2];
    sorted.sort();
    let (g2, rows2, cur2, bs, log2, gref2, _world2) = vml_fixture(vec![label], sorted.clone());
    assert!(vml(&g2, &rows2, cur2, &bs, &[], &gref2, &log2));
    let mut swapped = sorted;
    swapped.reverse();
    assert!(
        !vml(&g2, &rows2, cur2, &swapped, &[], &gref2, &log2),
        "bindings"
    );
}

#[test]
fn review2_bound_key_lost_at_completion() {
    let w = mworld(&["t1"]);
    let root = w.fx.root();
    let goal = mgoal(&w, vec![credit_tgd(KeyPolicy::Operator)]);
    let (_, birth) = rule_of(&goal, "t1");
    let it = mintent(&goal, vec![bind_to("credit", birth, "chosen")], vec![]);
    let Plot::Ready(first) = mplan(&root, &goal, w.p0, &it, &[]) else {
        panic!()
    };
    assert!(first
        .steps
        .iter()
        .any(|s| s.body.rule.right.contains_key(&id("credit", "chosen"))));
    let q = publish(
        &root,
        w.p0,
        vec![add_credit("other", "t1", "mix")],
        "foreign",
    );
    let replot = plot_with(&root, &goal, q, &it, &[], &mut big(), budget());
    eprintln!("replot: {replot:?}");
    if let Ok(Run::Finished(Finish::Satisfied(check))) =
        check_goal_with(&root, &goal, q, &it, &[], &mut big())
    {
        let c = Completion {
            target: q,
            check: *check,
            adoption_docs: vec![],
        };
        assert!(
            verify_completion(&root, &goal, &it, q, &c, &mut big()).is_err(),
            "verified chosen despite only other existing"
        );
        panic!("bound completion must remain open");
    }
}

/// CQ-R2-2: an intent-less Finish certifies only its own supplied obligations;
/// it can never complete a named goal, while `execute_next` always publishes
/// its Finish bound to the goal.
#[test]
fn unbound_finish_never_completes_a_named_goal() {
    use brix_kb::world::categorical::execute::{check_goal_with, Completion};
    use brix_kb::world::categorical::plot::lower2;
    use brix_kb::world::transition_preview::proof_publication::v2::{
        finish_binding, FinishBinding,
    };
    let completion = |root: &std::path::Path, w: &World, q: Pin| {
        let Run::Finished(Finish::Satisfied(check)) =
            check_goal_with(root, &w.goal, q, &intent(&w.goal), &[], &mut big()).unwrap()
        else {
            panic!("goal not satisfied at {q:?}")
        };
        Completion {
            target: q,
            check: *check,
            adoption_docs: vec![],
        }
    };
    // Unbound: the obligations happen to equal the goal's, but no intent.
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let p = w.genesis_seeded;
    let plan = ready(&w, p);
    assert_eq!(plan.units.len(), 1);
    let spec = fin(finish_spec(&root, &w.goal, p, &mut big()).unwrap());
    let steps: Vec<_> = plan.units[0]
        .steps
        .iter()
        .flat_map(|id| lower2(plan.steps.iter().find(|s| s.id == id.0).unwrap()))
        .collect();
    let req = v2::preview_steps(
        &root,
        p,
        steps,
        "unbound",
        Purpose::Finish {
            spec,
            goal: Default::default(),
        },
        budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&root, &req, budget()).unwrap().child;
    assert_eq!(finish_binding(&root, q).unwrap(), FinishBinding::Unbound);
    let c = completion(&root, &w, q);
    assert!(
        verify_completion(&root, &w.goal, &intent(&w.goal), q, &c, &mut big()).is_err(),
        "an unbound finish completed a named goal"
    );
    // Bound: execute_next publishes with the retained intent.
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let p = w.genesis_seeded;
    let plan = ready(&w, p);
    let r = fin(execute_next(
        &root,
        &w.goal,
        &intent(&w.goal),
        p,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert_eq!(
        finish_binding(&root, r.child).unwrap(),
        FinishBinding::Goal(doc_ref(&w.goal).unwrap())
    );
    let c = completion(&root, &w, r.child);
    verify_completion(&root, &w.goal, &intent(&w.goal), r.child, &c, &mut big()).unwrap();
}

// ---------------------------------------------------------------------------
// Oracle plot / verify_plan on gate-driven and update plans (B30)
// ---------------------------------------------------------------------------

fn oracle_plan_for(
    op: &str,
    goal: &Goal,
    schema: &Schema,
    now: (Pin, &Rows),
    frame: &Rows,
    gates: serde_json::Value,
    plan: Option<serde_json::Value>,
) -> (serde_json::Value, i32) {
    use oracle_ops_support::{oracle, rows_json};
    use serde_json::json;
    let arr = |r: &Rows| rows_json(r)["rows"].clone();
    let mut inputs: Vec<(&str, &str, serde_json::Value)> = vec![
        (
            "goal",
            "brix.world.migration-goal@1",
            serde_json::to_value(goal).unwrap(),
        ),
        (
            "intent",
            "brix.oracle.intent@1",
            json!({"bindings": [], "adoption_refs": [], "adoptions": [],
                   "target": serde_json::to_value(now.0).unwrap()}),
        ),
        (
            "schema",
            "brix.oracle.schema@1",
            serde_json::to_value(schema).unwrap(),
        ),
        (
            "plan_inputs",
            "brix.oracle.plan@1",
            json!({"sources": [{"seq": goal.origin.revision_seq, "rows": arr(frame)}],
                   "frame": arr(frame), "now": arr(now.1), "gates": gates}),
        ),
    ];
    if let Some(p) = plan {
        inputs.push(("plan", "brix.world.migration-plan@1", p));
    }
    oracle(op, &inputs)
}

fn removal_gate(name: &str, formula: &Formula) -> serde_json::Value {
    serde_json::json!([{"name": name, "role": "authorization",
        "on": {"relation": "motif", "change": "remove"},
        "formula": serde_json::to_value(formula).unwrap()}])
}

#[test]
fn oracle_plot_and_verify_plan_agree_on_gate_driven_schedules() {
    use oracle_ops_support::result_of;
    type Case = (
        &'static str,
        Formula,
        Vec<(&'static str, &'static str, &'static str)>,
        usize,
    );
    let cases: Vec<Case> = vec![
        (
            "one use consumed at the parent",
            needs_a_use_at_parent(),
            vec![("a", "draft", "one")],
            1,
        ),
        (
            "two writes jointly consume the permission",
            needs_a_use_at_parent(),
            vec![("a", "draft", "one"), ("b", "draft", "two")],
            1,
        ),
        (
            "an enabling cut is needed",
            needs_successor_at_parent(),
            vec![("a", "draft", "one"), ("b", "draft", "two")],
            2,
        ),
    ];
    for (name, formula, uses, want_units) in cases {
        let w = seeded(&gate_motif_removal(formula.clone()), uses.as_slice());
        let root = w.fx.root();
        let now = w.genesis_seeded;
        let prod = ready(&w, now);
        assert_eq!(prod.units.len(), want_units, "{name}");
        let rows = scan_rows(&root, now);
        let gates = removal_gate("motif-removal", &formula);
        let call = |op: &str, gates: serde_json::Value, plan: Option<serde_json::Value>| {
            oracle_plan_for(op, &w.goal, &schema(), (now, &rows), &rows, gates, plan)
        };
        let (a, code) = call("plot", gates.clone(), None);
        assert_eq!(code, 0, "{name}: {a}");
        let r = result_of(&a);
        assert_eq!(r["outcome"], "ready", "{name}: {r}");
        assert_eq!(
            r["steps"],
            serde_json::to_value(&prod.steps).unwrap(),
            "{name}"
        );
        assert_eq!(
            r["edges"],
            serde_json::to_value(&prod.edges).unwrap(),
            "{name}"
        );
        assert_eq!(
            r["units"],
            serde_json::to_value(&prod.units).unwrap(),
            "{name}"
        );
        let plan_json = serde_json::to_value(&prod).unwrap();
        let (a, _) = call("verify_plan", gates.clone(), Some(plan_json.clone()));
        assert_eq!(result_of(&a)["verified"], true, "{name}: {a}");
        // Without the gate the schedule collapses, so the gated plan is no
        // longer the canonical one when it needs more than one unit.
        let (a, _) = call("plot", serde_json::json!([]), None);
        assert_eq!(
            result_of(&a)["units"].as_array().unwrap().len(),
            1,
            "{name}"
        );
        if want_units == 2 {
            let (a, _) = call(
                "verify_plan",
                serde_json::json!([]),
                Some(plan_json.clone()),
            );
            assert_eq!(a["status"], "refused", "{name}: {a}");
            // One merged unit with consistent digests fails the gate at its parent.
            let mut t = plan_json.clone();
            let all: Vec<_> = prod.units.iter().flat_map(|u| u.steps.clone()).collect();
            t["units"] = serde_json::json!([{
                "steps": all.iter().map(|d| d.0.to_hex()).collect::<Vec<_>>(),
                "before": prod.units[0].before.0.to_hex(),
                "after": prod.units[1].after.0.to_hex(),
            }]);
            let (a, _) = call("verify_plan", gates.clone(), Some(t));
            let want = brix_csets_oracle::model::hex(&brix_csets_oracle::model::doc_digest(
                "brix.oracle.refusal@1",
                &oracle_ops_support::oj(&serde_json::json!({
                    "refusal": "unit_gate_or_application_fails",
                    "detail": {"unit": 0, "reason": "gate `motif-removal` is violated"}})),
            ));
            assert_eq!(a["witness"]["digest"], want, "{name}: {a}");
        }
    }
    // A gate nothing can satisfy: production blocks, and so does the oracle.
    let w = seeded(&grant_gated(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let rows = scan_rows(&root, w.genesis_seeded);
    let Plot::Blocked { .. } =
        fin(plot(&root, &w.goal, w.genesis_seeded, &[], &mut big(), budget()).unwrap())
    else {
        panic!("a retirement needing an absent grant row cannot be scheduled")
    };
    let granted = Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "g".into() },
                arrows: vec![],
                field: "for_row".into(),
            },
            rhs: PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        }),
    };
    let (a, code) = oracle_plan_for(
        "plot",
        &w.goal,
        &schema(),
        (w.genesis_seeded, &rows),
        &rows,
        removal_gate("needs-grant", &granted),
        None,
    );
    assert_eq!(code, 0, "{a}");
    assert_eq!(result_of(&a)["outcome"], "blocked", "{a}");
}

#[test]
fn oracle_plot_and_verify_plan_agree_on_a_same_key_update_plan() {
    use oracle_ops_support::result_of;
    let (fx, goal, p) = pc_world(Grant::Permit);
    let root = fx.root();
    let plan = match fin(plot(&root, &goal, p, &[], &mut big(), budget()).unwrap()) {
        Plot::Ready(plan) => plan,
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(plan
        .steps
        .iter()
        .any(|s| s.body.kind == brix_kb::world::categorical::plot::StepKind::Update));
    let rows = scan_rows(&root, p);
    let call = |op: &str, plan: Option<serde_json::Value>| {
        oracle_plan_for(
            op,
            &goal,
            &pc_schema(),
            (p, &rows),
            &rows,
            serde_json::json!([]),
            plan,
        )
    };
    let (a, code) = call("plot", None);
    assert_eq!(code, 0, "{a}");
    let r = result_of(&a);
    assert_eq!(r["outcome"], "ready", "{r}");
    assert_eq!(r["steps"], serde_json::to_value(&plan.steps).unwrap());
    assert_eq!(r["edges"], serde_json::to_value(&plan.edges).unwrap());
    assert_eq!(r["units"], serde_json::to_value(&plan.units).unwrap());
    let (a, _) = call("verify_plan", Some(serde_json::to_value(&plan).unwrap()));
    assert_eq!(result_of(&a)["verified"], true, "{a}");
    // A re-kinded edge or a dropped step is refused.
    let mut t = serde_json::to_value(&plan).unwrap();
    t["steps"].as_array_mut().unwrap().remove(0);
    let (a, _) = call("verify_plan", Some(t));
    assert_eq!(a["status"], "refused", "{a}");
}

/// The oracle planner and production `diff_steps` on one hand-built ground
/// target: two heights under one owner, a coalesced producer pair and a
/// producer that owns another step, so the strict-height grouping, the Arrow
/// edges, the Because edges and the unit order are all exercised.
#[test]
fn oracle_plot_agrees_with_diff_steps_on_heights_owners_and_because_edges() {
    use brix_csets_oracle::gate::GSchema;
    use brix_csets_oracle::json::canon;
    use brix_csets_oracle::matcher::Work;
    use brix_csets_oracle::plan::{plot, MigOut, PlanIn, PlotOut};
    use oracle_ops_support::oj;
    use serde_json::json;
    let s = pc_schema();
    let rows: Rows = Rows::from([
        (id("parent", "p"), fields(&[("label", "x")])),
        (id("parent", "q"), fields(&[("label", "y")])),
        (id("child", "c"), fields(&[("parent", "p")])),
    ]);
    // Event 0 produces p and c; event 1 also produces c and alone produces q.
    let producers = BTreeMap::from([
        (id("parent", "p"), BTreeSet::from([0u64])),
        (id("child", "c"), BTreeSet::from([0u64, 1])),
        (id("parent", "q"), BTreeSet::from([1u64])),
    ]);
    let g = diff_steps(
        &s,
        &Rows::new(),
        &GroundTarget {
            rows: rows.clone(),
            producers: producers.clone(),
        },
        &mut big(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(g.steps.len(), 3, "heights split the owner-0 rows");
    assert!(g.edges.iter().any(|e| e.kind == EdgeKind::Arrow));
    assert!(g.edges.iter().any(|e| e.kind == EdgeKind::Because));
    let Schedule::Found(units) = schedule(&g, &mut AcceptAll, &mut big()) else {
        panic!()
    };
    // The oracle.
    let ground = |r: &Rows| -> brix_csets_oracle::dpo::GRows {
        r.iter()
            .map(|(i, f)| ((i.relation.clone(), i.key.clone()), f.clone()))
            .collect()
    };
    let zero = "0".repeat(64);
    let goal = oj(
        &json!({"origin": {"manifest_digest": zero, "revision_seq": 1, "revision_digest": zero},
        "spec": {}}),
    );
    let schema = GSchema::decode(&oj(&serde_json::to_value(&s).unwrap())).unwrap();
    let inp = PlanIn {
        policy: None,
        schema: &schema,
        goal: &goal,
        sources: vec![(1, ground(&Rows::new()))],
        frame: ground(&Rows::new()),
        now: ground(&Rows::new()),
        gates: vec![],
        final_check: None,
        mig: Some(MigOut {
            demanded: rows
                .iter()
                .map(|(i, f)| {
                    (
                        (i.relation.clone(), i.key.clone()),
                        f.clone(),
                        producers[i].clone(),
                    )
                })
                .collect(),
            denied: 0,
            clash: None,
            open: 0,
            conflicts: vec![],
        }),
    };
    let PlotOut::Ready(plan) = plot(&inp, &mut Work::unbounded()).unwrap() else {
        panic!("expected a plan")
    };
    let wire = |j: &brix_csets_oracle::json::J| -> serde_json::Value {
        serde_json::from_slice(&canon(j)).unwrap()
    };
    assert_eq!(
        wire(&plan.steps_j()),
        serde_json::to_value(&g.steps).unwrap()
    );
    assert_eq!(
        wire(&plan.edges_j()),
        serde_json::to_value(&g.edges).unwrap()
    );
    assert_eq!(
        plan.units
            .iter()
            .map(|u| u.steps.clone())
            .collect::<Vec<_>>(),
        units
    );
}

#[test]
fn review3_completion_keeps_published_bindings() {
    let w = mworld(&["t1"]);
    let root = w.fx.root();
    let goal = mgoal(&w, vec![credit_tgd(KeyPolicy::Operator)]);
    let (_, birth) = rule_of(&goal, "t1");
    let original = mintent(&goal, vec![bind_to("credit", birth, "chosen")], vec![]);
    let Plot::Ready(p) = mplan(&root, &goal, w.p0, &original, &[]) else {
        panic!()
    };
    let receipt =
        fin(execute_next(&root, &goal, &original, w.p0, &p, &mut big(), budget()).unwrap());
    let q = receipt.child;
    let valid = |want: &BoundIntent| {
        let Ok(Run::Finished(Finish::Satisfied(check))) =
            check_goal_with(&root, &goal, q, want, &[], &mut big())
        else {
            return false;
        };
        let c = Completion {
            target: q,
            check: *check,
            adoption_docs: vec![],
        };
        matches!(
            verify_completion(&root, &goal, want, q, &c, &mut big()),
            Ok(Run::Finished(_))
        )
    };
    assert!(valid(&original));
    assert!(
        !valid(&mintent(&goal, vec![], vec![])),
        "verified two distinct intents at one bound Finish, including one with no assignment"
    );
}

#[test]
fn review3_binding_order_and_expected_intent() {
    let w = mworld(&["t1", "t2"]);
    let root = w.fx.root();
    let g = mgoal(&w, vec![credit_tgd(KeyPolicy::Operator)]);
    let mut bindings = vec![
        bind_to("credit", rule_of(&g, "t1").1, "a"),
        bind_to("credit", rule_of(&g, "t2").1, "b"),
    ];
    bindings.sort();
    let a = mintent(&g, bindings.clone(), vec![]);
    bindings.reverse();
    let b = mintent(&g, bindings, vec![]);
    let Plot::Ready(p) = mplan(&root, &g, w.p0, &a, &[]) else {
        panic!()
    };
    fin(verify_plan(&root, &g, &a, w.p0, &p, &mut big(), budget()).unwrap());
    // Bindings are a Vec. Check reproducibility for the same input and
    // ensure a different plan cannot be passed under the first expectation.
    let Plot::Ready(again) = mplan(&root, &g, w.p0, &a, &[]) else {
        panic!()
    };
    assert_eq!(p.id().unwrap(), again.id().unwrap());
    if let Ok(Run::Finished(Plot::Ready(q))) =
        plot_with(&root, &g, w.p0, &b, &[], &mut big(), budget())
    {
        fin(verify_plan(&root, &g, &b, w.p0, &q, &mut big(), budget()).unwrap());
        if p.id().unwrap() != q.id().unwrap() {
            assert!(verify_plan(&root, &g, &a, w.p0, &q, &mut big(), budget()).is_err());
        }
    }
    let mut dup = a.clone();
    dup.bindings.push(dup.bindings[0].clone());
    assert!(plot_with(&root, &g, w.p0, &dup, &[], &mut big(), budget()).is_err());
}

// ---------------------------------------------------------------------------
// A stopped run reports what it already knows.
// ---------------------------------------------------------------------------

/// Run once with room to spare, then under smaller and smaller budgets in each
/// dimension. Every finishing run gives the same answer; every stop is returned
/// after checking that it names unexamined work and survives the codec.
fn sweep<T: std::fmt::Debug>(run: impl Fn(&mut Meter) -> Run<T>) -> (T, Vec<Stop>) {
    let mut full = big();
    let done = fin(run(&mut full));
    let used = *full.used();
    let want = format!("{done:?}");
    let mut stops = Vec::new();
    for dim in 0..4 {
        let need = [used.work, used.bytes, used.matches, used.attempts][dim];
        let step = (need / 120).max(1);
        let samples = (0..=need)
            .step_by(step as usize)
            .chain(need.saturating_sub(24)..=need);
        for n in samples {
            let mut caps = *big().limits();
            *[
                &mut caps.work,
                &mut caps.bytes,
                &mut caps.matches,
                &mut caps.attempts,
            ][dim] = n;
            match run(&mut Meter::new(caps)) {
                Run::Finished(value) => assert_eq!(format!("{value:?}"), want),
                Run::Unfinished(stop) => {
                    assert!(!stop.unsearched.is_empty(), "{stop:?}");
                    let bytes = canonical_json(&stop).unwrap();
                    let read: Stop = decode_canonical(&bytes, &WireLimits::V1).unwrap();
                    assert_eq!(read, stop);
                    stops.push(stop);
                }
            }
        }
    }
    (done, stops)
}

/// What one retained `draft` use of song one owes after the rewire. The
/// successor key is the generated one the finish check names.
fn successor_of(w: &World, source: &str, song: &str) -> (Obligation, String) {
    let Finish::Remaining(items) =
        fin(check_goal(&w.fx.root(), &w.goal, w.genesis_seeded, &[], &mut big()).unwrap())
    else {
        panic!("nothing has run yet")
    };
    let key = items
        .iter()
        .find_map(|i| i.item.strip_prefix("successor:use/"))
        .expect("a successor item")
        .to_owned();
    let owed = Obligation::Successor {
        old: SourceRow {
            pin: w.goal.origin,
            id: id("use", source),
        },
        required: Head {
            exists: BTreeMap::new(),
            rows: BTreeMap::from([(
                "successor".into(),
                Atom {
                    relation: "use".into(),
                    key: Term::Const(Const::key("use", key.clone())),
                    fields: BTreeMap::from([
                        (
                            "motif".into(),
                            Term::Const(Const::key("motif", "canonical")),
                        ),
                        ("song".into(), Term::Const(Const::key("song", song))),
                    ]),
                },
            )]),
        },
    };
    (owed, key)
}

fn row_key(relation: &str, key: &str) -> RowKey {
    RowKey {
        relation: relation.into(),
        key: Value::Const(Const::key(relation, key)),
    }
}

#[test]
fn an_interrupted_finish_check_reports_what_it_judged_unsatisfied() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let (successor, _) = successor_of(&w, "a", "one");
    let gone = publish(
        &root,
        w.genesis_seeded,
        vec![del_use("unrelated", "canonical", "one")],
        "del",
    );
    let dangling = Obligation::Dangling {
        row: row_key("use", "a"),
        field: "motif".into(),
        target: row_key("motif", "draft"),
    };
    let expected = vec![
        successor.clone(),
        dangling.clone(),
        Obligation::Frame(SourceRow {
            pin: w.goal.dest_origin,
            id: id("use", "unrelated"),
        }),
        Obligation::Retire(id("motif", "draft")),
        Obligation::Retire(id("use", "a")),
    ];
    let (_, stops) = sweep(|m| check_goal(&root, &w.goal, gone, &[], m).unwrap());
    for stop in &stops {
        for o in &stop.outstanding {
            assert!(expected.contains(o), "unexpected {o:?}");
        }
    }
    assert!(stops.iter().any(|s| s.outstanding == expected));
    // Each fact appears as soon as it is known, not only with the last one.
    assert!(stops.iter().any(|s| s.outstanding == expected[..1]));
    assert!(stops.iter().any(|s| s.outstanding == expected[..2]));
}

#[test]
fn every_migration_entry_point_keeps_the_retained_successor_on_a_stop() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let (successor, _) = successor_of(&w, "a", "one");
    let pin = w.genesis_seeded;
    let bound = intent(&w.goal);
    let plan = ready(&w, pin);
    let kept = |name: &str, stops: Vec<Stop>| {
        assert!(
            stops.iter().any(|s| s.outstanding.contains(&successor)),
            "{name}"
        );
    };
    kept(
        "plot",
        sweep(|m| plot(&root, &w.goal, pin, &[], m, budget()).unwrap()).1,
    );
    kept(
        "verify_plan",
        sweep(
            |m| match verify_plan(&root, &w.goal, &bound, pin, &plan, m, budget()).unwrap() {
                Run::Finished(_) => Run::Finished(()),
                Run::Unfinished(stop) => Run::Unfinished(stop),
            },
        )
        .1,
    );
    // Publication moves the head, so only budgets that stop short are tried.
    let mut full = big();
    fin(verify_plan(&root, &w.goal, &bound, pin, &plan, &mut full, budget()).unwrap());
    let need = full.used().work;
    let mut stops = Vec::new();
    for work in (0..need).step_by((need / 60).max(1) as usize) {
        match execute_next(
            &root,
            &w.goal,
            &bound,
            pin,
            &plan,
            &mut meter(work),
            budget(),
        )
        .unwrap()
        {
            Run::Unfinished(stop) => stops.push(stop),
            Run::Finished(_) => break,
        }
    }
    assert_eq!(current_base(&root).unwrap(), pin);
    kept("execute_next", stops);
}

#[test]
fn a_stop_after_the_sources_are_read_keeps_the_successor_in_every_replay() {
    use brix_kb::world::categorical::execute::{derive_finish, verify_migration_log};
    use brix_kb::world::categorical::migrate_chase::{HeadVal, KeyPolicy, StTgd};
    use brix_kb::world::categorical::migrate_constraints::{Denial, PAtom, PTerm};
    // A target constraint makes the constraint phase run after the retained
    // sources are read, so there is work left to interrupt.
    let mut w = seeded(&permissive(), &[("a", "draft", "one")]);
    w.goal.spec.st = vec![StTgd {
        name: "note".into(),
        source_relation: "song".into(),
        head_relation: "grant".into(),
        slot: "k".into(),
        key: KeyPolicy::Source { field: None },
        fields: BTreeMap::from([("for_row".into(), HeadVal::SourceKey)]),
    }];
    w.goal.spec.denials = vec![Denial {
        name: "no-absent-motif".into(),
        body: vec![PAtom {
            relation: "motif".into(),
            key: PTerm::Const {
                value: "absent".into(),
            },
            fields: BTreeMap::new(),
        }],
    }];
    let root = w.fx.root();
    let (successor, _) = successor_of(&w, "a", "one");
    let pin = w.genesis_seeded;
    let bound = intent(&w.goal);
    let plan = ready(&w, pin);
    let log = plan
        .migration
        .as_ref()
        .expect("a constraint log")
        .log
        .clone();
    let kept = |name: &str, stops: Vec<Stop>| {
        assert!(
            stops.iter().any(|s| s.outstanding.contains(&successor)),
            "{name}"
        );
    };
    kept(
        "finish_spec",
        sweep(|m| finish_spec(&root, &w.goal, pin, m).unwrap()).1,
    );
    kept(
        "derive_finish",
        sweep(|m| derive_finish(&root, &w.goal, pin, &bound, &[], m).unwrap()).1,
    );
    kept(
        "verify_migration_log",
        sweep(|m| verify_migration_log(&root, &w.goal, &bound, pin, &log, &[], m).unwrap()).1,
    );
}

/// The byte budget one short of what `verify_plan` needs stops at its last
/// charge, after the plan has been derived again.
#[test]
fn a_stop_at_the_last_charge_of_a_replay_still_carries_the_successor() {
    let w = seeded(&permissive(), &[("a", "draft", "one")]);
    let root = w.fx.root();
    let (successor, _) = successor_of(&w, "a", "one");
    let pin = w.genesis_seeded;
    let bound = intent(&w.goal);
    let plan = ready(&w, pin);
    let mut full = big();
    fin(verify_plan(&root, &w.goal, &bound, pin, &plan, &mut full, budget()).unwrap());
    let short = || {
        let mut caps = *big().limits();
        caps.bytes = full.used().bytes - 1;
        Meter::new(caps)
    };
    let Run::Unfinished(stop) =
        verify_plan(&root, &w.goal, &bound, pin, &plan, &mut short(), budget()).unwrap()
    else {
        panic!("one byte short must stop")
    };
    assert_eq!(stop.outstanding, std::slice::from_ref(&successor));
    let Run::Unfinished(stop) =
        execute_next(&root, &w.goal, &bound, pin, &plan, &mut short(), budget()).unwrap()
    else {
        panic!("one byte short must stop")
    };
    assert_eq!(stop.outstanding, std::slice::from_ref(&successor));
    assert_eq!(current_base(&root).unwrap(), pin);
}
