//! Lane S: the Studio cutover on the real chase -> plot -> checked publication path.
use brix_canon::{CanonWriter, Digest, Domain};
use brix_kb::world::categorical::execute::D2;
use brix_kb::world::categorical::execute::{
    check_goal, drive, execute_next, plot, verify_completion, verify_plan, BoundIntent, Completion,
    DriveOutcome, Finish, Plan, Plot,
};
use brix_kb::world::categorical::plot::rows_digest;
use brix_kb::world::categorical::plot::{
    lower, successor_id, Blocker, Goal, MigrationSpec, Retirement, Rewire, Step,
};
use brix_kb::world::categorical::{Catalogue, PinnedStore};
use brix_kb::world::impact::classify::{
    ClaimEvaluator, ClaimKey, ClaimKind, Evaluated, Extractors, ReadView, ValueImpact,
};
use brix_kb::world::impact::delta::VerifiedEdge;
use brix_kb::world::impact::transport::{
    impact_edge, record_deps, ClaimRef, ClaimSource, Inventory, InventoryScope, Membership,
};
use brix_kb::world::transition_contract::{doc_ref, Limit, Meter, MeterLimits, Pin, Run};
use brix_kb::world::transition_contract::{Point, ReadMode, Ref, WorldIds};
use brix_kb::world::transition_preview::proof_gate::decision::{
    DecisionInput, DecisionRequirement,
};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::wire::{GateEvidence, GateReport2, Side, Site};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::RecordV2;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::proof_publication::ProofPublicationReceipt;
use brix_kb::world::transition_preview::{
    current_base, AttrType, GateSource, Relation, RowId, Rows, Rule, Schema,
};
use brix_kb::world::TupleRecord;
use brix_kernel::Budget;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const GATE: &str = "retire_only_unreferenced_drafts";
pub const OLD: &str = "draft-motif";
pub const NEW: &str = "canonical-motif";

struct Fx(PathBuf);
impl Fx {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "brix-studio-{}-{}",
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
fn rel(arrows: &[(&str, &str)], attrs: &[(&str, AttrType)]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, t)| ((*k).into(), *t)).collect(),
        arrows: arrows
            .iter()
            .map(|(a, b)| ((*a).into(), (*b).into()))
            .collect(),
    }
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[], &[("status", AttrType::Str)])),
            ("song".into(), rel(&[], &[])),
            (
                "use".into(),
                rel(&[("motif", "motif"), ("song", "song")], &[]),
            ),
            (
                "cons".into(),
                rel(&[("from", "motif"), ("into", "motif")], &[]),
            ),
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
fn lit(s: &str) -> PropTerm {
    PropTerm::Lit {
        value: PropScalar::Str { value: s.into() },
    }
}
fn bound(v: &str, arrows: &[&str], field: &str) -> PropTerm {
    PropTerm::Field {
        var: VarRef::Bound { name: v.into() },
        arrows: arrows.iter().map(|s| (*s).into()).collect(),
        field: field.into(),
    }
}
fn subject(arrows: &[&str], field: &str) -> PropTerm {
    PropTerm::Field {
        var: VarRef::Subject,
        arrows: arrows.iter().map(|s| (*s).into()).collect(),
        field: field.into(),
    }
}
fn cmp(op: PropOp, a: PropTerm, b: PropTerm) -> Formula {
    Formula::Cmp { op, lhs: a, rhs: b }
}
fn forall(var: &str, relation: &str, body: Formula) -> Formula {
    Formula::ForAll {
        var: var.into(),
        scope: Scope::All {
            relation: relation.into(),
        },
        body: Box::new(body),
    }
}
fn remove(relation: &str) -> GateOn {
    GateOn::Row {
        relation: relation.into(),
        change: Change::Remove,
    }
}

const RETIRE_POLICY: &str = "input status: Str\n\
input uses: Int\n\
propose allow() priority 1 when status == \"draft\" && uses == 0 = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

/// The Studio managed policy (@2): the parent-authorizing decision gate, the
/// equivalent kernel check, the directive-removal guard (Authorization at the
/// unit parent) and the independent successor guard (result Integrity).
fn studio_policy() -> ProofPolicyV2 {
    let a = |add, remove, update| RelationActions {
        add,
        remove,
        update,
    };
    let actions = BTreeMap::from([
        (
            "motif".to_owned(),
            a(Grant::Permit, Grant::RequireProof, Grant::Permit),
        ),
        (
            "song".to_owned(),
            a(Grant::Permit, Grant::Permit, Grant::Permit),
        ),
        (
            "use".to_owned(),
            a(Grant::Permit, Grant::Permit, Grant::Permit),
        ),
        (
            "cons".to_owned(),
            a(Grant::Permit, Grant::RequireProof, Grant::Permit),
        ),
    ]);
    let decision = DecisionRequirement {
        source: RETIRE_POLICY.into(),
        inputs: BTreeMap::from([
            (
                "status".to_owned(),
                DecisionInput {
                    read: GateSource::Subject {
                        field: "status".into(),
                    },
                    ty: AttrType::Str,
                },
            ),
            (
                "uses".to_owned(),
                DecisionInput {
                    read: GateSource::IncomingCount {
                        relation: "use".into(),
                        arrow: "motif".into(),
                    },
                    ty: AttrType::Int,
                },
            ),
        ]),
        profile: brix_kb::world::transition_preview::proof_gate::decision::profile_ref(),
    };
    // No use at the parent still points at the motif being retired.
    let empty_incoming = forall(
        "u",
        "use",
        cmp(PropOp::Ne, bound("u", &["motif"], "id"), subject(&[], "id")),
    );
    // The directive may be removed only when no use at the parent still reads
    // the directive's source motif.
    let directive_guard = forall(
        "u",
        "use",
        cmp(
            PropOp::Ne,
            bound("u", &["motif"], "id"),
            subject(&["from"], "id"),
        ),
    );
    // Result integrity: no use of the old motif survives a goal completion.
    let successor_guard = forall(
        "u",
        "use",
        cmp(PropOp::Ne, bound("u", &["motif"], "id"), lit(OLD)),
    );
    ProofPolicyV2::new(
        schema(),
        actions,
        BTreeMap::from([
            (
                GATE.to_owned(),
                GateV2::decision(remove("motif"), ProofGateRole::Authorization, decision),
            ),
            (
                "retire_motif_empty_incoming".to_owned(),
                GateV2::kernel(
                    remove("motif"),
                    ProofGateRole::Authorization,
                    empty_incoming,
                    limits(),
                ),
            ),
            (
                "directive_removal_guard".to_owned(),
                GateV2::kernel(
                    remove("cons"),
                    ProofGateRole::Authorization,
                    directive_guard,
                    limits(),
                ),
            ),
            (
                "successor_guard".to_owned(),
                GateV2::kernel(
                    GateOn::FinishIntegrity,
                    ProofGateRole::Integrity,
                    successor_guard,
                    limits(),
                ),
            ),
        ]),
        vec![],
    )
}

fn meter(work: u64) -> Meter {
    Meter::new(MeterLimits {
        work,
        bytes: 50_000_000,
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
    meter(50_000_000)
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
fn publish(root: &Path, base: Pin, rules: Vec<Rule>, key: &str) -> Pin {
    let req = v2::preview_unit(root, base, rules, key, Purpose::Direct, budget()).unwrap();
    v2::apply_unit(root, &req, budget()).unwrap().child
}
fn use_row(motif: &str, song: &str) -> BTreeMap<String, String> {
    fields(&[("motif", motif), ("song", song)])
}
fn seed_rows(uses: &[(&str, &str)]) -> Vec<(RowId, BTreeMap<String, String>)> {
    let mut v = vec![
        (id("motif", OLD), fields(&[("status", "draft")])),
        (id("motif", NEW), fields(&[("status", "canonical")])),
        (
            id("cons", "cons-1"),
            fields(&[("from", OLD), ("into", NEW)]),
        ),
    ];
    for (k, s) in uses {
        v.push((id("song", s), fields(&[])));
        v.push((id("use", k), use_row(OLD, s)));
    }
    v
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Studio {
    fx: Fx,
    goal: Goal,
}
impl Studio {
    fn root(&self) -> PathBuf {
        self.fx.root()
    }
}

fn goal_at(p: Pin) -> Goal {
    let spec = MigrationSpec {
        st: vec![],
        rewires: vec![Rewire {
            victim: id("motif", OLD),
            into: id("motif", NEW),
        }],
        retire: vec![Retirement {
            relation: "cons".into(),
            arrow: "from".into(),
            victim: id("motif", OLD),
        }],
        ..Default::default()
    };
    Goal {
        origin: p,
        dest_origin: p,
        enrolled: vec![],
        // The Studio goal names its spec by content address; every record
        // derived from it carries that digest.
        spec_ref: Some(spec.spec_ref().unwrap()),
        spec,
    }
}

/// Seed through the checked path in one unit.
fn studio(uses: &[(&str, &str)]) -> Studio {
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "studio", &studio_policy()).unwrap();
    let p = publish(&root, g, vec![add_rule(&seed_rows(uses))], "studio-seed");
    Studio {
        fx,
        goal: goal_at(p),
    }
}

/// Seed the same rows in separate units, in a caller-chosen order, to permute
/// the source and rule input order (the revision pins differ, the content not).
fn studio_permuted(uses: &[(&str, &str)], order: &[usize]) -> Studio {
    let fx = Fx::new();
    let root = fx.root();
    let mut head = v2::init(&root, "studio", &studio_policy()).unwrap();
    let rows = seed_rows(uses);
    // Referenced rows must exist before referrers: group by arrow height.
    let groups: Vec<Vec<(RowId, BTreeMap<String, String>)>> = vec![
        rows.iter()
            .filter(|(i, _)| i.relation == "motif" || i.relation == "song")
            .cloned()
            .collect(),
        rows.iter()
            .filter(|(i, _)| i.relation == "use")
            .cloned()
            .collect(),
        rows.iter()
            .filter(|(i, _)| i.relation == "cons")
            .cloned()
            .collect(),
    ];
    let mut have: Rows = Rows::new();
    for (n, k) in order.iter().enumerate() {
        let sch = schema();
        let mut context = Rows::new();
        for (rid, f) in &groups[*k] {
            for (arrow, target) in &sch.relations[&rid.relation].arrows {
                let t = id(target, &f[arrow]);
                if let Some(row) = have.get(&t) {
                    context.insert(t, row.clone());
                }
            }
        }
        let mut right = context.clone();
        right.extend(groups[*k].iter().cloned());
        head = publish(
            &root,
            head,
            vec![Rule {
                left: context.clone(),
                interface: context,
                right,
            }],
            &format!("seed-{n}"),
        );
        have.extend(groups[*k].iter().cloned());
    }
    Studio {
        fx,
        goal: goal_at(head),
    }
}

fn intent(goal: &Goal) -> BoundIntent {
    BoundIntent {
        goal: doc_ref(goal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    }
}

fn ready(root: &Path, goal: &Goal, now: Pin) -> Plan {
    match fin(plot(root, goal, now, &[], &mut big(), budget()).unwrap()) {
        Plot::Ready(p) => p,
        other => panic!("expected Ready, got {other:?}"),
    }
}

fn step_of<'a>(plan: &'a Plan, sid: &D2) -> &'a Step {
    plan.steps.iter().find(|s| s.id == sid.0).unwrap()
}

fn unit_rules(plan: &Plan, unit: usize) -> Vec<Rule> {
    plan.units[unit]
        .steps
        .iter()
        .flat_map(|sid| lower(step_of(plan, sid)))
        .collect()
}

fn successor_of(goal: &Goal, source: &RowId) -> RowId {
    successor_id(
        &goal.origin.manifest_digest,
        source,
        &[("motif".to_owned(), &goal.spec.rewires[0])],
    )
}

fn head_bytes(root: &Path) -> Vec<u8> {
    fs::read(root.join("HEAD")).unwrap()
}

// ---------------------------------------------------------------------------
// Independent oracle and digest helpers
// ---------------------------------------------------------------------------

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

/// Apply rules to `start` with the independent oracle DPO engine.
fn oracle_apply(schema: &Schema, start: &Rows, rules: &[Rule]) -> Rows {
    let osc =
        brix_csets_oracle::dpo::OSchema::from_json(&serde_json::to_vec(schema).unwrap()).unwrap();
    let mut rows: brix_csets_oracle::dpo::GRows = start
        .iter()
        .map(|(i, f)| ((i.relation.clone(), i.key.clone()), f.clone()))
        .collect();
    for rule in rules {
        rows = brix_csets_oracle::dpo::apply(&osc, &rows, &oracle_rule(rule)).unwrap();
    }
    rows.into_iter()
        .map(|((r, k), f)| (id(&r, &k), f))
        .collect()
}

/// Test-side recomputation of the managed writer's logical-result digest
/// (`brix.world.transition.logical-result@1`), so expected rows can be
/// compared with a receipt without trusting the production reader.
fn result_digest(rows: &Rows, schema: &Schema) -> Digest {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.transition.logical-result@1");
    w.write_uint(rows.len() as u64);
    for (rid, fields) in rows {
        let mut rec = TupleRecord::new();
        rec.set_str(&schema.relations[&rid.relation].key_field, &rid.key);
        for (k, v) in fields {
            rec.set_str(k, v);
        }
        w.write_str(&rid.relation);
        w.write_str(&rid.key);
        w.write_bytes(rec.to_tuple().as_bytes());
    }
    w.digest(Domain::Value)
}

fn seed_map(uses: &[(&str, &str)]) -> Rows {
    seed_rows(uses).into_iter().collect()
}

/// Locate a retained transition record for revision `seq`.
fn record_file(root: &Path, seq: u64) -> PathBuf {
    fn walk(dir: &Path, name: &str, out: &mut Option<PathBuf>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, name, out);
            } else if p.file_name().is_some_and(|n| n == name) {
                *out = Some(p);
            }
        }
    }
    let mut found = None;
    walk(root, &format!("{seq}.transition"), &mut found);
    found.expect("retained transition record")
}
fn record_of(root: &Path, seq: u64) -> RecordV2 {
    RecordV2::from_json(&fs::read(record_file(root, seq)).unwrap()).unwrap()
}
fn reports<'a>(rec: &'a RecordV2, gate: &str) -> Vec<(&'a Site, &'a GateReport2)> {
    rec.sites
        .iter()
        .flat_map(|s| s.reports.iter().map(move |r| (&s.site, r)))
        .filter(|(_, r)| r.target.gate == gate)
        .collect()
}

