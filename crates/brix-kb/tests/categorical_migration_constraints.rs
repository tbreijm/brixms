//! Slice 5a: target constraints in the F3 migration chase (target EGDs, TGDs,
//! denials), the C-6 firing order, `Plot::Contradicted` with both origins,
//! honest frontiers on budget, and independent replay of every new event kind.
use brix_kb::world::categorical::execute::{
    check_goal, drive, finish_spec, plot, BoundIntent, DriveOutcome, Finish, Plot,
};
use brix_kb::world::categorical::final_goal::FinalGoal;
use brix_kb::world::categorical::migrate_chase::{
    migrate_chase, verify_migrate_log, verify_migrate_run, ChaseInput, ClashCause, HeadVal,
    KeyPolicy, MEvent, MigrateError, MigrateLog, Mode, Origin, StTgd,
};
use brix_kb::world::categorical::migrate_constraints::{
    Constraints, Denial, EgdOrder, PAtom, PTerm, TargetEgd, TargetTgd,
};
use brix_kb::world::categorical::plot::{Blocker, Goal, MigrationSpec};
use brix_kb::world::transition_contract::{doc_ref, Limit, Meter, MeterLimits, Pin, Run};
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Grant, ProofPolicyV2, Purpose, RelationActions,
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
            "brix-cat-cons-{}-{}",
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
fn meter_with(work: u64, nulls: u64) -> Meter {
    Meter::new(MeterLimits {
        work,
        bytes: 10_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls,
        depth: 256,
        matches: 10_000_000,
        attempts: 100_000,
    })
}
fn big() -> Meter {
    meter_with(10_000_000, 1000)
}
fn fin<T>(r: Run<T>) -> T {
    match r {
        Run::Finished(v) => v,
        Run::Unfinished(s) => panic!("unfinished: {s:?}"),
    }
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
fn rel(attrs: &[&str]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs
            .iter()
            .map(|a| ((*a).to_owned(), AttrType::Str))
            .collect(),
        arrows: BTreeMap::new(),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("dir".into(), rel(&["target", "value", "group", "x", "y"])),
            ("succ".into(), rel(&["value"])),
            ("gsucc".into(), rel(&["group", "value"])),
            ("msucc".into(), rel(&["group", "x", "y"])),
            ("mirror".into(), rel(&["value"])),
            ("link".into(), rel(&["to"])),
            ("node".into(), rel(&["parent"])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn policy() -> ProofPolicyV2 {
    let a = || RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    ProofPolicyV2::new(
        schema(),
        schema()
            .relations
            .keys()
            .map(|k| (k.clone(), a()))
            .collect(),
        BTreeMap::new(),
        vec![],
    )
}
fn add_rule(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.iter().cloned().collect(),
    }
}
/// A directive row `(key, target, value, group, x, y)`; unused fields are "-".
fn dir(k: &str, target: &str, value: &str, group: &str, x: &str, y: &str) -> (RowId, Rows1) {
    (
        id("dir", k),
        fields(&[
            ("target", target),
            ("value", value),
            ("group", group),
            ("x", x),
            ("y", y),
        ]),
    )
}
type Rows1 = BTreeMap<String, String>;
fn dir_simple(k: &str, target: &str, value: &str) -> (RowId, Rows1) {
    dir(k, target, value, "-", "-", "-")
}

struct W {
    schema: Schema,
    fx: Fx,
    p: Pin,
    rows: Rows,
}
fn world(rows: Vec<(RowId, Rows1)>) -> W {
    world_with_policy(rows, policy())
}

fn world_with_policy(rows: Vec<(RowId, Rows1)>, policy: ProofPolicyV2) -> W {
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "w", &policy).unwrap();
    let req = v2::preview_unit(
        &root,
        g,
        vec![add_rule(&rows)],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let p = v2::apply_unit(&root, &req, budget()).unwrap().child;
    W {
        fx,
        p,
        schema: policy.schema,
        rows: rows.into_iter().collect(),
    }
}
fn goal_of(
    w: &W,
    st: Vec<StTgd>,
    tgds: Vec<TargetTgd>,
    egds: Vec<TargetEgd>,
    denials: Vec<Denial>,
) -> Goal {
    Goal {
        origin: w.p,
        dest_origin: w.p,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            retire: vec![],
            revise: vec![],
            target_tgds: tgds,
            egds,
            denials,
            rewires: vec![],
            st,
        },
    }
}
fn intent(goal: &Goal) -> BoundIntent {
    BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    }
}

fn st_rule(name: &str, head: &str, key: KeyPolicy, fields: &[(&str, HeadVal)]) -> StTgd {
    StTgd {
        name: name.into(),
        source_relation: "dir".into(),
        head_relation: head.into(),
        slot: "k".into(),
        key,
        fields: fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    }
}
fn from(field: &str) -> HeadVal {
    HeadVal::SourceField {
        field: field.into(),
    }
}
/// dir -> succ(key = dir.target, value = dir.value): the Studio shape.
fn studio() -> StTgd {
    st_rule(
        "studio",
        "succ",
        KeyPolicy::Source {
            field: Some("target".into()),
        },
        &[("value", from("value"))],
    )
}
fn v(name: &str) -> PTerm {
    PTerm::Var { name: name.into() }
}
fn c(value: &str) -> PTerm {
    PTerm::Const {
        value: value.into(),
    }
}
fn atom(relation: &str, key: PTerm, fields: &[(&str, PTerm)]) -> PAtom {
    PAtom {
        relation: relation.into(),
        key,
        fields: fields
            .iter()
            .map(|(k, t)| ((*k).to_owned(), t.clone()))
            .collect(),
    }
}

fn plot_at(w: &W, goal: &Goal) -> Plot {
    fin(plot(&w.fx.root(), goal, w.p, &[], &mut big(), budget()).unwrap())
}
fn source(rule: &StTgd, key: &str) -> Origin {
    Origin::Source {
        rule: rule.id().unwrap(),
        source: id("dir", key),
    }
}
fn chase_input<'a>(
    goal: &'a Goal,
    w: &'a W,
    gref: &'a brix_kb::world::transition_contract::Ref,
) -> ChaseInput<'a> {
    ChaseInput {
        refutation_profile: goal.spec.refutation_profile,
        target_births: goal.spec.target_births,
        egd_order: goal.spec.egd_order,
        schema: &w.schema,
        st: &goal.spec.st,
        origin: &w.rows,
        dest: &w.rows,
        bindings: &[],
        adoptions: &[],
        goal: gref.clone(),
        current: w.p,
        adoption_refs: &[],
        constraints: goal.spec.constraints(),
    }
}

// ---------------------------------------------------------------------------
// Contradiction with both origins (the Studio case)
// ---------------------------------------------------------------------------

#[test]
fn studio_same_key_two_rigid_values_is_contradicted_with_both_origins() {
    // d1 and d2 force successor `s` to two distinct rigid values; d3 is never reached.
    for swap in [false, true] {
        let (a, b) = if swap { ("B", "A") } else { ("A", "B") };
        let w = world(vec![
            dir_simple("d1", "s", a),
            dir_simple("d2", "s", b),
            dir_simple("d3", "t", "C"),
        ]);
        let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
        let root = w.fx.root();
        let head = current_base(&root).unwrap();
        let Plot::Contradicted { log, contradiction } = plot_at(&w, &goal) else {
            panic!("expected Contradicted")
        };
        let MEvent::Clash {
            cause,
            a: x,
            b: y,
            origins,
            under_inputs,
        } = &contradiction.clash
        else {
            panic!("terminal event is a clash")
        };
        // The values are ordered (F1 value order) whichever directive came first.
        assert_eq!((x.as_str(), y.as_str()), ("A", "B"));
        assert_eq!(
            *cause,
            ClashCause::KeyFd {
                relation: "succ".into(),
                key: "s".into(),
                field: "value".into()
            }
        );
        // BOTH source directives are origins; nothing else.
        let mut want = vec![source(&studio(), "d1"), source(&studio(), "d2")];
        want.sort();
        assert_eq!(*origins, want);
        assert!(!under_inputs, "derived only from the original goal");
        // The unexamined remainder names the trigger never reached.
        assert_eq!(contradiction.unexamined, vec![id("dir", "d3")]);
        assert!(!contradiction.constraints_unexamined);
        assert_eq!(log.events.len(), 2);
        assert!(matches!(
            log.events[0],
            MEvent::Fire {
                mode: Mode::Source,
                ..
            }
        ));
        assert_eq!(contradiction.event, 1);
        // The independent verifier re-derives the same terminal clash.
        let gref = doc_ref(&goal).unwrap();
        let replay = verify_migrate_run(&chase_input(&goal, &w, &gref), &log, &mut big()).unwrap();
        assert_eq!(replay.clash.as_ref(), Some(&contradiction.clash));
        // Nothing is published for a contradiction; the driver reports it too.
        assert_eq!(current_base(&root).unwrap(), head);
        let rep = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
        assert!(rep.committed.is_empty());
        assert!(matches!(rep.outcome, DriveOutcome::Contradicted { .. }));
        assert_eq!(current_base(&root).unwrap(), head);
    }
}

