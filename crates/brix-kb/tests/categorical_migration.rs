//! Lane E acceptance: general plot / verify / execute / replan (F3).
use brix_kb::world::categorical::execute::{
    check_goal, drive, execute_next, plot, verify_completion, verify_plan, BoundIntent,
    DriveOutcome, Finish, Plan, Plot,
};
use brix_kb::world::categorical::plot::{heights, Blocker, Goal, MigrationSpec, Rewire};
use brix_kb::world::transition_contract::{doc_ref, Limit, Meter, MeterLimits, Pin, Run};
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
        self.0.join("world")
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
        GateV2 {
            on: GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            role: ProofGateRole::Authorization,
            formula: granted,
            limits: limits(),
        },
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
        spec: MigrationSpec {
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
        spec: MigrationSpec {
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
        GateV2 {
            on: GateOn::Row {
                relation: "motif".into(),
                change: Change::Remove,
            },
            role: ProofGateRole::Authorization,
            formula,
            limits: limits(),
        },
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
    fn trial(&mut self, _: &(), _: &[Rule], _: bool) -> Result<Trial<()>, SimError> {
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
    // H: same sources, destination frame derived at q: the deletion is accepted.
    let h = Goal {
        dest_origin: q,
        ..w.goal.clone()
    };
    assert_ne!(doc_ref(&h).unwrap(), doc_ref(&w.goal).unwrap());
    let rep = drive(&root, &h, &intent(&h), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    // Verified zero-step satisfaction for H, still blocked for G at the same pin.
    assert!(matches!(
        fin(plot(&root, &h, head, &[], &mut big(), budget()).unwrap()),
        Plot::Satisfied(_)
    ));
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
        Purpose::Finish { spec: spec.clone() },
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
        GateV2 {
            on: GateOn::EveryUnit,
            role: ProofGateRole::Integrity,
            formula: inv,
            limits: limits(),
        },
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