// ---------------------------------------------------------------------------
// Fresh-process replay: this test binary re-executes one test as a child that
// only receives the root path and a JSON packet of receipts.
// ---------------------------------------------------------------------------

const CHILD_ROOT: &str = "BRIX_STUDIO_CHILD_ROOT";
const CHILD_PACKET: &str = "BRIX_STUDIO_CHILD_PACKET";

#[derive(serde::Serialize, serde::Deserialize)]
struct Packet {
    receipts: Vec<ProofPublicationReceipt>,
    completion: Option<Completion>,
    final_target: Pin,
    /// Goal the completion is verified against.
    goal: Goal,
}

#[test]
fn child_replays_studio_receipts() {
    let (Ok(root), Ok(packet)) = (std::env::var(CHILD_ROOT), std::env::var(CHILD_PACKET)) else {
        return;
    };
    let root = Path::new(&root);
    let packet: Packet = serde_json::from_slice(&fs::read(packet).unwrap()).unwrap();
    for r in &packet.receipts {
        let edge = v2::ApplyReceipt::from(r).edge;
        v2::verify_edge(root, &edge, budget()).expect("edge replays in a fresh process");
        brix_kb::world::transition_preview::proof_publication::verify(root, r, budget())
            .expect("receipt replays in a fresh process");
    }
    assert_eq!(current_base(root).unwrap(), packet.final_target);
    if let Some(c) = &packet.completion {
        fin(verify_completion(
            root,
            &packet.goal,
            &intent(&packet.goal),
            packet.final_target,
            c,
            &mut big(),
        )
        .unwrap());
    }
    println!("STUDIO-CHILD-VERIFIED {}", packet.receipts.len());
}

fn replay_in_fresh_process(scratch: &Path, root: &Path, packet: &Packet) {
    static N: AtomicU64 = AtomicU64::new(0);
    let path = scratch.join(format!("packet-{}.json", N.fetch_add(1, Ordering::Relaxed)));
    fs::write(&path, serde_json::to_vec(packet).unwrap()).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_replays_studio_receipts", "--nocapture"])
        .env(CHILD_ROOT, root)
        .env(CHILD_PACKET, &path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("STUDIO-CHILD-VERIFIED"));
}

// ---------------------------------------------------------------------------
// Claims for impact: a song's membership value is the sorted motifs of its uses.
// ---------------------------------------------------------------------------