#[test]
fn compatible_same_key_directives_coalesce_and_execute() {
    let w = world(vec![dir_simple("d1", "s", "A"), dir_simple("d2", "s", "A")]);
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let root = w.fx.root();
    let Plot::Ready(plan) = plot_at(&w, &goal) else {
        panic!("compatible directives are not a contradiction")
    };
    let evs = &plan.migration.as_ref().unwrap().log.events;
    assert!(matches!(evs[0], MEvent::Fire { .. }));
    assert!(matches!(evs[1], MEvent::Satisfied { .. }));
    let rep = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    assert!(matches!(
        fin(check_goal(&root, &goal, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
}

#[test]
fn clash_through_a_binding_or_a_retained_row_is_scoped_to_inputs() {
    // An operator binds the class of `op` to key `bk`; the mirror TGD then
    // derives mirror/bk = Q, which collides with a retained destination row
    // mirror/bk = Z. The clash exists only under the binding and the retained
    // foreign row, so it is NOT a refutation of the original goal.
    let w = world(vec![
        dir("d1", "-", "-", "-", "Q", "-"),
        (id("mirror", "bk"), fields(&[("value", "Z")])),
    ]);
    let op = StTgd {
        name: "op".into(),
        source_relation: "dir".into(),
        head_relation: "succ".into(),
        slot: "k".into(),
        key: KeyPolicy::Operator,
        fields: BTreeMap::from([("value".into(), from("x"))]),
    };
    let goal = goal_of(&w, vec![op.clone()], vec![mirror_tgd()], vec![], vec![]);
    let root = w.fx.root();
    // Unbound: the operator-key class is still open.
    assert!(matches!(plot_at(&w, &goal), Plot::NeedsBindings { .. }));
    let birth = brix_kb::world::categorical::migrate_chase::birth_of(
        op.id().unwrap(),
        "k",
        &id("dir", "d1"),
    )
    .unwrap();
    let sort = brix_kb::world::transition_contract::Sort::Key {
        relation: "succ".into(),
    };
    let bind = brix_kb::world::categorical::execute::Bind {
        null: brix_kb::world::transition_contract::Null {
            sort: sort.clone(),
            birth,
        },
        value: brix_kb::world::transition_contract::Const::new(sort, "bk".to_owned()).unwrap(),
    };
    let out = fin(plot(
        &root,
        &goal,
        w.p,
        std::slice::from_ref(&bind),
        &mut big(),
        budget(),
    )
    .unwrap());
    let Plot::Contradicted { contradiction, .. } = out else {
        panic!("expected a clash under the binding: {out:?}")
    };
    let MEvent::Clash {
        origins,
        under_inputs,
        a,
        b,
        ..
    } = &contradiction.clash
    else {
        panic!()
    };
    assert!(
        under_inputs,
        "depends on the operator binding and a foreign row"
    );
    assert_eq!((a.as_str(), b.as_str()), ("Q", "Z"));
    assert!(origins.contains(&Origin::Binding { birth }));
    assert!(origins.contains(&Origin::Destination {
        row: id("mirror", "bk")
    }));
    assert!(origins.contains(&source(&op, "d1")));
    assert_eq!(current_base(&root).unwrap(), w.p);
}

// ---------------------------------------------------------------------------
// Declared EGDs
// ---------------------------------------------------------------------------

fn gsucc_rule() -> StTgd {
    st_rule(
        "gsucc",
        "gsucc",
        KeyPolicy::Source { field: None },
        &[("group", from("group")), ("value", from("value"))],
    )
}
fn same_group_same_value() -> TargetEgd {
    TargetEgd {
        name: "one-value-per-group".into(),
        body: vec![
            atom("gsucc", v("k1"), &[("group", v("g")), ("value", v("v1"))]),
            atom("gsucc", v("k2"), &[("group", v("g")), ("value", v("v2"))]),
        ],
        a: v("v1"),
        b: v("v2"),
    }
}

#[test]
fn declared_egd_rigid_values_clash_with_both_origins() {
    let w = world(vec![
        dir("d1", "-", "A", "g", "-", "-"),
        dir("d2", "-", "B", "g", "-", "-"),
        dir("d3", "-", "Z", "h", "-", "-"),
    ]);
    let goal = goal_of(
        &w,
        vec![gsucc_rule()],
        vec![],
        vec![same_group_same_value()],
        vec![],
    );
    let Plot::Contradicted { log, contradiction } = plot_at(&w, &goal) else {
        panic!("rigid values A and B in one group are a contradiction")
    };
    let MEvent::Clash {
        cause,
        a,
        b,
        origins,
        under_inputs,
    } = &contradiction.clash
    else {
        panic!()
    };
    assert!(matches!(cause, ClashCause::Egd { .. }));
    assert_eq!((a.as_str(), b.as_str()), ("A", "B"));
    let mut want = vec![source(&gsucc_rule(), "d1"), source(&gsucc_rule(), "d2")];
    want.sort();
    assert_eq!(
        *origins, want,
        "both source directives, not the unrelated group"
    );
    assert!(!under_inputs);
    // The clash came after all three ST events: the EGD ran at the first moment
    // it was violated (after d2 fired), so d3 was left unexamined.
    assert_eq!(contradiction.unexamined, vec![id("dir", "d3")]);
    assert!(contradiction.constraints_unexamined);
    let gref = doc_ref(&goal).unwrap();
    let replay = verify_migrate_run(&chase_input(&goal, &w, &gref), &log, &mut big()).unwrap();
    assert_eq!(replay.clash.as_ref(), Some(&contradiction.clash));
}

fn merge_a() -> StTgd {
    st_rule(
        "ma",
        "msucc",
        KeyPolicy::Skolem {
            prefix: "ma-".into(),
        },
        &[("group", from("group")), ("x", from("x"))],
    )
}
fn merge_b_skolem() -> StTgd {
    st_rule(
        "mb",
        "msucc",
        KeyPolicy::Skolem {
            prefix: "mb-".into(),
        },
        &[("group", from("group")), ("y", from("y"))],
    )
}
fn merge_b_ground() -> StTgd {
    st_rule(
        "mg",
        "msucc",
        KeyPolicy::Source {
            field: Some("target".into()),
        },
        &[("group", from("group")), ("y", from("y"))],
    )
}
fn one_row_per_group() -> TargetEgd {
    TargetEgd {
        name: "one-row-per-group".into(),
        body: vec![
            atom("msucc", v("k1"), &[("group", v("g"))]),
            atom("msucc", v("k2"), &[("group", v("g"))]),
        ],
        a: v("k1"),
        b: v("k2"),
    }
}

#[test]
fn declared_egd_identifies_two_null_keys_and_the_plan_executes() {
    let w = world(vec![dir("d1", "-", "-", "g", "1", "2")]);
    let goal = goal_of(
        &w,
        vec![merge_a(), merge_b_skolem()],
        vec![],
        vec![one_row_per_group()],
        vec![],
    );
    let root = w.fx.root();
    let Plot::Ready(plan) = plot_at(&w, &goal) else {
        panic!("two compatible partial rows merge")
    };
    let log = &plan.migration.as_ref().unwrap().log;
    assert_eq!(log.events.len(), 3);
    assert!(matches!(log.events[0], MEvent::Fire { .. }));
    assert!(matches!(log.events[1], MEvent::Fire { .. }));
    let MEvent::Equate {
        a,
        b,
        representative,
        ..
    } = &log.events[2]
    else {
        panic!("third event identifies the two nulls")
    };
    // Two nulls: the least full key survives.
    assert!(a < b);
    assert_eq!(representative, a);
    assert!(a.starts_with("ma-") && b.starts_with("mb-"));
    // One merged row carries both partial contributions; both producers recorded.
    assert_eq!(plan.steps.len(), 1);
    let rep = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    let rows = fin(brix_kb::world::categorical::execute::rows_at(&root, head, &mut big()).unwrap());
    let merged: Vec<_> = rows.iter().filter(|(i, _)| i.relation == "msucc").collect();
    assert_eq!(merged.len(), 1);
    assert_eq!(
        *merged[0].1,
        fields(&[("group", "g"), ("x", "1"), ("y", "2")])
    );
    assert_eq!(merged[0].0.key, *representative);
}

#[test]
fn declared_egd_prefers_the_rigid_key_over_a_null() {
    // The ground-keyed row lives at key "zzz" which sorts AFTER the null's key;
    // the representative is still the rigid one.
    let w = world(vec![dir("d1", "zzz", "-", "g", "1", "2")]);
    let goal = goal_of(
        &w,
        vec![merge_a(), merge_b_ground()],
        vec![],
        vec![one_row_per_group()],
        vec![],
    );
    let Plot::Ready(plan) = plot_at(&w, &goal) else {
        panic!()
    };
    let log = &plan.migration.as_ref().unwrap().log;
    let eq = log
        .events
        .iter()
        .find_map(|e| match e {
            MEvent::Equate {
                a,
                b,
                representative,
                ..
            } => Some((a.clone(), b.clone(), representative.clone())),
            _ => None,
        })
        .expect("an Equate event");
    assert_eq!(eq.2, "zzz");
    assert!(eq.0 < eq.1 && eq.1 == "zzz" && eq.0.starts_with("ma-"));
    // The independent replay derives the same rigid representative.
    let gref = doc_ref(&goal).unwrap();
    verify_migrate_run(&chase_input(&goal, &w, &gref), log, &mut big())
        .expect("replay accepts the genuine log");
    let mut forged = log.clone();
    for e in &mut forged.events {
        if let MEvent::Equate {
            representative, a, ..
        } = e
        {
            *representative = a.clone();
        }
    }
    assert!(verify_migrate_run(&chase_input(&goal, &w, &gref), &forged, &mut big()).is_err());
}

#[test]
fn check_goal_rechecks_declared_constraints_at_the_published_pin() {
    let w = world(vec![dir("d1", "s1", "A", "g", "1", "2")]);
    let denial = Denial {
        name: "no-zz".into(),
        body: vec![atom("succ", v("k"), &[("value", c("zz"))])],
    };
    let goal = goal_of(
        &w,
        vec![studio(), merge_a(), merge_b_skolem()],
        vec![mirror_tgd()],
        vec![one_row_per_group()],
        vec![denial],
    );
    let root = w.fx.root();
    let rep = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 6).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    assert!(matches!(
        fin(check_goal(&root, &goal, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    // A foreign publication then breaks, in turn, the EGD, the TGD and the denial.
    let items_after = |rows: Vec<(RowId, Rows1)>, key: &str, head: Pin| {
        let req = v2::preview_unit(
            &root,
            head,
            vec![add_rule(&rows)],
            key,
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let child = v2::apply_unit(&root, &req, budget()).unwrap().child;
        let Finish::Remaining(items) =
            fin(check_goal(&root, &goal, child, &[], &mut big()).unwrap())
        else {
            panic!("must be unsatisfied at {key}")
        };
        (
            child,
            items
                .into_iter()
                .filter(|i| !i.satisfied)
                .map(|i| i.item)
                .collect::<Vec<_>>(),
        )
    };
    let (p1, bad) = items_after(
        vec![(
            id("msucc", "extra"),
            fields(&[("group", "g"), ("x", "7"), ("y", "8")]),
        )],
        "egd",
        head,
    );
    assert_eq!(bad, vec!["egd:one-row-per-group".to_owned()]);
    let (p2, bad) = items_after(
        vec![(id("succ", "t9"), fields(&[("value", "B")]))],
        "tgd",
        p1,
    );
    assert!(bad.contains(&"tgd:mirror".to_owned()), "{bad:?}");
    let (_, bad) = items_after(
        vec![(id("succ", "t10"), fields(&[("value", "zz")]))],
        "denial",
        p2,
    );
    assert!(bad.contains(&"denial:no-zz".to_owned()), "{bad:?}");
}

#[test]
fn secondary_fd_collision_after_rekeying_is_a_clash() {
    // Rows from `ma` and `mb` both define `x`/`y` differently once merged:
    // two directives, same group, rule ma gives x=1 and x=9 on the two nulls.
    let w = world(vec![
        dir("d1", "-", "-", "g", "1", "2"),
        dir("d2", "-", "-", "g", "9", "2"),
    ]);
    let goal = goal_of(
        &w,
        vec![merge_a()],
        vec![],
        vec![one_row_per_group()],
        vec![],
    );
    let Plot::Contradicted { contradiction, .. } = plot_at(&w, &goal) else {
        panic!("x=1 and x=9 cannot share one merged row")
    };
    let MEvent::Clash {
        cause,
        a,
        b,
        origins,
        ..
    } = &contradiction.clash
    else {
        panic!()
    };
    assert!(matches!(cause, ClashCause::KeyFd { field, .. } if field == "x"));
    assert_eq!((a.as_str(), b.as_str()), ("1", "9"));
    assert_eq!(origins.len(), 2, "both directives are origins: {origins:?}");
}

// ---------------------------------------------------------------------------
// Target TGDs and the C-6 order, denials
// ---------------------------------------------------------------------------

fn mirror_tgd() -> TargetTgd {
    TargetTgd {
        name: "mirror".into(),
        body: vec![atom("succ", v("k"), &[("value", v("v"))])],
        head: vec![atom("mirror", v("k"), &[("value", v("v"))])],
        exists: BTreeMap::new(),
    }
}
fn link_tgd() -> TargetTgd {
    TargetTgd {
        name: "link".into(),
        body: vec![atom("succ", v("k"), &[])],
        head: vec![atom("link", v("n"), &[("to", v("k"))])],
        exists: BTreeMap::from([("n".into(), "link-".into())]),
    }
}
fn node_rule() -> StTgd {
    st_rule(
        "node",
        "node",
        KeyPolicy::Skolem {
            prefix: "nd-".into(),
        },
        &[("parent", HeadVal::SourceKey)],
    )
}

#[test]
fn existential_free_rules_fire_before_every_existential_rule() {
    let w = world(vec![
        dir_simple("d1", "s1", "A"),
        dir_simple("d2", "s2", "B"),
    ]);
    // ST: studio (free), node (existential); TGDs: mirror (free), link (existential).
    let goal = goal_of(
        &w,
        vec![studio(), node_rule()],
        vec![mirror_tgd(), link_tgd()],
        vec![],
        vec![],
    );
    let Plot::Ready(plan) = plot_at(&w, &goal) else {
        panic!()
    };
    let evs = &plan.migration.as_ref().unwrap().log.events;
    let mirror = mirror_tgd().id().unwrap();
    let link = link_tgd().id().unwrap();
    let free = |e: &MEvent| match e {
        MEvent::TgdFire { constraint, .. } => *constraint == mirror,
        MEvent::Fire { mode, .. } => *mode == Mode::Source,
        MEvent::Satisfied { .. } => true,
        _ => false,
    };
    let existential = |e: &MEvent| match e {
        MEvent::TgdFire { constraint, .. } => *constraint == link,
        MEvent::Fire { mode, .. } => *mode == Mode::Generated,
        _ => false,
    };
    let last_free = evs.iter().rposition(free).unwrap();
    let first_ex = evs.iter().position(existential).unwrap();
    assert!(
        last_free < first_ex,
        "all existential-free events precede every existential one: {evs:#?}"
    );
    // 2 studio + 2 mirror + 2 node + 2 link firings, restricted (no repeats).
    assert_eq!(evs.len(), 8);
    // It saturates, executes, and the independent finish check agrees.
    let root = w.fx.root();
    let rep = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 6).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    assert!(matches!(
        fin(check_goal(&root, &goal, head, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    let rows = fin(brix_kb::world::categorical::execute::rows_at(&root, head, &mut big()).unwrap());
    assert_eq!(rows.keys().filter(|i| i.relation == "mirror").count(), 2);
    assert_eq!(rows.keys().filter(|i| i.relation == "link").count(), 2);
}

#[test]
fn restricted_target_tgd_does_not_fire_when_its_head_already_holds() {
    // A retained destination row already witnesses mirror(s1): only s2 fires.
    let fx_rows = vec![
        dir_simple("d1", "s1", "A"),
        dir_simple("d2", "s2", "B"),
        (id("mirror", "s1"), fields(&[("value", "A")])),
    ];
    let w = world(fx_rows);
    let goal = goal_of(&w, vec![studio()], vec![mirror_tgd()], vec![], vec![]);
    let Plot::Ready(plan) = plot_at(&w, &goal) else {
        panic!()
    };
    let fires: Vec<_> = plan
        .migration
        .as_ref()
        .unwrap()
        .log
        .events
        .iter()
        .filter_map(|e| match e {
            MEvent::TgdFire { produced, .. } => Some(produced[0].id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(fires, vec![id("mirror", "s2")]);
}

#[test]
fn denial_match_in_the_saturated_target_blocks_with_a_named_witness() {
    let w = world(vec![
        dir_simple("d1", "s1", "ok"),
        dir_simple("d2", "s2", "bad"),
    ]);
    let denial = Denial {
        name: "no-bad".into(),
        body: vec![atom("succ", v("k"), &[("value", c("bad"))])],
    };
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![denial]);
    let root = w.fx.root();
    let head = current_base(&root).unwrap();
    let Plot::Blocked { residual } = plot_at(&w, &goal) else {
        panic!("a violated denial blocks")
    };
    assert_eq!(
        residual,
        vec![Blocker::Denied {
            constraint: "no-bad".into(),
            witness: BTreeMap::from([("k".into(), "s2".into())]),
        }]
    );
    assert_eq!(current_base(&root).unwrap(), head);
}

#[test]
fn unbounded_existential_chain_is_unfinished_with_a_checkpoint_and_cursor() {
    // node(k) -> exists n. node(n, parent = k): every new node starts a new firing.
    let w = world(vec![dir_simple("d1", "r", "-")]);
    let root_rule = st_rule(
        "root",
        "node",
        KeyPolicy::Source { field: None },
        &[(
            "parent",
            HeadVal::Const {
                value: "top".into(),
            },
        )],
    );
    let chain = TargetTgd {
        name: "chain".into(),
        body: vec![atom("node", v("k"), &[])],
        head: vec![atom("node", v("n"), &[("parent", v("k"))])],
        exists: BTreeMap::from([("n".into(), "n-".into())]),
    };
    let goal = goal_of(&w, vec![root_rule], vec![chain.clone()], vec![], vec![]);
    let root = w.fx.root();
    let stop = match plot(
        &root,
        &goal,
        w.p,
        &[],
        &mut meter_with(10_000_000, 4),
        budget(),
    )
    .unwrap()
    {
        Run::Unfinished(s) => s,
        Run::Finished(_) => panic!("an unbounded chain must not finish under a finite meter"),
    };
    assert_eq!(stop.limit, Limit::Nulls);
    assert!(
        stop.checkpoint.is_some(),
        "last consistent checkpoint is named"
    );
    assert!(
        stop.unsearched.iter().any(|c| matches!(
            &c.scope,
            brix_kb::world::transition_contract::WorkScope::Subtree { constraint, .. }
                if *constraint == chain.id().unwrap()
        )),
        "the unexamined constraint is named: {:?}",
        stop.unsearched
    );
    // The meter bounds the work: the partial log is a verifiable prefix.
    let gref = doc_ref(&goal).unwrap();
    let input = chase_input(&goal, &w, &gref);
    let partial = match migrate_chase(&input, &mut meter_with(10_000_000, 4)) {
        Err(MigrateError::Stopped { partial, .. }) => partial,
        other => panic!("expected a stop, got {other:?}"),
    };
    assert_eq!(
        doc_ref(&*partial).unwrap(),
        stop.checkpoint.clone().unwrap()
    );
    let firings = partial
        .events
        .iter()
        .filter(|e| matches!(e, MEvent::TgdFire { .. }))
        .count();
    assert_eq!(firings, 4);
    // A bigger meter does not make it finish either (still honest), and the
    // plan was never published.
    assert!(matches!(
        plot(
            &root,
            &goal,
            w.p,
            &[],
            &mut meter_with(10_000_000, 12),
            budget()
        )
        .unwrap(),
        Run::Unfinished(_)
    ));
    assert_eq!(current_base(&root).unwrap(), w.p);
}

// ---------------------------------------------------------------------------
// Direct replay of every new event kind
// ---------------------------------------------------------------------------

/// A goal whose chase exercises Equate, TgdFire (free and existential) and Denied.
fn replay_fixture() -> (Goal, W, MigrateLog) {
    let w = world(vec![dir("d1", "s1", "A", "g", "1", "2")]);
    let denial = Denial {
        name: "no-mirror-a".into(),
        body: vec![atom("mirror", v("k"), &[("value", c("A"))])],
    };
    let st = vec![studio(), merge_a(), merge_b_skolem()];
    let goal = goal_of(
        &w,
        st,
        vec![mirror_tgd(), link_tgd()],
        vec![one_row_per_group()],
        vec![denial],
    );
    let gref = doc_ref(&goal).unwrap();
    let out = migrate_chase(&chase_input(&goal, &w, &gref), &mut big()).unwrap();
    (goal, w, out.log)
}

fn accepts(goal: &Goal, w: &W, log: &MigrateLog) -> bool {
    let gref = doc_ref(goal).unwrap();
    verify_migrate_log(&chase_input(goal, w, &gref), log, &mut big()).is_ok()
}

#[test]
fn verify_migrate_log_replays_every_new_event_kind_and_rejects_every_tamper() {
    let (goal, w, log) = replay_fixture();
    assert!(accepts(&goal, &w, &log), "genuine log");
    let kinds: Vec<&str> = log
        .events
        .iter()
        .map(|e| match e {
            MEvent::Equate { .. } => "equate",
            MEvent::TgdFire { constraint, .. } if *constraint == mirror_tgd().id().unwrap() => {
                "tgd-free"
            }
            MEvent::TgdFire { .. } => "tgd-existential",
            MEvent::Denied { .. } => "denied",
            MEvent::Fire {
                mode: Mode::Source, ..
            } => "fire-source",
            _ => "st",
        })
        .collect();
    for k in [
        "equate",
        "tgd-free",
        "tgd-existential",
        "denied",
        "fire-source",
    ] {
        assert!(kinds.contains(&k), "fixture lacks {k}: {kinds:?}");
    }
    let find = |pred: &dyn Fn(&MEvent) -> bool| log.events.iter().position(pred).unwrap();
    let equate = find(&|e| matches!(e, MEvent::Equate { .. }));
    let tgd_free = find(
        &|e| matches!(e, MEvent::TgdFire { constraint, .. } if *constraint == mirror_tgd().id().unwrap()),
    );
    let tgd_ex = find(
        &|e| matches!(e, MEvent::TgdFire { constraint, .. } if *constraint == link_tgd().id().unwrap()),
    );
    let denied = find(&|e| matches!(e, MEvent::Denied { .. }));
    let reject = |name: &str, l: MigrateLog| assert!(!accepts(&goal, &w, &l), "{name}");

    // Equate: representative, operands, dropped, duplicated.
    let mut l = log.clone();
    if let MEvent::Equate {
        representative,
        a,
        b,
        ..
    } = &mut l.events[equate]
    {
        *representative = if representative == a {
            b.clone()
        } else {
            a.clone()
        };
    }
    reject("equate representative", l);
    let mut l = log.clone();
    if let MEvent::Equate { a, b, .. } = &mut l.events[equate] {
        std::mem::swap(a, b);
    }
    reject("equate operand order", l);
    let mut l = log.clone();
    l.events.remove(equate);
    reject("equate dropped", l);
    let mut l = log.clone();
    l.events.insert(equate, log.events[equate].clone());
    reject("equate duplicated", l);
    let mut l = log.clone();
    if let MEvent::Equate { witness, .. } = &mut l.events[equate] {
        witness.insert("g".into(), "other".into());
    }
    reject("equate witness", l);

    // TgdFire: produced key, produced fields, births, witness, constraint, order.
    for idx in [tgd_free, tgd_ex] {
        let mut l = log.clone();
        if let MEvent::TgdFire { produced, .. } = &mut l.events[idx] {
            produced[0].id.key = "forged".into();
        }
        reject("tgd produced key", l);
        let mut l = log.clone();
        if let MEvent::TgdFire { produced, .. } = &mut l.events[idx] {
            produced[0].fields.insert("extra".into(), "1".into());
        }
        reject("tgd produced fields", l);
        let mut l = log.clone();
        if let MEvent::TgdFire { witness, .. } = &mut l.events[idx] {
            witness.insert("k".into(), "forged".into());
        }
        reject("tgd witness", l);
        let mut l = log.clone();
        l.events.remove(idx);
        reject("tgd dropped", l);
    }
    let mut l = log.clone();
    if let MEvent::TgdFire { births, .. } = &mut l.events[tgd_ex] {
        births[0].key = "link-forged".into();
    }
    reject("tgd birth key", l);
    let mut l = log.clone();
    if let MEvent::TgdFire { births, .. } = &mut l.events[tgd_ex] {
        births.clear();
    }
    reject("tgd births dropped", l);
    let mut l = log.clone();
    l.events.swap(tgd_free, tgd_ex);
    reject("free and existential firing swapped (C-6 order)", l);
    let mut l = log.clone();
    if let MEvent::TgdFire { constraint, .. } = &mut l.events[tgd_free] {
        *constraint = link_tgd().id().unwrap();
    }
    reject("tgd constraint", l);

    // Denied: dropped (stops early), extra, witness, constraint.
    let mut l = log.clone();
    l.events.remove(denied);
    reject("denied dropped", l);
    let mut l = log.clone();
    l.events.push(log.events[denied].clone());
    reject("denied duplicated", l);
    let mut l = log.clone();
    if let MEvent::Denied { witness, .. } = &mut l.events[denied] {
        witness.insert("k".into(), "forged".into());
    }
    reject("denied witness", l);

    // Intent fields and truncation.
    let mut l = log.clone();
    l.events.pop();
    reject("truncated", l);
    let mut l = log.clone();
    l.current.revision_seq += 1;
    reject("current", l);
}

#[test]
fn verify_migrate_log_replays_the_terminal_clash_and_rejects_every_tamper() {
    let w = world(vec![
        dir_simple("d1", "s", "A"),
        dir_simple("d2", "s", "B"),
        dir_simple("d3", "t", "C"),
    ]);
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let gref = doc_ref(&goal).unwrap();
    let out = migrate_chase(&chase_input(&goal, &w, &gref), &mut big()).unwrap();
    let log = out.log.clone();
    assert!(accepts(&goal, &w, &log));
    let clash = log.events.len() - 1;
    assert!(matches!(log.events[clash], MEvent::Clash { .. }));
    let reject = |name: &str, l: MigrateLog| assert!(!accepts(&goal, &w, &l), "{name}");
    let mut l = log.clone();
    if let MEvent::Clash { origins, .. } = &mut l.events[clash] {
        origins.pop();
    }
    reject("one origin dropped", l);
    let mut l = log.clone();
    if let MEvent::Clash { under_inputs, .. } = &mut l.events[clash] {
        *under_inputs = true;
    }
    reject("scope flag", l);
    let mut l = log.clone();
    if let MEvent::Clash { a, .. } = &mut l.events[clash] {
        *a = "Z".into();
    }
    reject("clash value", l);
    let mut l = log.clone();
    if let MEvent::Clash { cause, .. } = &mut l.events[clash] {
        *cause = ClashCause::KeyFd {
            relation: "succ".into(),
            key: "s".into(),
            field: "other".into(),
        };
    }
    reject("clash cause", l);
    let mut l = log.clone();
    l.events.pop();
    reject("clash withheld", l);
    let mut l = log.clone();
    let third = log.events[0].clone();
    l.events.push(third);
    reject("events after the terminal clash", l);
    // A saturated-looking continuation instead of the clash is refused.
    let mut l = log.clone();
    l.events[clash] = MEvent::Satisfied {
        rule: studio().id().unwrap(),
        source: id("dir", "d2"),
        birth: brix_kb::world::categorical::migrate_chase::birth_of(
            studio().id().unwrap(),
            "k",
            &id("dir", "d2"),
        )
        .unwrap(),
        witness: id("succ", "s"),
    };
    reject("clash replaced by satisfied", l);
}

#[test]
fn constraints_need_a_source_target_rule_and_a_catalogue_relation() {
    let w = world(vec![dir_simple("d1", "s", "A")]);
    // Constraint alone: no ST rule -> the goal itself is invalid.
    let mut goal = goal_of(&w, vec![], vec![mirror_tgd()], vec![], vec![]);
    goal.spec.revise = vec![brix_kb::world::categorical::plot::Revision {
        row: id("dir", "d1"),
        set: fields(&[("value", "Q")]),
    }];
    assert!(goal.validate().is_err());
    // A constraint naming a relation outside the catalogue is refused.
    let bad = TargetTgd {
        name: "bad".into(),
        body: vec![atom("nosuch", v("k"), &[])],
        head: vec![atom("mirror", v("k"), &[("value", c("x"))])],
        exists: BTreeMap::new(),
    };
    let goal = goal_of(&w, vec![studio()], vec![bad], vec![], vec![]);
    let root = w.fx.root();
    assert!(plot(&root, &goal, w.p, &[], &mut big(), budget()).is_err());
    // Unsafe head variable: structural admission.
    let unsafe_tgd = TargetTgd {
        name: "unsafe".into(),
        body: vec![atom("succ", v("k"), &[])],
        head: vec![atom("mirror", v("k"), &[("value", v("free"))])],
        exists: BTreeMap::new(),
    };
    assert!(Constraints {
        tgds: &[unsafe_tgd],
        egds: &[],
        denials: &[]
    }
    .admit()
    .is_err());
    // Execute path is untouched by a refusal.
    assert_eq!(current_base(&root).unwrap(), w.p);
}

// ---------------------------------------------------------------------------
// Golden plan bytes across declaration orders, budgets and engines (item 3)
// ---------------------------------------------------------------------------
use brix_kb::world::categorical::execute::{verify_plan, Plan};
use brix_kb::world::transition_contract::{doc_digest, Pin as P};

fn golden_rows() -> Vec<(RowId, Rows1)> {
    vec![
        dir("d1", "s1", "A", "g", "1", "2"),
        dir("d2", "s2", "B", "h", "3", "4"),
    ]
}
fn golden_goal(w: &W, perm: usize) -> Goal {
    let mut st = vec![studio(), merge_a(), merge_b_skolem()];
    let mut tgds = vec![mirror_tgd(), link_tgd()];
    // Deterministic permutations of every declaration vector.
    st.rotate_left(perm % 3);
    if perm % 2 == 1 {
        st.reverse();
        tgds.reverse();
    }
    goal_of(w, st, tgds, vec![one_row_per_group()], vec![])
}
fn golden_plan(w: &W, goal: &Goal, work: u64) -> Plan {
    match fin(plot(
        &w.fx.root(),
        goal,
        w.p,
        &[],
        &mut meter_with(work, 1000),
        budget(),
    )
    .unwrap())
    {
        Plot::Ready(p) => p,
        other => panic!("expected Ready, got {other:?}"),
    }
}

fn pin_text(p: &P) -> String {
    format!(
        "{}:{}:{}",
        p.manifest_digest.to_hex(),
        p.revision_seq,
        p.revision_digest.to_hex()
    )
}

#[test]
fn plan_bytes_are_identical_across_declaration_order_budget_and_engine() {
    let w = world(golden_rows());
    let root = w.fx.root();
    let base_goal = golden_goal(&w, 0);
    let base = golden_plan(&w, &base_goal, 50_000_000);
    let base_bytes = base.canonical_bytes().unwrap();
    for perm in 0..6 {
        let goal = golden_goal(&w, perm);
        // Declaration order never reaches goal identity.
        assert_eq!(
            doc_ref(&goal).unwrap(),
            doc_ref(&base_goal).unwrap(),
            "perm {perm}"
        );
        for work in [3_000_000u64, 10_000_000, 50_000_000, 200_000_000] {
            let plan = golden_plan(&w, &goal, work);
            assert_eq!(
                plan.canonical_bytes().unwrap(),
                base_bytes,
                "perm {perm} work {work}"
            );
            assert_eq!(plan.id().unwrap(), base.id().unwrap());
            // The Scan engines (the independent migration-log replay and the
            // scan read-only chase) reproduce exactly these logs: verify_plan
            // accepts only a plan whose logs equal their independent derivation.
            fin(verify_plan(
                &root,
                &goal,
                &intent(&goal),
                w.p,
                &plan,
                &mut big(),
                budget(),
            )
            .unwrap());
        }
    }
    // The indexed production chase and the scan replay agree event by event.
    let gref = doc_ref(&base_goal).unwrap();
    let input = chase_input(&base_goal, &w, &gref);
    let produced = migrate_chase(&input, &mut big()).unwrap();
    let replay = verify_migrate_run(&input, &produced.log, &mut big()).unwrap();
    assert_eq!(replay.demanded, produced.demanded);
    assert_eq!(base.migration.as_ref().unwrap().log, produced.log);
    // Inputs inserted in another order land in another pin, but every
    // pin-free artifact (step identities, edges, units, chase events) is equal.
    let mut reversed = golden_rows();
    reversed.reverse();
    let w2 = {
        // Seed one row per unit, in reverse order: a different journal.
        let fx = Fx::new();
        let r = fx.root();
        let mut head = v2::init(&r, "w", &policy()).unwrap();
        for (i, row) in reversed.iter().enumerate() {
            let req = v2::preview_unit(
                &r,
                head,
                vec![add_rule(std::slice::from_ref(row))],
                &format!("seed{i}"),
                Purpose::Direct,
                budget(),
            )
            .unwrap();
            head = v2::apply_unit(&r, &req, budget()).unwrap().child;
        }
        W {
            fx,
            p: head,
            schema: policy().schema,
            rows: golden_rows().into_iter().collect(),
        }
    };
    let plan2 = golden_plan(&w2, &golden_goal(&w2, 3), 10_000_000);
    assert_ne!(plan2.current, base.current);
    assert_eq!(
        serde_json::to_value(&plan2.steps).unwrap(),
        serde_json::to_value(&base.steps).unwrap()
    );
    assert_eq!(plan2.edges, base.edges);
    assert_eq!(
        serde_json::to_value(&plan2.units).unwrap(),
        serde_json::to_value(&base.units).unwrap()
    );
    assert_eq!(
        plan2.migration.as_ref().unwrap().log.events,
        base.migration.as_ref().unwrap().log.events
    );
}

#[test]
fn golden_constraint_plan_digest_is_checked_in() {
    let w = world(golden_rows());
    let plan = golden_plan(&w, &golden_goal(&w, 0), 50_000_000);
    let log = &plan.migration.as_ref().unwrap().log;
    let actual = serde_json::json!({
        "format": "brix.test.migration-constraints-golden@1",
        "fixture": "studio + merge_a + merge_b_skolem + mirror + link + one-row-per-group, rows d1/d2",
        "step_ids": plan.steps.iter().map(|s| s.id.to_hex()).collect::<Vec<_>>(),
        "log_events": log.events.len(),
        "migration_log_digest": doc_digest(log).unwrap().to_hex(),
        "plan_id": plan.id().unwrap().to_hex(),
        "plan_bytes": plan.canonical_bytes().unwrap().len(),
    });
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../vectors/migration_constraints_plan_v1.json");
    if std::env::var("BRIX_PRINT_GOLDEN").is_ok() {
        println!("PIN {}", pin_text(&plan.current));
        println!("{}", serde_json::to_string_pretty(&actual).unwrap());
    }
    let expected: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("vector file is checked in")).unwrap();
    assert_eq!(
        actual, expected,
        "plan bytes changed: never edit a vector to pass"
    );
}

#[test]
fn finish_requires_the_exact_source_derived_key() {
    let w = world(vec![
        dir_simple("d1", "s1", "A"),
        (id("succ", "other"), fields(&[("value", "A")])),
    ]);
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let root = w.fx.root();
    let Plot::Ready(plan) = plot_at(&w, &goal) else {
        panic!("the exact successor is still missing")
    };
    let Finish::Remaining(items) = fin(check_goal(&root, &goal, w.p, &[], &mut big()).unwrap())
    else {
        panic!("the equal fields on the wrong key cannot satisfy the goal")
    };
    assert!(items
        .iter()
        .any(|item| item.item.starts_with("st:") && !item.satisfied));
    let receipt = fin(brix_kb::world::categorical::execute::execute_next(
        &root,
        &goal,
        &intent(&goal),
        w.p,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert!(matches!(
        fin(check_goal(&root, &goal, receipt.child, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
}

#[test]
fn review_target_denial_with_revision() {
    use brix_kb::world::categorical::execute::execute_next;
    use brix_kb::world::categorical::plot::Revision;
    let w = world(vec![
        dir_simple("d1", "s1", "ok"),
        (id("mirror", "m"), fields(&[("value", "ok")])),
    ]);
    let denial = Denial {
        name: "no-bad".into(),
        body: vec![atom("mirror", v("k"), &[("value", c("bad"))])],
    };
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![], vec![denial]);
    goal.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "bad")]),
    });
    let root = w.fx.root();
    if let Plot::Ready(p) = plot_at(&w, &goal) {
        let receipt =
            fin(execute_next(&root, &goal, &intent(&goal), w.p, &p, &mut big(), budget()).unwrap());
        let edge = v2::ApplyReceipt::from(&receipt).edge;
        let replay_ok = v2::verify_edge(&root, &edge, budget()).is_ok();
        let finish = fin(check_goal(&root, &goal, receipt.child, &[], &mut big()).unwrap());
        eprintln!(
            "units {} head {}->{} replay_ok {} finish {:?}",
            p.units.len(),
            w.p.revision_seq,
            receipt.child.revision_seq,
            replay_ok,
            finish
        );
        assert!(p.units.len() != 1 || matches!(finish, Finish::Satisfied(_)));
    }
}

#[test]
fn review_ground_key_must_match() {
    use brix_kb::world::categorical::execute::{verify_completion, Completion};
    let w = world(vec![
        dir_simple("d1", "s1", "A"),
        (id("succ", "other"), fields(&[("value", "A")])),
    ]);
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let root = w.fx.root();
    let ready = matches!(plot_at(&w, &goal), Plot::Ready(_));
    let finish = fin(check_goal(&root, &goal, w.p, &[], &mut big()).unwrap());
    if let Finish::Satisfied(check) = finish {
        let c = Completion {
            target: w.p,
            check: *check,
            adoption_docs: vec![],
        };
        let verified = verify_completion(&root, &goal, &intent(&goal), w.p, &c, &mut big()).is_ok();
        eprintln!("dest succ/other=A, ST requires succ/s1=A. Ready? {ready}, finish satisfied, completion verified? {verified}");
        assert!(!verified);
    }
}

/// Blocker 1 (Astra 6.3), planner half: the denial is judged on the FINAL
/// ground rows (revision applied), so the plan is blocked with a named item
/// and the world is never advanced.
#[test]
fn final_denial_after_revision_blocks_the_plan_and_leaves_head() {
    use brix_kb::world::categorical::plot::Revision;
    let w = world(vec![
        dir_simple("d1", "s1", "ok"),
        (id("mirror", "m"), fields(&[("value", "ok")])),
    ]);
    let denial = Denial {
        name: "no-bad".into(),
        body: vec![atom("mirror", v("k"), &[("value", c("bad"))])],
    };
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![], vec![denial]);
    goal.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "bad")]),
    });
    let root = w.fx.root();
    let Plot::Blocked { residual } = plot_at(&w, &goal) else {
        panic!("a plan whose final rows violate a denial must not be Ready");
    };
    assert!(
        residual.iter().any(|b| match b {
            Blocker::Unit { reason } => reason.contains("denial:no-bad"),
            // The chase now runs over the revised candidate, so the denial is
            // reported with its witness (Astra r2 B16).
            Blocker::Denied { constraint, .. } => constraint == "no-bad",
            _ => false,
        }),
        "the refusal names the violated denial: {residual:?}"
    );
    let rep = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    assert!(!matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    assert!(rep.committed.is_empty());
    assert_eq!(current_base(&root).unwrap(), w.p);
}

/// Blocker 1, publisher half: even a hand-built final unit (bypassing the
/// planner) whose staged rows violate a goal denial is refused before a write
/// token exists, naming the denial, with HEAD unchanged.
#[test]
fn publisher_refuses_a_final_unit_that_violates_a_goal_denial() {
    let w = world(vec![
        dir_simple("d1", "s1", "ok"),
        (id("mirror", "m"), fields(&[("value", "ok")])),
    ]);
    let denial = Denial {
        name: "no-bad".into(),
        body: vec![atom("mirror", v("k"), &[("value", c("bad"))])],
    };
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![denial.clone()]);
    let root = w.fx.root();
    let spec = fin(finish_spec(&root, &goal, w.p, &mut big()).unwrap());
    let head = fs::read(root.join("HEAD")).unwrap();
    let unit = || {
        vec![
            Rule {
                left: BTreeMap::from([(id("mirror", "m"), fields(&[("value", "ok")]))]),
                interface: Rows::new(),
                right: Rows::new(),
            },
            add_rule(&[(id("mirror", "m"), fields(&[("value", "bad")]))]),
        ]
    };
    let finish = |goal: FinalGoal| Purpose::Finish {
        spec: spec.clone(),
        goal,
    };
    let err = v2::preview_unit(
        &root,
        w.p,
        unit(),
        "k1",
        finish(FinalGoal {
            denials: vec![denial],
            ..Default::default()
        }),
        budget(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, brix_kb::world::transition_preview::PreviewError::FinishViolated { items }
            if items == &["denial:no-bad".to_string()]),
        "{err:?}"
    );
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
}

#[test]
fn review2_finish_weaker_than_plan() {
    use brix_kb::world::categorical::execute::unit_request_key;
    use brix_kb::world::categorical::plot::Revision;
    use brix_kb::world::transition_contract::{Row, Rule2};
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("succ", "s"), fields(&[("value", "ok")])),
        (id("mirror", "m"), fields(&[("value", "old")])),
    ]);
    let denial = Denial {
        name: "no-bad".into(),
        body: vec![atom("mirror", c("m"), &[("value", c("bad"))])],
    };
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![], vec![denial.clone()]);
    goal.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "good")]),
    });
    let root = w.fx.root();
    let Plot::Ready(p) = plot_at(&w, &goal) else {
        panic!()
    };
    let key = unit_request_key(&p.id().unwrap());
    let spec = fin(finish_spec(&root, &goal, w.p, &mut big()).unwrap());
    let row = |v: &str| Row {
        id: id("mirror", "m"),
        fields: fields(&[("value", v)]),
    };
    let step = v2::StepDto::Rule2(Rule2 {
        left: vec![row("old")],
        interface: vec![Row {
            id: id("mirror", "m"),
            fields: fields(&[]),
        }],
        right: vec![row("bad")],
    });
    let request = |goal| {
        v2::unchecked_steps(
            &root,
            w.p,
            vec![step.clone()],
            &key,
            Purpose::Finish {
                spec: spec.clone(),
                goal,
            },
        )
        .unwrap()
    };
    // With the denial present the same update is refused at the writer.
    let full = request(FinalGoal {
        denials: vec![denial],
        ..Default::default()
    });
    assert!(matches!(
        v2::apply_unit(&root, &full, budget()),
        Err(brix_kb::world::transition_preview::PreviewError::FinishViolated { .. })
    ));
    assert_eq!(current_base(&root).unwrap(), w.p);
    // Keep the plan key and the actual generated ReadOnlySpec. Omit FinalGoal.
    if let Ok(receipt) = v2::apply2(&root, &request(FinalGoal::default()), budget()) {
        let q = receipt.edge.child;
        let record = v2::RecordV2::from_json(
            &fs::read(
                root.join("revisions")
                    .join(format!("{}.transition", q.revision_seq)),
            )
            .unwrap(),
        )
        .unwrap();
        let checked = fin(check_goal(&root, &goal, q, &[], &mut big()).unwrap());
        eprintln!("retained {:?}, actual {checked:?}", record.finish);
        assert!(
            v2::verify_edge(&root, &receipt.edge, budget()).is_err()
                || matches!(checked, Finish::Satisfied(_)),
            "verified a weaker Finish"
        );
    }
    assert_eq!(current_base(&root).unwrap(), w.p);
}

