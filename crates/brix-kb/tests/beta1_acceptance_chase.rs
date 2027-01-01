//! Beta 1 contract-named acceptance tests for causal sources, the restricted
//! chase, contradiction scope, canonical order and verified publication.
mod oracle_ops_support;

use brix_canon::{Date, Digest};
use brix_csets_oracle::{chase as ochase, json as ojson, matcher as om_match, model as om};
use brix_kb::world::categorical::chase::*;
use brix_kb::world::categorical::execute::{
    check_goal, drive, execute_next, plot, rows_at, verify_completion, verify_migration_log,
    verify_plan, Bind, BoundIntent, DriveOutcome, Finish, Plan, Plot,
};
use brix_kb::world::categorical::migrate_chase::{
    birth_of, HeadVal, KeyPolicy, MEvent, MigrateLog, Origin, StTgd,
};
use brix_kb::world::categorical::migrate_constraints::{PAtom, PTerm, TargetTgd};
use brix_kb::world::categorical::plot::{
    lower, rows_digest, Goal, MigrationSpec, Rewire, Step, StepBody, StepKind, StepOwner,
};
use brix_kb::world::categorical::template::match_id;
use brix_kb::world::categorical::{
    check_template, find_ordered, instantiate, Catalogue, Instance, JoinOrder, PinnedStore,
};
use brix_kb::world::transition_contract as tc;
use brix_kb::world::transition_contract::{
    canonical_json, doc_digest, doc_ref, Limit, Meter, MeterLimits, Pin, Ref, Run, WireDoc,
    WorldIds,
};
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{
    current_base, AttrType, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

struct Fx(PathBuf);
impl Fx {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "brix-acc-chase-{}-{}",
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
fn limits() -> MeterLimits {
    MeterLimits {
        work: 50_000_000,
        bytes: 10_000_000,
        firings: 100_000,
        unions: 100_000,
        rows: 100_000,
        nulls: 1000,
        depth: 256,
        matches: 10_000_000,
        attempts: 100_000,
    }
}
fn big() -> Meter {
    Meter::new(limits())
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
type Fields = BTreeMap<String, String>;
fn fields(f: &[(&str, &str)]) -> Fields {
    f.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
}
fn rel(attrs: &[&str], arrows: &[(&str, &str)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs
            .iter()
            .map(|a| ((*a).to_owned(), AttrType::Str))
            .collect(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn schema_of(relations: Vec<(&str, Relation)>) -> Schema {
    Schema {
        relations: relations.into_iter().map(|(n, r)| (n.into(), r)).collect(),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn permit(schema: Schema, denials: Vec<tc::Pattern>) -> ProofPolicyV2 {
    let actions = schema
        .relations
        .keys()
        .map(|k| {
            let all = RelationActions {
                add: Grant::Permit,
                remove: Grant::Permit,
                update: Grant::Permit,
            };
            (k.clone(), all)
        })
        .collect();
    ProofPolicyV2::new(schema, actions, BTreeMap::new(), denials)
}
fn add_rule(rows: &[(RowId, Fields)]) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.iter().cloned().collect(),
    }
}
fn publish(root: &Path, base: Pin, rules: Vec<Rule>, key: &str) -> Pin {
    let req = v2::preview_unit(root, base, rules, key, Purpose::Direct, budget()).unwrap();
    v2::apply_unit(root, &req, budget()).unwrap().child
}

struct World {
    fx: Fx,
    schema: Schema,
    seed: Pin,
    rows: Rows,
}
fn world(schema: Schema, rows: Vec<(RowId, Fields)>) -> World {
    let fx = Fx::new();
    let root = fx.root();
    let genesis = v2::init(&root, "w", &permit(schema.clone(), vec![])).unwrap();
    let seed = publish(&root, genesis, vec![add_rule(&rows)], "seed");
    World {
        fx,
        schema,
        seed,
        rows: rows.into_iter().collect(),
    }
}
fn spec() -> MigrationSpec {
    MigrationSpec {
        refutation_profile: Default::default(),
        target_births: Default::default(),
        egd_order: Default::default(),
        revise: vec![],
        retire: vec![],
        target_tgds: vec![],
        egds: vec![],
        denials: vec![],
        st: vec![],
        rewires: vec![],
    }
}
fn goal_at(pin: Pin, spec: MigrationSpec) -> Goal {
    Goal {
        origin: pin,
        dest_origin: pin,
        enrolled: vec![],
        spec_ref: None,
        spec,
    }
}
fn intent(goal: &Goal, bindings: &[Bind]) -> BoundIntent {
    BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings: bindings.to_vec(),
        adoptions: vec![],
    }
}
fn plot_at(root: &Path, goal: &Goal, now: Pin) -> Plot {
    fin(plot(root, goal, now, &[], &mut big(), budget()).unwrap())
}
fn ready(root: &Path, goal: &Goal, now: Pin) -> Plan {
    match plot_at(root, goal, now) {
        Plot::Ready(p) => p,
        other => panic!("expected Ready, got {other:?}"),
    }
}
fn rows_now(root: &Path, pin: Pin) -> Rows {
    fin(rows_at(root, pin, &mut big()).unwrap())
}
fn apply_logic(rows: &mut Rows, rule: &Rule) {
    for k in rule.left.keys().filter(|k| !rule.interface.contains_key(k)) {
        rows.remove(k);
    }
    for (k, v) in &rule.right {
        if !rule.interface.contains_key(k) {
            rows.insert(k.clone(), v.clone());
        }
    }
}
fn plan_target(start: &Rows, plan: &Plan) -> Rows {
    let mut rows = start.clone();
    for unit in &plan.units {
        for sid in &unit.steps {
            let step = plan.steps.iter().find(|s| s.id == sid.0).unwrap();
            for rule in lower(step) {
                apply_logic(&mut rows, &rule);
            }
        }
    }
    rows
}
fn bytes<T: serde::Serialize>(v: &T) -> Vec<u8> {
    canonical_json(v).unwrap()
}
fn oj<T: serde::Serialize>(v: &T) -> ojson::J {
    ojson::parse(&bytes(v), &ojson::Limits::BETA1).unwrap()
}
fn refusal_digest(body: Json) -> String {
    om::hex(&om::doc_digest(
        "brix.oracle.refusal@1",
        &oracle_ops_support::oj(&body),
    ))
}

/// Oracle `plot` / `verify_plan` with `sources` `(seq, rows)` as given.
fn oracle_plan(
    op: &str,
    goal: &Goal,
    w: &World,
    target: Pin,
    sources: &[(u64, Rows)],
    plan: Option<Json>,
) -> Json {
    let goal = serde_json::to_value(goal).unwrap();
    let (answer, code) = oracle_plan_raw(op, goal, w, target, sources, plan);
    assert_eq!(code, 0, "{answer}");
    answer
}

/// `oracle_plan` with the goal document supplied as JSON.
fn oracle_plan_raw(
    op: &str,
    goal: Json,
    w: &World,
    target: Pin,
    sources: &[(u64, Rows)],
    plan: Option<Json>,
) -> (Json, i32) {
    use oracle_ops_support::{oracle, rows_json};
    let arr = |r: &Rows| rows_json(r)["rows"].clone();
    let sources: Vec<Json> = sources
        .iter()
        .map(|(seq, rows)| json!({"seq": seq, "rows": arr(rows)}))
        .collect();
    let now = rows_now(&w.fx.0.join("world"), target);
    let mut inputs = vec![
        ("goal", "brix.world.migration-goal@1", goal),
        (
            "intent",
            "brix.oracle.intent@1",
            json!({"bindings": [], "adoption_refs": [], "adoptions": [], "target": target}),
        ),
        ("schema", "brix.oracle.schema@1", json!(w.schema)),
        (
            "plan_inputs",
            "brix.oracle.plan@1",
            json!({"sources": sources, "frame": arr(&w.rows), "now": arr(&now), "gates": []}),
        ),
    ];
    if let Some(p) = plan {
        inputs.push(("plan", "brix.world.migration-plan@1", p));
    }
    oracle(op, &inputs)
}

/// Oracle replay of a production migration log: `(answer body, exit code)`.
fn oracle_log(goal: &Goal, w: &World, log: &Json, bindings: &[Bind]) -> Json {
    use oracle_ops_support::{oracle, rows_json};
    let (answer, code) = oracle(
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
                json!({"bindings": bindings, "adoption_refs": [], "adoptions": [], "target": w.seed}),
            ),
        ],
    );
    assert_eq!(code, 0, "{answer}");
    answer
}
fn assert_oracle_accepts(goal: &Goal, w: &World, log: &MigrateLog, bindings: &[Bind]) {
    let a = oracle_log(goal, w, &json!(log), bindings);
    assert_eq!(oracle_ops_support::result_of(&a)["verified"], true, "{a}");
}
fn assert_oracle_refuses(goal: &Goal, w: &World, log: &MigrateLog, bindings: &[Bind], at: usize) {
    let a = oracle_log(goal, w, &json!(log), bindings);
    assert_eq!(a["status"], "refused", "{a}");
    assert_eq!(
        a["witness"]["digest"],
        refusal_digest(json!({"refusal": "not_the_canonical_next_event", "event": at})),
        "{a}"
    );
}
fn verify_log(goal: &Goal, w: &World, log: &MigrateLog, bindings: &[Bind]) -> Result<(), String> {
    verify_migration_log(
        &w.fx.root(),
        goal,
        &intent(goal, bindings),
        w.seed,
        log,
        &[],
        &mut big(),
    )
    .map(fin)
    .map_err(|e| format!("{e:?}"))
}
fn assert_log_rejected(goal: &Goal, w: &World, log: &MigrateLog, bindings: &[Bind]) {
    let why = verify_log(goal, w, log, bindings).unwrap_err();
    assert!(why.contains("migration log rejected by replay"), "{why}");
}

// ---------------------------------------------------------------------------
// Fixtures: the use/motif rewire world
// ---------------------------------------------------------------------------

fn studio_schema() -> Schema {
    schema_of(vec![
        ("motif", rel(&[], &[])),
        ("song", rel(&[], &[])),
        ("use", rel(&[], &[("motif", "motif"), ("song", "song")])),
    ])
}
fn use_row(motif: &str, song: &str) -> Fields {
    fields(&[("motif", motif), ("song", song)])
}
fn ctx(motif: &str, song: &str) -> Rows {
    Rows::from([
        (id("motif", motif), fields(&[])),
        (id("song", song), fields(&[])),
    ])
}
fn add_use(key: &str, motif: &str, song: &str) -> Rule {
    let mut right = ctx(motif, song);
    right.insert(id("use", key), use_row(motif, song));
    Rule {
        left: ctx(motif, song),
        interface: ctx(motif, song),
        right,
    }
}
fn del_use(key: &str, motif: &str, song: &str) -> Rule {
    let mut left = ctx(motif, song);
    left.insert(id("use", key), use_row(motif, song));
    Rule {
        left,
        interface: ctx(motif, song),
        right: ctx(motif, song),
    }
}
fn rewire_rows(uses: &[&str]) -> Vec<(RowId, Fields)> {
    let mut v = vec![
        (id("motif", "draft"), fields(&[])),
        (id("motif", "canonical"), fields(&[])),
        (id("song", "one"), fields(&[])),
        (id("song", "two"), fields(&[])),
        (id("use", "unrelated"), use_row("canonical", "one")),
    ];
    for u in uses {
        v.push((id("use", u), use_row("draft", "one")));
    }
    v
}
fn rewire_goal(pin: Pin) -> Goal {
    let mut s = spec();
    s.rewires = vec![Rewire {
        victim: id("motif", "draft"),
        into: id("motif", "canonical"),
    }];
    goal_at(pin, s)
}

// ---------------------------------------------------------------------------
// 1. One causal source for an observation seen at several pins
// ---------------------------------------------------------------------------

/// Origin pin plus two later pins at which use `z` is still visible; `b` is a
/// use that first exists at the first later pin and sorts before `z`.
fn enrolled_world() -> (World, Pin, Pin) {
    let w = world(studio_schema(), rewire_rows(&["z"]));
    let root = w.fx.root();
    let p1 = publish(&root, w.seed, vec![add_use("b", "draft", "two")], "late");
    let p2 = publish(
        &root,
        p1,
        vec![add_rule(&[(id("song", "other"), fields(&[]))])],
        "noise",
    );
    (w, p1, p2)
}

fn adds(plan: &Plan) -> Vec<&Step> {
    plan.steps
        .iter()
        .filter(|s| s.body.kind == StepKind::Add)
        .collect()
}

fn read_only_fires(plan: &Plan) -> usize {
    plan.chase
        .log
        .events
        .iter()
        .filter(|e| matches!(e, ReadOnlyEvent::Fire { .. }))
        .count()
}

#[test]
fn equal_observation_at_two_pins_has_one_causal_source() {
    let (w, p1, p2) = enrolled_world();
    let root = w.fx.root();
    let mut goal = rewire_goal(w.seed);
    goal.enrolled = vec![p1, p2];
    let plan = ready(&root, &goal, p2);

    // `z` is visible at three pins, `b` at two: one successor each.
    assert_eq!(adds(&plan).len(), 2);
    let target = plan_target(&rows_now(&root, p2), &plan);
    assert_eq!(target.keys().filter(|k| k.relation == "use").count(), 3);
    assert_eq!(
        read_only_fires(&plan),
        1,
        "one origin obligation in the log"
    );
    // The source is the earliest pin, not the key order: `z` (origin) is
    // source 0 although `b` sorts before it.
    let origins_of = |song: &str| {
        let step = adds(&plan)
            .into_iter()
            .find(|s| {
                s.body.rule.right.iter().any(|(k, f)| {
                    k.key.starts_with("rewire/") && f.get("song").map(String::as_str) == Some(song)
                })
            })
            .unwrap();
        step.body.origins.clone()
    };
    assert_eq!(origins_of("one"), BTreeSet::from([0]));
    assert_eq!(origins_of("two"), BTreeSet::from([1]));

    // Deterministic across repeated derivation and sufficient budgets.
    let again = fin(plot(
        &root,
        &goal,
        p2,
        &[],
        &mut Meter::new(MeterLimits {
            work: 200_000_000,
            ..limits()
        }),
        budget(),
    )
    .unwrap());
    let Plot::Ready(again) = again else {
        panic!("{again:?}")
    };
    assert_eq!(
        again.canonical_bytes().unwrap(),
        plan.canonical_bytes().unwrap()
    );
    assert_eq!(bytes(&again.chase.log), bytes(&plan.chase.log));

    // Enrolling further pins that show the same rows adds no source and moves
    // no step identity or log byte except the goal identity in the header.
    let mut one = goal.clone();
    one.enrolled = vec![p1];
    let fewer = ready(&root, &one, p2);
    assert_eq!(bytes(&fewer.steps), bytes(&plan.steps));
    assert_eq!(
        bytes(&fewer.chase.log.events),
        bytes(&plan.chase.log.events)
    );

    // The oracle derives the same steps, and verifies the whole plan and log.
    let sources: Vec<(u64, Rows)> = [w.seed, p1, p2]
        .iter()
        .map(|p| (p.revision_seq, rows_now(&root, *p)))
        .collect();
    let a = oracle_plan("plot", &goal, &w, p2, &sources, None);
    let r = oracle_ops_support::result_of(&a);
    assert_eq!(r["outcome"], "ready", "{r}");
    assert_eq!(r["steps"], serde_json::to_value(&plan.steps).unwrap());
    assert_eq!(r["edges"], serde_json::to_value(&plan.edges).unwrap());
    assert_eq!(r["units"], serde_json::to_value(&plan.units).unwrap());
    let a = oracle_plan(
        "verify_plan",
        &goal,
        &w,
        p2,
        &sources,
        Some(serde_json::to_value(&plan).unwrap()),
    );
    assert_eq!(oracle_ops_support::result_of(&a)["verified"], true, "{a}");
}

/// `enrolled` is a `Set<Pin>`: its input order is immaterial, and its wire
/// order is the F0 order of the members' canonical JSON bytes (contract lines
/// 247, 249, 392).
#[test]
fn equal_observation_at_two_pins_has_one_causal_source_under_shuffled_enrollment() {
    let (w, p1, p2) = enrolled_world();
    let root = w.fx.root();
    let mut goal = rewire_goal(w.seed);
    goal.enrolled = vec![p1, p2];
    let plan = ready(&root, &goal, p2);
    let mut shuffled = goal.clone();
    shuffled.enrolled = vec![p2, p1];
    let other = plot(&root, &shuffled, p2, &[], &mut big(), budget());
    let Ok(Run::Finished(Plot::Ready(other))) = other else {
        panic!("shuffled enrollment must plan identically, got {other:?}")
    };
    assert_eq!(
        other.canonical_bytes().unwrap(),
        plan.canonical_bytes().unwrap()
    );
}

/// A pin with chosen digests, for codec cases no real world can force.
fn pin(manifest: u8, seq: u64, revision: u8) -> Pin {
    Pin {
        manifest_digest: Digest::from_bytes([manifest; 32]),
        revision_seq: seq,
        revision_digest: Digest::from_bytes([revision; 32]),
    }
}
fn pin_text(seq: u64, revision: &str) -> String {
    format!(
        r#"{{"manifest_digest":"{}","revision_digest":"{}","revision_seq":{seq}}}"#,
        "11".repeat(32),
        revision.repeat(32)
    )
}
fn goal_bytes(goal: &Goal) -> Vec<u8> {
    tc::encode_doc(goal).unwrap()
}

/// Three pins whose digest order is the reverse of their revision order.
#[test]
fn enrolled_pins_are_a_canonical_set_on_the_wire() {
    let origin = pin(0x11, 1, 0x01);
    let (a, b, c) = (pin(0x11, 2, 0xcc), pin(0x11, 3, 0xbb), pin(0x11, 4, 0xaa));
    let mut goal = rewire_goal(origin);
    goal.enrolled = vec![a, b, c];
    let wire = goal_bytes(&goal);
    let wanted = format!(
        r#""enrolled":[{},{},{}]"#,
        pin_text(4, "aa"),
        pin_text(3, "bb"),
        pin_text(2, "cc")
    );
    let text = String::from_utf8(wire.clone()).unwrap();
    assert!(text.contains(&wanted), "{text}");

    for order in [
        [a, b, c],
        [a, c, b],
        [b, a, c],
        [b, c, a],
        [c, a, b],
        [c, b, a],
    ] {
        let mut other = goal.clone();
        other.enrolled = order.to_vec();
        other.validate().unwrap();
        assert_eq!(other, goal);
        assert_eq!(goal_bytes(&other), wire);
        assert_eq!(doc_ref(&other).unwrap(), doc_ref(&goal).unwrap());
        assert_eq!(other.source_pins(), vec![origin, a, b, c]);
    }

    // Admission normalizes the other order; the canonical decoder refuses it.
    let swapped = text.replace(
        &wanted,
        &format!(
            r#""enrolled":[{},{},{}]"#,
            pin_text(2, "cc"),
            pin_text(3, "bb"),
            pin_text(4, "aa")
        ),
    );
    assert_ne!(swapped, text);
    let v1 = tc::WireLimits::V1;
    assert!(tc::decode_doc_canonical::<Goal>(swapped.as_bytes(), &v1).is_err());
    let admitted = tc::decode_doc_admit::<Goal>(swapped.as_bytes(), &v1).unwrap();
    assert_eq!(goal_bytes(&admitted), wire);
    assert_eq!(tc::decode_doc_canonical::<Goal>(&wire, &v1).unwrap(), goal);

    // Zero and one pin have one order only.
    for (enrolled, wanted) in [
        (vec![], r#""enrolled":[],"#.to_owned()),
        (vec![a], format!(r#""enrolled":[{}],"#, pin_text(2, "cc"))),
    ] {
        let mut small = goal.clone();
        small.enrolled = enrolled;
        let text = String::from_utf8(goal_bytes(&small)).unwrap();
        assert!(text.contains(&wanted), "{text}");
    }

    // A repeated member is not a set, on admission either.
    let twice = text.replace(
        &wanted,
        &format!(r#""enrolled":[{0},{0}]"#, pin_text(2, "cc")),
    );
    assert!(tc::decode_doc_admit::<Goal>(twice.as_bytes(), &v1).is_err());
}

#[test]
fn enrolled_pins_refuse_non_sets_and_foreign_or_early_pins() {
    let origin = pin(0x11, 5, 0x01);
    let good = pin(0x11, 6, 0x02);
    for (enrolled, reason) in [
        (vec![good, good], "listed twice"),
        (vec![good, pin(0x11, 6, 0x03)], "name one revision"),
        (vec![good, pin(0x22, 7, 0x03)], "another world"),
        (vec![good, pin(0x11, 5, 0x03)], "not later than the origin"),
        (vec![good, pin(0x11, 4, 0x03)], "not later than the origin"),
    ] {
        let mut goal = rewire_goal(origin);
        goal.enrolled = enrolled;
        let refused = goal.validate().unwrap_err().to_string();
        assert!(refused.contains(reason), "{reason}: {refused}");
    }
    // A repeated member has no wire form at all, hence no identity.
    let mut goal = rewire_goal(origin);
    goal.enrolled = vec![good, good];
    assert!(doc_ref(&goal).is_err());
}

/// An enrolled world whose two later pins have digests in the opposite order
/// to their revisions.
fn crossed_world() -> (World, Pin, Pin) {
    for i in 0..64 {
        let w = world(studio_schema(), rewire_rows(&["z"]));
        let root = w.fx.root();
        let p1 = publish(&root, w.seed, vec![add_use("b", "draft", "two")], "late");
        let extra = id("song", &format!("other{i}"));
        let p2 = publish(&root, p1, vec![add_rule(&[(extra, fields(&[]))])], "noise");
        if p2.revision_digest < p1.revision_digest {
            return (w, p1, p2);
        }
    }
    panic!("no world with crossed digest order");
}

#[test]
fn reversed_enrollment_plans_publishes_and_verifies_with_oracle() {
    let (w, p1, p2) = crossed_world();
    let root = w.fx.root();
    let mut goal = rewire_goal(w.seed);
    goal.enrolled = vec![p1, p2];
    let mut reversed = goal.clone();
    reversed.enrolled = vec![p2, p1];
    assert_eq!(doc_ref(&reversed).unwrap(), doc_ref(&goal).unwrap());

    let plan = ready(&root, &reversed, p2);
    assert_eq!(bytes(&plan), bytes(&ready(&root, &goal, p2)));

    // The oracle receives both sets reversed, as JSON.
    let sources: Vec<(u64, Rows)> = [p2, p1, w.seed]
        .iter()
        .map(|p| (p.revision_seq, rows_now(&root, *p)))
        .collect();
    let mut raw = serde_json::to_value(&goal).unwrap();
    raw["enrolled"].as_array_mut().unwrap().reverse();
    assert_ne!(raw, serde_json::to_value(&goal).unwrap());
    let (a, code) = oracle_plan_raw("plot", raw.clone(), &w, p2, &sources, None);
    assert_eq!(code, 0, "{a}");
    let r = oracle_ops_support::result_of(&a);
    assert_eq!(r["steps"], serde_json::to_value(&plan.steps).unwrap());
    assert_eq!(r["units"], serde_json::to_value(&plan.units).unwrap());
    let (a, code) = oracle_plan_raw(
        "verify_plan",
        raw.clone(),
        &w,
        p2,
        &sources,
        Some(serde_json::to_value(&plan).unwrap()),
    );
    assert_eq!(code, 0, "{a}");
    assert_eq!(oracle_ops_support::result_of(&a)["verified"], true, "{a}");
    // Neither side reads a repeated revision or member as a set.
    let mut twice = sources.clone();
    twice.push(sources[0].clone());
    let (a, code) = oracle_plan_raw("plot", raw.clone(), &w, p2, &twice, None);
    assert_ne!(code, 0, "{a}");
    let member = raw["enrolled"][0].clone();
    raw["enrolled"].as_array_mut().unwrap().push(member);
    let (a, code) = oracle_plan_raw("plot", raw, &w, p2, &sources, None);
    assert_ne!(code, 0, "{a}");

    let want = intent(&goal, &[]);
    let report = drive(&root, &reversed, &want, &mut big(), budget(), 8).unwrap();
    let DriveOutcome::Satisfied(completion) = report.outcome else {
        panic!("{:?}", report.outcome)
    };
    assert!(!report.committed.is_empty(), "nothing was published");
    let head = current_base(&root).unwrap();
    assert_eq!(completion.check.enrolled, vec![p1, p2]);
    let mut shuffled = completion.clone();
    shuffled.check.enrolled.reverse();
    assert_eq!(shuffled.check, completion.check);
    assert_eq!(bytes(&shuffled), bytes(&completion));
    let wire = bytes(&completion.check);
    let wire: Json = serde_json::from_slice(&wire).unwrap();
    assert_eq!(wire["enrolled"][0], json!(p2), "digest order on the wire");
    for (g, c) in [(&goal, &shuffled), (&reversed, &completion)] {
        fin(verify_completion(&root, g, &want, head, c, &mut big()).unwrap());
    }
}

// ---------------------------------------------------------------------------
// 2. A valid DPO off the verified diff cannot publish
// ---------------------------------------------------------------------------

fn step_digest(body: &StepBody) -> Digest {
    doc_digest(body).unwrap()
}

/// The genuine plan plus one more valid deletion, with every digest the plan
/// carries recomputed.
fn padded(plan: &Plan, start: &Rows) -> (Plan, Digest) {
    let body = StepBody {
        kind: StepKind::Delete,
        origins: BTreeSet::new(),
        owner: StepOwner::Row(id("use", "unrelated")),
        rule: del_use("unrelated", "canonical", "one"),
    };
    let extra = Step {
        id: step_digest(&body),
        body,
    };
    let mut out = plan.clone();
    out.steps.push(extra.clone());
    out.steps.sort_by_key(|s| (s.body.kind.rank(), s.id));
    let rank = |d: Digest, steps: &[Step]| {
        let s = steps.iter().find(|s| s.id == d).unwrap();
        (s.body.kind.rank(), d)
    };
    let mut last = out.units.last().unwrap().steps.clone();
    last.push(brix_kb::world::categorical::execute::D2(extra.id));
    last.sort_by_key(|d| rank(d.0, &out.steps));
    out.units.last_mut().unwrap().steps = last;
    let mut rows = start.clone();
    for unit in &mut out.units {
        unit.before.0 = rows_digest(&rows);
        for sid in &unit.steps {
            let step = out.steps.iter().find(|s| s.id == sid.0).unwrap();
            for rule in lower(step) {
                apply_logic(&mut rows, &rule);
            }
        }
        unit.after.0 = rows_digest(&rows);
    }
    (out, extra.id)
}

#[test]
fn valid_dpo_continue_off_verified_diff_cannot_publish_full() {
    // The extra deletion is valid by itself on a separate Direct fixture.
    let direct = world(studio_schema(), rewire_rows(&["a"]));
    let child = publish(
        &direct.fx.root(),
        direct.seed,
        vec![del_use("unrelated", "canonical", "one")],
        "direct",
    );
    assert!(!rows_now(&direct.fx.root(), child).contains_key(&id("use", "unrelated")));

    let w = world(studio_schema(), rewire_rows(&["a"]));
    let root = w.fx.root();
    let goal = rewire_goal(w.seed);
    let expected = intent(&goal, &[]);
    let p = w.seed;
    let plan = ready(&root, &goal, p);
    assert_eq!(plan.units.len(), 1);
    let (bad, extra) = padded(&plan, &w.rows);

    // The padded plan is internally consistent: the oracle accepts every
    // digest in it and objects only to the step that is not in the diff.
    let a = oracle_plan(
        "verify_plan",
        &goal,
        &w,
        p,
        &[(p.revision_seq, w.rows.clone())],
        Some(serde_json::to_value(&bad).unwrap()),
    );
    assert_eq!(a["status"], "refused", "{a}");
    assert_eq!(
        a["witness"]["digest"],
        refusal_digest(json!({"refusal": "steps_extra", "detail": [extra.to_hex()]})),
        "{a}"
    );

    let refused = |plan: &Plan| {
        let why = format!(
            "{:?}",
            execute_next(&root, &goal, &expected, p, plan, &mut big(), budget()).unwrap_err()
        );
        assert!(
            why.contains("plan differs from the independently derived plan"),
            "{why}"
        );
        assert!(verify_plan(&root, &goal, &expected, p, plan, &mut big(), budget()).is_err());
    };
    refused(&bad);
    assert_eq!(current_base(&root).unwrap(), p);

    // Interrupted verification is Unfinished at every cut, never a publication.
    let mut full = big();
    fin(verify_plan(&root, &goal, &expected, p, &plan, &mut full, budget()).unwrap());
    let total = full.used().work;
    for work in [1, total / 4, total / 2, total * 3 / 4, total - 1] {
        let mut m = Meter::new(MeterLimits { work, ..limits() });
        let out = execute_next(&root, &goal, &expected, p, &plan, &mut m, budget()).unwrap();
        assert!(matches!(out, Run::Unfinished(_)), "work {work}: {out:?}");
        assert_eq!(current_base(&root).unwrap(), p, "work {work}");
    }

    // The genuine plan publishes; its exact retry after HEAD moved answers
    // with the historical receipt and publishes nothing.
    let first = fin(execute_next(&root, &goal, &expected, p, &plan, &mut big(), budget()).unwrap());
    assert!(!first.is_idempotent_replay);
    let moved = publish(
        &root,
        first.child,
        vec![add_rule(&[(id("song", "later"), fields(&[]))])],
        "later",
    );
    let retry = fin(execute_next(&root, &goal, &expected, p, &plan, &mut big(), budget()).unwrap());
    assert!(retry.is_idempotent_replay);
    assert_eq!(retry.child, first.child);
    assert_eq!(current_base(&root).unwrap(), moved);
    // The padded plan does not ride on the retained receipt.
    refused(&bad);
    assert_eq!(current_base(&root).unwrap(), moved);
}

// ---------------------------------------------------------------------------
// Fixtures: the directive world (source-to-target rules)
// ---------------------------------------------------------------------------

fn dir_schema() -> Schema {
    schema_of(vec![
        ("dir", rel(&["target", "value"], &[])),
        ("succ", rel(&["value"], &[])),
        ("mirror", rel(&["value"], &[])),
        ("link", rel(&["to"], &[])),
    ])
}
fn dir(k: &str, target: &str, value: &str) -> (RowId, Fields) {
    (
        id("dir", k),
        fields(&[("target", target), ("value", value)]),
    )
}
fn st(name: &str, key: KeyPolicy, head: &str, source: &str) -> StTgd {
    StTgd {
        name: name.into(),
        source_relation: "dir".into(),
        head_relation: head.into(),
        slot: "k".into(),
        key,
        fields: BTreeMap::from([(
            "value".into(),
            HeadVal::SourceField {
                field: source.into(),
            },
        )]),
    }
}
/// dir -> succ(key = dir.target, value = dir.value).
fn studio_st() -> StTgd {
    st(
        "studio",
        KeyPolicy::Source {
            field: Some("target".into()),
        },
        "succ",
        "value",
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
fn atom(relation: &str, key: PTerm, f: &[(&str, PTerm)]) -> PAtom {
    PAtom {
        relation: relation.into(),
        key,
        fields: f.iter().map(|(k, t)| ((*k).into(), t.clone())).collect(),
    }
}
fn tgd(name: &str, head: Vec<PAtom>, exists: &[(&str, &str)]) -> TargetTgd {
    TargetTgd {
        name: name.into(),
        body: vec![atom("succ", v("k"), &[])],
        head,
        exists: exists
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
/// `succ(k) -> exists n. link(n, to = k)`
fn any_link(name: &str, var: &str) -> TargetTgd {
    tgd(
        name,
        vec![atom("link", v(var), &[("to", v("k"))])],
        &[(var, name)],
    )
}
/// `succ(k) -> link("fixed", to = k)`
fn fixed_link() -> TargetTgd {
    tgd(
        "specific",
        vec![atom("link", c("fixed"), &[("to", v("k"))])],
        &[],
    )
}
fn dir_goal(pin: Pin, st: Vec<StTgd>, tgds: Vec<TargetTgd>) -> Goal {
    let mut s = spec();
    s.st = st;
    s.target_tgds = tgds;
    goal_at(pin, s)
}
fn log_of(plan: &Plan) -> &MigrateLog {
    &plan.migration.as_ref().unwrap().log
}
fn tgd_fires(log: &MigrateLog) -> Vec<(Digest, usize)> {
    log.events
        .iter()
        .filter_map(|e| match e {
            MEvent::TgdFire {
                constraint, births, ..
            } => Some((*constraint, births.len())),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 3. Completed plan bytes ignore a sufficient match budget
// ---------------------------------------------------------------------------

#[test]
fn completed_plan_bytes_ignore_sufficient_match_budget_full() {
    use brix_csets_oracle::plan::origin_chase;
    // `d1`'s source head has two legal witnesses (w-a, w-b), so has the target
    // rule's head at w-a (l-a, l-b); `d2` is a pending addition.
    let rule = st(
        "made",
        KeyPolicy::Skolem {
            prefix: "s-".into(),
        },
        "succ",
        "value",
    );
    let w = world(
        dir_schema(),
        vec![
            dir("d1", "-", "A"),
            dir("d2", "-", "B"),
            (id("succ", "w-b"), fields(&[("value", "A")])),
            (id("succ", "w-a"), fields(&[("value", "A")])),
            (id("link", "l-b"), fields(&[("to", "w-a")])),
            (id("link", "l-a"), fields(&[("to", "w-a")])),
            (id("link", "l-c"), fields(&[("to", "w-b")])),
        ],
    );
    let root = w.fx.root();
    let goal = dir_goal(w.seed, vec![rule], vec![any_link("any", "n")]);
    let run = |matches: u64| {
        let mut m = Meter::new(MeterLimits {
            matches,
            ..limits()
        });
        let out = plot(&root, &goal, w.seed, &[], &mut m, budget()).unwrap();
        (out, m.used().matches)
    };
    let (first, used) = run(10_000_000);
    let Run::Finished(Plot::Ready(plan)) = first else {
        panic!("{first:?}")
    };
    assert_eq!(plan.units.len(), 1);
    assert_eq!(adds(&plan).len(), 2, "the successor and its link");
    // The satisfied trigger names the least witness.
    let witnesses: Vec<&RowId> = log_of(&plan)
        .events
        .iter()
        .filter_map(|e| match e {
            MEvent::Satisfied { witness, .. } => Some(witness),
            _ => None,
        })
        .collect();
    assert_eq!(witnesses, vec![&id("succ", "w-a")]);

    // Exactly-sufficient and ample budgets give identical plan and log bytes.
    assert!(used > 0, "the fixture must spend match credit");
    let (second, _) = run(used);
    let Run::Finished(Plot::Ready(tight)) = second else {
        panic!("{second:?}")
    };
    assert_eq!(
        tight.canonical_bytes().unwrap(),
        plan.canonical_bytes().unwrap()
    );
    assert_eq!(tight.id().unwrap(), plan.id().unwrap());
    assert_eq!(bytes(log_of(&tight)), bytes(log_of(&plan)));
    assert_eq!(bytes(&tight.chase.log), bytes(&plan.chase.log));

    // Dependency bytes derived by the oracle, not copied from the plan.
    let (_, ids) = PinnedStore::open_proof_world(&root).unwrap();
    let schema =
        brix_csets_oracle::gate::GSchema::decode(&oracle_ops_support::oj(&json!(w.schema)))
            .unwrap();
    let grows: brix_csets_oracle::dpo::GRows = w
        .rows
        .iter()
        .map(|(k, f)| ((k.relation.clone(), k.key.clone()), f.clone()))
        .collect();
    let (spec_j, log_j) = origin_chase(
        &oj(&goal),
        &schema,
        &[(w.seed.revision_seq, grows)],
        &oj(&ids),
        &mut om_match::Work::unbounded(),
    )
    .unwrap_or_else(|_| panic!("oracle origin chase stopped"))
    .unwrap();
    let reference = |format: &str, body: &ojson::J| json!({"format": format, "digest": om::hex(&om::doc_digest(format, body))});
    let expected = json!([
        reference("brix.world.read-only-constraints@2", &spec_j),
        reference("brix.world.read-only-log@2", &log_j),
        reference("brix.world.chase-log@1", &oj(log_of(&plan))),
    ]);
    assert_eq!(
        String::from_utf8(bytes(&plan.deps)).unwrap(),
        String::from_utf8(ojson::canon(&oracle_ops_support::oj(&expected))).unwrap()
    );
    let a = oracle_plan(
        "verify_plan",
        &goal,
        &w,
        w.seed,
        &[(w.seed.revision_seq, w.rows.clone())],
        Some(serde_json::to_value(&plan).unwrap()),
    );
    assert_eq!(oracle_ops_support::result_of(&a)["verified"], true, "{a}");

    // One credit short, or none, is Unfinished with a cursor.
    for matches in [0, used - 1] {
        let (out, _) = run(matches);
        let Run::Unfinished(stop) = out else {
            panic!("matches {matches}: {out:?}")
        };
        assert_eq!(stop.limit, Limit::Matches, "matches {matches}");
        assert!(!stop.unsearched.is_empty(), "matches {matches}");
    }
    assert_eq!(current_base(&root).unwrap(), w.seed);
}

// ---------------------------------------------------------------------------
// 4. Specific and existential rule in both declaration orders
// ---------------------------------------------------------------------------

fn ro_key(rel: &str, name: &str) -> tc::Term {
    tc::Term::Const(tc::Const::key(rel, name))
}
fn ro_sort(rel: &str) -> tc::Sort {
    tc::Sort::Key {
        relation: rel.into(),
    }
}
fn ro_pattern(label: &str, relation: &str, key: tc::Term) -> tc::Pattern {
    let mut vars = BTreeMap::new();
    if let tc::Term::Var(name) = &key {
        vars.insert(name.clone(), ro_sort(relation));
    }
    tc::Pattern {
        vars,
        rows: BTreeMap::from([(
            label.into(),
            tc::Atom {
                relation: relation.into(),
                key,
                fields: BTreeMap::new(),
            },
        )]),
        tests: BTreeSet::new(),
    }
}
fn ro_tgd(existential: bool) -> ReadOnlyTgd {
    ReadOnlyTgd {
        body: ro_pattern("s", "s", ro_key("s", "s")),
        head: ro_pattern(
            "r",
            "r",
            if existential {
                tc::Term::Var("z".into())
            } else {
                ro_key("r", "k")
            },
        ),
        exists: if existential {
            BTreeMap::from([("z".into(), ro_sort("r"))])
        } else {
            BTreeMap::new()
        },
    }
}
fn ro_setup(rules: Vec<ReadOnlyTgd>) -> (PinnedStore, ReadOnlyGoal, CheckedReadOnlySpec) {
    let cat = Catalogue::new(schema_of(vec![("s", rel(&[], &[])), ("r", rel(&[], &[]))])).unwrap();
    let d = Digest::from_bytes([1; 32]);
    let pin = Pin {
        manifest_digest: d,
        revision_seq: 0,
        revision_digest: d,
    };
    let ids = WorldIds {
        schema: cat.digest(),
        program: d,
        policy: d,
        profile: d,
    };
    let checked = fin(admit_read_only_spec(
        &cat,
        ReadOnlySpec {
            target: rules,
            denials: vec![],
            equalities: vec![],
        },
        &mut big(),
    )
    .unwrap());
    let rows = Rows::from([(id("s", "s"), fields(&[]))]);
    let store = PinnedStore::trusted_memory(cat, vec![(pin, rows)], ids).unwrap();
    let goal = ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: checked.digest(),
        },
    };
    (store, goal, checked)
}

#[test]
fn restricted_chase_specific_and_existential_rule_order() {
    // Read-only profile: log, target, finish and obligations.
    let mut seen = Vec::new();
    for rules in [
        vec![ro_tgd(true), ro_tgd(false)],
        vec![ro_tgd(false), ro_tgd(true)],
    ] {
        for work in [1_000_000, 50_000_000] {
            let meter = || Meter::new(MeterLimits { work, ..limits() });
            let (store, goal, spec) = ro_setup(rules.clone());
            let out = fin(read_only_chase(&store, &goal, &spec, &mut meter()).unwrap());
            assert_eq!(out.target.len(), 2, "exactly s and r(k)");
            assert!(out.log.events.iter().all(|e| !matches!(
                e,
                ReadOnlyEvent::Fire { births, .. } if !births.is_empty()
            )));
            let pinned = fin(check_read_only_goal(&store, &goal, &spec, &mut meter()).unwrap());
            assert!(matches!(&pinned, ReadOnlyFinish::Remaining(o) if o.len() == 2));
            seen.push((
                bytes(&out.log),
                bytes(&out.target),
                format!("{:?}", out.finish),
                format!("{pinned:?}"),
            ));
        }
    }
    assert!(seen.windows(2).all(|p| p[0] == p[1]));
    // Control: alone, the existential rule fires with a birth.
    let (store, goal, spec) = ro_setup(vec![ro_tgd(true)]);
    let out = fin(read_only_chase(&store, &goal, &spec, &mut big()).unwrap());
    assert!(out.log.events.iter().any(|e| matches!(
        e,
        ReadOnlyEvent::Fire { births, .. } if births.len() == 1
    )));

    // Migration profile: plan, logs, target and obligations.
    let w = world(dir_schema(), vec![dir("d", "s1", "A")]);
    let root = w.fx.root();
    let mut seen = Vec::new();
    for tgds in [
        vec![any_link("any", "n"), fixed_link()],
        vec![fixed_link(), any_link("any", "n")],
    ] {
        let goal = dir_goal(w.seed, vec![studio_st()], tgds);
        for work in [3_000_000, 50_000_000] {
            let meter = || Meter::new(MeterLimits { work, ..limits() });
            let Plot::Ready(plan) =
                fin(plot(&root, &goal, w.seed, &[], &mut meter(), budget()).unwrap())
            else {
                panic!("not ready")
            };
            assert_eq!(
                tgd_fires(log_of(&plan)),
                vec![(fixed_link().id().unwrap(), 0)]
            );
            let target = plan_target(&w.rows, &plan);
            assert_eq!(
                target
                    .keys()
                    .filter(|k| k.relation == "link")
                    .collect::<Vec<_>>(),
                vec![&id("link", "fixed")]
            );
            let open = fin(check_goal(&root, &goal, w.seed, &[], &mut meter()).unwrap());
            let Finish::Remaining(open) = open else {
                panic!("nothing is published yet")
            };
            assert!(open.iter().any(|i| !i.satisfied));
            assert_oracle_accepts(&goal, &w, log_of(&plan), &[]);
            seen.push((
                plan.canonical_bytes().unwrap(),
                bytes(log_of(&plan)),
                bytes(&plan.chase.log),
                format!("{target:?}"),
                bytes(&open),
            ));
        }
    }
    assert!(seen.windows(2).all(|p| p[0] == p[1]));
    let alone = dir_goal(w.seed, vec![studio_st()], vec![any_link("any", "n")]);
    let plan = ready(&root, &alone, w.seed);
    assert_eq!(
        tgd_fires(log_of(&plan)),
        vec![(any_link("any", "n").id().unwrap(), 1)]
    );
}

// ---------------------------------------------------------------------------
// 5. Three occurrences of one key have one first conflict
// ---------------------------------------------------------------------------

fn str_const(s: &str) -> tc::Term {
    tc::Term::Const(tc::Const::new(tc::Sort::Attr { ty: tc::Attr::Str }, s).unwrap())
}
fn ro_three_heads() -> (PinnedStore, ReadOnlyGoal, CheckedReadOnlySpec) {
    let cat = Catalogue::new(schema_of(vec![
        ("s", rel(&[], &[])),
        ("r", rel(&["x"], &[])),
    ]))
    .unwrap();
    let d = Digest::from_bytes([1; 32]);
    let pin = Pin {
        manifest_digest: d,
        revision_seq: 0,
        revision_digest: d,
    };
    let ids = WorldIds {
        schema: cat.digest(),
        program: d,
        policy: d,
        profile: d,
    };
    let mut head = ro_pattern("third", "r", ro_key("r", "k"));
    head.rows
        .get_mut("third")
        .unwrap()
        .fields
        .insert("x".into(), str_const("c"));
    for (label, value) in [("first", "a"), ("second", "b")] {
        let mut row = head.rows["third"].clone();
        row.fields.insert("x".into(), str_const(value));
        head.rows.insert(label.into(), row);
    }
    let checked = fin(admit_read_only_spec(
        &cat,
        ReadOnlySpec {
            target: vec![ReadOnlyTgd {
                body: ro_pattern("s", "s", ro_key("s", "s")),
                head,
                exists: BTreeMap::new(),
            }],
            denials: vec![],
            equalities: vec![],
        },
        &mut big(),
    )
    .unwrap());
    let rows = Rows::from([(id("s", "s"), fields(&[]))]);
    let store = PinnedStore::trusted_memory(cat, vec![(pin, rows)], ids).unwrap();
    let goal = ReadOnlyGoal {
        pin,
        ids,
        spec: Ref {
            format: ReadOnlySpec::FORMAT.into(),
            digest: checked.digest(),
        },
    };
    (store, goal, checked)
}

#[test]
fn three_same_key_head_occurrences_have_one_first_conflict() {
    // Read-only profile: labelled head atoms.
    let (store, goal, spec) = ro_three_heads();
    let out = fin(read_only_chase(&store, &goal, &spec, &mut big()).unwrap());
    let conflicts: Vec<_> = out
        .log
        .events
        .iter()
        .filter(|e| matches!(e, ReadOnlyEvent::Conflict { .. }))
        .collect();
    assert_eq!(conflicts.len(), 1);
    let ReadOnlyEvent::Conflict {
        a,
        b,
        cause: ReadOnlyEqualityCause::KeyFd { support, .. },
        ..
    } = conflicts[0]
    else {
        panic!("{:?}", out.log)
    };
    assert_eq!((a.text.as_str(), b.text.as_str()), ("a", "b"));
    assert_eq!(
        support.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
    fin(verify_read_only_log(&store, &goal, &spec, &out.log, &mut big()).unwrap());
    // (0,2) with matching support is a true contradiction, but not the first.
    let mut other = out.log.clone();
    let Some(ReadOnlyEvent::Conflict {
        b,
        cause: ReadOnlyEqualityCause::KeyFd { support, .. },
        ..
    }) = other.events.last_mut()
    else {
        panic!()
    };
    b.text = "c".into();
    support[1].label = "third".into();
    let err = verify_read_only_log(&store, &goal, &spec, &other, &mut big()).unwrap_err();
    assert_eq!(err.path, "$.log.events", "{err}");

    // Migration profile, judged by production and by the oracle. Head atoms
    // carry z, b, a in that order.
    let w = world(dir_schema(), vec![dir("d", "s", "ok")]);
    let t = tgd(
        "three",
        vec![
            atom("mirror", v("k"), &[("value", c("z"))]),
            atom("mirror", c("s"), &[("value", c("b"))]),
            atom("mirror", c("s"), &[("value", c("a"))]),
        ],
        &[],
    );
    let goal = dir_goal(w.seed, vec![studio_st()], vec![t]);
    let Plot::Contradicted { log, .. } = plot_at(&w.fx.root(), &goal, w.seed) else {
        panic!("three values cannot share one key")
    };
    let MEvent::Clash { a, b, origins, .. } = log.events.last().unwrap() else {
        panic!("{log:?}")
    };
    assert_eq!((a.as_str(), b.as_str()), ("a", "b"));
    // The source row and firing that bound `k` are origins too; of the three
    // head atoms only the two clashing ones are.
    let labels: Vec<u64> = origins
        .iter()
        .filter_map(|o| match o {
            Origin::Head { atom, .. } => Some(*atom),
            _ => None,
        })
        .collect();
    assert_eq!(labels, vec![1, 2], "both head labels, and only those");
    verify_log(&goal, &w, &log, &[]).unwrap();
    assert_oracle_accepts(&goal, &w, &log, &[]);
    // (a, z): value and support both changed to the other valid pair.
    let mut forged = log.clone();
    let Some(MEvent::Clash { b, origins, .. }) = forged.events.last_mut() else {
        panic!()
    };
    *b = "z".into();
    for o in origins.iter_mut() {
        if let Origin::Head { atom, .. } = o {
            if *atom == 1 {
                *atom = 0;
            }
        }
    }
    origins.sort();
    assert_log_rejected(&goal, &w, &forged, &[]);
    assert_oracle_refuses(&goal, &w, &forged, &[], log.events.len() - 1);
}

// ---------------------------------------------------------------------------
// 6. A second overlapping existential rule rechecks its head
// ---------------------------------------------------------------------------

#[test]
fn second_overlapping_existential_rechecks_head() {
    let w = world(dir_schema(), vec![dir("d", "s1", "A")]);
    let root = w.fx.root();
    let (one, two) = (any_link("one", "n"), any_link("two", "m"));
    let ids = [one.id().unwrap(), two.id().unwrap()];
    assert_ne!(ids[0], ids[1]);
    // Each rule is active on its own.
    let mut solo_events = BTreeMap::new();
    for rule in [&one, &two] {
        let goal = dir_goal(w.seed, vec![studio_st()], vec![rule.clone()]);
        let plan = ready(&root, &goal, w.seed);
        assert_eq!(tgd_fires(log_of(&plan)), vec![(rule.id().unwrap(), 1)]);
        solo_events.insert(rule.id().unwrap(), log_of(&plan).events.last().cloned());
    }
    let mut seen = Vec::new();
    for tgds in [
        vec![one.clone(), two.clone()],
        vec![two.clone(), one.clone()],
    ] {
        let goal = dir_goal(w.seed, vec![studio_st()], tgds);
        let plan = ready(&root, &goal, w.seed);
        let log = log_of(&plan).clone();
        let fires = tgd_fires(&log);
        assert_eq!(fires.len(), 1, "one firing");
        assert_eq!(fires[0], (*ids.iter().min().unwrap(), 1), "one birth");
        assert_eq!(
            plan_target(&w.rows, &plan)
                .keys()
                .filter(|k| k.relation == "link")
                .count(),
            1
        );
        verify_log(&goal, &w, &log, &[]).unwrap();
        assert_oracle_accepts(&goal, &w, &log, &[]);
        // A snapshot round would append the other rule's firing.
        let mut snapshot = log.clone();
        let loser = *ids.iter().max().unwrap();
        snapshot
            .events
            .push(solo_events[&loser].clone().expect("solo firing"));
        assert_log_rejected(&goal, &w, &snapshot, &[]);
        let a = oracle_log(&goal, &w, &json!(snapshot), &[]);
        assert_eq!(a["status"], "refused", "{a}");
        assert_eq!(
            a["witness"]["digest"],
            refusal_digest(json!({"refusal": "events_past_saturation", "event": log.events.len()})),
            "{a}"
        );
        seen.push((bytes(&log), plan.canonical_bytes().unwrap()));
    }
    assert_eq!(seen[0], seen[1]);

    // Direct chase agreement: two different existential TGDs, one firing.
    let body = |key: om::Term, vars: &[(&str, om::Sort)]| om::Pattern {
        vars: vars.iter().map(|(n, s)| ((*n).into(), s.clone())).collect(),
        rows: BTreeMap::from([(
            "s".into(),
            om::Atom {
                relation: "s".into(),
                key,
                fields: BTreeMap::new(),
            },
        )]),
        tests: vec![],
    };
    let sort = |r: &str| om::Sort::Key(r.into());
    let head = |var: &str| om::Pattern {
        vars: BTreeMap::from([(var.into(), sort("r"))]),
        rows: BTreeMap::from([(
            "r".into(),
            om::Atom {
                relation: "r".into(),
                key: om::Term::Var(var.into()),
                fields: BTreeMap::new(),
            },
        )]),
        tests: vec![],
    };
    let konst = om::Term::Const(om::Const {
        sort: sort("s"),
        text: "s".into(),
    });
    let rules = [
        ochase::Rule::new(
            body(konst, &[]),
            head("z"),
            BTreeMap::from([("z".into(), sort("r"))]),
        ),
        ochase::Rule::new(
            body(om::Term::Var("x".into()), &[("x", sort("s"))]),
            head("y"),
            BTreeMap::from([("y".into(), sort("r"))]),
        ),
    ];
    let initial = om_match::Inst {
        rows: vec![om::SymRow {
            id: om::RowKey {
                relation: "s".into(),
                key: om::Value::Const(om::Const {
                    sort: sort("s"),
                    text: "s".into(),
                }),
            },
            fields: BTreeMap::new(),
        }],
    };
    let ochase::Run::Saturated(expected) = ochase::chase(&initial, &rules, 10) else {
        panic!("oracle did not saturate")
    };
    assert_eq!(expected.events.len(), 1);
    assert_eq!(expected.events[0].births.len(), 1);
    let production = |r: &ochase::Rule| -> ReadOnlyTgd {
        let doc = ojson::J::obj(vec![
            ("body", om::enc_pattern(&r.body)),
            ("head", om::enc_pattern(&r.head)),
            (
                "exists",
                ojson::J::Obj(
                    r.existentials
                        .iter()
                        .map(|(k, s)| (k.clone(), om::enc_sort(s)))
                        .collect(),
                ),
            ),
        ]);
        serde_json::from_slice(&ojson::canon(&doc)).unwrap()
    };
    let (store, goal, spec) = ro_setup(rules.iter().map(production).collect());
    let out = fin(read_only_chase(&store, &goal, &spec, &mut big()).unwrap());
    let fired: Vec<_> = out
        .log
        .events
        .iter()
        .filter_map(|e| match e {
            ReadOnlyEvent::Fire { rule, births, .. } => Some((
                *rule.as_bytes(),
                births.iter().map(|b| *b.null.birth.as_bytes()).collect(),
            )),
            _ => None,
        })
        .collect::<Vec<(_, Vec<_>)>>();
    assert_eq!(
        fired,
        vec![(
            expected.events[0].rule,
            vec![expected.events[0].births[0].null.birth]
        )]
    );
}

// ---------------------------------------------------------------------------
// 7. A conditional contradiction is not a refutation of the goal
// ---------------------------------------------------------------------------

fn flip_scope(log: &MigrateLog) -> MigrateLog {
    let mut out = log.clone();
    let Some(MEvent::Clash { under_inputs, .. }) = out.events.last_mut() else {
        panic!("{log:?}")
    };
    *under_inputs = !*under_inputs;
    out
}
fn under_inputs(log: &MigrateLog) -> bool {
    let Some(MEvent::Clash { under_inputs, .. }) = log.events.last() else {
        panic!("{log:?}")
    };
    *under_inputs
}

#[test]
fn bound_false_contradiction_accepts_true_replot() {
    let w = world(
        dir_schema(),
        vec![
            dir("d1", "-", "Q"),
            (id("mirror", "bk"), fields(&[("value", "Z")])),
        ],
    );
    let root = w.fx.root();
    let op = st("op", KeyPolicy::Operator, "succ", "value");
    let mirror = TargetTgd {
        name: "mirror".into(),
        body: vec![atom("succ", v("k"), &[("value", v("x"))])],
        head: vec![atom("mirror", v("k"), &[("value", v("x"))])],
        exists: BTreeMap::new(),
    };
    let goal = dir_goal(w.seed, vec![op.clone()], vec![mirror]);
    let sort = tc::Sort::Key {
        relation: "succ".into(),
    };
    let bind = |key: &str| {
        vec![Bind {
            null: tc::Null {
                sort: sort.clone(),
                birth: birth_of(op.id().unwrap(), "k", &id("dir", "d1")).unwrap(),
            },
            value: tc::Const::new(sort.clone(), key.to_owned()).unwrap(),
        }]
    };
    let at = |binds: &[Bind]| fin(plot(&root, &goal, w.seed, binds, &mut big(), budget()).unwrap());

    let wrong = bind("bk");
    let Plot::Contradicted { log, .. } = at(&wrong) else {
        panic!("the binding collides with the retained row")
    };
    assert!(under_inputs(&log));
    assert_eq!(log.bindings, wrong, "the rejected assignment is named");
    verify_log(&goal, &w, &log, &wrong).unwrap();
    assert_oracle_accepts(&goal, &w, &log, &wrong);
    // Relabelled as a refutation of the original goal.
    let relabelled = flip_scope(&log);
    assert_log_rejected(&goal, &w, &relabelled, &wrong);
    assert_oracle_refuses(&goal, &w, &relabelled, &wrong, log.events.len() - 1);
    assert_eq!(current_base(&root).unwrap(), w.seed);

    // Two constants on one key with no binding: a genuine refutation.
    let u = world(dir_schema(), vec![dir("d1", "s", "A"), dir("d2", "s", "B")]);
    let ugoal = dir_goal(u.seed, vec![studio_st()], vec![]);
    let Plot::Contradicted { log: ulog, .. } = plot_at(&u.fx.root(), &ugoal, u.seed) else {
        panic!("A and B cannot share one key")
    };
    assert!(!under_inputs(&ulog));
    assert!(ulog.bindings.is_empty());
    verify_log(&ugoal, &u, &ulog, &[]).unwrap();
    assert_oracle_accepts(&ugoal, &u, &ulog, &[]);
    assert_log_rejected(&ugoal, &u, &flip_scope(&ulog), &[]);
    assert_oracle_refuses(&ugoal, &u, &flip_scope(&ulog), &[], ulog.events.len() - 1);

    // The true binding replots, verifies, publishes and satisfies the goal.
    let right = bind("free");
    let Plot::Ready(plan) = at(&right) else {
        panic!("a free key must plan")
    };
    fin(verify_plan(
        &root,
        &goal,
        &intent(&goal, &right),
        w.seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    let report = drive(
        &root,
        &goal,
        &intent(&goal, &right),
        &mut big(),
        budget(),
        8,
    )
    .unwrap();
    let DriveOutcome::Satisfied(done) = report.outcome else {
        panic!("{:?}", report.outcome)
    };
    assert_eq!(
        rows_now(&root, done.target)[&id("succ", "free")],
        fields(&[("value", "Q")])
    );
}

// ---------------------------------------------------------------------------
// 8. Semantic choice order and wire set order
// ---------------------------------------------------------------------------

const HI_BIRTH: &str = "0100000000000000000000000000000000000000000000000000000000000000";
const LO_BIRTH: &str = "00000000000000000000000000000000000000000000000000000000000000ff";

fn digest_of(hex: &str) -> Digest {
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
    }
    Digest::from_bytes(out)
}

/// Canonical JSON of one constant `R` key, written from the F0 rules.
fn key_json(text: &str) -> String {
    format!(
        r#"{{"kind":"const","value":{{"sort":{{"kind":"key","relation":"R"}},"text":"{text}"}}}}"#
    )
}
fn null_json(birth: &str) -> String {
    format!(
        r#"{{"kind":"null","value":{{"birth":"{birth}","sort":{{"kind":"key","relation":"R"}}}}}}"#
    )
}
/// Canonical JSON of the match `{k -> key}` / `{r -> R[key]}`.
fn match_json(key: &str) -> String {
    format!(r#"{{"bindings":{{"k":{key}}},"rows":{{"r":{{"key":{key},"relation":"R"}}}}}}"#)
}
fn attr_const(ty: &str, text: &str) -> String {
    format!(r#"{{"sort":{{"kind":"attr","ty":"{ty}"}},"text":"{text}"}}"#)
}

#[test]
fn semantic_choice_and_wire_set_have_independent_golden_order_full() {
    let cat = Catalogue::new(schema_of(vec![
        ("R", rel(&[], &[])),
        ("N", rel(&[], &[("r", "R")])),
    ]))
    .unwrap();
    let pattern = tc::Pattern {
        vars: BTreeMap::from([("k".into(), ro_sort("R"))]),
        rows: ro_pattern("r", "R", tc::Term::Var("k".into())).rows,
        tests: BTreeSet::new(),
    };
    let checked =
        fin(brix_kb::world::categorical::check_pattern(&cat, pattern.clone(), &mut big()).unwrap());
    let opattern = om::dec_pattern(&oj(&pattern), "$").unwrap();
    let const_key = |k: &str| tc::Value::Const(tc::Const::key("R", k));
    let null_key = |birth: &str| {
        tc::Value::Null(tc::Null {
            sort: ro_sort("R"),
            birth: digest_of(birth),
        })
    };
    // Production (both engines) and the oracle on the same rows.
    let ask = |keys: &[tc::Value], require: tc::Require| -> Vec<String> {
        let rows: Vec<tc::SymRow> = keys
            .iter()
            .map(|k| tc::SymRow {
                id: tc::RowKey {
                    relation: "R".into(),
                    key: k.clone(),
                },
                fields: BTreeMap::new(),
            })
            .collect();
        let query = tc::Query {
            mode: tc::Mode::Monic,
            require,
            seed: BTreeMap::new(),
        };
        let oinst = om_match::Inst {
            rows: rows
                .iter()
                .map(|r| om::dec_symrow(&oj(r), "$").unwrap())
                .collect(),
        };
        let oracle =
            om_match::find(&oinst, &opattern, &om::dec_query(&oj(&query), "$").unwrap()).unwrap();
        let mut out = vec![String::from_utf8(ojson::canon(&om::enc_matches(&oracle))).unwrap()];
        let inst = Instance::new(&cat, rows).unwrap();
        for engine in [tc::Engine::Scan, tc::Engine::Indexed] {
            let found = find_ordered(
                &inst,
                &checked,
                &query,
                engine,
                &JoinOrder::Semantic,
                &mut big(),
            )
            .unwrap();
            out.push(String::from_utf8(bytes(&fin(found.result))).unwrap());
        }
        out
    };

    // Exists / Unique / All over R keys z and aa.
    let two = [const_key("z"), const_key("aa")];
    let (aa, z) = (match_json(&key_json("aa")), match_json(&key_json("z")));
    for (require, golden) in [
        (
            tc::Require::Exists,
            format!(r#"{{"kind":"witness","value":{aa}}}"#),
        ),
        (
            tc::Require::Unique,
            format!(r#"{{"first":{aa},"kind":"ambiguous","second":{z}}}"#),
        ),
        (
            tc::Require::All,
            format!(r#"{{"kind":"exhaustive","value":[{aa},{z}]}}"#),
        ),
    ] {
        for got in ask(&two, require) {
            assert_eq!(got, golden, "{require:?}");
        }
    }

    // Prefix strings, escapes, and two full birth ids: constants by UTF-8
    // bytes, then nulls by all 32 bytes.
    let keys = [
        null_key(HI_BIRTH),
        const_key("z"),
        const_key("ab"),
        const_key("a\\"),
        null_key(LO_BIRTH),
        const_key("a"),
        const_key("aa"),
        const_key("a\""),
    ];
    let golden: Vec<String> = [
        key_json("a"),
        key_json(r#"a\""#),
        key_json(r"a\\"),
        key_json("aa"),
        key_json("ab"),
        key_json("z"),
        null_json(LO_BIRTH),
        null_json(HI_BIRTH),
    ]
    .iter()
    .map(|k| match_json(k))
    .collect();
    let golden = format!(r#"{{"kind":"exhaustive","value":[{}]}}"#, golden.join(","));
    for got in ask(&keys, tc::Require::All) {
        assert_eq!(got, golden);
    }

    // Value order (2 < 10, sorts, dates) differs from wire set order.
    let int = |n| tc::Const::int(n);
    assert!(int(2) < int(10));
    let date = |s: &str| tc::Const::date(Date::parse_iso(s).unwrap());
    assert!(date("2024-02-29") < date("2024-03-01"));
    let mixed = [
        const_key("zz"),
        null_key(LO_BIRTH),
        tc::Value::Const(tc::Const::new(tc::Sort::Attr { ty: tc::Attr::Str }, "a").unwrap()),
        tc::Value::Const(int(1)),
        tc::Value::Const(date("2024-02-29")),
    ];
    assert!(mixed.windows(2).all(|w| w[0] < w[1]), "{mixed:?}");
    let omixed: Vec<om::Value> = mixed
        .iter()
        .map(|x| om::dec_value(&oj(x), "$").unwrap())
        .collect();
    assert!(omixed
        .windows(2)
        .all(|w| om::cmp_value(&w[0], &w[1]).is_lt()));

    let choices = |set: Vec<tc::Const>| tc::Test::In {
        a: tc::Term::Var("v".into()),
        choices: set.into_iter().collect(),
    };
    for (test, golden) in [
        (
            choices(vec![int(2), int(10)]),
            format!(
                r#"{{"a":{{"kind":"var","value":"v"}},"choices":[{},{}],"kind":"in"}}"#,
                attr_const("int", "10"),
                attr_const("int", "2")
            ),
        ),
        (
            choices(vec![date("2024-03-01"), date("2024-02-29")]),
            format!(
                r#"{{"a":{{"kind":"var","value":"v"}},"choices":[{},{}],"kind":"in"}}"#,
                attr_const("date", "2024-02-29"),
                attr_const("date", "2024-03-01")
            ),
        ),
    ] {
        assert_eq!(String::from_utf8(bytes(&test)).unwrap(), golden);
        // The oracle's codec gives the same bytes from a reversed input.
        let mut wire: Json = serde_json::from_str(&golden).unwrap();
        wire["choices"].as_array_mut().unwrap().reverse();
        let shuffled = tc::Pattern {
            vars: BTreeMap::new(),
            rows: BTreeMap::new(),
            tests: BTreeSet::from([serde_json::from_value(wire).unwrap()]),
        };
        let decoded = om::dec_pattern(&oj(&shuffled), "$").unwrap();
        let encoded = ojson::canon(&om::enc_test(&decoded.tests[0]));
        assert_eq!(String::from_utf8(encoded).unwrap(), golden);
    }

    // Digests of the selected matches, and fresh keys that follow them.
    let template = tc::Template {
        left: pattern.clone(),
        keep: BTreeSet::from(["r".into()]),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::from([(
            "n".into(),
            tc::NewRow {
                relation: "N".into(),
                key: tc::KeyExpr::Fresh { slot: "sl".into() },
                fields: BTreeMap::from([("r".into(), tc::Term::Var("k".into()))]),
            },
        )]),
        preserved_alias_groups: vec![],
    };
    let template = fin(check_template(&cat, template, &mut big()).unwrap());
    let ids = Rows::from([(id("R", "z"), fields(&[])), (id("R", "aa"), fields(&[]))]);
    let inst = Instance::from_rows(&cat, &ids).unwrap();
    let query = tc::Query {
        mode: tc::Mode::Monic,
        require: tc::Require::All,
        seed: BTreeMap::new(),
    };
    let found = find_ordered(
        &inst,
        template.left(),
        &query,
        tc::Engine::Scan,
        &JoinOrder::Semantic,
        &mut big(),
    )
    .unwrap();
    let tc::Run::Finished(tc::Matches::Exhaustive(matches)) = &found.result else {
        panic!("{:?}", found.result)
    };
    let d = Digest::from_bytes([3; 32]);
    let base = Pin {
        manifest_digest: d,
        revision_seq: 7,
        revision_digest: d,
    };
    let scoped = tc::Scoped {
        at: tc::At {
            pin: base,
            logical: d,
        },
        ids: WorldIds {
            schema: cat.digest(),
            policy: d,
            program: d,
            profile: d,
        },
    };
    let new_key = |wanted: &tc::Match| {
        let rules = fin(instantiate(
            &scoped,
            &ids,
            &template,
            &query,
            &tc::Selection::Explicit(match_id(wanted).unwrap()),
            &found,
            &mut big(),
        )
        .unwrap());
        assert_eq!(rules.len(), 1);
        rules[0]
            .right
            .iter()
            .find(|r| r.id.relation == "N")
            .unwrap()
            .id
            .key
            .clone()
    };
    let mut keys = Vec::new();
    for (m, golden) in matches.iter().zip([&aa, &z]) {
        assert_eq!(&String::from_utf8(bytes(m)).unwrap(), golden);
        let omatch = om::dec_match(&oj(m), "$").unwrap();
        let body = ojson::parse(golden.as_bytes(), &ojson::Limits::BETA1).unwrap();
        assert_eq!(
            match_id(m).unwrap().as_bytes(),
            &om::doc_digest(om::F_MATCH, &body)
        );
        let want = om::fresh_key(
            &om::dec_pin(&oj(&base), "$").unwrap(),
            &omatch,
            "N",
            "sl",
            template.digest().as_bytes(),
        );
        assert_eq!(new_key(m), want);
        assert_eq!(new_key(m), want, "a repeated identical match keeps its key");
        keys.push(want);
    }
    assert_ne!(keys[0], keys[1]);
}

// ---------------------------------------------------------------------------
// 9. Oracle judgement of policy denials and of the finish predicate
// ---------------------------------------------------------------------------

fn motif_schema() -> Schema {
    schema_of(vec![
        ("motif", rel(&["label"], &[])),
        ("grant", rel(&["for_motif"], &[])),
    ])
}
fn motif(k: &str, label: &str) -> (RowId, Fields) {
    (id("motif", k), fields(&[("label", label)]))
}
fn add(rows: &[(RowId, Fields)]) -> Rule {
    add_rule(rows)
}
fn del(rows: &[(RowId, Fields)]) -> Rule {
    Rule {
        left: rows.iter().cloned().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }
}
/// The oracle's rows after applying `rule` to `rows` by its own DPO engine.
fn oracle_apply(
    rows: &brix_csets_oracle::dpo::GRows,
    rule: &Rule,
) -> brix_csets_oracle::dpo::GRows {
    let schema =
        brix_csets_oracle::dpo::OSchema::from_json(&serde_json::to_vec(&motif_schema()).unwrap())
            .unwrap();
    let conv = |rows: &Rows| {
        rows.iter()
            .map(|(k, f)| om::Row {
                relation: k.relation.clone(),
                key: k.key.clone(),
                fields: f.clone(),
            })
            .collect()
    };
    brix_csets_oracle::dpo::apply(
        &schema,
        rows,
        &om::Rule2 {
            left: conv(&rule.left),
            interface: conv(&rule.interface),
            right: conv(&rule.right),
        },
    )
    .unwrap()
}
fn symbolic(rows: &brix_csets_oracle::dpo::GRows) -> om_match::Inst {
    let constant = |sort: om::Sort, text: &str| {
        om::Value::Const(om::Const {
            sort,
            text: text.into(),
        })
    };
    om_match::Inst {
        rows: rows
            .iter()
            .map(|((r, k), f)| om::SymRow {
                id: om::RowKey {
                    relation: r.clone(),
                    key: constant(om::Sort::Key(r.clone()), k),
                },
                fields: f
                    .iter()
                    .map(|(n, v)| (n.clone(), constant(om::Sort::Attr(om::Attr::Str), v)))
                    .collect(),
            })
            .collect(),
    }
}

#[test]
fn direct_policy_denial_runs_with_no_gate_reports_with_oracle() {
    let denied = ro_pattern("r", "motif", ro_key("motif", "bad"));
    let fx = Fx::new();
    let root = fx.root();
    let genesis = v2::init(&root, "w", &permit(motif_schema(), vec![denied.clone()])).unwrap();
    let base = publish(&root, genesis, vec![add(&[motif("m1", "a")])], "seed");
    let pattern = om::dec_pattern(&oj(&denied), "$").unwrap();
    let query = om::Query {
        mode: om::Mode::Monic,
        require: om::Require::Absent,
        seed: BTreeMap::new(),
    };
    let start = oracle_apply(&Default::default(), &add(&[motif("m1", "a")]));
    let cases: [(&str, Vec<Rule>, bool); 3] = [
        ("add", vec![add(&[motif("bad", "x")])], true),
        (
            "transient",
            vec![
                add(&[motif("bad", "x")]),
                del(&[motif("bad", "x")]),
                add(&[motif("ok", "y")]),
            ],
            true,
        ),
        ("good", vec![add(&[motif("good", "z")])], false),
    ];
    for (name, steps, forbidden) in cases {
        // The oracle searches every intermediate result.
        let mut rows = start.clone();
        let mut hit = false;
        for rule in &steps {
            rows = oracle_apply(&rows, rule);
            let found = om_match::find(&symbolic(&rows), &pattern, &query).unwrap();
            hit |= found != om::Matches::NoMatch;
        }
        assert_eq!(hit, forbidden, "{name}");
        let got = v2::preview_unit(&root, base, steps, name, Purpose::Direct, budget());
        if forbidden {
            assert!(
                matches!(
                    got,
                    Err(PreviewError::PolicyDenied {
                        change: "denial",
                        ..
                    })
                ),
                "{name}: {got:?}"
            );
            assert_eq!(current_base(&root).unwrap(), base);
        } else {
            v2::apply_unit(&root, &got.unwrap(), budget()).unwrap();
        }
    }
    // An interrupted absence search passes on neither side.
    let head = current_base(&root).unwrap();
    assert!(om_match::find_work(
        &symbolic(&start),
        &pattern,
        &query,
        &mut om_match::Work::new(0)
    )
    .unwrap()
    .is_none());
    let tiny = v2::preview_unit(
        &root,
        head,
        vec![add(&[motif("ok", "y")])],
        "tiny",
        Purpose::Direct,
        Budget::new(40, 64),
    );
    assert!(
        matches!(tiny, Err(PreviewError::BudgetExceeded)),
        "{tiny:?}"
    );
    assert_eq!(current_base(&root).unwrap(), head);
}

#[test]
fn finish_record_requires_recomputed_finish_even_without_gates_with_oracle() {
    let row = |label: &str, relation: &str, key: &str, field: &str, value: &str| {
        let mut p = ro_pattern(label, relation, ro_key(relation, key));
        p.rows
            .get_mut(label)
            .unwrap()
            .fields
            .insert(field.into(), str_const(value));
        p
    };
    let rule = ReadOnlyTgd {
        body: row("m", "motif", "m1", "label", "a"),
        head: row("g", "grant", "g1", "for_motif", "m1"),
        exists: BTreeMap::new(),
    };
    let finish = || Purpose::Finish {
        spec: ReadOnlySpec {
            target: vec![rule.clone()],
            denials: vec![],
            equalities: vec![],
        },
        goal: Default::default(),
    };
    let orule = ochase::Rule::new(
        om::dec_pattern(&oj(&rule.body), "$").unwrap(),
        om::dec_pattern(&oj(&rule.head), "$").unwrap(),
        BTreeMap::new(),
    );
    let fx = Fx::new();
    let root = fx.root();
    let genesis = v2::init(&root, "w", &permit(motif_schema(), vec![])).unwrap();
    let base = publish(&root, genesis, vec![add(&[motif("m1", "a")])], "seed");
    let start = oracle_apply(&Default::default(), &add(&[motif("m1", "a")]));
    for (name, grant, met) in [("unmet", ("gx", "m9"), false), ("met", ("g1", "m1"), true)] {
        let step = add(&[(id("grant", grant.0), fields(&[("for_motif", grant.1)]))]);
        let rows = oracle_apply(&start, &step);
        assert_eq!(
            ochase::is_saturated(&symbolic(&rows), std::slice::from_ref(&orule)),
            met,
            "{name}"
        );
        let got = v2::preview_unit(&root, base, vec![step], name, finish(), budget());
        assert_eq!(got.is_ok(), met, "{name}: {got:?}");
        assert_eq!(current_base(&root).unwrap(), base);
        if met {
            v2::apply_unit(&root, &got.unwrap(), budget()).unwrap();
        }
    }
}