struct SongMotifs;
fn mkey(song: &str) -> ClaimKey {
    ClaimKey {
        kind: ClaimKind::Decision,
        name: "song_motifs".into(),
        entity: song.into(),
        params: Digest::from_bytes([0; 32]),
    }
}
impl ClaimEvaluator for SongMotifs {
    fn kind(&self) -> ClaimKind {
        ClaimKind::Decision
    }
    fn identity(&self) -> Digest {
        Digest::from_bytes([77; 32])
    }
    fn enumerate(&self, rows: &Rows) -> Option<Vec<ClaimKey>> {
        Some(
            rows.keys()
                .filter(|i| i.relation == "song")
                .map(|i| mkey(&i.key))
                .collect(),
        )
    }
    fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
        if view.get("song", &k.entity).is_none() {
            return Evaluated::Absent;
        }
        let mut motifs: Vec<String> = view
            .incoming("use", "song", &k.entity, ReadMode::Aggregate)
            .into_iter()
            .map(|(_, f)| f["motif"].clone())
            .collect();
        motifs.sort();
        let mut w = CanonWriter::new();
        w.write_tag("studio.song-motifs");
        for m in motifs {
            w.write_str(&m);
        }
        Evaluated::Value(w.digest(Domain::Value))
    }
}
fn extractors() -> Extractors {
    let mut e = Extractors::new();
    e.register(Box::new(SongMotifs));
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
        for k in SongMotifs.enumerate(rows).unwrap() {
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

fn memory_store(parent: (Pin, &Rows), child: (Pin, &Rows)) -> PinnedStore {
    let cat = Catalogue::new(schema()).unwrap();
    let d = |b: u8| Digest::from_bytes([b; 32]);
    let ids = WorldIds {
        schema: cat.digest(),
        policy: d(2),
        program: d(3),
        profile: d(4),
    };
    PinnedStore::trusted_memory(
        cat,
        vec![(parent.0, parent.1.clone()), (child.0, child.1.clone())],
        ids,
    )
    .unwrap()
}

// ---------------------------------------------------------------------------
// 1. studio_chase_plan_execute_verify
// ---------------------------------------------------------------------------

const USES2: [(&str, &str); 2] = [("use-a-old", "song-a"), ("use-b-old", "song-b")];

fn plan_content(plan: &Plan) -> Vec<u8> {
    serde_json::to_vec(&(&plan.steps, &plan.edges, &plan.units)).unwrap()
}

#[test]
fn studio_chase_plan_execute_verify() {
    let s = studio(&USES2);
    let root = s.root();
    let seed = s.goal.origin;
    let sch = schema();
    let start = seed_map(&USES2);

    // -- 1. Plot from the exact seed pin; two sufficient budgets: identical bytes/ID.
    let plan = ready(&root, &s.goal, seed);
    let other = match fin(plot(
        &root,
        &s.goal,
        seed,
        &[],
        &mut meter(5_000_000),
        Budget::new(900_000, 64),
    )
    .unwrap())
    {
        Plot::Ready(p) => p,
        o => panic!("{o:?}"),
    };
    assert_eq!(
        plan.canonical_bytes().unwrap(),
        other.canonical_bytes().unwrap()
    );
    assert_eq!(plan.id().unwrap(), other.id().unwrap());
    // Permuted seeding history (separate world, different pins): the same
    // steps, edges and units.
    let ordered = studio_permuted(&USES2, &[0, 1, 2]);
    let ordered_plan = ready(&ordered.root(), &ordered.goal, ordered.goal.origin);
    assert_ne!(
        ordered.goal.origin, seed,
        "different seeding history, different pin"
    );
    assert_eq!(plan_content(&ordered_plan), plan_content(&plan));

    // Two publication units: rewire both uses, then retire motif + directive
    // at a parent with zero old uses.
    assert_eq!(plan.units.len(), 2);
    let kinds = |u: usize| -> Vec<(String, String)> {
        plan.units[u]
            .steps
            .iter()
            .map(|sid| {
                let st = step_of(&plan, sid);
                let rels: Vec<String> = match st.body.kind {
                    brix_kb::world::categorical::plot::StepKind::Delete => st
                        .body
                        .rule
                        .left
                        .keys()
                        .filter(|k| !st.body.rule.interface.contains_key(*k))
                        .map(|k| format!("{}/{}", k.relation, k.key))
                        .collect(),
                    _ => st
                        .body
                        .rule
                        .right
                        .keys()
                        .filter(|k| !st.body.rule.interface.contains_key(*k))
                        .map(|k| k.relation.clone())
                        .collect(),
                };
                (format!("{:?}", st.body.kind), rels.join(","))
            })
            .collect()
    };
    let u0 = kinds(0);
    let u1 = kinds(1);
    assert_eq!(
        u0.iter().filter(|(k, r)| k == "Add" && r == "use").count(),
        2
    );
    for old in ["use/use-a-old", "use/use-b-old"] {
        assert!(u0.contains(&("Delete".into(), old.into())), "{u0:?}");
    }
    assert_eq!(
        u1.iter().map(|(_, r)| r.as_str()).collect::<BTreeSet<_>>(),
        BTreeSet::from(["cons/cons-1", "motif/draft-motif"]),
        "{u1:?}"
    );

    // Normalized target and plan against the independent oracle engine.
    let all_rules: Vec<Rule> = (0..2).flat_map(|u| unit_rules(&plan, u)).collect();
    let oracle_target = oracle_apply(&sch, &start, &all_rules);
    assert!(!oracle_target.contains_key(&id("motif", OLD)));
    assert!(!oracle_target.contains_key(&id("cons", "cons-1")));
    let succ_a = successor_of(&s.goal, &id("use", "use-a-old"));
    let succ_b = successor_of(&s.goal, &id("use", "use-b-old"));
    assert_eq!(oracle_target[&succ_a], use_row(NEW, "song-a"));
    assert_eq!(oracle_target[&succ_b], use_row(NEW, "song-b"));
    assert_eq!(rows_digest(&oracle_target), plan.units[1].after.0);
    let after_unit0 = oracle_apply(&sch, &start, &unit_rules(&plan, 0));
    assert_eq!(rows_digest(&after_unit0), plan.units[0].after.0);
    // Origin chase: one firing per source row referencing the victim (the two
    // uses; the retired directive is not a source).
    let fires = plan
        .chase
        .log
        .events
        .iter()
        .filter(|e| {
            matches!(
                e,
                brix_kb::world::categorical::chase::ReadOnlyEvent::Fire { .. }
            )
        })
        .count();
    assert_eq!(fires, 2);

    // -- 2. Execute unit 0 from its real pin.
    let verified = fin(verify_plan(
        &root,
        &s.goal,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert_eq!(verified.id(), plan.id().unwrap());
    let r0 = fin(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert!(!r0.is_idempotent_replay);
    assert_eq!(r0.parent, seed);
    assert_eq!(current_base(&root).unwrap(), r0.child);
    // Rows after unit 0, from the oracle, equal the stored logical result.
    assert_eq!(r0.result_digest, result_digest(&after_unit0, &sch));
    assert!(after_unit0.contains_key(&succ_a) && after_unit0.contains_key(&succ_b));
    assert!(!after_unit0.contains_key(&id("use", "use-a-old")));
    // The production finish check names every successor as satisfied directly.
    let Finish::Remaining(items) =
        fin(check_goal(&root, &s.goal, r0.child, &[], &mut big()).unwrap())
    else {
        panic!("unit 0 alone must not complete the goal")
    };
    for succ in [&succ_a, &succ_b] {
        assert!(items
            .iter()
            .any(|i| i.satisfied && i.item == format!("successor:{}/{}", succ.relation, succ.key)));
    }
    assert!(items
        .iter()
        .any(|i| !i.satisfied && i.item == format!("retired:motif/{OLD}")));
    // Record verified from a separately opened store and in a fresh process.
    brix_kb::world::transition_preview::proof_publication::verify(&root, &r0, budget()).unwrap();
    replay_in_fresh_process(
        &s.fx.0,
        &root,
        &Packet {
            receipts: vec![r0.clone()],
            completion: None,
            final_target: r0.child,
            goal: s.goal.clone(),
        },
    );
    let rec0 = record_of(&root, r0.child.revision_seq);
    assert!(reports(&rec0, GATE).is_empty());
    assert!(rec0.finish.is_none(), "unit 0 is not the finishing unit");

    // Per-step and net impacts (membership claims per song).
    let steps0 = unit_rules(&plan, 0);
    let st = memory_store((seed, &start), (r0.child, &after_unit0));
    let ex = extractors();
    let edge = match VerifiedEdge::replay(&st, seed, Some(r0.child), &steps0, &mut big()).unwrap() {
        Run::Finished(e) => e,
        _ => panic!("edge replay unfinished"),
    };
    let mut hints = Hints::default();
    for i in 0..=edge.steps() {
        hints.retain(&ex, edge.rows(i), edge.point(i));
    }
    let imp = match impact_edge(
        &st,
        &ex,
        &edge,
        &hints,
        &InventoryScope::RegisteredWorld,
        &mut big(),
    )
    .unwrap()
    {
        Run::Finished(i) => i,
        _ => panic!("impact unfinished"),
    };
    assert_eq!(imp.sites.len(), steps0.len() + 1);
    let net = imp.sites.last().unwrap();
    assert_eq!(net.site, Site::Net);
    for song in ["song-a", "song-b"] {
        let c = net
            .report
            .claims
            .iter()
            .find(|c| c.key.entity == song)
            .unwrap();
        assert_eq!(c.membership, Membership::PresentBoth);
        assert!(
            matches!(c.value_impact, ValueImpact::Changed { .. }),
            "{song}: {:?}",
            c.value_impact
        );
    }
    // Step level: exactly the two steps that touch song-a's uses (the
    // successor add and the old-use delete) may change its membership; the
    // other two steps (song-b's) are Stable for it.
    let a_impacts: Vec<bool> = imp.sites[..steps0.len()]
        .iter()
        .map(|site| {
            let a = site
                .report
                .claims
                .iter()
                .find(|c| c.key.entity == "song-a")
                .unwrap();
            match &a.value_impact {
                ValueImpact::Stable => false,
                ValueImpact::MayChange { .. } => true,
                other => panic!("step impact {other:?}"),
            }
        })
        .collect();
    assert_eq!(a_impacts.iter().filter(|c| **c).count(), 2, "{a_impacts:?}");
    assert_eq!(a_impacts.iter().filter(|c| !**c).count(), steps0.len() - 2);
    // G1 closed: the directive is retired by the spec, not rewired. The final
    // target has both canonical successors, no directive row at all and no
    // from == into row.
    assert!(oracle_target.keys().all(|k| k.relation != "cons"));
    assert!(oracle_target
        .values()
        .all(|f| f.get("from").is_none() || f.get("from") != f.get("into")));
    assert!(!after_unit0
        .keys()
        .any(|k| k.relation == "cons" && k.key.starts_with("rewire/")));
    assert!(
        after_unit0.contains_key(&id("cons", "cons-1")),
        "the directive survives unit 0 (the guard needs it)"
    );

    // Retry of the first intent/key: the old receipt, no second HEAD update.
    let head_before = head_bytes(&root);
    // G2 closed: HEAD has moved past the plan's pin, yet the historical plan
    // still verifies (the simulator rewinds an authenticated scratch copy, it
    // never copies the advanced live world) and the exact retry through
    // `execute_next` returns the old receipt without moving HEAD.
    let reverified = fin(verify_plan(
        &root,
        &s.goal,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert_eq!(reverified.id(), plan.id().unwrap());
    let retry = fin(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert!(retry.is_idempotent_replay);
    assert_eq!(retry.child, r0.child);
    assert_eq!(retry.record_digest, r0.record_digest);
    assert_eq!(head_bytes(&root), head_before);

    // -- Replot on the actual HEAD with the original goal.
    let plan1 = ready(&root, &s.goal, r0.child);
    assert_eq!(plan1.current, r0.child, "freshly bound parent");
    assert_eq!(plan1.units.len(), 1);
    assert_eq!(
        plan1.units[0].after, plan.units[1].after,
        "same required effect"
    );
    assert_ne!(plan1.id().unwrap(), plan.id().unwrap());
    let head_before = head_bytes(&root);
    assert!(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        r0.child,
        &plan,
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(head_bytes(&root), head_before);

    // -- Execute unit 1 with Finish.
    let r1 = fin(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        r0.child,
        &plan1,
        &mut big(),
        budget(),
    )
    .unwrap());
    assert_eq!(r1.parent, r0.child);
    // Both historical plans still retry to their own receipts (HEAD is at r1).
    let head_final = head_bytes(&root);
    for (pin, p, want) in [(seed, &plan, &r0), (r0.child, &plan1, &r1)] {
        let again = fin(execute_next(
            &root,
            &s.goal,
            &intent(&s.goal),
            pin,
            p,
            &mut big(),
            budget(),
        )
        .unwrap());
        assert!(again.is_idempotent_replay);
        assert_eq!(again.child, want.child);
    }
    assert_eq!(head_bytes(&root), head_final);
    assert_eq!(r1.result_digest, result_digest(&oracle_target, &sch));
    let rec1 = record_of(&root, r1.child.revision_seq);
    let fcheck = rec1.finish.as_ref().expect("finish check recorded");
    assert_eq!(fcheck.outcome, "satisfied");
    let dec = reports(&rec1, GATE);
    assert_eq!(dec.len(), 1);
    let (_, report) = dec[0];
    assert!(report.is_positive());
    assert_eq!(report.target.role, ProofGateRole::Authorization);
    assert_eq!(report.judged_at.side, Side::Parent);
    assert_eq!(
        report.judged_at.parent, r0.child,
        "judged at the unit parent"
    );
    assert_eq!(report.target.subject, Some(id("motif", OLD)));
    assert!(matches!(report.evidence, GateEvidence::Decision { .. }));
    assert!(
        report.blobs.is_some(),
        "decision input shard and bundle retained"
    );
    for (gate, subject) in [
        ("retire_motif_empty_incoming", id("motif", OLD)),
        ("directive_removal_guard", id("cons", "cons-1")),
    ] {
        let rs = reports(&rec1, gate);
        assert_eq!(rs.len(), 1, "{gate}");
        let (_, r) = rs[0];
        assert!(r.is_positive(), "{gate}");
        assert_eq!(r.target.role, ProofGateRole::Authorization);
        assert_eq!(
            r.judged_at.side,
            Side::Parent,
            "{gate} judged at the parent"
        );
        assert_eq!(r.judged_at.parent, r0.child);
        assert_eq!(r.target.subject, Some(subject));
        assert!(matches!(r.evidence, GateEvidence::Kernel { .. }));
    }
    let sg = reports(&rec1, "successor_guard");
    assert_eq!(sg.len(), 1);
    assert_eq!(sg[0].0, &Site::Finish);
    assert_eq!(sg[0].1.target.role, ProofGateRole::Integrity);
    assert_eq!(sg[0].1.judged_at.side, Side::Result);
    assert!(sg[0].1.is_positive());

    // Completion against the ORIGINAL goal; fresh-process replay of both receipts.
    let Plot::Satisfied(completion) =
        fin(plot(&root, &s.goal, r1.child, &[], &mut big(), budget()).unwrap())
    else {
        panic!("the goal must be complete at the final pin")
    };
    assert_eq!(completion.check.goal, doc_ref(&s.goal).unwrap());
    assert_eq!(completion.check.target_content, rows_digest(&oracle_target));
    fin(verify_completion(
        &root,
        &s.goal,
        &intent(&s.goal),
        r1.child,
        &completion,
        &mut big(),
    )
    .unwrap());
    let mut other_goal = s.goal.clone();
    other_goal.spec.rewires[0].into = id("motif", "elsewhere");
    assert!(verify_completion(
        &root,
        &other_goal,
        &intent(&other_goal),
        r1.child,
        &completion,
        &mut big()
    )
    .is_err());
    replay_in_fresh_process(
        &s.fx.0,
        &root,
        &Packet {
            receipts: vec![r0, r1.clone()],
            completion: Some(completion),
            final_target: r1.child,
            goal: s.goal.clone(),
        },
    );
}

// ---------------------------------------------------------------------------
// 2. The intervening foreign use (V-17, AR-4)
// ---------------------------------------------------------------------------

fn old_motif_ctx() -> Rows {
    Rows::from([(id("motif", OLD), fields(&[("status", "draft")]))])
}
fn add_foreign_use(key: &str, song: &str, create_song: bool) -> Rule {
    let mut ctx = old_motif_ctx();
    if !create_song {
        ctx.insert(id("song", song), fields(&[]));
    }
    let mut right = ctx.clone();
    if create_song {
        right.insert(id("song", song), fields(&[]));
    }
    right.insert(id("use", key), use_row(OLD, song));
    Rule {
        left: ctx.clone(),
        interface: ctx,
        right,
    }
}
fn del_foreign_use(key: &str, song: &str) -> Rule {
    let mut ctx = old_motif_ctx();
    ctx.insert(id("song", song), fields(&[]));
    let mut left = ctx.clone();
    left.insert(id("use", key), use_row(OLD, song));
    Rule {
        left,
        interface: ctx.clone(),
        right: ctx,
    }
}
fn publish_receipt(root: &Path, base: Pin, rules: Vec<Rule>, key: &str) -> ProofPublicationReceipt {
    let req = v2::preview_unit(root, base, rules, key, Purpose::Direct, budget()).unwrap();
    v2::apply_unit(root, &req, budget()).unwrap()
}

#[test]
fn intervening_foreign_use_needs_explicit_enrollment_and_replays() {
    let s = studio(&USES2);
    let root = s.root();
    let seed = s.goal.origin;
    let sch = schema();
    let plan = ready(&root, &s.goal, seed);
    let r0 = fin(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    // The retirement unit is planned and bound to r0.child ...
    let stale = ready(&root, &s.goal, r0.child);
    assert_eq!(stale.units.len(), 1);
    // ... then a foreign use of the old motif arrives, is removed again (the
    // content is restored) and arrives once more.
    let p1 = publish(
        &root,
        r0.child,
        vec![add_foreign_use("use-c-old", "song-c", true)],
        "foreign-1",
    );
    let restored = publish_receipt(
        &root,
        p1,
        vec![del_foreign_use("use-c-old", "song-c")],
        "foreign-restore",
    );
    let p2 = restored.child;
    // Content restored: unit-0 rows plus the song row the foreign edit left.
    let mut restored_rows = oracle_apply(&sch, &seed_map(&USES2), &unit_rules(&plan, 0));
    restored_rows.insert(id("song", "song-c"), fields(&[]));
    assert_eq!(restored.result_digest, result_digest(&restored_rows, &sch));
    let head = head_bytes(&root);
    // Stale even with the content restored: the parent pin differs.
    assert!(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        r0.child,
        &stale,
        &mut big(),
        budget()
    )
    .is_err());
    assert!(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        p2,
        &stale,
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(head_bytes(&root), head, "refusals leave HEAD unchanged");
    let p3 = publish(
        &root,
        p2,
        vec![add_foreign_use("use-c-old", "song-c", false)],
        "foreign-2",
    );

    // The original goal reports the use and its blocker; nothing is planned.
    let Plot::Blocked { residual } =
        fin(plot(&root, &s.goal, p3, &[], &mut big(), budget()).unwrap())
    else {
        panic!("the original goal cannot absorb a later source")
    };
    assert!(residual.iter().any(|b| matches!(b,
        Blocker::ForeignReference { source, arrow, target }
            if *source == id("use", "use-c-old") && arrow == "motif" && *target == id("motif", OLD))));
    let head = head_bytes(&root);
    assert!(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        p3,
        &stale,
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(head_bytes(&root), head);

    // Explicit enrollment of the new source pin: a new goal identity; the
    // retained directive (cons-1, still present) rewires the third use too.
    let g2 = Goal {
        enrolled: vec![p3],
        ..s.goal.clone()
    };
    assert_ne!(doc_ref(&g2).unwrap(), doc_ref(&s.goal).unwrap());
    let plan2 = ready(&root, &g2, p3);
    let succ_c = successor_of(&g2, &id("use", "use-c-old"));
    assert!(plan2
        .steps
        .iter()
        .any(|st| st.body.rule.right.get(&succ_c) == Some(&use_row(NEW, "song-c"))));
    // Retirement cannot qualify yet: the parent still has an old use.
    assert_eq!(plan2.units.len(), 2);
    let rep = drive(&root, &g2, &intent(&g2), &mut big(), budget(), 8).unwrap();
    assert_eq!(rep.committed.len(), 2, "third successor, then retirement");
    let DriveOutcome::Satisfied(completion) = rep.outcome else {
        panic!("{:?}", rep.outcome)
    };
    let last = rep.committed.last().unwrap().clone();
    let rec = record_of(&root, last.child.revision_seq);
    assert_eq!(rec.finish.as_ref().unwrap().outcome, "satisfied");
    let dec = reports(&rec, GATE);
    assert_eq!(dec.len(), 1);
    assert!(dec[0].1.is_positive());
    assert_eq!(
        dec[0].1.judged_at.parent, rep.committed[0].child,
        "judged at a parent with zero old uses"
    );
    // Replay both receipts and the final completion from a fresh process.
    let mut receipts = vec![r0];
    receipts.extend(rep.committed.iter().cloned());
    // The foreign publications are part of history: replay them as edges too.
    replay_in_fresh_process(
        &s.fx.0,
        &root,
        &Packet {
            receipts: receipts.clone(),
            completion: Some(completion),
            final_target: last.child,
            goal: g2.clone(),
        },
    );
    // The original goal never saw the third use; completing g2 does not hide it.
    assert_eq!(receipts.len(), 3);
}

// ---------------------------------------------------------------------------
// 3. Negative runs
// ---------------------------------------------------------------------------

use brix_kb::world::transition_preview::proof_publication::v2::{
    apply2, verify_violation, ApplyError, FailureKind,
};
use brix_kb::world::transition_preview::PreviewError;

/// Refuse through the full checked path and return the retained dual.
fn refused(root: &Path, base: Pin, rules: Vec<Rule>, key: &str) -> v2::Refusal {
    let head = head_bytes(root);
    let req = v2::unchecked_request(root, base, rules, key, Purpose::Direct).unwrap();
    let ApplyError::Refused(refusal) = apply2(root, &req, budget()).unwrap_err() else {
        panic!("refusal expected")
    };
    assert_eq!(head_bytes(root), head, "a refusal leaves HEAD unchanged");
    assert_eq!(current_base(root).unwrap(), base);
    if refusal.kind == FailureKind::ProofViolated {
        let evidence = refusal.evidence.clone().expect("retained dual");
        let site = refusal.site.clone().expect("site");
        let v = verify_violation(root, &req, &site, &evidence, budget()).unwrap();
        assert_eq!(Some(v.gate().to_owned()), refusal.gate);
    }
    refusal
}

fn retire_rule(delete_uses: &[(&str, &str)], directive: bool, motif: &str, status: &str) -> Rule {
    let mut left = Rows::from([(id("motif", motif), fields(&[("status", status)]))]);
    let mut interface = Rows::new();
    for (k, song) in delete_uses {
        left.insert(id("use", k), use_row(OLD, song));
        left.insert(id("song", song), fields(&[]));
        interface.insert(id("song", song), fields(&[]));
    }
    if directive {
        left.insert(
            id("cons", "cons-1"),
            fields(&[("from", OLD), ("into", NEW)]),
        );
        left.insert(id("motif", NEW), fields(&[("status", "canonical")]));
        interface.insert(id("motif", NEW), fields(&[("status", "canonical")]));
    }
    Rule {
        left,
        right: interface.clone(),
        interface,
    }
}

#[test]
fn omitted_use_b_old_has_a_dangling_witness() {
    let s = studio(&USES2);
    let root = s.root();
    let head = head_bytes(&root);
    // Retire the draft motif and its directive, dropping only use-a-old.
    let err = v2::unchecked_request(
        &root,
        s.goal.origin,
        vec![retire_rule(&[("use-a-old", "song-a")], true, OLD, "draft")],
        "omit-b",
        Purpose::Direct,
    )
    .unwrap_err();
    let PreviewError::Blocked(w) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(
        format!("{w:?}"),
        format!(
            "{:?}",
            brix_kb::world::transition_preview::Violation::Dangling {
                source: id("use", "use-b-old"),
                arrow: "motif".into(),
                target: id("motif", OLD),
            }
        )
    );
    assert_eq!(head_bytes(&root), head);
}

#[test]
fn canonical_retirement_and_joint_deletion_are_refused_with_head_unchanged() {
    let s = studio(&USES2);
    let root = s.root();
    let seed = s.goal.origin;
    // Retiring the canonical motif alone is structurally blocked (cons-1.into).
    let canonical = Rule {
        left: Rows::from([(id("motif", NEW), fields(&[("status", "canonical")]))]),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let head = head_bytes(&root);
    assert!(matches!(
        v2::unchecked_request(
            &root,
            seed,
            vec![canonical.clone()],
            "canon-1",
            Purpose::Direct
        ),
        Err(PreviewError::Blocked(_))
    ));
    assert_eq!(head_bytes(&root), head);
    // Together with its directive (and with uses present at the parent) it is
    // refused by the checked gates; HEAD unchanged, the dual replays.
    let canonical_and_directive = Rule {
        left: Rows::from([
            (id("motif", NEW), fields(&[("status", "canonical")])),
            (id("motif", OLD), fields(&[("status", "draft")])),
            (
                id("cons", "cons-1"),
                fields(&[("from", OLD), ("into", NEW)]),
            ),
        ]),
        interface: Rows::from([(id("motif", OLD), fields(&[("status", "draft")]))]),
        right: Rows::from([(id("motif", OLD), fields(&[("status", "draft")]))]),
    };
    let r = refused(
        &root,
        seed,
        vec![canonical_and_directive.clone()],
        "canon-2",
    );
    assert_eq!(r.kind, FailureKind::ProofViolated);
    // In a world with no uses at all only the finite decision can stop it.
    let bare = studio(&[]);
    let r = refused(
        &bare.root(),
        bare.goal.origin,
        vec![canonical_and_directive],
        "canon-3",
    );
    assert_eq!(r.kind, FailureKind::ProofViolated);
    assert_eq!(r.gate.as_deref(), Some(GATE));
    assert!(r.rows.contains(&id("motif", NEW)));
    // Deleting both uses together with the draft motif cannot authorize
    // itself: the gates read the uses at the unit PARENT.
    let sneaky = retire_rule(&USES2, true, OLD, "draft");
    let r = refused(&root, seed, vec![sneaky], "sneaky");
    assert_eq!(r.kind, FailureKind::ProofViolated);
    assert!(
        matches!(
            r.gate.as_deref(),
            Some(g) if g == GATE || g == "retire_motif_empty_incoming" || g == "directive_removal_guard"
        ),
        "{r:?}"
    );
    assert!(r.rows.contains(&id("motif", OLD)) || r.rows.contains(&id("cons", "cons-1")));
    // The directive alone cannot be removed while a use still reads its source.
    let only_directive = Rule {
        left: Rows::from([
            (
                id("cons", "cons-1"),
                fields(&[("from", OLD), ("into", NEW)]),
            ),
            (id("motif", OLD), fields(&[("status", "draft")])),
            (id("motif", NEW), fields(&[("status", "canonical")])),
        ]),
        interface: Rows::from([
            (id("motif", OLD), fields(&[("status", "draft")])),
            (id("motif", NEW), fields(&[("status", "canonical")])),
        ]),
        right: Rows::from([
            (id("motif", OLD), fields(&[("status", "draft")])),
            (id("motif", NEW), fields(&[("status", "canonical")])),
        ]),
    };
    let r = refused(&root, seed, vec![only_directive], "directive-only");
    assert_eq!(r.gate.as_deref(), Some("directive_removal_guard"));
    // After unit 0 the uses reference the canonical motif: retiring it is
    // refused by the same gates, and by the structural check as well.
    let plan = ready(&root, &s.goal, seed);
    let r0 = fin(execute_next(
        &root,
        &s.goal,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget(),
    )
    .unwrap());
    let head = head_bytes(&root);
    assert!(v2::preview_unit(
        &root,
        r0.child,
        vec![canonical],
        "after",
        Purpose::Direct,
        budget()
    )
    .is_err());
    assert_eq!(head_bytes(&root), head);
}

#[test]
fn two_surviving_uses_on_one_song_keep_per_use_successors() {
    let uses = [("use-a1-old", "song-a"), ("use-a2-old", "song-a")];
    let s = studio(&uses);
    let root = s.root();
    let plan = ready(&root, &s.goal, s.goal.origin);
    let a1 = successor_of(&s.goal, &id("use", "use-a1-old"));
    let a2 = successor_of(&s.goal, &id("use", "use-a2-old"));
    assert_ne!(a1, a2, "per-use successor keys");
    let target = oracle_apply(
        &schema(),
        &seed_map(&uses),
        &(0..plan.units.len())
            .flat_map(|u| unit_rules(&plan, u))
            .collect::<Vec<_>>(),
    );
    // Two distinct rows with identical (song, motif) content: a set-valued
    // reading would have kept one.
    assert_eq!(target[&a1], use_row(NEW, "song-a"));
    assert_eq!(target[&a2], use_row(NEW, "song-a"));
    assert_eq!(target.keys().filter(|k| k.relation == "use").count(), 2);
    let rep = drive(&root, &s.goal, &intent(&s.goal), &mut big(), budget(), 8).unwrap();
    assert_eq!(rep.committed.len(), 2);
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    assert_eq!(
        rep.committed.last().unwrap().result_digest,
        result_digest(&target, &schema())
    );
}

#[test]
fn meter_limited_before_extension_search_is_unfinished_with_unexamined_scope() {
    let s = studio(&USES2);
    let root = s.root();
    let seed = s.goal.origin;
    let mut probe = big();
    let _ = fin(plot(&root, &s.goal, seed, &[], &mut probe, budget()).unwrap());
    let cost = probe.used().work;
    assert!(cost > 4);
    let full = ready(&root, &s.goal, seed).canonical_bytes().unwrap();
    let mut unfinished = 0;
    // Sweep: every allowance below the cost stops with a named frontier; every
    // sufficient allowance gives byte-identical plans.
    for work in (0..cost).step_by(((cost / 10).max(1)) as usize) {
        match plot(&root, &s.goal, seed, &[], &mut meter(work), budget()).unwrap() {
            Run::Unfinished(stop) => {
                unfinished += 1;
                assert_eq!(stop.limit, Limit::Work);
                assert!(
                    !stop.unsearched.is_empty(),
                    "unexamined scope named at {work}"
                );
            }
            Run::Finished(_) => panic!("work {work} < cost {cost} must not finish"),
        }
    }
    assert!(unfinished >= 9);
    for work in [cost, cost + 1, cost * 3] {
        let Plot::Ready(p) =
            fin(plot(&root, &s.goal, seed, &[], &mut meter(work), budget()).unwrap())
        else {
            panic!()
        };
        assert_eq!(p.canonical_bytes().unwrap(), full);
    }
    // Interrupted drive: the committed prefix survives, HEAD is a real child.
    // Allowance = exactly what plotting and publishing unit 0 costs, plus one.
    let spent = {
        let w = studio(&USES2);
        let mut p = big();
        let Plot::Ready(plan) =
            fin(plot(&w.root(), &w.goal, w.goal.origin, &[], &mut p, budget()).unwrap())
        else {
            panic!()
        };
        let mut m = big();
        let _ = fin(execute_next(
            &w.root(),
            &w.goal,
            &intent(&w.goal),
            w.goal.origin,
            &plan,
            &mut m,
            budget(),
        )
        .unwrap());
        p.used().work + m.used().work
    };
    let w2 = studio(&USES2);
    let mut m = meter(spent + 1);
    let rep = drive(&w2.root(), &w2.goal, &intent(&w2.goal), &mut m, budget(), 8).unwrap();
    match rep.outcome {
        DriveOutcome::Unfinished(stop) => {
            assert!(!stop.unsearched.is_empty());
            assert_eq!(rep.committed.len(), 1, "unit 0 committed before the stop");
            assert_eq!(current_base(&w2.root()).unwrap(), rep.committed[0].child);
        }
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Genuine EGD contradiction through the migration chase (same successor key,
// two directives, two distinct rigid destination motifs).
// ---------------------------------------------------------------------------

use brix_kb::world::categorical::execute::{plot_with, rows_at, Bind};
use brix_kb::world::categorical::migrate_chase::{
    birth_of, verify_migrate_run, ChaseInput, ClashCause, HeadVal, KeyPolicy, MEvent, Origin, StTgd,
};
use brix_kb::world::transition_contract::{Const, Null, Sort};

/// Two directives (cons-1 -> canonical, cons-2 -> alt-motif) and one s-t rule
/// that demands a `use` row whose motif is read rigidly from each directive.
fn egd_world() -> (Fx, Pin, Rows) {
    let fx = Fx::new();
    let root = fx.root();
    let g = v2::init(&root, "studio-egd", &studio_policy()).unwrap();
    // No old use survives (the finish-integrity successor guard must hold).
    let mut rows = seed_rows(&[]);
    rows.push((id("song", "song-a"), fields(&[])));
    rows.push((id("motif", "alt-motif"), fields(&[("status", "canonical")])));
    rows.push((
        id("cons", "cons-2"),
        fields(&[("from", OLD), ("into", "alt-motif")]),
    ));
    let p = publish(&root, g, vec![add_rule(&rows)], "seed");
    let start: Rows = rows.into_iter().collect();
    (fx, p, start)
}

fn directive_successor(key: KeyPolicy) -> StTgd {
    StTgd {
        name: "directive-successor".into(),
        source_relation: "cons".into(),
        head_relation: "use".into(),
        slot: "k".into(),
        key,
        fields: BTreeMap::from([
            (
                "motif".into(),
                HeadVal::SourceField {
                    field: "into".into(),
                },
            ),
            (
                "song".into(),
                HeadVal::Const {
                    value: "song-a".into(),
                },
            ),
        ]),
    }
}

fn st_goal(p: Pin, tgd: &StTgd) -> Goal {
    Goal {
        origin: p,
        dest_origin: p,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            st: vec![tgd.clone()],
            ..Default::default()
        },
    }
}

/// The terminal clash of a `Plot::Contradicted`, checked against the
/// independent replay of its own log under the same inputs.
fn replayed_clash(
    root: &Path,
    goal: &Goal,
    p: Pin,
    bindings: &[Bind],
    log: &brix_kb::world::categorical::migrate_chase::MigrateLog,
) -> MEvent {
    let origin = fin(rows_at(root, p, &mut big()).unwrap());
    let input = ChaseInput {
        st: &goal.spec.st,
        origin: &origin,
        dest: &origin,
        bindings,
        adoptions: &[],
        goal: doc_ref(goal).unwrap(),
        current: p,
        adoption_refs: &[],
        constraints: goal.spec.constraints(),
    };
    let replay = verify_migrate_run(&input, log, &mut big()).expect("the log replays");
    replay.clash.expect("the replay ends at the same clash")
}

#[test]
fn same_successor_key_with_two_rigid_motifs_is_a_named_contradiction() {
    let (fx, p, _) = egd_world();
    let root = fx.root();
    let head = head_bytes(&root);
    let clash_cause = |key: &str| ClashCause::KeyFd {
        relation: "use".into(),
        key: key.into(),
        field: "motif".into(),
    };

    // (a) Operator keys: the operator binds both directives' classes to ONE
    // key. Through the slice-5a constraint path this is a Contradicted plot
    // (not merely Blocked) naming both directive origins and the input scope.
    let tgd = directive_successor(KeyPolicy::Operator);
    let goal = st_goal(p, &tgd);
    let rule = tgd.id().unwrap();
    let bind = |directive: &str, key: &str| Bind {
        null: Null {
            sort: Sort::Key {
                relation: "use".into(),
            },
            birth: birth_of(rule, "k", &id("cons", directive)).unwrap(),
        },
        value: Const::new(
            Sort::Key {
                relation: "use".into(),
            },
            key.to_owned(),
        )
        .unwrap(),
    };
    let both = BoundIntent {
        goal: doc_ref(&goal).unwrap(),
        bindings: vec![bind("cons-1", "use-shared"), bind("cons-2", "use-shared")],
        adoptions: vec![],
    };
    let out = fin(plot_with(&root, &goal, p, &both, &[], &mut big(), budget()).unwrap());
    let Plot::Contradicted { log, contradiction } = out else {
        panic!("incompatible rigid values under one key must be Contradicted, got {out:?}")
    };
    let MEvent::Clash {
        cause,
        a,
        b,
        origins,
        under_inputs,
    } = &contradiction.clash
    else {
        panic!("terminal event is a clash")
    };
    assert_eq!(*cause, clash_cause("use-shared"));
    assert_eq!(
        (a.as_str(), b.as_str()),
        ("alt-motif", NEW),
        "ordered values"
    );
    let src = |d: &str| Origin::Source {
        rule,
        source: id("cons", d),
    };
    let bnd = |d: &str| Origin::Binding {
        birth: birth_of(rule, "k", &id("cons", d)).unwrap(),
    };
    let mut want = vec![src("cons-1"), src("cons-2"), bnd("cons-1"), bnd("cons-2")];
    want.sort();
    assert_eq!(*origins, want, "both directive origins and both bindings");
    assert!(*under_inputs, "scoped to the operator bindings");
    assert_eq!(log.events.last(), Some(&contradiction.clash));
    assert_eq!(
        replayed_clash(&root, &goal, p, &both.bindings, &log),
        contradiction.clash
    );
    // Tampering: the verifier refuses a log whose clash lost an origin, was
    // downgraded to the old blocked-conflict event, or changed its scope flag.
    let origin_rows = fin(rows_at(&root, p, &mut big()).unwrap());
    let input = ChaseInput {
        st: &goal.spec.st,
        origin: &origin_rows,
        dest: &origin_rows,
        bindings: &both.bindings,
        adoptions: &[],
        goal: doc_ref(&goal).unwrap(),
        current: p,
        adoption_refs: &[],
        constraints: goal.spec.constraints(),
    };
    let last = log.events.len() - 1;
    let mut forged: Vec<MEvent> = Vec::new();
    if let MEvent::Clash {
        cause,
        a,
        b,
        origins,
        under_inputs,
    } = &log.events[last]
    {
        let mut fewer = origins.clone();
        fewer.retain(|o| *o != src("cons-1"));
        forged.push(MEvent::Clash {
            cause: cause.clone(),
            a: a.clone(),
            b: b.clone(),
            origins: fewer,
            under_inputs: *under_inputs,
        });
        forged.push(MEvent::Clash {
            cause: cause.clone(),
            a: a.clone(),
            b: b.clone(),
            origins: origins.clone(),
            under_inputs: !*under_inputs,
        });
    }
    for f in forged {
        let mut bad = log.clone();
        bad.events[last] = f;
        assert!(verify_migrate_run(&input, &bad, &mut big()).is_err());
    }
    let mut dropped = log.clone();
    dropped.events.truncate(last);
    assert!(
        verify_migrate_run(&input, &dropped, &mut big()).is_err(),
        "a log that omits the terminal clash is not saturated"
    );
    assert_eq!(head_bytes(&root), head, "a contradiction publishes nothing");
    let rep = drive(&root, &goal, &both, &mut big(), budget(), 4).unwrap();
    assert!(rep.committed.is_empty());
    assert!(matches!(rep.outcome, DriveOutcome::Contradicted { .. }));
    assert_eq!(head_bytes(&root), head);

    // (b) Ground keys: both directives name the same key through
    // `KeyPolicy::Source { from }` (both read `from = draft-motif`): the
    // contradiction needs no operator input, so it is NOT input-scoped.
    let ground = directive_successor(KeyPolicy::Source {
        field: Some("from".into()),
    });
    let ggoal = st_goal(p, &ground);
    let gi = BoundIntent {
        goal: doc_ref(&ggoal).unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };
    let out = fin(plot_with(&root, &ggoal, p, &gi, &[], &mut big(), budget()).unwrap());
    let Plot::Contradicted { log, contradiction } = out else {
        panic!("{out:?}")
    };
    let MEvent::Clash {
        cause,
        origins,
        under_inputs,
        ..
    } = &contradiction.clash
    else {
        panic!("terminal event is a clash")
    };
    assert_eq!(*cause, clash_cause(OLD));
    let grule = ground.id().unwrap();
    let mut want = vec![
        Origin::Source {
            rule: grule,
            source: id("cons", "cons-1"),
        },
        Origin::Source {
            rule: grule,
            source: id("cons", "cons-2"),
        },
    ];
    want.sort();
    assert_eq!(*origins, want);
    assert!(!under_inputs);
    assert_eq!(
        replayed_clash(&root, &ggoal, p, &[], &log),
        contradiction.clash
    );
    assert_eq!(head_bytes(&root), head);

    // Control: distinct operator keys are no contradiction.
    let apart = BoundIntent {
        goal: doc_ref(&goal).unwrap(),
        bindings: vec![bind("cons-1", "use-x"), bind("cons-2", "use-y")],
        adoptions: vec![],
    };
    let out = fin(plot_with(&root, &goal, p, &apart, &[], &mut big(), budget()).unwrap());
    assert!(matches!(out, Plot::Ready(_)), "{out:?}");
}

#[test]
fn bound_key_occupied_by_a_foreign_row_stays_blocked_not_contradicted() {
    // A retained destination row (not demanded by this run) under the bound key
    // is a frame conflict: the goal itself is not refuted, so it stays Blocked
    // with the named NullConflict.
    let (fx, p0, _) = egd_world();
    let root = fx.root();
    let foreign = publish(
        &root,
        p0,
        vec![{
            let ctx: Rows = Rows::from([
                (id("motif", "alt-motif"), fields(&[("status", "canonical")])),
                (id("song", "song-a"), fields(&[])),
            ]);
            let mut right = ctx.clone();
            right.insert(id("use", "use-foreign"), use_row("alt-motif", "song-a"));
            Rule {
                left: ctx.clone(),
                interface: ctx,
                right,
            }
        }],
        "foreign",
    );
    // Reuse the same directives but demand `canonical-motif` under the foreign key.
    let tgd = directive_successor(KeyPolicy::Operator);
    let goal = st_goal(foreign, &tgd);
    let rule = tgd.id().unwrap();
    let key = || {
        Const::new(
            Sort::Key {
                relation: "use".into(),
            },
            "use-foreign".to_owned(),
        )
        .unwrap()
    };
    let bound = |d: &str| Bind {
        null: Null {
            sort: Sort::Key {
                relation: "use".into(),
            },
            birth: birth_of(rule, "k", &id("cons", d)).unwrap(),
        },
        value: key(),
    };
    let intent = BoundIntent {
        goal: doc_ref(&goal).unwrap(),
        bindings: vec![bound("cons-1"), bound("cons-2")],
        adoptions: vec![],
    };
    let head = head_bytes(&root);
    let out = fin(plot_with(&root, &goal, foreign, &intent, &[], &mut big(), budget()).unwrap());
    match out {
        Plot::Blocked { residual } => assert!(residual.iter().any(|b| matches!(b,
            Blocker::NullConflict { row, .. } if *row == id("use", "use-foreign")))),
        other => panic!("a foreign occupant blocks, it does not refute: {other:?}"),
    }
    assert_eq!(head_bytes(&root), head);
}

// ---------------------------------------------------------------------------
// The goal's spec is a content-addressed document named by every record
// ---------------------------------------------------------------------------

#[test]
fn records_name_the_spec_by_digest_and_a_substituted_spec_is_refused() {
    let s = studio(&USES2);
    let root = s.root();
    let seed = s.goal.origin;
    let spec_ref = s.goal.spec.spec_ref().unwrap();
    assert_eq!(s.goal.spec_ref, Some(spec_ref.clone()));
    assert_eq!(spec_ref.format, "brix.world.migration-spec@1");

    // The plan names the spec.
    let plan = ready(&root, &s.goal, seed);
    assert_eq!(plan.spec, Some(spec_ref.clone()));
    let head = head_bytes(&root);

    // A plan carrying another spec digest, or none, is refused by verification
    // and by execution; HEAD does not move.
    let other_spec = {
        let mut sp = s.goal.spec.clone();
        sp.rewires[0].into = id("motif", "elsewhere");
        sp.spec_ref().unwrap()
    };
    for forged in [Some(other_spec.clone()), None] {
        let mut bad = plan.clone();
        bad.spec = forged;
        for run in [
            verify_plan(
                &root,
                &s.goal,
                &intent(&s.goal),
                seed,
                &bad,
                &mut big(),
                budget(),
            )
            .map(|_| ()),
            execute_next(
                &root,
                &s.goal,
                &intent(&s.goal),
                seed,
                &bad,
                &mut big(),
                budget(),
            )
            .map(|_| ()),
        ] {
            let e = run.unwrap_err().to_string();
            assert!(e.contains("different spec"), "{e}");
        }
    }
    assert_eq!(head_bytes(&root), head);

    // A goal whose spec was swapped under the same digest fails validation at
    // every entry point (plot, verify, check).
    let mut swapped = s.goal.clone();
    swapped.spec.rewires[0].into = id("motif", "elsewhere");
    assert!(plot(&root, &swapped, seed, &[], &mut big(), budget()).is_err());
    assert!(check_goal(&root, &swapped, seed, &[], &mut big()).is_err());
    // A goal consistently re-addressed to another spec is another goal: the
    // expected intent (the operator's goal Ref) refuses it.
    let mut readdressed = swapped.clone();
    readdressed.spec_ref = Some(other_spec);
    assert!(readdressed.validate().is_ok());
    assert!(verify_plan(
        &root,
        &readdressed,
        &intent(&s.goal),
        seed,
        &plan,
        &mut big(),
        budget()
    )
    .is_err());
    assert_eq!(head_bytes(&root), head);

    // The completion names the spec too and a stripped or substituted digest
    // is refused.
    let rep = drive(&root, &s.goal, &intent(&s.goal), &mut big(), budget(), 4).unwrap();
    let DriveOutcome::Satisfied(completion) = rep.outcome else {
        panic!("{:?}", rep.outcome)
    };
    assert_eq!(completion.check.spec, Some(spec_ref));
    let end = current_base(&root).unwrap();
    fin(verify_completion(
        &root,
        &s.goal,
        &intent(&s.goal),
        end,
        &completion,
        &mut big(),
    )
    .unwrap());
    for forged in [None, Some(plan.deps[0].clone())] {
        let mut bad = completion.clone();
        bad.check.spec = forged;
        assert!(
            verify_completion(&root, &s.goal, &intent(&s.goal), end, &bad, &mut big()).is_err()
        );
    }
}

#[test]
fn retire_spec_is_validated_and_absent_from_older_goal_bytes() {
    let s = studio(&USES2);
    let root = s.root();
    // Older goals keep their bytes: an empty `retire` and an absent spec_ref
    // serialize to nothing.
    let mut older = s.goal.clone();
    older.spec.retire.clear();
    older.spec_ref = None;
    let json =
        String::from_utf8(brix_kb::world::transition_contract::canonical_json(&older).unwrap())
            .unwrap();
    assert!(
        !json.contains("retire") && !json.contains("spec_ref"),
        "{json}"
    );
    assert!(json.contains("rewires"));
    // A retirement must name a rewired victim from another relation, once.
    let mut bad = s.goal.clone();
    bad.spec.retire[0].victim = id("motif", "not-a-victim");
    bad.spec_ref = Some(bad.spec.spec_ref().unwrap());
    assert!(plot(&root, &bad, s.goal.origin, &[], &mut big(), budget()).is_err());
    let mut twice = s.goal.clone();
    twice.spec.retire.push(twice.spec.retire[0].clone());
    twice.spec_ref = Some(twice.spec.spec_ref().unwrap());
    assert!(twice.validate().is_err());
    // An undeclared arrow is refused when the schema is known.
    let mut arrow = s.goal.clone();
    arrow.spec.retire[0].arrow = "nowhere".into();
    arrow.spec_ref = Some(arrow.spec.spec_ref().unwrap());
    assert!(plot(&root, &arrow, s.goal.origin, &[], &mut big(), budget()).is_err());
    // Without the retirement the directive is the old spurious source again
    // (the characterization the retirement closes): three firings, a self-directive.
    let mut plain = s.goal.clone();
    plain.spec.retire.clear();
    plain.spec_ref = Some(plain.spec.spec_ref().unwrap());
    let plan = ready(&root, &plain, s.goal.origin);
    assert!(plan
        .units
        .iter()
        .flat_map(|u| &u.steps)
        .any(|sid| step_of(&plan, sid)
            .body
            .rule
            .right
            .iter()
            .any(|(k, f)| k.relation == "cons" && f["from"] == f["into"])));
}

// ---------------------------------------------------------------------------
// G6: the oracle chase over the arrow-bearing Studio schema
// ---------------------------------------------------------------------------

fn oracle_sort(schema: &Schema, relation: &str, field: &str) -> brix_csets_oracle::model::Sort {
    use brix_csets_oracle::model::{Attr, Sort as OSort};
    match schema.relations[relation].arrows.get(field) {
        Some(target) => OSort::Key(target.clone()),
        None => OSort::Attr(Attr::Str),
    }
}

/// The ground rows as an oracle instance. Arrow fields are `Key` constants of
/// their target relation, exactly as the production catalogue sorts them.
fn oracle_instance(schema: &Schema, rows: &Rows) -> brix_csets_oracle::matcher::Inst {
    use brix_csets_oracle::model::{
        Const as OConst, RowKey, Sort as OSort, SymRow, Value as OValue,
    };
    brix_csets_oracle::matcher::Inst {
        rows: rows
            .iter()
            .map(|(rid, f)| SymRow {
                id: RowKey {
                    relation: rid.relation.clone(),
                    key: OValue::Const(OConst {
                        sort: OSort::Key(rid.relation.clone()),
                        text: rid.key.clone(),
                    }),
                },
                fields: f
                    .iter()
                    .map(|(name, text)| {
                        (
                            name.clone(),
                            OValue::Const(OConst {
                                sort: oracle_sort(schema, &rid.relation, name),
                                text: text.clone(),
                            }),
                        )
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn from_production<T: serde::Serialize, U>(
    value: &T,
    decode: fn(&brix_csets_oracle::json::J, &str) -> Result<U, brix_csets_oracle::json::OErr>,
) -> U {
    use brix_csets_oracle::json::{parse, Limits};
    let bytes = brix_kb::world::transition_contract::canonical_json(value).unwrap();
    decode(&parse(&bytes, &Limits::BETA1).unwrap(), "$").unwrap()
}

#[test]
fn studio_chase_log_and_target_match_the_oracle_on_the_arrow_bearing_schema() {
    use brix_csets_oracle::chase as oc;
    use brix_csets_oracle::model as om;
    use brix_kb::world::categorical::chase::ReadOnlyEvent;

    let s = studio(&USES2);
    let sch = schema();
    let start = seed_map(&USES2);
    let plan = ready(&s.root(), &s.goal, s.goal.origin);

    // The oracle's rules are the production chase spec's TGDs, decoded by the
    // oracle's own decoder (no shared matching or firing code).
    let rules: Vec<oc::Rule> = plan
        .chase
        .spec
        .target
        .iter()
        .map(|tgd| {
            oc::Rule::new(
                from_production(&tgd.body, om::dec_pattern),
                from_production(&tgd.head, om::dec_pattern),
                Default::default(),
            )
        })
        .collect();
    assert_eq!(
        rules.len(),
        2,
        "one source obligation per old use; the retired directive is not one"
    );
    let initial = oracle_instance(&sch, &start);
    let oc::Run::Saturated(trace) = oc::chase(&initial, &rules, 16) else {
        panic!("oracle chase exhausted")
    };

    // The full chase LOG: event for event (order, rule, trigger, produced rows).
    let prod: Vec<(om::Match, Vec<om::SymRow>, [u8; 32])> = plan
        .chase
        .log
        .events
        .iter()
        .filter_map(|e| match e {
            ReadOnlyEvent::Fire {
                rule,
                witness,
                produced,
                births,
            } => {
                assert!(births.is_empty());
                Some((
                    from_production(witness, om::dec_match),
                    produced
                        .iter()
                        .map(|r| from_production(r, om::dec_symrow))
                        .collect(),
                    *rule.as_bytes(),
                ))
            }
            _ => None,
        })
        .collect();
    assert_eq!(prod.len(), trace.events.len());
    for ((trigger, rows, rule), want) in prod.iter().zip(&trace.events) {
        assert_eq!(*rule, want.rule);
        assert_eq!(trigger, &want.trigger);
        assert_eq!(rows, &want.rows);
        assert!(want.births.is_empty());
    }
    // The oracle replays the production log (and so verifies its order).
    let claimed: Vec<oc::Fire> = trace.events.clone();
    oc::verify_log(&initial, &rules, &claimed).unwrap();

    // The chase TARGET, then the migration target derived from it independently
    // of the planner: the chase target (a superset of the origin), minus the
    // victim, the released sources (every row with an arrow to the victim,
    // retired directives included) equals the DPO target of the plan's units.
    let text = |v: &om::Value| match v {
        om::Value::Const(c) => c.text.clone(),
        _ => panic!("ground"),
    };
    let chased: Rows = trace
        .target
        .rows
        .iter()
        .map(|r| {
            (
                id(&r.id.relation, &text(&r.id.key)),
                r.fields.iter().map(|(k, v)| (k.clone(), text(v))).collect(),
            )
        })
        .collect();
    let mut migrated = chased.clone();
    migrated.retain(|rid, f| {
        let refers_to_victim = sch.relations[&rid.relation]
            .arrows
            .iter()
            .any(|(arrow, target)| {
                target == "motif" && f.get(arrow).map(String::as_str) == Some(OLD)
            });
        !(refers_to_victim || *rid == id("motif", OLD))
    });
    let all_rules: Vec<Rule> = (0..plan.units.len())
        .flat_map(|u| unit_rules(&plan, u))
        .collect();
    let dpo_target = oracle_apply(&sch, &start, &all_rules);
    assert_eq!(migrated, dpo_target);
    assert_eq!(rows_digest(&migrated), plan.units.last().unwrap().after.0);
    assert!(migrated.keys().all(|k| k.relation != "cons"));
}

// ---------------------------------------------------------------------------
// Stripped scan / proof / site report
// ---------------------------------------------------------------------------

use brix_kb::world::impact::classify::Deps;
use brix_kb::world::impact::delta::verify_delta;
use brix_kb::world::impact::transport::impact;
use brix_kb::world::transition_contract::encode_doc;

#[test]
fn stripped_scan_is_unknown_and_stripped_report_or_proof_invalidates_the_record() {
    // (a) Impact: a retained dependency record with its negative (empty
    // extent) scan removed, re-hashed so the ref still matches, is Unknown.
    let start = seed_map(&USES2);
    let plan = {
        let s = studio(&USES2);
        ready(&s.root(), &s.goal, s.goal.origin)
    };
    let after0 = oracle_apply(&schema(), &start, &unit_rules(&plan, 0));
    let (p0, p1) = {
        let d = |b: u8| Digest::from_bytes([b; 32]);
        let mk = |seq: u64| Pin {
            manifest_digest: d(1),
            revision_seq: seq,
            revision_digest: d(10 + seq as u8),
        };
        (mk(1), mk(2))
    };
    let st = memory_store((p0, &start), (p1, &after0));
    let ex = extractors();
    let mut hints = Hints::default();
    hints.retain(&ex, &start, &Point::Published(p0));
    let delta = match verify_delta(&st, p0, p1, &mut big()).unwrap() {
        Run::Finished(d) => d,
        _ => panic!(),
    };
    let genuine = match impact(
        &st,
        &ex,
        &delta,
        &hints,
        &InventoryScope::RegisteredWorld,
        &mut big(),
    )
    .unwrap()
    {
        Run::Finished(r) => r,
        _ => panic!(),
    };
    let a = genuine
        .claims
        .iter()
        .find(|c| c.key.entity == "song-a")
        .unwrap();
    assert!(matches!(a.value_impact, ValueImpact::Changed { .. }));
    // Strip every scan from song-a's retained record and re-hash it.
    let key = serde_json::to_string(&Point::Published(p0)).unwrap();
    let inv = hints.inv.get_mut(&key).unwrap();
    let claim = inv
        .claims
        .iter_mut()
        .find(|c| c.key.entity == "song-a")
        .unwrap();
    let old_ref = claim.evidence.clone().unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&hints.blobs[&old_ref]).unwrap();
    let mut deps: Deps = serde_json::from_value(envelope["body"].clone()).unwrap();
    assert!(!deps.scans.is_empty());
    deps.scans.clear();
    let new_ref = doc_ref(&deps).unwrap();
    hints
        .blobs
        .insert(new_ref.clone(), encode_doc(&deps).unwrap());
    let inv = hints.inv.get_mut(&key).unwrap();
    inv.claims
        .iter_mut()
        .find(|c| c.key.entity == "song-a")
        .unwrap()
        .evidence = Some(new_ref);
    let stripped = match impact(
        &st,
        &ex,
        &delta,
        &hints,
        &InventoryScope::RegisteredWorld,
        &mut big(),
    )
    .unwrap()
    {
        Run::Finished(r) => r,
        _ => panic!(),
    };
    let a = stripped
        .claims
        .iter()
        .find(|c| c.key.entity == "song-a")
        .unwrap();
    assert!(
        matches!(a.value_impact, ValueImpact::Unknown { .. }),
        "stripped scan must not certify: {:?}",
        a.value_impact
    );
    // The untouched song keeps its verdict.
    let b = stripped
        .claims
        .iter()
        .find(|c| c.key.entity == "song-b")
        .unwrap();
    assert!(matches!(b.value_impact, ValueImpact::Changed { .. }));

    // (b) Retained transition record: strip a site report, a kernel proof or
    // the finish check (byte-level edits of the retained document, so the
    // record digest no longer matches; a rehashed variant needs crate-private
    // writer access and is P's `rewrite` harness).
    let s = studio(&USES2);
    let root = s.root();
    let rep = drive(&root, &s.goal, &intent(&s.goal), &mut big(), budget(), 8).unwrap();
    let last = rep.committed.last().unwrap().clone();
    let file = record_file(&root, last.child.revision_seq);
    let pristine = fs::read(&file).unwrap();
    v2::verify_edge(&root, &v2::ApplyReceipt::from(&last).edge, budget()).unwrap();
    type Edit = Box<dyn Fn(&mut serde_json::Value)>;
    let variants: Vec<(&str, Edit)> = vec![
        (
            "drop a site report",
            Box::new(|v| {
                for site in v["sites"].as_array_mut().unwrap() {
                    if let Some(r) = site["reports"].as_array_mut() {
                        if !r.is_empty() {
                            r.remove(0);
                            return;
                        }
                    }
                }
            }),
        ),
        (
            "drop the kernel proof",
            Box::new(|v| {
                for site in v["sites"].as_array_mut().unwrap() {
                    for r in site["reports"].as_array_mut().unwrap() {
                        if r["evidence"]["kind"] == "kernel" {
                            r.as_object_mut().unwrap().remove("evidence");
                            return;
                        }
                    }
                }
            }),
        ),
        (
            "drop the finish check",
            Box::new(|v| {
                v["finish"] = serde_json::Value::Null;
            }),
        ),
    ];
    for (what, edit) in variants {
        let mut v: serde_json::Value = serde_json::from_slice(&pristine).unwrap();
        edit(&mut v);
        let bytes = serde_json::to_vec(&v).unwrap();
        assert_ne!(bytes, pristine, "{what}: the edit must change the record");
        fs::write(&file, &bytes).unwrap();
        assert!(
            v2::verify_edge(&root, &v2::ApplyReceipt::from(&last).edge, budget()).is_err(),
            "{what}: edge replay must refuse"
        );
        assert!(
            brix_kb::world::transition_preview::proof_publication::verify(&root, &last, budget())
                .is_err(),
            "{what}: receipt replay must refuse"
        );
    }
    fs::write(&file, &pristine).unwrap();
    v2::verify_edge(&root, &v2::ApplyReceipt::from(&last).edge, budget()).unwrap();
}

// ---------------------------------------------------------------------------
// 4. Replay through the full Studio program (as far as production supports)
// ---------------------------------------------------------------------------

use brix_kb::world::{WorldBatch, WorldBatchOp, WorldKey};
use serde_json::{json, Value};

fn studio_root() -> Option<PathBuf> {
    let root = PathBuf::from(
        std::env::var("BRIX_STUDIO_ROOT")
            .unwrap_or_else(|_| "/Users/tonyreijm/Projects/sweet-tea-studio".into()),
    );
    root.join("crates/model/brix").is_dir().then_some(root)
}

fn studio_sources(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for e in fs::read_dir(root.join("crates/model/brix"))
        .unwrap()
        .flatten()
    {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "brix") {
            out.insert(
                p.file_stem().unwrap().to_str().unwrap().to_owned(),
                fs::read_to_string(&p).unwrap(),
            );
        }
    }
    out
}

fn studio_relation(managed: &str) -> Option<&'static str> {
    match managed {
        "motif" => Some("catalogue::motifs"),
        "use" => Some("catalogue::motif_uses"),
        "song" => Some("identity::songs"),
        _ => None, // the directive and managed-only attributes have no Studio form
    }
}

fn studio_op(relation: &str, key: &str, tuple: Value) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: relation.into(),
        key: WorldKey::from_str(key),
        tuple: TupleRecord::from_batch_fields(tuple.as_object().unwrap()).to_tuple(),
    }
}

/// Test-local row projection (NOT F8): mapped upserts/removals between two
/// managed row maps. `status` has no Studio field.
fn project(before: &Rows, after: &Rows) -> Vec<WorldBatchOp> {
    let mut ops = Vec::new();
    for (rid, f) in after {
        if before.get(rid) == Some(f) {
            continue;
        }
        let Some(rel) = studio_relation(&rid.relation) else {
            continue;
        };
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), Value::String(rid.key.clone()));
        for (k, v) in f {
            if k != "status" {
                obj.insert(k.clone(), Value::String(v.clone()));
            }
        }
        ops.push(studio_op(rel, &rid.key, Value::Object(obj)));
    }
    for rid in before.keys() {
        if let (false, Some(rel)) = (after.contains_key(rid), studio_relation(&rid.relation)) {
            ops.push(WorldBatchOp::Remove {
                relation: rel.into(),
                key: WorldKey::from_str(&rid.key),
            });
        }
    }
    ops
}

fn variant(nominal: &str, name: &str) -> Value {
    json!({"type":"sum", "nominal":nominal, "variant":name, "args":[]})
}
fn occurrence_inputs() -> Vec<WorldBatchOp> {
    vec![
        studio_op(
            "identity::recordings",
            "take-evidence",
            json!({"id":"take-evidence", "song":"song-evidence", "pcm":"synthetic-pcm", "ms":200_000}),
        ),
        studio_op(
            "identity::selected",
            "song-evidence",
            json!({"song":"song-evidence", "recording":"take-evidence"}),
        ),
        studio_op(
            "claims::subjects",
            "occurrence_of@take-evidence",
            json!({"id":"occurrence_of@take-evidence", "recording":"take-evidence", "concept":"occurrence_of"}),
        ),
        studio_op(
            "claims::runs",
            "occurrence-run",
            json!({"id":"occurrence-run", "subject":"occurrence_of@take-evidence", "pcm":"synthetic-pcm",
                   "tool":"motif_finder", "source":variant("claims::Source", "Measured"),
                   "output":"synthetic-run", "current":true}),
        ),
        studio_op(
            "claims::claims",
            "occurrence-review",
            json!({"id":"occurrence-review", "run":"occurrence-run", "about":"take-evidence", "concept":"occurrence_of",
                   "value":OLD, "status":variant("claims::Status", "Proven"), "checker":"occurrence_checker",
                   "basis":"synthetic checked occurrence"}),
        ),
    ]
}
fn dkey(song: &str, motif: &str) -> String {
    json!([song, motif]).to_string()
}
fn winner(w: &brix_kb::world::WorldSession, decision: &str, entity: &str) -> Option<String> {
    w.explain_decision_for(decision, entity)
        .unwrap()
        .and_then(|e| e.winning_candidate)
}

#[test]
fn studio_full_program_replay_member_on_canonical_and_pin_bound_evidence() {
    let Some(studio_dir) = studio_root() else {
        eprintln!("SKIPPED: the Studio checkout is not present (set BRIX_STUDIO_ROOT)");
        return;
    };
    let sources = studio_sources(&studio_dir);
    assert!(sources.len() >= 20, "the real Studio model, not a stub");
    // Managed world driven to completion by the real chase/plot/execute path.
    let s = studio(&USES2);
    let root = s.root();
    let rep = drive(&root, &s.goal, &intent(&s.goal), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let start = seed_map(&USES2);
    let target = {
        let probe = studio(&USES2);
        let p = ready(&probe.root(), &probe.goal, probe.goal.origin);
        let rules: Vec<Rule> = (0..p.units.len()).flat_map(|u| unit_rules(&p, u)).collect();
        oracle_apply(&schema(), &start, &rules)
    };
    // Independent check: the driven world's final result equals the oracle rows.
    assert_eq!(
        rep.committed.last().unwrap().result_digest,
        result_digest(&target, &schema())
    );

    let scratch = Fx::new();
    let decision_root = scratch.0.join("studio-model");
    let mut world =
        brix_kb::world::WorldSession::from_program_with_sources(&decision_root, "main", &sources)
            .expect("the full executable Studio program opens");
    let program = world.manifest().program_digest;
    let before = world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            project(&Rows::new(), &start)
                .into_iter()
                .chain(occurrence_inputs())
                .collect(),
        ))
        .unwrap();
    assert_eq!(
        winner(
            &world,
            "catalogue::motif_membership",
            &dkey("song-evidence", OLD)
        )
        .as_deref(),
        Some("suggested")
    );
    assert_eq!(
        winner(&world, "catalogue::motif_membership", &dkey("song-b", OLD)).as_deref(),
        Some("member")
    );
    let old_key = dkey("song-evidence", OLD);
    let old_evidence = world
        .request_decision_evidence(
            before.revision_seq,
            "catalogue::motif_membership",
            &old_key,
            Vec::new(),
            true,
        )
        .unwrap();
    // Wrong before-pin at the world layer: refused, nothing applied.
    let ops = project(&start, &target);
    assert!(!ops.is_empty());
    assert!(world
        .apply_batch(WorldBatch::new(
            before.revision_seq + 7,
            "wrong-pin",
            ops.clone()
        ))
        .is_err());
    // An empty map substitutes nothing: the old membership stays.
    assert_eq!(
        winner(&world, "catalogue::motif_membership", &dkey("song-b", NEW)),
        None
    );
    // The mapped replay.
    let after = world
        .apply_batch(WorldBatch::new(before.revision_seq, "cutover", ops))
        .unwrap();
    for song in ["song-a", "song-b"] {
        assert_eq!(
            winner(&world, "catalogue::motif_membership", &dkey(song, NEW)).as_deref(),
            Some("member")
        );
        assert_eq!(
            winner(&world, "catalogue::motif_membership", &dkey(song, OLD)),
            None
        );
    }
    assert_eq!(
        winner(&world, "claims::standing", "occurrence-review").as_deref(),
        Some("established")
    );
    let fresh = world
        .request_decision_evidence(
            after.revision_seq,
            "catalogue::motif_membership",
            &dkey("song-a", NEW),
            Vec::new(),
            true,
        )
        .unwrap();
    let reopened = brix_kb::world::WorldSession::open(&decision_root).unwrap();
    assert_eq!(
        reopened.manifest().program_digest,
        program,
        "separate program pin"
    );
    reopened
        .use_decision_evidence(
            &old_evidence,
            before.revision_seq,
            "catalogue::motif_membership",
            &old_key,
            Vec::new(),
        )
        .expect("historical Suggested evidence at its old pin");
    assert!(reopened
        .use_decision_evidence(
            &old_evidence,
            after.revision_seq,
            "catalogue::motif_membership",
            &old_key,
            Vec::new()
        )
        .is_err());
    reopened
        .use_decision_evidence(
            &fresh,
            after.revision_seq,
            "catalogue::motif_membership",
            &dkey("song-a", NEW),
            Vec::new(),
        )
        .expect("fresh evidence at the destination");
    // Equal sequence numbers, different meanings: the managed and the Studio
    // worlds are distinct manifests.
    assert_ne!(
        rep.committed.last().unwrap().child.manifest_digest,
        before_manifest(&reopened)
    );
}

fn before_manifest(w: &brix_kb::world::WorldSession) -> Digest {
    w.manifest().digest()
}
/// F8 is not in this tree (no `ProjectionReceipt`, no `verify_projection`): the
/// named projection and membership acceptance tests are registered but cannot be
/// written without faking the verifier. See LANE-REPORT gap G5.
#[test]
#[ignore = "F8 ProjectionReceipt/verify_projection absent from brix-kb"]
fn studio_projection_cannot_substitute_empty_map_or_wrong_before_pin() {
    unimplemented!("needs F8 ProjectionReceipt");
}

#[test]
#[ignore = "F8 ProjectionReceipt and wire-level membership for Studio decision claims absent"]
fn deleted_claim_and_unrechecked_survivor_have_distinct_wire_membership() {
    unimplemented!("needs F8 ProjectionReceipt and Studio claim inventories");
}

// ---------------------------------------------------------------------------
// Checked fixtures
// ---------------------------------------------------------------------------

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/beta1/studio")
}

#[test]
fn checked_policy_and_seed_fixtures_match_the_code() {
    let policy_json = serde_json::to_vec_pretty(&studio_policy()).unwrap();
    let seed_json = serde_json::to_vec_pretty(
        &seed_rows(&USES2)
            .into_iter()
            .map(|(i, f)| json!({"relation": i.relation, "key": i.key, "fields": f}))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    if std::env::var("BRIX_UPDATE_FIXTURES").is_ok() {
        fs::create_dir_all(fixture_dir()).unwrap();
        fs::write(fixture_dir().join("studio_policy_v2.json"), &policy_json).unwrap();
        fs::write(fixture_dir().join("studio_seed_rows.json"), &seed_json).unwrap();
    }
    let on_disk_policy = fs::read(fixture_dir().join("studio_policy_v2.json")).unwrap();
    let decoded: ProofPolicyV2 = serde_json::from_slice(&on_disk_policy).unwrap();
    assert_eq!(decoded.digest().unwrap(), studio_policy().digest().unwrap());
    assert_eq!(
        fs::read(fixture_dir().join("studio_seed_rows.json")).unwrap(),
        seed_json
    );
}