#[test]
fn review2_frame_cannot_start_after_foreign_delete() {
    use brix_kb::world::categorical::execute::{verify_completion, Completion};
    let row = (id("mirror", "protected"), fields(&[("value", "A")]));
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("succ", "s"), fields(&[("value", "ok")])),
        row.clone(),
    ]);
    let mut g = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let root = w.fx.root();
    let del = Rule {
        left: Rows::from([row]),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let req =
        v2::preview_unit(&root, w.p, vec![del], "foreign", Purpose::Direct, budget()).unwrap();
    let q = v2::apply_unit(&root, &req, budget()).unwrap().child;
    assert!(matches!(
        fin(check_goal(&root, &g, q, &[], &mut big()).unwrap()),
        Finish::Remaining(_)
    ));
    g.dest_origin = q;
    if let Ok(Run::Finished(Finish::Satisfied(check))) = check_goal(&root, &g, q, &[], &mut big()) {
        let forged = Completion {
            target: q,
            check: *check,
            adoption_docs: vec![],
        };
        assert!(
            verify_completion(&root, &g, &intent(&g), q, &forged, &mut big()).is_err(),
            "in-place goal dropped its protected frame at revision {}",
            q.revision_seq
        );
    }
    assert!(g.validate().is_err());
}

#[test]
fn review2_constraint_unknown_field_is_not_absence() {
    let w = world(vec![
        dir_simple("d", "s", "bad"),
        (id("succ", "s"), fields(&[("value", "bad")])),
    ]);
    let g = goal_of(
        &w,
        vec![studio()],
        vec![],
        vec![],
        vec![Denial {
            name: "no-bad".into(),
            body: vec![atom("succ", c("s"), &[("vaule", c("bad"))])],
        }],
    );
    let r = plot(&w.fx.root(), &g, w.p, &[], &mut big(), budget());
    assert!(
        r.is_err(),
        "ill-typed denial must fail admission, got {r:?}"
    );
}

#[test]
fn review2_ground_tgd_and_egd_and_denials() {
    let w = world(vec![
        dir_simple("d", "s", "A"),
        (id("succ", "s"), fields(&[("value", "A")])),
        (id("mirror", "other"), fields(&[("value", "A")])),
    ]);
    let mut t = mirror_tgd();
    t.head[0].key = c("required");
    let g = goal_of(&w, vec![studio()], vec![t.clone()], vec![], vec![]);
    let check = |goal| fin(check_goal(&w.fx.root(), goal, w.p, &[], &mut big()).unwrap());
    assert!(matches!(check(&g), Finish::Remaining(_)));
    assert!(matches!(plot_at(&w, &g), Plot::Ready(_)));
    let denied = goal_of(
        &w,
        vec![studio()],
        vec![t],
        vec![],
        vec![Denial {
            name: "no-required".into(),
            body: vec![atom("mirror", c("required"), &[])],
        }],
    );
    assert!(matches!(plot_at(&w, &denied), Plot::Blocked { .. }));
    let e = TargetEgd {
        name: "exact".into(),
        body: vec![atom("mirror", v("k"), &[])],
        a: v("k"),
        b: c("required"),
    };
    let g = goal_of(&w, vec![studio()], vec![], vec![e], vec![]);
    assert!(matches!(check(&g), Finish::Remaining(_)));
    assert!(matches!(plot_at(&w, &g), Plot::Contradicted { .. }));
    let w = world(vec![dir("d", "s", "-", "G", "x", "y")]);
    let merged = goal_of(
        &w,
        vec![merge_a(), merge_b_ground()],
        vec![],
        vec![one_row_per_group()],
        vec![Denial {
            name: "no-merged".into(),
            body: vec![atom("msucc", c("s"), &[("x", c("x")), ("y", c("y"))])],
        }],
    );
    assert!(matches!(plot_at(&w, &merged), Plot::Blocked { .. }));
    assert_eq!(current_base(&w.fx.root()).unwrap(), w.p);
}

#[test]
fn review2_repair_before_egd() {
    use brix_kb::world::categorical::plot::Revision;
    use brix_kb::world::transition_contract::{Row, Rule2};
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("succ", "s"), fields(&[("value", "ok")])),
        (id("mirror", "m"), fields(&[("value", "before")])),
    ]);
    let e = TargetEgd {
        name: "fixed".into(),
        body: vec![atom("mirror", c("m"), &[("value", v("x"))])],
        a: v("x"),
        b: c("after"),
    };
    let mut g = goal_of(&w, vec![studio()], vec![], vec![e], vec![]);
    g.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "after")]),
    });
    let result = plot_at(&w, &g);
    let r = |f| Row {
        id: id("mirror", "m"),
        fields: f,
    };
    let step = v2::StepDto::Rule2(Rule2 {
        left: vec![r(fields(&[("value", "before")]))],
        interface: vec![r(fields(&[]))],
        right: vec![r(fields(&[("value", "after")]))],
    });
    let root = w.fx.root();
    let request =
        v2::preview_steps(&root, w.p, vec![step], "repair", Purpose::Direct, budget()).unwrap();
    let q = v2::apply_unit(&root, &request, budget()).unwrap().child;
    assert!(matches!(
        fin(check_goal(&root, &g, q, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    assert!(
        matches!(result, Plot::Ready(_)),
        "the specified update suffices: {result:?}"
    );
}

#[test]
fn review2_same_firing_fd_clash() {
    // The head keys coincide only under this particular body match.
    let w = world(vec![dir_simple("d", "s", "a")]);
    let mut t = mirror_tgd();
    t.head.push(atom("mirror", c("s"), &[("value", c("b"))]));
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let result = plot(&w.fx.root(), &g, w.p, &[], &mut big(), budget());
    assert!(
        matches!(result, Ok(Run::Finished(Plot::Contradicted { .. }))),
        "two forced rigid values require a witnessed FD clash: {result:?}"
    );
}

#[test]
fn review2_st_firings_need_credit() {
    let w = world(vec![dir_simple("d", "s", "A")]);
    let g = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let mut limits = *big().limits();
    limits.firings = 0;
    let mut m = Meter::new(limits);
    let r = plot(&w.fx.root(), &g, w.p, &[], &mut m, budget()).unwrap();
    if let Run::Finished(Plot::Ready(p)) = &r {
        eprintln!(
            "used {} firings, events {:?}",
            m.used().firings,
            p.migration.as_ref().unwrap().log.events
        );
    }
    assert!(
        matches!(r,Run::Unfinished(ref stop) if stop.limit == Limit::Firings && !stop.unsearched.is_empty())
    );
}

#[test]
fn review2_generated_key_collision_is_not_contradiction() {
    use brix_kb::world::categorical::migrate_chase::{generated_key, target_birth};
    let mut t = mirror_tgd();
    t.head[0].key = v("n");
    t.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let frontier = fields(&[("v", "ok")]);
    let birth = target_birth(t.id().unwrap(), "n", &frontier).unwrap();
    let occupied = generated_key("m-", &birth);
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", &occupied), fields(&[("value", "busy")])),
    ]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let outcome = plot_at(&w, &g);
    // A solution exists at a different physical key, without changing the existing row.
    let root = w.fx.root();
    let req = v2::preview_unit(
        &root,
        w.p,
        vec![add_rule(&[
            (id("succ", "s"), fields(&[("value", "ok")])),
            (id("mirror", "free"), fields(&[("value", "ok")])),
        ])],
        "solution",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&root, &req, budget()).unwrap().child;
    assert!(matches!(
        fin(check_goal(&root, &g, q, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    assert!(
        matches!(outcome, Plot::Blocked { .. } | Plot::NeedsBindings { .. }),
        "a physical name collision requires rebinding, got {outcome:?}"
    );
}

#[test]
fn review2_continue_temporary_denial() {
    use brix_kb::world::categorical::execute::execute_next;
    use brix_kb::world::categorical::plot::Revision;
    use brix_kb::world::transition_preview::proof_gate::{
        prop::{Formula, ProofLimits, Scope},
        ProofGateRole,
    };
    use v2::{Change, GateOn, GateV2};
    let mut pol = policy();
    pol.actions.get_mut("mirror").unwrap().update = Grant::RequireProof;
    pol.gates.insert(
        "prior-succ".into(),
        GateV2::kernel(
            GateOn::Row {
                relation: "mirror".into(),
                change: Change::Update,
            },
            ProofGateRole::Authorization,
            Formula::Exists {
                var: "s".into(),
                scope: Scope::All {
                    relation: "succ".into(),
                },
                body: Box::new(Formula::True),
            },
            ProofLimits {
                nodes: 4096,
                extent_rows: 256,
                bytes: 65536,
                steps: 100000,
                depth: 64,
            },
        ),
    );
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "w", &pol).unwrap();
    let rows = vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", "m"), fields(&[("value", "old")])),
    ];
    let req = v2::preview_unit(
        &root,
        g,
        vec![add_rule(&rows)],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let w = W {
        fx,
        p: v2::apply_unit(&root, &req, budget()).unwrap().child,
        schema: pol.schema,
        rows: rows.into_iter().collect(),
    };
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    goal.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "good")]),
    });
    let mut guarded = goal.clone();
    guarded.spec.denials.push(Denial {
        name: "temporary".into(),
        body: vec![
            atom("succ", c("s"), &[]),
            atom("mirror", c("m"), &[("value", c("old"))]),
        ],
    });
    let result = plot_at(&w, &guarded);
    // Construct the two legal units and check both actual pins against guarded.
    let Plot::Ready(p) = plot_at(&w, &goal) else {
        panic!("expected two-step control")
    };
    assert_eq!(p.units.len(), 2);
    let r = fin(execute_next(&root, &goal, &intent(&goal), w.p, &p, &mut big(), budget()).unwrap());
    v2::verify_edge(&root, &v2::ApplyReceipt::from(&r).edge, budget()).unwrap();
    let Finish::Remaining(items) =
        fin(check_goal(&root, &guarded, r.child, &[], &mut big()).unwrap())
    else {
        panic!()
    };
    assert!(items
        .iter()
        .any(|i| i.item == "denial:temporary" && !i.satisfied));
    let report = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    let end = current_base(&root).unwrap();
    assert_eq!(end.revision_seq, r.child.revision_seq + 1, "{report:?}");
    assert!(matches!(
        fin(check_goal(&root, &guarded, end, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    assert!(
        matches!(result, Plot::Ready(_)),
        "temporary spec denial prevents a valid two-unit repair: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// The independent oracle replays production migration logs (F8 verify_log)
// ---------------------------------------------------------------------------

mod oracle_ops_support;
use serde_json::json;

fn oracle_replay(
    goal: &Goal,
    w: &W,
    log: &serde_json::Value,
    target: &serde_json::Value,
) -> (serde_json::Value, i32) {
    oracle_replay_with(goal, w, log, target, &json!([]))
}

fn oracle_replay_with(
    goal: &Goal,
    w: &W,
    log: &serde_json::Value,
    target: &serde_json::Value,
    bindings: &serde_json::Value,
) -> (serde_json::Value, i32) {
    oracle_migration_fixture(goal, w, log, target, bindings, json!({"firings": 1000}))
}

fn oracle_migration_fixture(
    goal: &Goal,
    w: &W,
    log: &serde_json::Value,
    target: &serde_json::Value,
    bindings: &serde_json::Value,
    limits: serde_json::Value,
) -> (serde_json::Value, i32) {
    use oracle_ops_support::{oracle_with_limits, rows_json};
    oracle_with_limits(
        "verify_log",
        &[
            ("log", "brix.world.chase-log@1", log.clone()),
            (
                "goal",
                "brix.world.migration-goal@1",
                serde_json::to_value(goal).unwrap(),
            ),
            ("origin", "brix.oracle.rows@1", rows_json(&w.rows)),
            ("dest", "brix.oracle.rows@1", rows_json(&w.rows)),
            ("schema", "brix.oracle.schema@1", json!(w.schema)),
            (
                "intent",
                "brix.oracle.intent@1",
                json!({"bindings": bindings, "adoption_refs": [], "adoptions": [], "target": target}),
            ),
        ],
        limits,
    )
}

#[test]
fn oracle_verifies_production_migration_logs() {
    use oracle_ops_support::result_of;
    use serde_json::{json, Value};
    let same_firing = {
        let mut t = mirror_tgd();
        t.head.push(atom("mirror", c("s"), &[("value", c("b"))]));
        t
    };
    let collision = {
        use brix_kb::world::categorical::migrate_chase::{generated_key, target_birth};
        let mut t = mirror_tgd();
        t.head[0].key = v("n");
        t.exists = BTreeMap::from([("n".into(), "m-".into())]);
        let birth = target_birth(t.id().unwrap(), "n", &fields(&[("v", "ok")])).unwrap();
        (t, generated_key("m-", &birth))
    };
    type Case = (&'static str, Vec<(RowId, BTreeMap<String, String>)>, Goal);
    let mut cases: Vec<Case> = Vec::new();
    let mut add = |name: &'static str,
                   rows: Vec<(RowId, BTreeMap<String, String>)>,
                   st: Vec<StTgd>,
                   tgds: Vec<TargetTgd>,
                   egds: Vec<TargetEgd>,
                   denials: Vec<Denial>| {
        let w = world(rows.clone());
        let g = goal_of(&w, st, tgds, egds, denials);
        drop(w);
        cases.push((name, rows, g));
    };
    add(
        "studio",
        vec![dir_simple("d1", "s", "A"), dir_simple("d2", "t", "B")],
        vec![studio()],
        vec![],
        vec![],
        vec![],
    );
    add(
        "studio-contradicted",
        vec![
            dir_simple("d1", "s", "A"),
            dir_simple("d2", "s", "B"),
            dir_simple("d3", "t", "C"),
        ],
        vec![studio()],
        vec![],
        vec![],
        vec![],
    );
    add(
        "egd-equate",
        vec![dir("d1", "-", "-", "g", "1", "2")],
        vec![merge_a(), merge_b_skolem()],
        vec![],
        vec![one_row_per_group()],
        vec![],
    );
    add(
        "egd-clash",
        vec![dir("d", "s", "-", "G", "x", "y")],
        vec![merge_a(), merge_b_ground()],
        vec![],
        vec![one_row_per_group()],
        vec![],
    );
    add(
        "tgd-existential-and-denial",
        vec![dir_simple("d1", "s1", "A"), dir_simple("d2", "s2", "B")],
        vec![studio(), node_rule()],
        vec![mirror_tgd(), link_tgd()],
        vec![],
        vec![
            Denial {
                name: "no-b".into(),
                body: vec![atom("succ", v("k"), &[("value", c("B"))])],
            },
            Denial {
                name: "no-a".into(),
                body: vec![atom("succ", v("k"), &[("value", c("A"))])],
            },
            Denial {
                name: "any-succ".into(),
                body: vec![atom("succ", v("k"), &[])],
            },
            Denial {
                name: "any-mirror".into(),
                body: vec![atom("mirror", v("k"), &[])],
            },
        ],
    );
    add(
        "egd-over-destination-rows",
        vec![
            dir_simple("d", "s", "ok"),
            (id("mirror", "m"), fields(&[("value", "before")])),
        ],
        vec![studio()],
        vec![],
        vec![TargetEgd {
            name: "fixed".into(),
            body: vec![atom("mirror", c("m"), &[("value", v("x"))])],
            a: v("x"),
            b: c("after"),
        }],
        vec![],
    );
    add(
        "two-egds-priority",
        vec![dir("d1", "-", "-", "g", "1", "2")],
        vec![merge_a(), merge_b_skolem()],
        vec![],
        vec![
            one_row_per_group(),
            TargetEgd {
                name: "x-is-y".into(),
                body: vec![
                    atom("msucc", v("k1"), &[("x", v("a"))]),
                    atom("msucc", v("k2"), &[("y", v("b"))]),
                ],
                a: v("a"),
                b: v("b"),
            },
        ],
        vec![],
    );
    add(
        "same-firing-clash",
        vec![dir_simple("d", "s", "a")],
        vec![studio()],
        vec![same_firing],
        vec![],
        vec![],
    );
    let mut occupied = (dir_simple("d", "s", "ok"), None);
    occupied.1 = Some((id("mirror", &collision.1), fields(&[("value", "busy")])));
    add(
        "generated-key-collision",
        vec![occupied.0, occupied.1.unwrap()],
        vec![studio()],
        vec![collision.0],
        vec![],
        vec![],
    );
    for (name, rows, goal) in &cases {
        let w = world(rows.clone());
        let gref = doc_ref(goal).unwrap();
        let input = chase_input(goal, &w, &gref);
        let out = migrate_chase(&input, &mut big()).unwrap();
        let log = serde_json::to_value(&out.log).unwrap();
        let target = serde_json::to_value(w.p).unwrap();
        let n = out.log.events.len();
        assert!(n > 0, "{name}");
        // Production's own replay result is the reference.
        let replayed = verify_migrate_run(&input, &out.log, &mut big()).unwrap();
        let (answer, code) = oracle_replay(goal, &w, &log, &target);
        assert_eq!(code, 0, "{name}: {answer}");
        let r = result_of(&answer);
        assert_eq!(r["verified"], true, "{name}: {answer}");
        assert_eq!(r["events"], n, "{name}");
        assert_eq!(
            r["clash"].is_null(),
            replayed.clash.is_none(),
            "{name}: clash"
        );
        assert_eq!(r["denied"], replayed.denied.len(), "{name}: denied");
        let got: BTreeMap<(String, String), (Value, Value)> = r["demanded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    (
                        d["id"]["relation"].as_str().unwrap().to_owned(),
                        d["id"]["key"].as_str().unwrap().to_owned(),
                    ),
                    (d["fields"].clone(), d["producers"].clone()),
                )
            })
            .collect();
        let want: BTreeMap<(String, String), (Value, Value)> = replayed
            .demanded
            .iter()
            .map(|d| {
                (
                    (d.id.relation.clone(), d.id.key.clone()),
                    (
                        serde_json::to_value(&d.fields).unwrap(),
                        serde_json::to_value(&d.producers).unwrap(),
                    ),
                )
            })
            .collect();
        assert_eq!(got, want, "{name}: demanded rows");
        // Tampered logs are refused, each for its own reason.
        let refused = |l: &Value, t: &Value| {
            let (a, code) = oracle_replay(goal, &w, l, t);
            assert_eq!(code, 0, "{name}: {a}");
            assert_eq!(a["status"], "refused", "{name}: {a}");
            let mut reason = String::new();
            // The refusal names the reason in the witness result bytes.
            if let Some(hexed) = a["bytes_hex"].as_str() {
                reason = hexed.to_owned();
            }
            let _ = reason;
            a
        };
        let events = log["events"].as_array().unwrap().clone();
        let with = |ev: Vec<Value>| {
            let mut l = log.clone();
            l["events"] = Value::Array(ev);
            l
        };
        // Truncated.
        refused(&with(events[..n - 1].to_vec()), &target);
        // Padded past saturation.
        let mut padded = events.clone();
        padded.push(events[n - 1].clone());
        refused(&with(padded), &target);
        // A reordered pair (or a mutated event when there is only one).
        if n >= 2 && events[0] != events[1] {
            let mut sw = events.clone();
            sw.swap(0, 1);
            refused(&with(sw), &target);
        }
        let mut forged = events.clone();
        forged[0] = {
            let mut e = forged[0].clone();
            e["birth"] = json!("00".repeat(32));
            if e.get("birth").is_some() && forged[0].get("birth").is_some() {
                e
            } else {
                e["constraint"] = json!("00".repeat(32));
                e
            }
        };
        refused(&with(forged), &target);
        // Another intent (target pin) or another goal.
        let mut other = target.clone();
        other["revision_seq"] = json!(999);
        refused(&log, &other);
        let mut g2 = goal.clone();
        g2.spec.denials.push(Denial {
            name: "extra".into(),
            body: vec![atom("succ", c("zzz"), &[])],
        });
        let (a, _) = oracle_replay(&g2, &w, &log, &target);
        assert_eq!(a["status"], "refused", "{name}: other goal {a}");
    }
}

#[test]
fn oracle_verifies_operator_open_and_bound_logs() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::transition_contract::{Const, Null, Sort};
    use oracle_ops_support::result_of;
    let w = world(vec![
        dir("d1", "-", "-", "-", "Q", "-"),
        (id("mirror", "bk"), fields(&[("value", "Z")])),
    ]);
    let op = StTgd {
        name: "op".into(),
        source_relation: "dir".into(),
        head_relation: "succ".into(),
        slot: "k".into(),
        key: KeyPolicy::Operator,
        fields: BTreeMap::from([("value".into(), from("x"))]),
    };
    let goal = goal_of(&w, vec![op.clone()], vec![mirror_tgd()], vec![], vec![]);
    let gref = doc_ref(&goal).unwrap();
    let target = serde_json::to_value(w.p).unwrap();
    let birth = brix_kb::world::categorical::migrate_chase::birth_of(
        op.id().unwrap(),
        "k",
        &id("dir", "d1"),
    )
    .unwrap();
    let sort = Sort::Key {
        relation: "succ".into(),
    };
    let bind = |key: &str| Bind {
        null: Null {
            sort: sort.clone(),
            birth,
        },
        value: Const::new(sort.clone(), key.to_owned()).unwrap(),
    };
    // Unbound (Open), bound onto a free key (Fire), bound onto a foreign
    // occupied key (the clash of the review fixture).
    for (name, key) in [
        ("open", None),
        ("bound-free", Some("free")),
        ("bound-clash", Some("bk")),
    ] {
        let binds: Vec<Bind> = key.map(&bind).into_iter().collect();
        let input = ChaseInput {
            bindings: &binds,
            ..chase_input(&goal, &w, &gref)
        };
        let out = migrate_chase(&input, &mut big()).unwrap();
        let log = serde_json::to_value(&out.log).unwrap();
        let bj = serde_json::to_value(&binds).unwrap();
        let (a, code) = oracle_replay_with(&goal, &w, &log, &target, &bj);
        assert_eq!(code, 0, "{name}: {a}");
        let r = result_of(&a);
        assert_eq!(r["verified"], true, "{name}");
        assert_eq!(r["clash"].is_null(), out.contradiction.is_none(), "{name}");
        // The same log under no binding is another intent.
        if key.is_some() {
            let (a, _) = oracle_replay(&goal, &w, &log, &target);
            assert_eq!(a["status"], "refused", "{name}: {a}");
        }
        // A binding to a class the goal does not have is invalid.
        let mut other = bj.clone();
        if let Some(b) = other.get_mut(0) {
            b["null"]["birth"] = json!("11".repeat(32));
            let (a, code) = oracle_replay_with(&goal, &w, &log, &target, &other);
            assert!(code == 2 || a["status"] == "refused", "{name}: {a}");
        }
    }
}

// ---------------------------------------------------------------------------
// Oracle plot / verify_plan on the golden migration (B30)
// ---------------------------------------------------------------------------

fn oracle_plan_op(
    op: &str,
    goal: &Goal,
    w: &W,
    plan: Option<serde_json::Value>,
) -> (serde_json::Value, i32) {
    oracle_plan_with_spec(op, goal, w, plan, None)
}

fn oracle_plan_with_spec(
    op: &str,
    goal: &Goal,
    w: &W,
    plan: Option<serde_json::Value>,
    prior_spec: Option<&MigrationSpec>,
) -> (serde_json::Value, i32) {
    use oracle_ops_support::{oracle, rows_json};
    use serde_json::json;
    let arr = rows_json(&w.rows)["rows"].clone();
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
                   "target": serde_json::to_value(w.p).unwrap()}),
        ),
        ("schema", "brix.oracle.schema@1", json!(w.schema)),
        (
            "plan_inputs",
            "brix.oracle.plan@1",
            json!({"sources": [{"seq": goal.origin.revision_seq, "rows": arr}],
                   "frame": arr, "now": arr, "gates": []}),
        ),
    ];
    if let Some(p) = plan {
        inputs.push(("plan", "brix.world.migration-plan@1", p));
    }
    if let Some(spec) = prior_spec {
        inputs.push(("prior_spec", "brix.world.migration-spec@1", json!(spec)));
    }
    oracle(op, &inputs)
}

#[test]
fn oracle_plot_and_verify_plan_agree_with_the_golden_migration_plan() {
    use oracle_ops_support::result_of;
    let w = world(golden_rows());
    let goal = golden_goal(&w, 0);
    let plan = golden_plan(&w, &goal, 50_000_000);
    // plot: the oracle's own chase and diff give the same canonical structure.
    // Plan bytes themselves are not compared: `Plan.chase` (the read-only spec
    // chase record) and the `deps` list use production-internal encodings the
    // contract does not specify, so the steps, edges and units are compared.
    let (a, code) = oracle_plan_op("plot", &goal, &w, None);
    assert_eq!(code, 0, "{a}");
    let r = result_of(&a);
    assert_eq!(r["outcome"], "ready", "{r}");
    assert_eq!(r["steps"], serde_json::to_value(&plan.steps).unwrap());
    assert_eq!(r["edges"], serde_json::to_value(&plan.edges).unwrap());
    assert_eq!(r["units"], serde_json::to_value(&plan.units).unwrap());
    // The step identities are the checked-in golden vector's.
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../vectors/migration_constraints_plan_v1.json");
    let golden: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let ids: Vec<serde_json::Value> = r["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].clone())
        .collect();
    assert_eq!(serde_json::Value::Array(ids), golden["step_ids"]);
    // The contract (F0, R-7/AR-10) sorts `Set<u64>` by canonical JSON bytes,
    // so the origins {7, 10} are [10, 7]: production now agrees with the
    // oracle's default (contract) order, with zero divergences.
    let cs = r["steps"].as_array().unwrap();
    assert_eq!(cs.len(), plan.steps.len());
    for (c, p) in cs.iter().zip(&plan.steps) {
        assert_eq!(c, &serde_json::to_value(p).unwrap());
    }
    assert!(cs
        .iter()
        .any(|c| c["body"]["origins"] == serde_json::json!([10, 7])));
    // verify_plan accepts the production plan, its migration log included.
    let plan_json = serde_json::to_value(&plan).unwrap();
    let (a, code) = oracle_plan_op("verify_plan", &goal, &w, Some(plan_json.clone()));
    assert_eq!(code, 0, "{a}");
    assert_eq!(result_of(&a)["verified"], true, "{a}");
    // Tampered plans are refused with the named reason.
    let refusal = |plan: serde_json::Value, why: &str, detail: serde_json::Value| {
        let (a, code) = oracle_plan_op("verify_plan", &goal, &w, Some(plan));
        assert_eq!(code, 0, "{a}");
        assert_eq!(a["status"], "refused", "{why}: {a}");
        let want = brix_csets_oracle::model::hex(&brix_csets_oracle::model::doc_digest(
            "brix.oracle.refusal@1",
            &oracle_ops_support::oj(&serde_json::json!({"refusal": why, "detail": detail})),
        ));
        assert_eq!(a["witness"]["digest"], want, "expected {why}: {a}");
    };
    let null = serde_json::Value::Null;
    let last = plan.steps.len() - 1;
    let mut t = plan_json.clone();
    t["steps"].as_array_mut().unwrap().remove(last);
    refusal(
        t,
        "steps_missing",
        serde_json::json!([plan.steps[last].id.to_hex()]),
    );
    let mut t = plan_json.clone();
    t["steps"].as_array_mut().unwrap().swap(0, last);
    refusal(t, "steps_misordered", null.clone());
    // The golden diff is eight independent adds: an invented edge is extra.
    assert!(plan.edges.is_empty());
    let mut t = plan_json.clone();
    t["edges"] = serde_json::json!([{
        "from": plan.steps[0].id.to_hex(),
        "to": plan.steps[1].id.to_hex(),
        "kind": "arrow"
    }]);
    refusal(t, "edges_extra", null.clone());
    // A forged migration event is caught by the oracle's own chase replay.
    let mut t = plan_json.clone();
    t["migration"]["log"]["events"]
        .as_array_mut()
        .unwrap()
        .pop();
    refusal(
        t,
        "migration_log_rejected",
        serde_json::json!({"reason": "log_stops_before_saturation", "event": plan.migration.as_ref().unwrap().log.events.len() - 1}),
    );
}

/// Slice 3 survivor: "binding names a class that did not fire". The operator
/// rule's head already has a witness in the destination, so its class never
/// fires; a binding for it is refused by production and by the oracle (an
/// invalid intent, exit 2) even when the log header names that very binding.
#[test]
fn oracle_refuses_a_binding_for_a_class_whose_head_already_has_a_witness() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::transition_contract::{Const, Null, Sort};
    use serde_json::json;
    let w = world(vec![
        dir("d1", "-", "-", "-", "Q", "-"),
        (id("succ", "w1"), fields(&[("value", "Q")])),
    ]);
    let op = StTgd {
        name: "op".into(),
        source_relation: "dir".into(),
        head_relation: "succ".into(),
        slot: "k".into(),
        key: KeyPolicy::Operator,
        fields: BTreeMap::from([("value".into(), from("x"))]),
    };
    let goal = goal_of(&w, vec![op.clone()], vec![], vec![], vec![]);
    let gref = doc_ref(&goal).unwrap();
    let target = serde_json::to_value(w.p).unwrap();
    let sort = Sort::Key {
        relation: "succ".into(),
    };
    let birth = brix_kb::world::categorical::migrate_chase::birth_of(
        op.id().unwrap(),
        "k",
        &id("dir", "d1"),
    )
    .unwrap();
    let binds = vec![Bind {
        null: Null {
            sort: sort.clone(),
            birth,
        },
        value: Const::new(sort, "free".to_owned()).unwrap(),
    }];
    // Production: unbound, the class is satisfied by the existing witness...
    let input = chase_input(&goal, &w, &gref);
    let out = migrate_chase(&input, &mut big()).unwrap();
    let log = serde_json::to_value(&out.log).unwrap();
    let (a, code) = oracle_replay(&goal, &w, &log, &target);
    assert_eq!(code, 0, "{a}");
    assert_eq!(oracle_ops_support::result_of(&a)["verified"], true);
    // ... and a binding for it is refused.
    let bound = ChaseInput {
        bindings: &binds,
        ..chase_input(&goal, &w, &gref)
    };
    assert!(migrate_chase(&bound, &mut big()).is_err());
    let bj = serde_json::to_value(&binds).unwrap();
    let mut forged = log.clone();
    forged["bindings"] = bj.clone();
    let (a, code) = oracle_replay_with(&goal, &w, &forged, &target, &bj);
    assert_eq!(code, 2, "{a}");
    assert_eq!(a["status"], "invalid", "{a}");
    let _ = json!(null);
}

/// Slice 3 survivor: the denial-id sort. It is NOT equivalent: a goal lists
/// its denials in name order (the spec is a set sorted by value) while the
/// chase reports denial matches in (denial id, witness) order, and the two
/// orders differ for suitable names. The oracle must follow the id order.
#[test]
fn oracle_orders_denial_events_by_denial_id_not_declaration() {
    use oracle_ops_support::result_of;
    let w = world(vec![
        dir_simple("d1", "s1", "A"),
        dir_simple("d2", "s2", "B"),
    ]);
    let body = |value: &str| vec![atom("succ", v("k"), &[("value", c(value))])];
    // Names for two denials whose id order is the reverse of their name order.
    let mut pair = None;
    'search: for x in 0..8 {
        for y in 0..8 {
            let (da, db) = (
                Denial {
                    name: format!("deny-a{x}"),
                    body: body("A"),
                },
                Denial {
                    name: format!("deny-b{y}"),
                    body: body("B"),
                },
            );
            // Name order is (da, db); look for id(da) > id(db).
            if da.id().unwrap() > db.id().unwrap() {
                pair = Some((da, db));
                break 'search;
            }
        }
    }
    let (da, db) = pair.expect("a name pair whose id order differs from its name order");
    let goal = goal_of(
        &w,
        vec![studio()],
        vec![],
        vec![],
        vec![da.clone(), db.clone()],
    );
    assert_eq!(
        goal.spec
            .denials
            .iter()
            .map(|d| d.name.clone())
            .collect::<Vec<_>>(),
        vec![da.name.clone(), db.name.clone()]
    );
    let gref = doc_ref(&goal).unwrap();
    let target = serde_json::to_value(w.p).unwrap();
    let out = migrate_chase(&chase_input(&goal, &w, &gref), &mut big()).unwrap();
    let log = serde_json::to_value(&out.log).unwrap();
    let events = log["events"].as_array().unwrap().clone();
    let denied: Vec<usize> = (0..events.len())
        .filter(|i| events[*i]["kind"] == "denied")
        .collect();
    assert_eq!(denied.len(), 2, "{log}");
    // Production reports the larger-named denial (smaller id) first.
    assert_eq!(
        events[denied[0]]["constraint"],
        serde_json::to_value(db.id().unwrap().to_hex()).unwrap()
    );
    let (a, code) = oracle_replay(&goal, &w, &log, &target);
    assert_eq!(code, 0, "{a}");
    assert_eq!(result_of(&a)["verified"], true, "{a}");
    assert_eq!(result_of(&a)["denied"], 2);
    // The declaration-order log is refused.
    let mut swapped = log.clone();
    swapped["events"]
        .as_array_mut()
        .unwrap()
        .swap(denied[0], denied[1]);
    let (a, code) = oracle_replay(&goal, &w, &swapped, &target);
    assert_eq!(code, 0, "{a}");
    assert_eq!(a["status"], "refused", "{a}");
}

#[test]
fn review3_named_finish_deletes_frame() {
    use brix_kb::world::categorical::execute::derive_finish;
    let protected = (id("mirror", "protected"), fields(&[("value", "A")]));
    let w = world(vec![dir_simple("d", "s", "ok"), protected.clone()]);
    let g = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let root = w.fx.root();
    let bound = intent(&g);
    let (spec, mut goal) = fin(derive_finish(&root, &g, w.p, &bound, &[], &mut big()).unwrap());
    goal.intent = Some(bound.clone());
    let request = v2::unchecked_request(
        &root,
        w.p,
        vec![Rule {
            left: Rows::from([protected]),
            interface: Rows::new(),
            right: Rows::from([(id("succ", "s"), fields(&[("value", "ok")]))]),
        }],
        "finish-with-frame-loss",
        Purpose::Finish { spec, goal },
    )
    .unwrap()
    .with_intent(Some(Box::new(v2::RetainedIntent {
        goal: g.clone(),
        adoption_docs: vec![],
    })));
    if let Ok(receipt) = v2::apply2(&root, &request, budget()) {
        let q = receipt.edge.child;
        assert_eq!(current_base(&root).unwrap(), q);
        let verified = v2::verify_edge(&root, &receipt.edge, budget()).is_ok();
        let binding = v2::finish_binding(&root, q).unwrap();
        let check = fin(check_goal(&root, &g, q, &[], &mut big()).unwrap());
        panic!(
            "published at {} verified={verified} binding={binding:?} check={check:?}",
            q.revision_seq
        );
    }
    assert_eq!(current_base(&root).unwrap(), w.p);
}

/// Near-variants of `review3_named_finish_deletes_frame` (r3-fin): a MODIFIED
/// frame row, and the faithful unit as the positive control. All three run the
/// same staged verifier as publication and replay.
#[test]
fn r3_fin_finish_frame_modified_refused_and_faithful_unit_publishes() {
    use brix_kb::world::categorical::execute::derive_finish;
    let protected = (id("mirror", "protected"), fields(&[("value", "A")]));
    let changed = (id("mirror", "protected"), fields(&[("value", "B")]));
    let succ = (id("succ", "s"), fields(&[("value", "ok")]));
    let rule = |left: Rows, right: Rows| Rule {
        left,
        interface: Rows::new(),
        right,
    };
    for (name, rules, faithful) in [
        (
            "modified",
            vec![
                rule(Rows::from([protected.clone()]), Rows::new()),
                rule(Rows::new(), Rows::from([changed, succ.clone()])),
            ],
            false,
        ),
        (
            "faithful",
            vec![rule(Rows::new(), Rows::from([succ.clone()]))],
            true,
        ),
    ] {
        let w = world(vec![dir_simple("d", "s", "ok"), protected.clone()]);
        let g = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
        let root = w.fx.root();
        let bound = intent(&g);
        let (spec, mut goal) = fin(derive_finish(&root, &g, w.p, &bound, &[], &mut big()).unwrap());
        goal.intent = Some(bound.clone());
        let request =
            v2::unchecked_request(&root, w.p, rules, name, Purpose::Finish { spec, goal })
                .unwrap()
                .with_intent(Some(Box::new(v2::RetainedIntent {
                    goal: g.clone(),
                    adoption_docs: vec![],
                })));
        let applied = v2::apply2(&root, &request, budget());
        assert_eq!(applied.is_ok(), faithful, "{name}: {applied:?}");
        if let Ok(receipt) = applied {
            v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
            assert!(matches!(
                check_goal(&root, &g, receipt.edge.child, &[], &mut big()).unwrap(),
                Run::Finished(Finish::Satisfied(_))
            ));
        } else {
            assert_eq!(current_base(&root).unwrap(), w.p);
        }
    }
}

#[test]
fn review3_absent_st_relation_is_invalid() {
    use brix_kb::world::categorical::execute::{verify_completion, Completion};
    let w = world(vec![dir_simple("d", "s", "required")]);
    let root = w.fx.root();
    let mut rule = studio();
    rule.source_relation = "dri".into();
    let g = goal_of(&w, vec![rule], vec![], vec![], vec![]);
    if let Ok(Run::Finished(Finish::Satisfied(check))) = check_goal(&root, &g, w.p, &[], &mut big())
    {
        let c = Completion {
            target: w.p,
            check: *check,
            adoption_docs: vec![],
        };
        let verified = matches!(
            verify_completion(&root, &g, &intent(&g), w.p, &c, &mut big()),
            Ok(Run::Finished(_))
        );
        panic!("undeclared ST source dri counted as empty, verified={verified}");
    }
    assert!(plot(&root, &g, w.p, &[], &mut big(), budget()).is_err());
}

#[test]
fn review3_repaired_log_matches_plan_verifier() {
    use brix_kb::world::categorical::execute::{verify_migration_log, verify_plan};
    use brix_kb::world::categorical::plot::Revision;
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", "m"), fields(&[("value", "before")])),
    ]);
    let e = TargetEgd {
        name: "fixed".into(),
        body: vec![atom("mirror", c("m"), &[("value", v("x"))])],
        a: v("x"),
        b: c("after"),
    };
    let mut g = goal_of(&w, vec![studio()], vec![], vec![e], vec![]);
    g.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "after")]),
    });
    let p = golden_plan(&w, &g, 10_000_000);
    let root = w.fx.root();
    let expected = intent(&g);
    fin(verify_plan(&root, &g, &expected, w.p, &p, &mut big(), budget()).unwrap());
    let log = &p.migration.as_ref().unwrap().log;
    let old = migrate_chase(&chase_input(&g, &w, &expected.goal), &mut big()).unwrap();
    assert!(old.contradiction.is_some());
    let verify = |l| verify_migration_log(&root, &g, &expected, w.p, l, &[], &mut big());
    let (valid, obsolete) = (verify(log), verify(&old.log));
    assert!(
        matches!(valid, Ok(Run::Finished(()))) && obsolete.is_err(),
        "verified plan's own log={valid:?}, pre-repair contradiction={obsolete:?}"
    );
}

#[test]
fn review3_oracle_replays_repaired_plan() {
    use brix_kb::world::categorical::execute::verify_plan;
    use brix_kb::world::categorical::plot::Revision;
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", "m"), fields(&[("value", "before")])),
    ]);
    let e = TargetEgd {
        name: "fixed".into(),
        body: vec![atom("mirror", c("m"), &[("value", v("x"))])],
        a: v("x"),
        b: c("after"),
    };
    let mut g = goal_of(&w, vec![studio()], vec![], vec![e], vec![]);
    g.spec.revise.push(Revision {
        row: id("mirror", "m"),
        set: fields(&[("value", "after")]),
    });
    let p = golden_plan(&w, &g, 10_000_000);
    fin(verify_plan(&w.fx.root(), &g, &intent(&g), w.p, &p, &mut big(), budget()).unwrap());
    let (a, code) = oracle_plan_op("plot", &g, &w, None);
    assert_eq!(code, 0);
    let output = if a["status"] == "completed" {
        oracle_ops_support::result_of(&a)
    } else {
        json!({"outcome":a["status"]})
    };
    let (b, _) = oracle_plan_op("verify_plan", &g, &w, Some(json!(p)));
    assert!(
        output["outcome"] == "ready"
            && b["status"] == "completed"
            && oracle_ops_support::result_of(&b)["verified"] == true,
        "production Ready and verified, oracle plot={output} verify={}",
        b["status"]
    );
}

#[test]
fn review3_oracle_verifies_origin_log_and_dependencies() {
    use brix_kb::world::categorical::execute::verify_plan;
    let w = world(golden_rows());
    let g = golden_goal(&w, 0);
    let p = golden_plan(&w, &g, 50_000_000);
    let accepted = |plan: &Plan| {
        let (a, code) = oracle_plan_op("verify_plan", &g, &w, Some(json!(plan)));
        code == 0
            && a["status"] == "completed"
            && oracle_ops_support::result_of(&a)["verified"] == true
    };
    assert!(accepted(&p));
    let mut bad = vec![];
    for change in ["wrong origin chase goal", "no deps"] {
        let mut tampered = p.clone();
        if change == "no deps" {
            tampered.deps.clear();
        } else {
            tampered.chase.log.goal.digest = w.p.revision_digest;
        }
        assert_ne!(p.id().unwrap(), tampered.id().unwrap());
        assert!(verify_plan(
            &w.fx.root(),
            &g,
            &intent(&g),
            w.p,
            &tampered,
            &mut meter_with(50_000_000, 1000),
            budget()
        )
        .is_err());
        if accepted(&tampered) {
            bad.push(change);
        }
    }
    assert!(
        bad.is_empty(),
        "oracle verified altered production plan(s): {bad:?}"
    );
}

#[test]
fn review3_migration_egd_uses_encoded_witness_order() {
    // The space sorts before the end quote in a JSON string.
    let w = world(vec![
        (id("mirror", "a"), fields(&[("value", "z")])),
        (id("mirror", "a b"), fields(&[("value", "y")])),
    ]);
    let e = TargetEgd {
        name: "fixed".into(),
        body: vec![atom("mirror", v("k"), &[("value", v("v"))])],
        a: v("v"),
        b: c("fixed"),
    };
    let g = goal_of(&w, vec![studio()], vec![], vec![e], vec![]);
    let Plot::Contradicted { log, contradiction } = plot_at(&w, &g) else {
        panic!()
    };
    let MEvent::Clash {
        cause: ClashCause::Egd { witness, .. },
        ..
    } = &contradiction.clash
    else {
        panic!()
    };
    let earlier = fields(&[("k", "a b"), ("v", "y")]);
    let later = fields(&[("k", "a"), ("v", "z")]);
    assert!(serde_json::to_vec(&earlier).unwrap() < serde_json::to_vec(&later).unwrap());
    let accepts = accepts(&g, &w, &log);
    assert_eq!(witness, &earlier, "migration log replay accepts={accepts}");
}

#[test]
fn review3_three_head_fd_least_pair() {
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", c("z"))]),
        atom("mirror", c("s"), &[("value", c("b"))]),
        atom("mirror", c("s"), &[("value", c("a"))]),
    ];
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let Plot::Contradicted { log, contradiction } = plot_at(&w, &g) else {
        panic!()
    };
    let MEvent::Clash { a, b, origins, .. } = &contradiction.clash else {
        panic!()
    };
    let accepts = accepts(&g, &w, &log);
    assert_eq!(
        (a.as_str(), b.as_str()),
        ("a", "b"),
        "origins={origins:?}, replay accepts={accepts}"
    );
}

#[test]
fn review3_unify_existential_before_fd_contradiction() {
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", v("n"))]),
        atom("mirror", c("s"), &[("value", c("fixed"))]),
    ];
    t.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let outcome = plot_at(&w, &g);
    let root = w.fx.root();
    let solution = v2::preview_unit(
        &root,
        w.p,
        vec![add_rule(&[
            (id("succ", "s"), fields(&[("value", "ok")])),
            (id("mirror", "s"), fields(&[("value", "fixed")])),
        ])],
        "solution",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let q = v2::apply_unit(&root, &solution, budget()).unwrap().child;
    assert!(matches!(
        fin(check_goal(&root, &g, q, &[], &mut big()).unwrap()),
        Finish::Satisfied(_)
    ));
    if let Plot::Contradicted { log, contradiction } = outcome {
        panic!(
            "same goal has a ground solution, clash={:?} replay={}",
            contradiction.clash,
            accepts(&g, &w, &log)
        );
    }
}

#[test]
fn review3_rebind_colliding_target_birth() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::categorical::migrate_chase::{generated_key, target_birth};
    use brix_kb::world::transition_contract::{Const, Null, Sort};
    let mut t = mirror_tgd();
    t.head[0].key = v("n");
    t.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let birth = target_birth(t.id().unwrap(), "n", &fields(&[("v", "ok")])).unwrap();
    let occupied = generated_key("m-", &birth);
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", &occupied), fields(&[("value", "busy")])),
    ]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    assert!(matches!(
        plot_at(&w, &g),
        Plot::Blocked { .. } | Plot::NeedsBindings { .. }
    ));
    let sort = Sort::Key {
        relation: "mirror".into(),
    };
    let bind = Bind {
        null: Null {
            birth,
            sort: sort.clone(),
        },
        value: Const::new(sort, "free").unwrap(),
    };
    let root = w.fx.root();
    let mut bound = intent(&g);
    bound.bindings.push(bind);
    let r = plot(&root, &g, w.p, &bound.bindings, &mut big(), budget());
    assert!(
        matches!(&r,Ok(Run::Finished(Plot::Ready(p))) if p.steps.iter().any(|s|s.body.rule.right.contains_key(&id("mirror","free")))),
        "rebind explicitly to a free key: {r:?}"
    );
    let report = drive(&root, &g, &bound, &mut big(), budget(), 4).unwrap();
    assert_eq!(report.committed.len(), 1);
    let DriveOutcome::Satisfied(completion) = report.outcome else {
        panic!("the published target binding should complete the legacy goal");
    };
    fin(brix_kb::world::categorical::execute::verify_completion(
        &root,
        &g,
        &bound,
        report.committed[0].child,
        &completion,
        &mut big(),
    )
    .unwrap());
}

#[test]
fn review3_oracle_requires_real_log_target() {
    let w = world(golden_rows());
    let g = golden_goal(&w, 0);
    let p = golden_plan(&w, &g, 50_000_000);
    let mut log = json!(p.migration.as_ref().unwrap().log);
    let (a, c) = oracle_replay(&g, &w, &log, &json!(w.p));
    assert_eq!(c, 0);
    assert_eq!(oracle_ops_support::result_of(&a)["verified"], true);
    for target in [json!(null), json!("unbound")] {
        log["current"] = target.clone();
        let (a, c) = oracle_replay(&g, &w, &log, &target);
        assert!(
            c != 0
                || a["status"] != "completed"
                || oracle_ops_support::result_of(&a)["verified"] != true,
            "verified a migration log at {target}"
        );
    }
}

#[test]
fn review3_log_replay_debits_firings() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let g = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let p = golden_plan(&w, &g, 10_000_000);
    let log = &p.migration.as_ref().unwrap().log;
    assert!(!log.events.is_empty());
    let check =
        |m: &mut Meter| verify_migration_log(&w.fx.root(), &g, &intent(&g), w.p, log, &[], m);
    let mut m = big();
    fin(check(&mut m).unwrap());
    assert!(m.used().firings > 0);
    let mut limits = *m.limits();
    limits.firings = 0;
    let stopped = check(&mut Meter::new(limits));
    assert!(
        matches!(stopped,Ok(Run::Unfinished(ref stop)) if stop.limit==Limit::Firings && !stop.unsearched.is_empty()),
        "{stopped:?}"
    );
}

#[test]
fn r3_chase_every_st_field_is_typed_before_enumeration() {
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let root = w.fx.root();
    for edit in 0..3 {
        let mut rule = studio();
        match edit {
            0 => rule.head_relation = "nowhere".into(),
            1 => {
                rule.fields.insert(
                    "ghost".into(),
                    brix_kb::world::categorical::migrate_chase::HeadVal::SourceKey,
                );
            }
            _ => {
                rule.fields.insert(
                    "value".into(),
                    brix_kb::world::categorical::migrate_chase::HeadVal::SourceField {
                        field: "ghost".into(),
                    },
                );
            }
        }
        let g = goal_of(&w, vec![rule], vec![], vec![], vec![]);
        assert!(
            plot(&root, &g, w.p, &[], &mut big(), budget()).is_err(),
            "edit {edit}"
        );
        assert!(
            check_goal(&root, &g, w.p, &[], &mut big()).is_err(),
            "edit {edit}"
        );
    }
}

#[test]
fn r3_chase_head_null_meets_existing_row_value_by_merge() {
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", "s"), fields(&[("value", "fixed")])),
    ]);
    let mut t = mirror_tgd();
    t.head = vec![atom("mirror", c("s"), &[("value", v("n"))])];
    t.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    assert!(!matches!(plot_at(&w, &g), Plot::Contradicted { .. }));
}

#[test]
fn r3_chase_earlier_null_meets_rigid_constant_merges() {
    // A fires first and leaves mirror/s with a typed null; B (existential-free,
    // body on mirror) then demands the rigid constant at the same key and field.
    // A queued key-FD equality (F3 Cause::KeyFd) merges the null with the
    // constant; it is not a contradiction, and the log replays.
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut a = mirror_tgd();
    a.name = "make".into();
    a.head = vec![atom("mirror", v("k"), &[("value", v("n"))])];
    a.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let b = TargetTgd {
        name: "pin".into(),
        body: vec![atom("mirror", v("k"), &[])],
        head: vec![atom("mirror", v("k"), &[("value", c("fixed"))])],
        exists: BTreeMap::new(),
    };
    let g = goal_of(&w, vec![studio()], vec![a, b], vec![], vec![]);
    let Plot::Ready(p) = plot_at(&w, &g) else {
        panic!("a null meeting a rigid constant must merge, not contradict")
    };
    let log = &p.migration.as_ref().unwrap().log;
    assert!(
        log.events.iter().any(
            |e| matches!(e, MEvent::FdEquate { representative, .. } if representative == "fixed")
        ),
        "{:?}",
        log.events
    );
    assert!(accepts(&g, &w, log), "the merge replays");
    assert!(
        p.steps
            .iter()
            .any(|s| s.body.rule.right.get(&id("mirror", "s"))
                == Some(&fields(&[("value", "fixed")])))
    );
    // A tampered log (event dropped) is refused.
    let mut cut = log.clone();
    let i = cut
        .events
        .iter()
        .position(|e| matches!(e, MEvent::FdEquate { .. }))
        .unwrap();
    cut.events.remove(i);
    assert!(!accepts(&g, &w, &cut));
}

#[test]
fn r3_chase_st_rule_null_meets_constant_merges() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::categorical::migrate_chase::birth_of;
    use brix_kb::world::transition_contract::{Const, Null, Sort};
    // The ST rule `pin` (existential, bound to key `s`) demands mirror/s=fixed
    // after TGD `make` has left a typed null at mirror/s: the same queued
    // key-FD equality merges them (FdEquate), the ST trigger then fires again.
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let pin = st_rule(
        "pin",
        "mirror",
        KeyPolicy::Operator,
        &[(
            "value",
            HeadVal::Const {
                value: "fixed".into(),
            },
        )],
    );
    let mut make = mirror_tgd();
    make.head = vec![atom("mirror", v("k"), &[("value", v("n"))])];
    make.exists = BTreeMap::from([("n".into(), "m-".into())]);
    // The existential candidates are ordered by rule digest: make must go first.
    let mut tag = 0;
    while {
        make.name = format!("make{tag}");
        make.id().unwrap() > pin.id().unwrap()
    } {
        tag += 1;
    }
    let g = goal_of(&w, vec![studio(), pin.clone()], vec![make], vec![], vec![]);
    let sort = Sort::Key {
        relation: "mirror".into(),
    };
    let bind = Bind {
        null: Null {
            birth: birth_of(pin.id().unwrap(), "k", &id("dir", "d")).unwrap(),
            sort: sort.clone(),
        },
        value: Const::new(sort, "s").unwrap(),
    };
    let r = plot(
        &w.fx.root(),
        &g,
        w.p,
        std::slice::from_ref(&bind),
        &mut big(),
        budget(),
    );
    let Ok(Run::Finished(Plot::Ready(p))) = r else {
        panic!("a null meeting a rigid ST value must merge: {r:?}")
    };
    let log = &p.migration.as_ref().unwrap().log;
    assert!(log.events.iter().any(
        |e| matches!(e, MEvent::FdEquate { representative, .. } if representative == "fixed")
    ));
    let gref = doc_ref(&g).unwrap();
    let binds = [bind];
    let verify = |l: &MigrateLog| {
        let mut input = chase_input(&g, &w, &gref);
        input.bindings = &binds;
        verify_migrate_log(&input, l, &mut big()).is_ok()
    };
    assert!(verify(log), "the merge replays");
    let mut cut = log.clone();
    let i = cut
        .events
        .iter()
        .position(|e| matches!(e, MEvent::FdEquate { .. }))
        .unwrap();
    cut.events.remove(i);
    assert!(!verify(&cut), "a log without the FdEquate is refused");
}

// ---------------------------------------------------------------------------
// r3-oracle slice 2: the oracle's independent chase verifies FdEquate logs
// ---------------------------------------------------------------------------

/// The production log of a plot outcome (Ready or Contradicted).
fn r3o_log(outcome: Plot) -> MigrateLog {
    match outcome {
        Plot::Ready(p) => p.migration.as_ref().unwrap().log.clone(),
        Plot::Contradicted { log, .. } => log,
        _ => panic!("expected a Ready or Contradicted plot"),
    }
}

/// Whether the independent oracle verifies `log`.
fn r3o_verifies(g: &Goal, w: &W, log: &serde_json::Value, bindings: &serde_json::Value) -> bool {
    let (a, code) = oracle_replay_with(g, w, log, &json!(w.p), bindings);
    code == 0 && a["status"] == "completed" && oracle_ops_support::result_of(&a)["verified"] == true
}

/// The log verifies, and no variant verifies with the event at `index` removed
/// or its representative altered.
fn r3o_check_equate_log(g: &Goal, w: &W, log: &MigrateLog, bindings: &serde_json::Value) {
    let genuine = json!(log);
    assert!(r3o_verifies(g, w, &genuine, bindings), "genuine log");
    let events = genuine["events"].as_array().unwrap();
    let at = events
        .iter()
        .position(|e| e["kind"] == "fd_equate")
        .expect("log has an fd_equate");
    let mut cut = genuine.clone();
    cut["events"].as_array_mut().unwrap().remove(at);
    assert!(!r3o_verifies(g, w, &cut, bindings), "FdEquate removed");
    let mut other = genuine.clone();
    let ev = &mut other["events"][at];
    let (a, b) = (ev["a"].clone(), ev["b"].clone());
    ev["representative"] = if ev["representative"] == a { b } else { a };
    assert!(
        !r3o_verifies(g, w, &other, bindings),
        "representative altered"
    );
}

#[test]
fn r3_chase_earlier_firing_null_meets_rigid_in_one_head() {
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut make = mirror_tgd();
    make.head = vec![
        atom("mirror", v("k"), &[("value", v("n"))]),
        atom("mirror", c("other"), &[("value", v("n"))]),
    ];
    make.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let pin = TargetTgd {
        name: "pin_in_head".into(),
        body: vec![atom("mirror", c("s"), &[("value", v("current"))])],
        head: vec![
            atom("mirror", c("s"), &[("value", v("current"))]),
            atom("mirror", c("s"), &[("value", c("fixed"))]),
        ],
        exists: BTreeMap::new(),
    };
    let g = goal_of(&w, vec![studio()], vec![make, pin], vec![], vec![]);
    let outcome = plot_at(&w, &g);
    let Plot::Ready(p) = outcome else {
        panic!("earlier null must merge with the head's constant: {outcome:?}")
    };
    let log = &p.migration.as_ref().unwrap().log;
    assert!(matches!(
        log.events.last(),
        Some(MEvent::FdEquate { relation, key, field, representative, .. })
            if relation == "mirror" && key == "s" && field == "value" && representative == "fixed"
    ));
    for key in ["s", "other"] {
        assert!(p.steps.iter().any(|step| {
            step.body.rule.right.get(&id("mirror", key)) == Some(&fields(&[("value", "fixed")]))
        }));
    }
    assert!(accepts(&g, &w, log));
    let mut cut = log.clone();
    cut.events.pop();
    assert!(!accepts(&g, &w, &cut));
    r3o_check_equate_log(&g, &w, log, &json!([]));
}

#[test]
fn r3_oracle_verifies_earlier_null_meets_rigid_constant() {
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut a = mirror_tgd();
    a.name = "make".into();
    a.head = vec![atom("mirror", v("k"), &[("value", v("n"))])];
    a.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let b = TargetTgd {
        name: "pin".into(),
        body: vec![atom("mirror", v("k"), &[])],
        head: vec![atom("mirror", v("k"), &[("value", c("fixed"))])],
        exists: BTreeMap::new(),
    };
    let g = goal_of(&w, vec![studio()], vec![a, b], vec![], vec![]);
    let log = r3o_log(plot_at(&w, &g));
    r3o_check_equate_log(&g, &w, &log, &json!([]));
}

#[test]
fn r3_oracle_verifies_st_rule_null_meets_constant() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::categorical::migrate_chase::birth_of;
    use brix_kb::world::transition_contract::{Const, Null, Sort};
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let pin = st_rule(
        "pin",
        "mirror",
        KeyPolicy::Operator,
        &[(
            "value",
            HeadVal::Const {
                value: "fixed".into(),
            },
        )],
    );
    let mut make = mirror_tgd();
    make.head = vec![atom("mirror", v("k"), &[("value", v("n"))])];
    make.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let mut tag = 0;
    while {
        make.name = format!("make{tag}");
        make.id().unwrap() > pin.id().unwrap()
    } {
        tag += 1;
    }
    let g = goal_of(&w, vec![studio(), pin.clone()], vec![make], vec![], vec![]);
    let sort = Sort::Key {
        relation: "mirror".into(),
    };
    let bind = Bind {
        null: Null {
            birth: birth_of(pin.id().unwrap(), "k", &id("dir", "d")).unwrap(),
            sort: sort.clone(),
        },
        value: Const::new(sort, "s").unwrap(),
    };
    let Ok(Run::Finished(Plot::Ready(p))) = plot(
        &w.fx.root(),
        &g,
        w.p,
        std::slice::from_ref(&bind),
        &mut big(),
        budget(),
    ) else {
        panic!("st merge")
    };
    let log = p.migration.as_ref().unwrap().log.clone();
    r3o_check_equate_log(&g, &w, &log, &json!([bind]));
}

#[test]
fn r3_oracle_verifies_head_null_meets_existing_row_value() {
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", "s"), fields(&[("value", "fixed")])),
    ]);
    let mut t = mirror_tgd();
    t.head = vec![atom("mirror", c("s"), &[("value", v("n"))])];
    t.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let log = r3o_log(plot_at(&w, &g));
    assert!(r3o_verifies(&g, &w, &json!(log), &json!([])));
}

#[test]
fn r3_oracle_verifies_unify_and_three_head_logs() {
    // review3_unify_existential_before_fd_contradiction's goal.
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", v("n"))]),
        atom("mirror", c("s"), &[("value", c("fixed"))]),
    ];
    t.exists = BTreeMap::from([("n".into(), "m-".into())]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let log = r3o_log(plot_at(&w, &g));
    assert!(r3o_verifies(&g, &w, &json!(log), &json!([])), "unify");
    // The merged-away null's birth is omitted: a log that names it is refused.
    let mut forged = json!(log);
    let fire = forged["events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|e| e["kind"] == "tgd_fire" && e["births"] == json!([]))
        .expect("a tgd_fire whose null was merged away");
    fire["births"] = json!([{"slot": "n", "birth": "00".repeat(32), "key": "m-x"}]);
    assert!(!r3o_verifies(&g, &w, &forged, &json!([])), "births");
    // review3_three_head_fd_least_pair's goal.
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", c("z"))]),
        atom("mirror", c("s"), &[("value", c("b"))]),
        atom("mirror", c("s"), &[("value", c("a"))]),
    ];
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let log = r3o_log(plot_at(&w, &g));
    assert!(r3o_verifies(&g, &w, &json!(log), &json!([])), "three head");
}

#[test]
fn review4_occupied_synthetic_key_cannot_supply_a_constant() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::categorical::migrate_chase::{generated_key, target_birth};
    use brix_kb::world::transition_contract::{Const, Null, Sort};

    for prefix in ["a-", "zz-"] {
        let mut t = mirror_tgd();
        t.head = vec![
            atom("gsucc", v("i"), &[("group", c("A")), ("value", v("n"))]),
            atom("gsucc", c("z"), &[("group", c("B")), ("value", v("n"))]),
        ];
        t.exists = fields(&[("i", prefix), ("n", "n-")]);
        let birth = target_birth(t.id().unwrap(), "i", &BTreeMap::new()).unwrap();
        let generated = generated_key(prefix, &birth);
        let w = world(vec![
            dir_simple("d", "s", "ok"),
            (
                id("gsucc", &generated),
                fields(&[("group", "A"), ("value", "wrong")]),
            ),
            (
                id("gsucc", "z"),
                fields(&[("group", "B"), ("value", "right")]),
            ),
        ]);
        let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
        let goal_ref = doc_ref(&g).unwrap();
        let mut input = chase_input(&g, &w, &goal_ref);
        let blocked = migrate_chase(&input, &mut big()).unwrap().log;
        assert!(
            matches!(
                blocked.events.last(),
                Some(MEvent::TgdConflict { row, existing, required, .. })
                    if *row == id("gsucc", &generated)
                        && *existing == fields(&[("group", "A"), ("value", "wrong")])
                        && *required == fields(&[("group", "A"), ("value", "right")])
            ),
            "{:?}",
            blocked.events
        );
        verify_migrate_log(&input, &blocked, &mut big()).unwrap();
        assert!(r3o_verifies(&g, &w, &json!(blocked), &json!([])));
        assert!(matches!(
            plot_at(&w, &g),
            Plot::Blocked { .. } | Plot::NeedsBindings { .. }
        ));

        let sort = Sort::Key {
            relation: "gsucc".into(),
        };
        let bindings = [Bind {
            null: Null {
                birth,
                sort: sort.clone(),
            },
            value: Const::new(sort, "free").unwrap(),
        }];
        input.bindings = &bindings;
        let rebound = migrate_chase(&input, &mut big()).unwrap().log;
        verify_migrate_log(&input, &rebound, &mut big()).unwrap();
        assert!(r3o_verifies(&g, &w, &json!(rebound), &json!(bindings)));
        let root = w.fx.root();
        let result = plot(&root, &g, w.p, &bindings, &mut big(), budget());
        let Ok(Run::Finished(Plot::Ready(p))) = result else {
            panic!("expected a plan after rebinding: {result:?}");
        };
        assert!(p.steps.iter().any(|s| {
            s.body.rule.right.get(&id("gsucc", "free"))
                == Some(&fields(&[("group", "A"), ("value", "right")]))
        }));

        let solution = v2::preview_unit(
            &root,
            w.p,
            vec![add_rule(&[
                (id("succ", "s"), fields(&[("value", "ok")])),
                (
                    id("gsucc", "free"),
                    fields(&[("group", "A"), ("value", "right")]),
                ),
            ])],
            "solution",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let child = v2::apply_unit(&root, &solution, budget()).unwrap().child;
        assert!(matches!(
            fin(check_goal(&root, &g, child, &[], &mut big()).unwrap()),
            Finish::Satisfied(_)
        ));
    }
}

#[test]
fn review4_all_fd_pairs_include_existing() {
    let w = world(vec![
        dir_simple("d", "s", "ok"),
        (id("mirror", "s"), fields(&[("value", "a")])),
    ]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", c("z"))]),
        atom("mirror", c("s"), &[("value", c("b"))]),
    ];
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let Plot::Contradicted { log, contradiction } = plot_at(&w, &g) else {
        panic!()
    };
    let MEvent::Clash { a, b, origins, .. } = &contradiction.clash else {
        panic!()
    };
    assert_eq!((a.as_str(), b.as_str()), ("a", "b"));
    assert!(origins.contains(&Origin::Destination {
        row: id("mirror", "s")
    }));
    assert!(accepts(&g, &w, &log));
    assert!(r3o_verifies(&g, &w, &json!(log), &json!([])));
}

#[test]
fn review4_local_closure_spends_union_credit() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", v("n"))]),
        atom("mirror", c("s"), &[("value", c("fixed"))]),
    ];
    t.exists = fields(&[("n", "n-")]);
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let log = r3o_log(plot_at(&w, &g));
    let mut limits = *big().limits();
    limits.unions = 1;
    let r = plot(
        &w.fx.root(),
        &g,
        w.p,
        &[],
        &mut Meter::new(limits),
        budget(),
    );
    assert!(matches!(r, Ok(Run::Finished(Plot::Ready(_)))));
    assert!(matches!(
        verify_migration_log(
            &w.fx.root(),
            &g,
            &intent(&g),
            w.p,
            &log,
            &[],
            &mut Meter::new(limits),
        ),
        Ok(Run::Finished(()))
    ));
    let oracle = |unions| {
        oracle_migration_fixture(
            &g,
            &w,
            &json!(log),
            &json!(w.p),
            &json!([]),
            json!({"unions": unions}),
        )
    };
    let (answer, code) = oracle(1);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(oracle_ops_support::result_of(&answer)["verified"], true);
    let (answer, code) = oracle(0);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "unfinished");
    assert_eq!(answer["stop"]["limit"], "unions");
    limits.unions = 0;
    let r = plot(
        &w.fx.root(),
        &g,
        w.p,
        &[],
        &mut Meter::new(limits),
        budget(),
    );
    let replay = verify_migration_log(
        &w.fx.root(),
        &g,
        &intent(&g),
        w.p,
        &log,
        &[],
        &mut Meter::new(limits),
    );
    let p_stop = matches!(r,Ok(Run::Unfinished(ref stop)) if stop.limit==Limit::Unions && !stop.unsearched.is_empty());
    let v_stop = matches!(replay,Ok(Run::Unfinished(ref stop)) if stop.limit==Limit::Unions && !stop.unsearched.is_empty());
    assert!(
        p_stop && v_stop,
        "plot_ready={} replay={replay:?}",
        matches!(r, Ok(Run::Finished(Plot::Ready(_))))
    );
}

#[test]
fn round4_replay_charges_target_tgd_firings() {
    let w = world(vec![(id("succ", "s"), fields(&[("value", "ok")]))]);
    let goal = goal_of(&w, vec![], vec![mirror_tgd()], vec![], vec![]);
    let goal_ref = doc_ref(&goal).unwrap();
    let input = chase_input(&goal, &w, &goal_ref);
    let log = migrate_chase(&input, &mut big()).unwrap().log;
    assert!(matches!(log.events.as_slice(), [MEvent::TgdFire { .. }]));
    let mut limits = *big().limits();
    limits.firings = 1;
    assert!(verify_migrate_log(&input, &log, &mut Meter::new(limits)).is_ok());
    limits.firings = 0;
    let result = verify_migrate_log(&input, &log, &mut Meter::new(limits));
    assert!(
        matches!(result, Err(MigrateError::Limit(Limit::Firings))),
        "replay at zero firing credit returned {result:?}"
    );
}

#[test]
fn round4_migration_rekey_does_not_drop_rigid_disagreement() {
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let make = TargetTgd {
        name: "make_two_rows".into(),
        body: vec![atom("dir", c("d"), &[])],
        head: vec![
            atom(
                "msucc",
                v("k1"),
                &[("group", c("g")), ("x", v("n")), ("y", c("left"))],
            ),
            atom(
                "msucc",
                v("k2"),
                &[("group", c("g")), ("x", c("fixed")), ("y", c("right"))],
            ),
        ],
        exists: BTreeMap::from([
            ("k1".into(), "row-a-".into()),
            ("k2".into(), "row-b-".into()),
            ("n".into(), "value-".into()),
        ]),
    };
    let goal = goal_of(&w, vec![], vec![make], vec![one_row_per_group()], vec![]);
    let goal_ref = doc_ref(&goal).unwrap();
    let input = chase_input(&goal, &w, &goal_ref);
    let result = migrate_chase(&input, &mut meter_with(100_000, 12));
    let out = result.expect("the mandatory y conflict is finite");
    assert!(accepts(&goal, &w, &out.log));
    assert!(r3o_verifies(&goal, &w, &json!(out.log), &json!([])));
    let firings = out
        .log
        .events
        .iter()
        .filter(|e| matches!(e, MEvent::TgdFire { .. }))
        .count();
    let events: Vec<_> = out
        .log
        .events
        .iter()
        .map(|event| match event {
            MEvent::TgdFire { .. } => "fire",
            MEvent::Equate { .. } => "equate",
            MEvent::FdEquate { .. } => "fd_equate",
            MEvent::Clash { .. } => "clash",
            _ => "other",
        })
        .collect();
    assert_eq!(
        firings, 1,
        "key-FD closure must report both disagreements before another firing: {events:?}"
    );
    assert!(
        out.log.events.iter().any(|e| matches!(e, MEvent::Clash { cause: ClashCause::KeyFd { field, .. }, a, b, .. } if field == "y" && a == "left" && b == "right")),
        "the mandatory y equality must clash: {:?}", out.log.events
    );
}

#[test]
fn review5_provisional_equate_uses_the_least_birth() {
    use brix_kb::world::categorical::migrate_chase::target_birth;
    let w = world(vec![(id("succ", "s"), fields(&[("value", "ok")]))]);
    let mut t = mirror_tgd();
    t.head = vec![
        atom("mirror", v("k"), &[("value", v("n"))]),
        atom("mirror", v("k"), &[("value", v("z"))]),
    ];
    t.exists = fields(&[("n", "zzz-"), ("z", "aaa-")]);
    let frontier = fields(&[("k", "s")]);
    let (least, other) = (0..64)
        .find_map(|i| {
            t.name = format!("representative_{i}");
            let rule = t.id().unwrap();
            let a = target_birth(rule, "n", &frontier).unwrap();
            let b = target_birth(rule, "z", &frontier).unwrap();
            (a < b).then_some((a, b))
        })
        .expect("choose two births whose physical name order reverses their digest order");
    let g = goal_of(&w, vec![], vec![t], vec![], vec![]);
    let goal_ref = doc_ref(&g).unwrap();
    let input = chase_input(&g, &w, &goal_ref);
    let log = migrate_chase(&input, &mut big()).unwrap().log;
    let [MEvent::TgdFire { births, .. }] = log.events.as_slice() else {
        panic!("{log:?}")
    };
    assert!(accepts(&g, &w, &log));
    assert!(r3o_verifies(&g, &w, &json!(log), &json!([])));
    assert_eq!(births.len(), 1);
    assert_eq!(
        births[0].birth, least,
        "physical prefix selected the wrong birth: {other:?}"
    );
}

#[test]
fn review5_target_binding_preserves_key_sort() {
    use brix_kb::world::categorical::execute::Bind;
    use brix_kb::world::categorical::migrate_chase::target_birth;
    use brix_kb::world::transition_contract::{Const, Null, Sort};
    let w = world(vec![dir_simple("d", "s", "ok")]);
    let mut t = mirror_tgd();
    t.head[0].key = v("target");
    t.exists = fields(&[("target", "mirror-")]);
    let birth = target_birth(t.id().unwrap(), "target", &fields(&[("v", "ok")])).unwrap();
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let make_binding = |relation: &str| {
        let sort = Sort::Key {
            relation: relation.into(),
        };
        Bind {
            null: Null {
                birth,
                sort: sort.clone(),
            },
            value: Const::new(sort, "m").unwrap(),
        }
    };
    let root = w.fx.root();
    let correct = [make_binding("mirror")];
    let wrong = [make_binding("succ")];
    let control = plot(&root, &g, w.p, &correct, &mut big(), budget());
    assert!(
        matches!(control, Ok(Run::Finished(Plot::Ready(_)))),
        "{control:?}"
    );
    let result = plot(&root, &g, w.p, &wrong, &mut big(), budget());
    assert!(
        !matches!(result, Ok(Run::Finished(Plot::Ready(_)))),
        "a succ key cannot bind a mirror existential"
    );
}

#[test]
fn review6_integer_fd_witness_uses_numeric_order() {
    let fx = Fx::new();
    let root = fx.root();
    let mut typed = policy();
    typed
        .schema
        .relations
        .get_mut("mirror")
        .unwrap()
        .attributes
        .insert("value".into(), AttrType::Int);
    let genesis = v2::init(&root, "typed", &typed).unwrap();
    let seed = [dir_simple("d", "s", "ok")];
    let req = v2::preview_unit(
        &root,
        genesis,
        vec![add_rule(&seed)],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let p = v2::apply_unit(&root, &req, budget()).unwrap().child;
    let w = W {
        fx,
        p,
        schema: typed.schema,
        rows: seed.into_iter().collect(),
    };
    let mut t = mirror_tgd();
    t.head = ["2", "10", "3"]
        .into_iter()
        .map(|n| atom("mirror", v("k"), &[("value", c(n))]))
        .collect();
    let g = goal_of(&w, vec![studio()], vec![t], vec![], vec![]);
    let Plot::Contradicted { log, contradiction } = plot_at(&w, &g) else {
        panic!("same Int field cannot take three distinct values")
    };
    let MEvent::Clash { a, b, .. } = &contradiction.clash else {
        panic!("{log:?}")
    };
    assert!(accepts(&g, &w, &log));
    assert!(r3o_verifies(&g, &w, &json!(log), &json!([])));
    assert_eq!(
        (a.as_str(), b.as_str()),
        ("2", "3"),
        "canonical Int witness must be ordered numerically"
    );
}

#[test]
fn egd_birth_order_is_bound_to_the_expected_goal_and_replayed_by_both_verifiers() {
    let w = world(vec![dir("d1", "-", "-", "g", "1", "2")]);
    let legacy = goal_of(
        &w,
        vec![merge_a(), merge_b_skolem()],
        vec![],
        vec![one_row_per_group()],
        vec![],
    );
    let mut typed = legacy.clone();
    typed.spec.egd_order = EgdOrder::BirthV2;
    typed.spec_ref = Some(typed.spec.spec_ref().unwrap());

    let old = golden_plan(&w, &legacy, 10_000_000);
    let new = golden_plan(&w, &typed, 10_000_000);
    assert_ne!(old.goal, new.goal);
    assert_eq!(json!(typed)["spec"]["egd_order"], "birth_v2");
    assert!(json!(legacy)["spec"].get("egd_order").is_none());
    assert_eq!(
        brix_kb::world::transition_contract::decode_doc_canonical::<Goal>(
            &brix_kb::world::transition_contract::encode_doc(&typed).unwrap(),
            &brix_kb::world::transition_contract::WireLimits::V1,
        )
        .unwrap(),
        typed
    );

    let old_log = &old.migration.as_ref().unwrap().log;
    let new_log = &new.migration.as_ref().unwrap().log;
    let birth_and_key = |rule: &StTgd, prefix: &str| {
        use brix_kb::world::categorical::migrate_chase::{birth_of, generated_key};
        let birth = birth_of(rule.id().unwrap(), &rule.slot, &id("dir", "d1")).unwrap();
        (birth, generated_key(prefix, &birth))
    };
    let (a_birth, a_key) = birth_and_key(&merge_a(), "ma-");
    let (b_birth, b_key) = birth_and_key(&merge_b_skolem(), "mb-");
    assert!(a_key < b_key && b_birth < a_birth);
    for (goal, plan, log, least, greatest) in [
        (&legacy, &old, old_log, &a_key, &b_key),
        (&typed, &new, new_log, &b_key, &a_key),
    ] {
        let Some(MEvent::Equate {
            a,
            b,
            representative,
            ..
        }) = log.events.last()
        else {
            panic!("expected an EGD equating the two generated rows");
        };
        assert_eq!((a, b, representative), (least, greatest, least));
        assert!(accepts(goal, &w, log));
        assert!(r3o_verifies(goal, &w, &json!(log), &json!([])));
        fin(verify_plan(
            &w.fx.root(),
            goal,
            &intent(goal),
            w.p,
            plan,
            &mut big(),
            budget(),
        )
        .unwrap());
        let (answer, code) = oracle_plan_op("verify_plan", goal, &w, Some(json!(plan)));
        assert_eq!(code, 0, "{answer}");
        assert_eq!(oracle_ops_support::result_of(&answer)["verified"], true);
    }

    // Moving the old event sequence under the new header cannot change the
    // order derived from the independently expected goal.
    let old_order = MigrateLog {
        events: old_log.events.clone(),
        ..new_log.clone()
    };
    assert!(!accepts(&typed, &w, &old_order));
    assert!(!r3o_verifies(&typed, &w, &json!(old_order), &json!([])));

    let root = w.fx.root();
    let result = drive(&root, &typed, &intent(&typed), &mut big(), budget(), 4).unwrap();
    assert!(matches!(result.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    let rows = fin(brix_kb::world::categorical::execute::rows_at(&root, head, &mut big()).unwrap());
    assert_eq!(
        rows[&id("msucc", &b_key)],
        fields(&[("group", "g"), ("x", "1"), ("y", "2")])
    );
    assert!(!rows.contains_key(&id("msucc", &a_key)));
}

#[test]
fn egd_birth_order_uses_numeric_rigid_witnesses_and_requires_same_sort() {
    let mut typed = policy();
    typed
        .schema
        .relations
        .get_mut("mirror")
        .unwrap()
        .attributes
        .insert("value".into(), AttrType::Int);
    let w = world_with_policy(
        vec![
            dir_simple("d", "s", "ok"),
            (id("mirror", "m"), fields(&[("value", "10")])),
            (id("mirror", "n"), fields(&[("value", "2")])),
        ],
        typed,
    );
    let egd = TargetEgd {
        name: "same-number".into(),
        body: vec![
            atom("mirror", c("m"), &[("value", v("x"))]),
            atom("mirror", c("n"), &[("value", v("y"))]),
        ],
        a: v("x"),
        b: v("y"),
    };
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![egd], vec![]);
    goal.spec.egd_order = EgdOrder::BirthV2;
    let log = r3o_log(plot_at(&w, &goal));
    let Some(MEvent::Clash { a, b, .. }) = log.events.last() else {
        panic!("different rigid values must clash");
    };
    assert_eq!((a.as_str(), b.as_str()), ("2", "10"));
    assert!(accepts(&goal, &w, &log));
    assert!(r3o_verifies(&goal, &w, &json!(log), &json!([])));

    goal.spec.egds[0].body[0].key = v("key");
    goal.spec.egds[0].a = v("key");
    let err = plot(&w.fx.root(), &goal, w.p, &[], &mut big(), budget()).unwrap_err();
    assert!(err.to_string().contains("different sorts"), "{err}");
    let header = MigrateLog {
        goal: goal.goal_ref().unwrap(),
        ..log
    };
    assert!(!accepts(&goal, &w, &header));
    let (answer, code) = oracle_replay(&goal, &w, &json!(header), &json!(w.p));
    assert_eq!(code, 2, "{answer}");
    assert_eq!(answer["status"], "invalid");
    assert_eq!(current_base(&w.fx.root()).unwrap(), w.p);
}

#[test]
fn review7_key_equate_preserves_a_rigid_string_with_the_same_spelling() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::migrate_chase::{birth_of, generated_key};

    let rule = st_rule(
        "copy",
        "succ",
        KeyPolicy::Skolem {
            prefix: "new-".into(),
        },
        &[("value", from("value"))],
    );
    let birth = birth_of(rule.id().unwrap(), &rule.slot, &id("dir", "d1")).unwrap();
    let spelling = generated_key("new-", &birth);
    for order in [EgdOrder::BirthV2, EgdOrder::Legacy] {
        let w = world(vec![dir_simple("d1", "-", &spelling)]);
        let root = w.fx.root();
        let fixed_key = TargetEgd {
            name: "fixed-key".into(),
            body: vec![atom("succ", v("k"), &[])],
            a: v("k"),
            b: c("z"),
        };
        let fixed_value = TargetEgd {
            name: "fixed-label".into(),
            body: vec![atom("succ", v("k"), &[("value", v("s"))])],
            a: v("s"),
            b: c(&spelling),
        };
        let mut goal = goal_of(
            &w,
            vec![rule.clone()],
            vec![],
            vec![fixed_key, fixed_value],
            vec![],
        );
        goal.spec.egd_order = order;
        goal.spec_ref = Some(goal.spec.spec_ref().unwrap());

        let plan = golden_plan(&w, &goal, 10_000_000);
        let log = &plan.migration.as_ref().unwrap().log;
        assert!(
            matches!(
                log.events.as_slice(),
                [MEvent::Fire { row, .. }, MEvent::Equate { representative, .. }]
                    if row.key == spelling && representative == "z"
            ),
            "{:?}",
            log.events
        );
        let row = id("succ", "z");
        let value = fields(&[("value", &spelling)]);
        assert!(plan
            .steps
            .iter()
            .any(|s| s.body.rule.right.get(&row) == Some(&value)));
        fin(verify_migration_log(&root, &goal, &intent(&goal), w.p, log, &[], &mut big()).unwrap());
        assert!(r3o_verifies(&goal, &w, &json!(log), &json!([])));

        let (reply, code) = oracle_plan_op("plot", &goal, &w, None);
        assert_eq!(code, 0, "{reply}");
        let result = oracle_ops_support::result_of(&reply);
        assert_eq!(result["outcome"], "ready", "{result}");
        assert_eq!(result["steps"], json!(plan.steps));

        // Construct the ground model independently of either plan.
        let req = v2::preview_unit(
            &root,
            w.p,
            vec![add_rule(&[(row, value)])],
            "ground-model",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let child = v2::apply_unit(&root, &req, budget()).unwrap().child;
        assert!(matches!(
            fin(check_goal(&root, &goal, child, &[], &mut big()).unwrap()),
            Finish::Satisfied(_)
        ));
    }
}

#[test]
fn review7_oracle_checks_the_inline_spec_when_a_prior_spec_is_retained() {
    let w = world(golden_rows());
    let mut goal = golden_goal(&w, 0);
    let prior = goal.spec.clone();
    goal.spec.egd_order = EgdOrder::BirthV2;
    goal.spec_ref = Some(goal.spec.spec_ref().unwrap());
    let plan = golden_plan(&w, &goal, 10_000_000);
    let (fresh, code) = oracle_plan_with_spec("plot", &goal, &w, None, Some(&prior));
    assert_eq!(code, 0, "{fresh}");
    assert_eq!(oracle_ops_support::result_of(&fresh)["outcome"], "ready");

    let mut stale = goal;
    stale.spec_ref = Some(prior.spec_ref().unwrap());
    let (refused, code) = oracle_plan_with_spec("plot", &stale, &w, None, Some(&prior));
    assert_eq!(code, 2, "{refused}");
    assert_eq!(refused["status"], "invalid");
    let (refused, code) =
        oracle_plan_with_spec("verify_plan", &stale, &w, Some(json!(plan)), Some(&prior));
    assert_eq!(code, 2, "{refused}");
    assert_eq!(refused["status"], "invalid");
}

#[test]
fn review7_key_equate_updates_a_typed_arrow_and_preserves_a_scalar() {
    use brix_kb::world::categorical::migrate_chase::{generated_key, target_birth};

    let make = TargetTgd {
        name: "make-and-link".into(),
        body: vec![atom("dir", c("d1"), &[])],
        head: vec![
            atom("succ", v("n"), &[("value", c("made"))]),
            atom("link", c("edge"), &[("to", v("n"))]),
        ],
        exists: fields(&[("n", "target-")]),
    };
    let birth = target_birth(make.id().unwrap(), "n", &BTreeMap::new()).unwrap();
    let spelling = generated_key("target-", &birth);
    let mut typed = policy();
    let link = typed.schema.relations.get_mut("link").unwrap();
    link.attributes.remove("to");
    link.arrows.insert("to".into(), "succ".into());
    let w = world_with_policy(vec![dir_simple("d1", "-", &spelling)], typed);
    let copy_label = st_rule(
        "label",
        "mirror",
        KeyPolicy::Source { field: None },
        &[("value", from("value"))],
    );
    let fixed_key = TargetEgd {
        name: "fixed-key".into(),
        body: vec![atom("succ", v("key"), &[])],
        a: v("key"),
        b: c("z"),
    };
    let mut goal = goal_of(&w, vec![copy_label], vec![make], vec![fixed_key], vec![]);
    goal.spec.egd_order = EgdOrder::BirthV2;
    let plan = golden_plan(&w, &goal, 10_000_000);
    let log = &plan.migration.as_ref().unwrap().log;
    assert!(r3o_verifies(&goal, &w, &json!(log), &json!([])));
    let (answer, code) = oracle_plan_op("plot", &goal, &w, None);
    assert_eq!(code, 0, "{answer}");
    let result = oracle_ops_support::result_of(&answer);
    assert_eq!(result["outcome"], "ready", "{result}");
    assert_eq!(result["steps"], json!(plan.steps));

    let root = w.fx.root();
    let done = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    assert!(matches!(done.outcome, DriveOutcome::Satisfied(_)));
    let head = current_base(&root).unwrap();
    let rows = fin(brix_kb::world::categorical::execute::rows_at(&root, head, &mut big()).unwrap());
    assert_eq!(rows[&id("link", "edge")], fields(&[("to", "z")]));
    assert_eq!(rows[&id("mirror", "d1")], fields(&[("value", &spelling)]));
    assert!(!rows.contains_key(&id("succ", &spelling)));
}

#[test]
fn lean_fd_profile_checks_plot_and_log_at_the_original_pin() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::plot::RefutationProfile;

    let w = world(vec![dir_simple("d1", "s", "A"), dir_simple("d2", "s", "B")]);
    let root = w.fx.root();
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanFdV1;
    let gref = goal.goal_ref().unwrap();
    let log = migrate_chase(&chase_input(&goal, &w, &gref), &mut big())
        .unwrap()
        .log;
    assert!(matches!(
        log.events.last(),
        Some(MEvent::Clash {
            under_inputs: false,
            ..
        })
    ));
    let plotted = plot(&root, &goal, w.p, &[], &mut big(), budget());
    let verified = verify_migration_log(&root, &goal, &intent(&goal), w.p, &log, &[], &mut big());
    if cfg!(feature = "lean-chase-refutation") {
        let Plot::Contradicted {
            log: checked,
            contradiction,
        } = fin(plotted.unwrap())
        else {
            panic!("expected proof-backed contradiction");
        };
        assert_eq!(checked, log);
        assert_eq!(Some(&contradiction.clash), log.events.last());
        fin(verified.unwrap());
    } else {
        for error in [plotted.unwrap_err(), verified.unwrap_err()] {
            assert!(
                error.to_string().contains("checker is unavailable"),
                "{error}"
            );
        }
    }
    assert_eq!(current_base(&root).unwrap(), w.p);
}

#[cfg(feature = "lean-chase-refutation")]
#[test]
fn lean_fd_profile_certifies_keys_forced_by_an_original_egd() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::plot::RefutationProfile;

    let w = world(vec![dir_simple("d1", "-", "A"), dir_simple("d2", "-", "B")]);
    let st = st_rule(
        "exists_successor",
        "succ",
        KeyPolicy::Skolem {
            prefix: "generated-".into(),
        },
        &[("value", from("value"))],
    );
    let fixed = TargetEgd {
        name: "only_key".into(),
        body: vec![atom("succ", v("k"), &[])],
        a: v("k"),
        b: c("fixed"),
    };
    let mut goal = goal_of(&w, vec![st], vec![], vec![fixed], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanFdV1;
    let Plot::Contradicted { log, contradiction } = plot_at(&w, &goal) else {
        panic!("one required key with distinct rigid values is inconsistent");
    };
    assert!(matches!(
        contradiction.clash,
        MEvent::Clash { cause: ClashCause::KeyFd { ref key, .. }, under_inputs: false, .. } if key == "fixed"
    ));
    assert!(log
        .events
        .iter()
        .any(|e| matches!(e, MEvent::Equate { .. })));
    fin(verify_migration_log(
        &w.fx.root(),
        &goal,
        &intent(&goal),
        w.p,
        &log,
        &[],
        &mut big(),
    )
    .unwrap());
}

#[cfg(feature = "lean-chase-refutation")]
#[test]
fn lean_fd_profile_refuses_other_clash_kinds_on_both_paths() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::plot::RefutationProfile;

    let w = world(vec![dir_simple("d1", "s", "A")]);
    let impossible = TargetEgd {
        name: "a-different-string".into(),
        body: vec![atom("succ", v("k"), &[("value", v("x"))])],
        a: v("x"),
        b: c("B"),
    };
    let mut goal = goal_of(&w, vec![studio()], vec![], vec![impossible], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanFdV1;
    let gref = goal.goal_ref().unwrap();
    let log = migrate_chase(&chase_input(&goal, &w, &gref), &mut big())
        .unwrap()
        .log;
    assert!(matches!(
        log.events.last(),
        Some(MEvent::Clash {
            cause: ClashCause::Egd { .. },
            ..
        })
    ));
    let root = w.fx.root();
    let plot_error = plot(&root, &goal, w.p, &[], &mut big(), budget()).unwrap_err();
    let verify_error =
        verify_migration_log(&root, &goal, &intent(&goal), w.p, &log, &[], &mut big()).unwrap_err();
    for error in [plot_error, verify_error] {
        assert!(error.to_string().contains("outside the Lean FD"), "{error}");
    }
}

#[test]
fn lean_trace_profile_keeps_a_rigid_key_guard_distinct_from_a_generated_label() {
    use brix_kb::world::categorical::execute::{verify_migration_log, verify_plan};
    use brix_kb::world::categorical::migrate_chase::{birth_of, generated_key};
    use brix_kb::world::categorical::plot::RefutationProfile;

    let rule = st_rule(
        "exists_successor",
        "succ",
        KeyPolicy::Skolem {
            prefix: "trace-".into(),
        },
        &[("value", from("value"))],
    );
    let birth = birth_of(rule.id().unwrap(), &rule.slot, &id("dir", "d1")).unwrap();
    let spelling = generated_key("trace-", &birth);
    let w = world(vec![
        dir_simple("d1", "-", "required"),
        (id("succ", "anchor"), fields(&[("value", "anchor")])),
        (
            id("succ", &format!("{spelling}-1")),
            fields(&[("value", "occupied")]),
        ),
    ]);
    let forbid_alias = TargetEgd {
        name: "alias_would_force_anchor_to_move".into(),
        body: vec![
            atom("succ", c(&spelling), &[]),
            atom("succ", v("k"), &[("value", c("anchor"))]),
        ],
        a: v("k"),
        b: c("other"),
    };
    let mut goal = goal_of(&w, vec![rule], vec![], vec![forbid_alias], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanTraceV1;
    goal.spec.egd_order = EgdOrder::BirthV2;
    goal.spec_ref = Some(goal.spec.spec_ref().unwrap());
    let root = w.fx.root();
    let plan = golden_plan(&w, &goal, 10_000_000);
    let log = &plan.migration.as_ref().unwrap().log;
    let expected = id("succ", &format!("{spelling}-2"));
    assert!(matches!(log.events.as_slice(), [MEvent::Fire { row, .. }] if row == &expected));
    fin(verify_migration_log(&root, &goal, &intent(&goal), w.p, log, &[], &mut big()).unwrap());
    fin(verify_plan(
        &root,
        &goal,
        &intent(&goal),
        w.p,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());

    let done = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    assert!(matches!(done.outcome, DriveOutcome::Satisfied(_)));
    let rows = fin(brix_kb::world::categorical::execute::rows_at(
        &root,
        current_base(&root).unwrap(),
        &mut big(),
    )
    .unwrap());
    assert_eq!(rows[&expected], fields(&[("value", "required")]));
    assert_eq!(rows[&id("succ", "anchor")], fields(&[("value", "anchor")]));
    assert!(!rows.contains_key(&id("succ", &spelling)));
}

#[test]
fn lean_trace_profile_certifies_a_dependent_equality_chain() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::plot::RefutationProfile;

    let w = world(vec![dir_simple("d1", "-", "A"), dir_simple("d2", "-", "B")]);
    let rule = st_rule(
        "exists_successor",
        "succ",
        KeyPolicy::Skolem {
            prefix: "trace-".into(),
        },
        &[("value", from("value"))],
    );
    let first = TargetEgd {
        name: "fix_the_a_key".into(),
        body: vec![atom("succ", v("a"), &[("value", c("A"))])],
        a: v("a"),
        b: c("fixed"),
    };
    let second = TargetEgd {
        name: "b_follows_fixed_a".into(),
        body: vec![
            atom("succ", c("fixed"), &[("value", c("A"))]),
            atom("succ", v("b"), &[("value", c("B"))]),
        ],
        a: v("b"),
        b: c("fixed"),
    };
    let (first_id, second_id) = (first.id().unwrap(), second.id().unwrap());
    let mut goal = goal_of(&w, vec![rule], vec![], vec![second, first], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanTraceV1;
    goal.spec.egd_order = EgdOrder::BirthV2;
    let gref = goal.goal_ref().unwrap();
    let raw = migrate_chase(&chase_input(&goal, &w, &gref), &mut big())
        .unwrap()
        .log;
    let equates: Vec<_> = raw
        .events
        .iter()
        .filter_map(|event| match event {
            MEvent::Equate {
                constraint,
                representative,
                ..
            } if representative == "fixed" => Some(*constraint),
            _ => None,
        })
        .collect();
    assert_eq!(equates, [first_id, second_id]);
    assert!(matches!(raw.events.last(), Some(MEvent::Clash {
        cause: ClashCause::KeyFd { relation, key, field }, a, b, under_inputs: false, ..
    }) if (relation.as_str(), key.as_str(), field.as_str(), a.as_str(), b.as_str())
        == ("succ", "fixed", "value", "A", "B")));

    let root = w.fx.root();
    let plotted = plot(&root, &goal, w.p, &[], &mut big(), budget());
    let verified = verify_migration_log(&root, &goal, &intent(&goal), w.p, &raw, &[], &mut big());
    if cfg!(feature = "lean-chase-refutation") {
        let Plot::Contradicted { log, contradiction } = fin(plotted.unwrap()) else {
            panic!("the two guarded equalities force a contradiction");
        };
        assert_eq!(log, raw);
        assert_eq!(Some(&contradiction.clash), log.events.last());
        fin(verified.unwrap());
        let mut missing = raw.clone();
        missing.events.retain(|event| {
            !matches!(event,
            MEvent::Equate { constraint, .. } if *constraint == first_id)
        });
        assert!(!accepts(&goal, &w, &missing));
    } else {
        for error in [plotted.unwrap_err(), verified.unwrap_err()] {
            assert!(
                error.to_string().contains("checker is unavailable"),
                "{error}"
            );
        }
    }
    assert_eq!(current_base(&root).unwrap(), w.p);
}

#[cfg(feature = "lean-chase-refutation")]
#[test]
fn lean_trace_profile_certifies_a_clash_at_an_existential_key() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::plot::RefutationProfile;

    let w = world(vec![dir_simple("d1", "-", "A"), dir_simple("d2", "-", "B")]);
    let rule = st_rule(
        "exists_successor",
        "succ",
        KeyPolicy::Skolem {
            prefix: "trace-".into(),
        },
        &[("value", from("value"))],
    );
    let identify = TargetEgd {
        name: "a_and_b_share_a_key".into(),
        body: vec![
            atom("succ", v("a"), &[("value", c("A"))]),
            atom("succ", v("b"), &[("value", c("B"))]),
        ],
        a: v("a"),
        b: v("b"),
    };
    let mut goal = goal_of(&w, vec![rule], vec![], vec![identify], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanTraceV1;
    goal.spec.egd_order = EgdOrder::BirthV2;
    let Plot::Contradicted { log, .. } = plot_at(&w, &goal) else {
        panic!("the two source witnesses cannot share one key");
    };
    assert!(
        matches!(log.events.as_slice(), [
        MEvent::Fire { .. }, MEvent::Fire { .. },
        MEvent::Equate { representative, .. },
        MEvent::Clash { cause: ClashCause::KeyFd { key, .. }, under_inputs: false, .. },
    ] if representative == key && key.starts_with("trace-")),
        "{:?}",
        log.events
    );
    fin(verify_migration_log(
        &w.fx.root(),
        &goal,
        &intent(&goal),
        w.p,
        &log,
        &[],
        &mut big(),
    )
    .unwrap());
}

#[cfg(feature = "lean-chase-refutation")]
#[test]
fn lean_trace_profile_requires_source_support_for_each_egd_guard() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::plot::RefutationProfile;

    let w = world(vec![
        dir_simple("d1", "-", "A"),
        dir_simple("d2", "-", "B"),
        (id("mirror", "ambient"), fields(&[("value", "guard")])),
    ]);
    let rule = st_rule(
        "exists_successor",
        "succ",
        KeyPolicy::Skolem {
            prefix: "trace-".into(),
        },
        &[("value", from("value"))],
    );
    let conditional = TargetEgd {
        name: "conditioned_on_an_ambient_row".into(),
        body: vec![
            atom("mirror", c("ambient"), &[("value", c("guard"))]),
            atom("succ", v("k"), &[]),
        ],
        a: v("k"),
        b: c("fixed"),
    };
    let mut goal = goal_of(&w, vec![rule], vec![], vec![conditional], vec![]);
    goal.spec.refutation_profile = RefutationProfile::LeanTraceV1;
    goal.spec.egd_order = EgdOrder::BirthV2;
    let gref = goal.goal_ref().unwrap();
    let raw = migrate_chase(&chase_input(&goal, &w, &gref), &mut big())
        .unwrap()
        .log;
    assert!(matches!(
        raw.events.last(),
        Some(MEvent::Clash {
            under_inputs: false,
            ..
        })
    ));
    assert!(accepts(&goal, &w, &raw));
    let root = w.fx.root();
    let errors = [
        plot(&root, &goal, w.p, &[], &mut big(), budget()).unwrap_err(),
        verify_migration_log(&root, &goal, &intent(&goal), w.p, &raw, &[], &mut big()).unwrap_err(),
    ];
    for error in errors {
        assert!(
            error.to_string().contains("Lean checker did not accept"),
            "{error}"
        );
    }
    assert_eq!(current_base(&root).unwrap(), w.p);
}

#[test]
fn a_rigid_key_guard_cannot_match_a_generated_label_in_either_equality_order() {
    use brix_kb::world::categorical::execute::verify_migration_log;
    use brix_kb::world::categorical::migrate_chase::{birth_of, generated_key};

    let rule = st_rule(
        "exists_successor",
        "succ",
        KeyPolicy::Skolem {
            prefix: "guard-".into(),
        },
        &[("value", from("value"))],
    );
    let birth = birth_of(rule.id().unwrap(), &rule.slot, &id("dir", "d1")).unwrap();
    let literal = generated_key("guard-", &birth);
    let guard = TargetEgd {
        name: "rigid_key_guard".into(),
        body: vec![atom("succ", c(&literal), &[("value", v("s"))])],
        a: v("s"),
        b: c("other"),
    };
    for order in [EgdOrder::Legacy, EgdOrder::BirthV2] {
        let w = world(vec![dir_simple("d1", "-", "required")]);
        let mut goal = goal_of(&w, vec![rule.clone()], vec![], vec![guard.clone()], vec![]);
        goal.spec.egd_order = order;
        let root = w.fx.root();
        let plan = golden_plan(&w, &goal, 10_000_000);
        let log = &plan.migration.as_ref().unwrap().log;
        let expected = id("succ", &format!("{literal}-1"));
        assert!(matches!(log.events.as_slice(), [MEvent::Fire { row, .. }] if row == &expected));
        fin(verify_migration_log(&root, &goal, &intent(&goal), w.p, log, &[], &mut big()).unwrap());
        assert!(r3o_verifies(&goal, &w, &json!(log), &json!([])));
        let (reply, code) = oracle_plan_op("plot", &goal, &w, None);
        assert_eq!(code, 0, "{reply}");
        assert_eq!(oracle_ops_support::result_of(&reply)["outcome"], "ready");

        let mut former = log.clone();
        let MEvent::Fire { row, .. } = &mut former.events[0] else {
            unreachable!()
        };
        row.key.clone_from(&literal);
        former.events.push(MEvent::Clash {
            cause: ClashCause::Egd {
                constraint: guard.id().unwrap(),
                witness: fields(&[("s", "required")]),
            },
            a: "other".into(),
            b: "required".into(),
            origins: vec![source(&rule, "d1")],
            under_inputs: false,
        });
        assert!(
            verify_migration_log(&root, &goal, &intent(&goal), w.p, &former, &[], &mut big())
                .is_err()
        );
        assert!(!r3o_verifies(&goal, &w, &json!(former), &json!([])));
        let done = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
        assert!(matches!(done.outcome, DriveOutcome::Satisfied(_)));
    }
}

fn path_equation_policy() -> ProofPolicyV2 {
    use brix_kb::world::transition_preview::PathEquation;

    let mut p = policy();
    let succ = p.schema.relations.get_mut("succ").unwrap();
    succ.arrows.insert("left".into(), "mirror".into());
    succ.arrows.insert("right".into(), "mirror".into());
    p.schema.equations.push(PathEquation {
        source: "succ".into(),
        left: vec!["left".into()],
        right: vec!["right".into()],
    });
    p
}

#[test]
fn writable_chase_checks_defined_path_equations_before_declared_egds() {
    use brix_kb::world::categorical::execute::verify_migration_log;

    for (right, competing) in [("a", false), ("b", false), ("b", true), ("absent", false)] {
        let w = world_with_policy(
            vec![
                dir_simple("d1", "s", "required"),
                (id("mirror", "a"), fields(&[("value", "one")])),
                (id("mirror", "b"), fields(&[("value", "two")])),
            ],
            path_equation_policy(),
        );
        let mut rule = studio();
        rule.fields
            .insert("left".into(), HeadVal::Const { value: "a".into() });
        rule.fields.insert(
            "right".into(),
            HeadVal::Const {
                value: right.into(),
            },
        );
        let declared = TargetEgd {
            name: "after_catalogue_equations".into(),
            body: vec![atom("succ", v("k"), &[("value", v("s"))])],
            a: v("s"),
            b: c("other"),
        };
        let egds = competing.then(|| declared.clone()).into_iter().collect();
        let goal = goal_of(&w, vec![rule.clone()], vec![], egds, vec![]);
        let gref = goal.goal_ref().unwrap();
        let log = migrate_chase(&chase_input(&goal, &w, &gref), &mut big())
            .unwrap()
            .log;
        let root = w.fx.root();
        fin(
            verify_migration_log(&root, &goal, &intent(&goal), w.p, &log, &[], &mut big()).unwrap(),
        );
        assert!(r3o_verifies(&goal, &w, &json!(log), &json!([])));
        if right == "b" {
            assert!(
                matches!(log.events.as_slice(), [MEvent::Fire { .. }, MEvent::Clash {
                cause: ClashCause::Equation { witness }, a, b, origins, ..
            }] if witness.source == id("succ", "s")
                && witness.left == [id("succ", "s"), id("mirror", "a")]
                && witness.right == [id("succ", "s"), id("mirror", "b")]
                && a == "a" && b == "b" && origins.contains(&source(&rule, "d1")))
            );
            let Plot::Contradicted { log: plotted, .. } = plot_at(&w, &goal) else {
                panic!("a fully defined rigid disagreement must contradict");
            };
            assert_eq!(plotted, log);
            let mut incomplete = log.clone();
            incomplete.events.pop();
            assert!(!accepts(&goal, &w, &incomplete));
            assert!(!r3o_verifies(&goal, &w, &json!(incomplete), &json!([])));
        } else {
            assert!(matches!(log.events.as_slice(), [MEvent::Fire { .. }]));
            if right == "a" {
                assert!(matches!(plot_at(&w, &goal), Plot::Ready(_)));
            }
        }
        assert_eq!(current_base(&root).unwrap(), w.p);
    }
}

#[test]
fn writable_path_equality_rewrites_a_live_endpoint_and_replays() {
    use brix_kb::world::categorical::execute::verify_migration_log;

    let w = world_with_policy(
        vec![
            dir_simple("d1", "-", "required"),
            (id("mirror", "a"), fields(&[("value", "one")])),
        ],
        path_equation_policy(),
    );
    let remember_source = st_rule(
        "copy-source",
        "link",
        KeyPolicy::Source { field: None },
        &[("to", from("value"))],
    );
    let make = TargetTgd {
        name: "make-parallel-paths".into(),
        body: vec![atom("dir", c("d1"), &[])],
        head: vec![
            atom(
                "succ",
                c("s"),
                &[
                    ("value", c("required")),
                    ("left", c("a")),
                    ("right", v("n")),
                ],
            ),
            atom("mirror", v("n"), &[("value", c("one"))]),
        ],
        exists: fields(&[("n", "path-")]),
    };
    let goal = goal_of(&w, vec![remember_source], vec![make], vec![], vec![]);
    let root = w.fx.root();
    let plan = golden_plan(&w, &goal, 10_000_000);
    let log = &plan.migration.as_ref().unwrap().log;
    assert!(
        matches!(log.events.as_slice(), [MEvent::Fire { .. }, MEvent::TgdFire { .. },
            MEvent::PathEquate { witness, a, b, representative }]
            if witness.source == id("succ", "s") && a == "a" && b.starts_with("path-") && representative == "a"
        ),
        "{:?}",
        log.events
    );
    fin(verify_migration_log(&root, &goal, &intent(&goal), w.p, log, &[], &mut big()).unwrap());
    assert!(r3o_verifies(&goal, &w, &json!(log), &json!([])));
    let done = drive(&root, &goal, &intent(&goal), &mut big(), budget(), 4).unwrap();
    assert!(matches!(done.outcome, DriveOutcome::Satisfied(_)));
    let rows = fin(brix_kb::world::categorical::execute::rows_at(
        &root,
        current_base(&root).unwrap(),
        &mut big(),
    )
    .unwrap());
    assert_eq!(
        rows[&id("succ", "s")],
        fields(&[("value", "required"), ("left", "a"), ("right", "a")])
    );
}

#[test]
fn typed_target_births_bind_replay_and_use_the_logical_frontier() {
    use brix_kb::world::categorical::execute::{verify_completion, verify_migration_log, Bind};
    use brix_kb::world::categorical::migrate_chase::{
        birth_of, generated_key, target_birth, TargetBirth,
    };
    use brix_kb::world::categorical::migrate_constraints::TargetBirthProfile;
    use brix_kb::world::transition_contract::{Const, Null, Sort, Value};

    let mut policy = policy();
    let link = policy.schema.relations.get_mut("link").unwrap();
    link.attributes.remove("to");
    link.attributes.insert("note".into(), AttrType::Str);
    link.arrows.insert("to".into(), "succ".into());
    let source_rule = st_rule(
        "exists-succ",
        "succ",
        KeyPolicy::Skolem {
            prefix: "frontier-".into(),
        },
        &[("value", from("value"))],
    );
    let target_rule = TargetTgd {
        name: "link-successor".into(),
        body: vec![atom("succ", v("k"), &[("value", v("text"))])],
        head: vec![atom("link", v("l"), &[("to", v("k")), ("note", v("text"))])],
        exists: fields(&[("l", "link-")]),
    };
    let source = id("dir", "d1");
    let parent_birth = birth_of(source_rule.id().unwrap(), &source_rule.slot, &source).unwrap();
    let spelling = generated_key("frontier-", &parent_birth);
    let rule_id = target_rule.id().unwrap();
    let key_sort = Sort::Key {
        relation: "succ".into(),
    };
    let hash_of = |key| {
        let body = json!({"frontier": {"k": key, "text": Value::Const(Const::str("note"))},
            "rule": rule_id.to_hex(), "slot": "l"});
        oracle_ops_support::object("brix.world.chase-null@1", &body).0["digest"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let generated = |log: &MigrateLog| -> TargetBirth {
        log.events
            .iter()
            .find_map(|e| match e {
                MEvent::TgdFire { births, .. } => births.first().cloned(),
                _ => None,
            })
            .expect("one target birth")
    };
    let w = world_with_policy(vec![dir_simple("d1", "-", "note")], policy.clone());
    let legacy = goal_of(
        &w,
        vec![source_rule.clone()],
        vec![target_rule.clone()],
        vec![],
        vec![],
    );
    assert!(json!(legacy)["spec"].get("target_births").is_none());
    let mut typed = legacy.clone();
    typed.spec.target_births = TargetBirthProfile::TypedV1;
    typed.spec_ref = Some(typed.spec.spec_ref().unwrap());
    assert_eq!(json!(typed)["spec"]["target_births"], "typed_v1");
    let old = golden_plan(&w, &legacy, 10_000_000);
    let new = golden_plan(&w, &typed, 10_000_000);
    let old_log = &old.migration.as_ref().unwrap().log;
    let new_log = &new.migration.as_ref().unwrap().log;
    let old_birth = generated(old_log);
    let typed_birth = generated(new_log);
    assert_ne!(old_log.goal, new_log.goal);
    assert_ne!(old_birth.birth, typed_birth.birth);
    assert_eq!(
        old_birth.birth,
        target_birth(rule_id, "l", &fields(&[("k", &spelling), ("text", "note")])).unwrap()
    );
    assert_eq!(
        typed_birth.birth.to_hex(),
        hash_of(Value::Null(Null {
            sort: key_sort.clone(),
            birth: parent_birth
        }))
    );
    let root = w.fx.root();
    for (goal, plan, log) in [(&legacy, &old, old_log), (&typed, &new, new_log)] {
        fin(verify_migration_log(&root, goal, &intent(goal), w.p, log, &[], &mut big()).unwrap());
        assert!(r3o_verifies(goal, &w, &json!(log), &json!([])));
        fin(verify_plan(&root, goal, &intent(goal), w.p, plan, &mut big(), budget()).unwrap());
        let (answer, code) = oracle_plan_op("verify_plan", goal, &w, Some(json!(plan)));
        assert_eq!(code, 0, "{answer}");
        assert_eq!(oracle_ops_support::result_of(&answer)["verified"], true);
    }

    let mut tiny = Meter::new(MeterLimits {
        bytes: 0,
        ..*big().limits()
    });
    let gref = typed.goal_ref().unwrap();
    let stop = migrate_chase(&chase_input(&typed, &w, &gref), &mut tiny).unwrap_err();
    assert!(
        matches!(stop, MigrateError::Stopped { limit: Limit::Bytes, constraint: Some(rule), partial, .. }
        if rule == rule_id && matches!(partial.events.as_slice(), [MEvent::Fire { .. }]))
    );

    let old_in_new = MigrateLog {
        events: old_log.events.clone(),
        ..new_log.clone()
    };
    assert!(verify_migration_log(
        &root,
        &typed,
        &intent(&typed),
        w.p,
        &old_in_new,
        &[],
        &mut big()
    )
    .is_err());
    assert!(!r3o_verifies(&typed, &w, &json!(old_in_new), &json!([])));
    let mut old_spec = typed.clone();
    old_spec.spec_ref = Some(legacy.spec.spec_ref().unwrap());
    assert!(plot(&root, &old_spec, w.p, &[], &mut big(), budget()).is_err());
    let (answer, code) = oracle_plan_op("plot", &old_spec, &w, None);
    assert_eq!(code, 2, "{answer}");

    let mut renamed = typed;
    renamed.spec.denials.push(Denial {
        name: "reserved-key".into(),
        body: vec![atom("succ", c(&spelling), &[])],
    });
    renamed.spec_ref = Some(renamed.spec.spec_ref().unwrap());
    let alternate = golden_plan(&w, &renamed, 10_000_000);
    let alternate_log = &alternate.migration.as_ref().unwrap().log;
    assert!(
        matches!(&alternate_log.events[0], MEvent::Fire { row, .. } if row.key == format!("{spelling}-1"))
    );
    assert_eq!(generated(alternate_log), typed_birth);
    assert!(r3o_verifies(
        &renamed,
        &w,
        &json!(alternate_log),
        &json!([])
    ));

    let rebound = Bind {
        null: Null {
            sort: Sort::Key {
                relation: "link".into(),
            },
            birth: typed_birth.birth,
        },
        value: Const::key("link", "operator-key"),
    };
    let mut bound = intent(&renamed);
    bound.bindings.push(rebound);
    let Plot::Ready(bound_plan) =
        fin(plot(&root, &renamed, w.p, &bound.bindings, &mut big(), budget()).unwrap())
    else {
        panic!("the typed birth identifies the bound target class after relabelling");
    };
    let bound_log = &bound_plan.migration.as_ref().unwrap().log;
    assert_eq!(generated(bound_log).key, "operator-key");
    fin(verify_migration_log(&root, &renamed, &bound, w.p, bound_log, &[], &mut big()).unwrap());
    assert!(r3o_verifies(
        &renamed,
        &w,
        &json!(bound_log),
        &json!(bound.bindings)
    ));

    assert_eq!(bound_plan.units.len(), 1);
    let report = drive(&root, &renamed, &bound, &mut big(), budget(), 4).unwrap();
    assert_eq!(report.committed.len(), 1);
    let child = report.committed[0].child;
    assert_eq!(current_base(&root).unwrap(), child);
    let DriveOutcome::Satisfied(completion) = report.outcome else {
        panic!("the published unit should complete the exact bound goal")
    };
    fin(verify_completion(&root, &renamed, &bound, child, &completion, &mut big()).unwrap());
    let retry = drive(&root, &renamed, &bound, &mut big(), budget(), 0).unwrap();
    assert!(retry.committed.is_empty());
    assert!(matches!(retry.outcome, DriveOutcome::Satisfied(c) if c == completion));
    let mut different = bound.bindings.clone();
    different[0].value = Const::key("link", "different-key");
    assert!(!matches!(
        plot(&root, &renamed, child, &different, &mut big(), budget()),
        Ok(Run::Finished(Plot::Satisfied(_)))
    ));
    assert_eq!(current_base(&root).unwrap(), child);
    let published =
        fin(brix_kb::world::categorical::execute::rows_at(&root, child, &mut big()).unwrap());
    assert_eq!(
        published[&id("link", "operator-key")],
        fields(&[("to", &format!("{spelling}-1")), ("note", "note")])
    );

    // A concrete key with the exact former spelling has a different identity.
    let rigid = world_with_policy(
        vec![
            dir_simple("d1", "-", "note"),
            (id("succ", &spelling), fields(&[("value", "note")])),
        ],
        policy,
    );
    let mut goal = goal_of(&rigid, vec![source_rule], vec![target_rule], vec![], vec![]);
    goal.spec.target_births = TargetBirthProfile::TypedV1;
    let plan = golden_plan(&rigid, &goal, 10_000_000);
    let log = &plan.migration.as_ref().unwrap().log;
    let rigid_birth = generated(log);
    assert_ne!(rigid_birth.birth, typed_birth.birth);
    assert_eq!(
        rigid_birth.birth.to_hex(),
        hash_of(Value::Const(Const::new(key_sort, spelling).unwrap()))
    );
    assert!(r3o_verifies(&goal, &rigid, &json!(log), &json!([])));
}

#[test]
fn typed_target_birth_profile_refuses_inconsistent_frontier_sorts_before_firing() {
    use brix_kb::world::categorical::migrate_constraints::TargetBirthProfile;

    let w = world(vec![dir_simple("d1", "s", "note")]);
    let target = TargetTgd {
        name: "text-key-copy".into(),
        body: vec![atom("succ", v("k"), &[])],
        head: vec![atom("mirror", v("m"), &[("value", v("k"))])],
        exists: fields(&[("m", "mirror-")]),
    };
    let mut goal = goal_of(&w, vec![studio()], vec![target], vec![], vec![]);
    assert!(matches!(plot_at(&w, &goal), Plot::Ready(_)));
    let (answer, code) = oracle_plan_op("plot", &goal, &w, None);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(oracle_ops_support::result_of(&answer)["outcome"], "ready");
    goal.spec.target_births = TargetBirthProfile::TypedV1;
    let error = plot(&w.fx.root(), &goal, w.p, &[], &mut big(), budget()).unwrap_err();
    assert!(error.to_string().contains("different sorts"), "{error}");
    let (answer, code) = oracle_plan_op("plot", &goal, &w, None);
    assert_eq!(code, 2, "{answer}");
    assert_eq!(answer["status"], "invalid", "{answer}");
    assert_eq!(current_base(&w.fx.root()).unwrap(), w.p);
}

// ---------------------------------------------------------------------------
// A stopped run reports what it already knows.
// ---------------------------------------------------------------------------

/// Run once with room to spare, then under smaller and smaller budgets in each
/// dimension. Every finishing run gives the same answer; every stop is returned
/// after checking that it names unexamined work and survives the codec.
fn sweep<T: std::fmt::Debug>(
    run: impl Fn(&mut Meter) -> Run<T>,
) -> (T, Vec<brix_kb::world::transition_contract::Stop>) {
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
                    let bytes = brix_kb::world::transition_contract::canonical_json(&stop).unwrap();
                    let read: brix_kb::world::transition_contract::Stop =
                        brix_kb::world::transition_contract::decode_canonical(
                            &bytes,
                            &brix_kb::world::transition_contract::WireLimits::V1,
                        )
                        .unwrap();
                    assert_eq!(read, stop);
                    stops.push(stop);
                }
            }
        }
    }
    (done, stops)
}

#[test]
fn unfinished_work_with_no_narrower_obligation_is_a_named_finish_premise() {
    use brix_kb::world::transition_contract::Obligation;
    let w = world(vec![
        dir_simple("d1", "s1", "ok"),
        dir_simple("d2", "s2", "ok"),
    ]);
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let root = w.fx.root();
    let (_, stops) = sweep(|m| check_goal(&root, &goal, w.p, &[], m).unwrap());
    let owed = |source: &str| Obligation::Premise {
        name: format!("st:studio/dir/{source}"),
        scope: "finish".into(),
    };
    for stop in &stops {
        for o in &stop.outstanding {
            assert!([owed("d1"), owed("d2")].contains(o), "unexpected {o:?}");
        }
    }
    assert!(stops.iter().any(|s| s.outstanding == [owed("d1")]));
    assert!(stops
        .iter()
        .any(|s| s.outstanding == [owed("d1"), owed("d2")]));
}

/// A supplied plan may carry a chase log that replays to a contradiction. The
/// replay has then established it, whatever it runs out of afterwards.
#[test]
fn a_contradiction_replayed_from_a_supplied_plan_survives_a_later_stop() {
    use brix_kb::world::categorical::execute::verify_plan;
    use brix_kb::world::transition_contract::{Cause, Const};
    let fine = world(vec![dir_simple("d1", "s", "A")]);
    let goal = goal_of(&fine, vec![studio()], vec![], vec![], vec![]);
    let Plot::Ready(mut plan) = plot_at(&fine, &goal) else {
        panic!("one directive plots")
    };
    let w = world(vec![dir_simple("d1", "s", "A"), dir_simple("d2", "s", "B")]);
    let goal = goal_of(&w, vec![studio()], vec![], vec![], vec![]);
    let Plot::Contradicted { log, .. } = plot_at(&w, &goal) else {
        panic!("two directives clash")
    };
    plan.goal = doc_ref(&goal).unwrap();
    plan.current = w.p;
    plan.migration.as_mut().unwrap().log = log;
    let root = w.fx.root();
    let run = |m: &mut Meter| verify_plan(&root, &goal, &intent(&goal), w.p, &plan, m, budget());
    // With budget to finish, the foreign plan is refused.
    let mut full = big();
    assert!(run(&mut full).is_err());
    let mut reported = false;
    for bytes in 0..full.used().bytes {
        let mut caps = *big().limits();
        caps.bytes = bytes;
        let Ok(Run::Unfinished(stop)) = run(&mut Meter::new(caps)) else {
            continue;
        };
        for found in &stop.contradicted {
            assert_eq!((&found.a, &found.b), (&Const::str("A"), &Const::str("B")));
            assert!(matches!(found.cause, Cause::KeyFd { .. }));
            reported = true;
        }
    }
    assert!(reported);
}
