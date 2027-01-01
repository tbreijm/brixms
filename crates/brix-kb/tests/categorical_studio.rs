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
use brix_kb::world::impact::decision::{decision_changes, decision_impact, DecisionSubject};
use brix_kb::world::impact::delta::{diff_edits, Edge, Edit, VerifiedEdge};
use brix_kb::world::impact::transport::{
    impact_edge, record_deps, ClaimRef, ClaimSource, Destination, Inventory, InventoryScope,
    Membership,
};
use brix_kb::world::projection::{
    build_projection_receipt, projected_impact, verify_projection, FootprintImpact, MemoryProgram,
    ProjectionMap, ProjectionReceipt, ProjectionTarget, RelationMap, VerifiedProjection,
    WorldProgram,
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
mod oracle_ops_support;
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
        refutation_profile: Default::default(),
        target_births: Default::default(),
        egd_order: Default::default(),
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
    // The authorization report is at the step; the net site now also owes the
    // same row trigger from the full net diff (F2 l.372, B01).
    let dec: Vec<_> = reports(&rec1, GATE)
        .into_iter()
        .filter(|(site, _)| matches!(site, Site::Step { .. }))
        .collect();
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
        // Step-site judgment; the net site owes the same trigger (F2 l.372).
        let rs: Vec<_> = reports(&rec1, gate)
            .into_iter()
            .filter(|(site, _)| matches!(site, Site::Step { .. }))
            .collect();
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
    let dec: Vec<_> = reports(&rec, GATE)
        .into_iter()
        .filter(|(site, _)| matches!(site, Site::Step { .. }))
        .collect();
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
    *refusal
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
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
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
    let (store, _) =
        brix_kb::world::categorical::match_search::PinnedStore::open_proof_world(root).unwrap();
    let input = ChaseInput {
        refutation_profile: goal.spec.refutation_profile,
        target_births: goal.spec.target_births,
        egd_order: goal.spec.egd_order,
        schema: store.catalogue().schema(),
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
    let (store, _) =
        brix_kb::world::categorical::match_search::PinnedStore::open_proof_world(&root).unwrap();
    let input = ChaseInput {
        refutation_profile: goal.spec.refutation_profile,
        target_births: goal.spec.target_births,
        egd_order: goal.spec.egd_order,
        schema: store.catalogue().schema(),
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
    let named = std::env::var_os("BRIX_STUDIO_ROOT").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let root = named.or_else(|| Some(home?.join("Projects/sweet-tea-studio")))?;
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

fn studio_op(relation: &str, key: &str, tuple: Value) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: relation.into(),
        key: WorldKey::from_str(key),
        tuple: TupleRecord::from_batch_fields(tuple.as_object().unwrap()).to_tuple(),
    }
}

/// CQ-S1, decided: the managed `status` attribute and the `cons` directive
/// relation have no Studio form, and the map SAYS so (a declared drop and a
/// declared exclusion), instead of a test helper silently skipping them.
fn studio_map() -> ProjectionMap {
    let rm = |source: &str, dest: &str, fields: &[&str], dropped: &[&str]| RelationMap {
        source: source.into(),
        dest: dest.into(),
        key_field: "id".into(),
        fields: fields.iter().map(|f| ((*f).into(), (*f).into())).collect(),
        dropped_fields: dropped.iter().map(|f| (*f).into()).collect(),
    };
    ProjectionMap {
        relations: vec![
            rm("motif", "catalogue::motifs", &[], &["status"]),
            rm("use", "catalogue::motif_uses", &["motif", "song"], &[]),
            rm("song", "identity::songs", &[], &[]),
        ],
        excluded_relations: BTreeSet::from(["cons".to_string()]),
    }
}

fn ops_of_edits(edits: &[Edit]) -> Vec<WorldBatchOp> {
    edits
        .iter()
        .map(|e| match &e.new {
            Some(fields) => {
                let obj: serde_json::Map<String, Value> = fields
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                studio_op(&e.id.relation, &e.id.key, Value::Object(obj))
            }
            None => WorldBatchOp::Remove {
                relation: e.id.relation.clone(),
                key: WorldKey::from_str(&e.id.key),
            },
        })
        .collect()
}

/// The mapped upserts/removals between two managed row maps, driven by the
/// declared map (not by a test-local filter).
fn project(map: &ProjectionMap, before: &Rows, after: &Rows) -> Vec<WorldBatchOp> {
    ops_of_edits(&map.mapped_edits(before, after))
}

fn studio_pin(w: &brix_kb::world::WorldSession) -> Pin {
    Pin {
        manifest_digest: w.manifest().digest(),
        revision_seq: w.current_revision(),
        revision_digest: w.current_revision_digest().unwrap(),
    }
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
            project(&studio_map(), &Rows::new(), &start)
                .into_iter()
                .chain(occurrence_inputs())
                .collect(),
        ))
        .unwrap();
    let q_before = studio_pin(&world);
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
    let ops = project(&studio_map(), &start, &target);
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
    let q_after = studio_pin(&world);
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

    // ---- G5: the typed F8 projection, recomputed from both worlds' rows at
    // the exact pins (managed HEAD is revision 3, the Studio pins are 1 and 2:
    // equal sequence numbers would mean nothing across worlds).
    let m = studio_map();
    let edge = Edge {
        parent: s.goal.origin,
        child: rep.committed.last().unwrap().child,
    };
    let (store, _) = PinnedStore::open_proof_world(&root).unwrap();
    let programs = WorldProgram {
        root: decision_root.clone(),
    };
    let receipt =
        fin(
            build_projection_receipt(&store, &programs, &m, edge, q_before, q_after, &mut big())
                .unwrap(),
        );
    let expected = ProjectionTarget {
        source: edge,
        program_before: q_before,
        program_after: q_after,
        mapping: doc_ref(&m).unwrap(),
        required_scope: InventoryScope::RegisteredWorld,
    };
    let vp =
        fin(verify_projection(&store, &programs, &expected, &receipt, &m, &mut big()).unwrap());
    assert!(
        vp.excluded_relations().contains("cons"),
        "declared, not silent"
    );
    assert!(vp.source_gaps().is_empty() && vp.destination_gaps().is_empty());
    let removed: Vec<_> = vp
        .mapped_delta()
        .iter()
        .filter(|e| e.new.is_none())
        .map(|e| e.id.key.as_str())
        .collect();
    assert!(removed.contains(&"use-a-old") && removed.contains(&"use-b-old"));
    // A wrong before-pin is refused by the projection too.
    let mut wrong = expected.clone();
    wrong.program_before = q_after;
    assert!(verify_projection(&store, &programs, &wrong, &receipt, &m, &mut big()).is_err());

    // ---- Step 3: decision and data claims, graded only at the Studio pins.
    let subjects: Vec<DecisionSubject> = ["song-a", "song-b"]
        .iter()
        .flat_map(|song| {
            [OLD, NEW].map(|motif| DecisionSubject {
                decide: "catalogue::motif_membership".into(),
                entity: dkey(song, motif),
            })
        })
        .chain([DecisionSubject {
            decide: "claims::standing".into(),
            entity: "occurrence-review".into(),
        }])
        .collect();
    let changes =
        fin(decision_changes(&decision_root, q_before, q_after, &subjects, &mut big()).unwrap());
    for song in ["song-a", "song-b"] {
        let of = |motif: &str| {
            changes
                .iter()
                .find(|c| c.subject.entity == dkey(song, motif))
                .unwrap()
        };
        // The old membership target DISAPPEARED, the new one APPEARED.
        assert_eq!(of(OLD).membership, Membership::Disappeared, "{song}");
        assert_eq!(of(NEW).membership, Membership::Appeared, "{song}");
        assert_eq!(of(OLD).before.as_ref().unwrap().candidate, "member");
        assert_eq!(of(NEW).after.as_ref().unwrap().candidate, "member");
        // Evidence for each side names its own pin only.
        assert_eq!(of(OLD).before.as_ref().unwrap().evidence_pin, q_before);
        assert_eq!(of(NEW).after.as_ref().unwrap().evidence_pin, q_after);
    }
    let review = changes
        .iter()
        .find(|c| c.subject.entity == "occurrence-review")
        .unwrap();
    assert_eq!(review.membership, Membership::PresentBoth);
    assert_eq!(review.after.as_ref().unwrap().candidate, "established");
    assert!(review.evidence_pin_changed, "evidence never transfers");
    assert!(
        review.after.as_ref().unwrap().evidence_pin != review.before.as_ref().unwrap().evidence_pin
    );
    // occurrence-review is a data claim: with no complete verified record its
    // impact is Unknown (never Stable); the destination judgment is separate.
    let req_at = |pin: Pin| {
        let snap = reopened.pin_revision(pin.revision_seq).unwrap();
        brix_kb::world::decision_deps::DecisionDepRequest {
            pin,
            program,
            exec_profile: snap.revision.exec_profile_digest.unwrap().to_hex(),
            decide: "claims::standing".into(),
            entity: "occurrence-review".into(),
        }
    };
    let (rq_before, rq_after) = (req_at(q_before), req_at(q_after));
    let none =
        fin(decision_impact(&decision_root, &rq_before, q_after, None, None, &mut big()).unwrap());
    assert!(
        matches!(none.value_impact, ValueImpact::Unknown { .. }),
        "no verified record -> Unknown, got {:?}",
        none.value_impact
    );
    assert!(matches!(none.destination, Destination::Pending { .. }));
    // An actual fresh settlement at the destination is reported SEPARATELY and
    // does not upgrade the source-side Unknown.
    let fresh_rec = match brix_kb::world::decision_deps::record_decision_deps(
        &decision_root,
        &rq_after,
        &mut big(),
    )
    .unwrap()
    {
        Run::Finished(r) => r,
        _ => panic!("unfinished"),
    };
    let fresh = fin(decision_impact(
        &decision_root,
        &rq_before,
        q_after,
        None,
        Some(&fresh_rec),
        &mut big(),
    )
    .unwrap());
    assert!(matches!(fresh.value_impact, ValueImpact::Unknown { .. }));
    assert!(
        matches!(fresh.destination, Destination::Established { ref grade } if grade.at == q_after),
        "{:?}",
        fresh.destination
    );
}

fn before_manifest(w: &brix_kb::world::WorldSession) -> Digest {
    w.manifest().digest()
}
// ---------------------------------------------------------------------------
// F8 on the Studio fixture, with claims evaluated in the PROGRAM world
// ---------------------------------------------------------------------------

fn dpin(n: u64) -> Pin {
    Pin {
        manifest_digest: Digest::from_bytes([50; 32]),
        revision_seq: n,
        revision_digest: Digest::from_bytes([60 + n as u8; 32]),
    }
}
fn dkind(kind: ClaimKind, name: &str, entity: &str) -> ClaimKey {
    ClaimKey {
        kind,
        name: name.into(),
        entity: entity.into(),
        params: Digest::from_bytes([0; 32]),
    }
}
fn count_digest(n: usize) -> Digest {
    let mut w = CanonWriter::new();
    w.write_tag("studio.count");
    w.write_uint(n as u64);
    w.digest(Domain::Value)
}

/// Studio `motif_membership(song, motif)`: exists while the song has a use of
/// the motif; its value is the number of such uses.
struct StudioMembership;
impl ClaimEvaluator for StudioMembership {
    fn kind(&self) -> ClaimKind {
        ClaimKind::Decision
    }
    fn identity(&self) -> Digest {
        Digest::from_bytes([88; 32])
    }
    fn enumerate(&self, rows: &Rows) -> Option<Vec<ClaimKey>> {
        let keys: BTreeSet<String> = rows
            .iter()
            .filter(|(i, _)| i.relation == "catalogue::motif_uses")
            .map(|(_, f)| dkey(&f["song"], &f["motif"]))
            .collect();
        Some(
            keys.into_iter()
                .map(|k| dkind(ClaimKind::Decision, "motif_membership", &k))
                .collect(),
        )
    }
    fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
        let pair: Vec<String> = serde_json::from_str(&k.entity).unwrap();
        let n = view
            .incoming(
                "catalogue::motif_uses",
                "song",
                &pair[0],
                ReadMode::Aggregate,
            )
            .into_iter()
            .filter(|(_, f)| f["motif"] == pair[1])
            .count();
        if n == 0 {
            Evaluated::Absent
        } else {
            Evaluated::Value(count_digest(n))
        }
    }
}

/// Studio `uses_of(motif)`: an AGGREGATE that exists for every motif and is
/// empty (count 0) until a use arrives. Its claim registry is a Studio row
/// (`claims::registry/uses_of`); without it the claim space cannot be listed.
struct UsesOf;
impl ClaimEvaluator for UsesOf {
    fn kind(&self) -> ClaimKind {
        ClaimKind::DataClaim
    }
    fn identity(&self) -> Digest {
        Digest::from_bytes([89; 32])
    }
    fn enumerate(&self, rows: &Rows) -> Option<Vec<ClaimKey>> {
        if !rows.contains_key(&id("claims::registry", "uses_of")) {
            return None;
        }
        Some(
            rows.keys()
                .filter(|i| i.relation == "catalogue::motifs")
                .map(|i| dkind(ClaimKind::DataClaim, "uses_of", &i.key))
                .collect(),
        )
    }
    fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
        if view.get("catalogue::motifs", &k.entity).is_none() {
            return Evaluated::Absent;
        }
        let n = view
            .incoming(
                "catalogue::motif_uses",
                "motif",
                &k.entity,
                ReadMode::Aggregate,
            )
            .len();
        Evaluated::Value(count_digest(n))
    }
}
fn studio_extractors() -> Extractors {
    let mut e = Extractors::new();
    e.register(Box::new(StudioMembership));
    e.register(Box::new(UsesOf));
    e
}

/// Retained dependency records for the program world's claims, per point.
#[derive(Default)]
struct ProgramHints {
    blobs: BTreeMap<Ref, Vec<u8>>,
    inv: BTreeMap<String, Inventory>,
}
impl ProgramHints {
    fn retain(&mut self, ex: &Extractors, rows: &Rows, at: &Point) {
        let mut claims = Vec::new();
        for e in ex.all() {
            for k in e.enumerate(rows).unwrap_or_default() {
                if let Some(r) = record_deps(ex, &k, rows, at).unwrap() {
                    self.blobs.insert(r.reference.clone(), r.bytes);
                    claims.push(r.claim);
                }
            }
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
impl ClaimSource for ProgramHints {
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

fn mrow(motif: &str, status: &str) -> (RowId, BTreeMap<String, String>) {
    (id("motif", motif), fields(&[("status", status)]))
}
fn sref(song: &str) -> (RowId, BTreeMap<String, String>) {
    (id("song", song), fields(&[]))
}

/// Managed before/after rows: song-a moves off the draft motif, song-keep is
/// untouched, the draft motif stays (so its aggregate empties).
fn managed_pair() -> (Rows, Rows) {
    let common = [
        mrow(OLD, "draft"),
        mrow(NEW, "canonical"),
        mrow("alt-motif", "canonical"),
        (
            id("cons", "cons-1"),
            fields(&[("from", OLD), ("into", NEW)]),
        ),
        sref("song-a"),
        sref("song-keep"),
        (id("use", "use-keep"), use_row("alt-motif", "song-keep")),
    ];
    let mut before: Rows = common.iter().cloned().collect();
    before.insert(id("use", "use-a-old"), use_row(OLD, "song-a"));
    let mut after: Rows = common.iter().cloned().collect();
    after.insert(id("use", "use-a-new"), use_row(NEW, "song-a"));
    (before, after)
}

/// The same program rows as a REAL journaled program world: authenticated
/// pin evidence, unlike the caller-attested `MemoryProgram`.
struct RealProgram {
    _dir: Fx,
    program: WorldProgram,
    q0: Pin,
    q1: Pin,
}

fn real_program(p0: &Rows, p1: &Rows) -> RealProgram {
    let dir = Fx::new();
    let root = dir.0.join("program");
    let sources = BTreeMap::from([
        (
            "catalogue".to_string(),
            "export rel input motifs: { id: Str } key id\nexport rel input motif_uses: { id: Str, motif: Str, song: Str } key id\n".to_string(),
        ),
        (
            "identity".to_string(),
            "export rel input songs: { id: Str } key id\n".to_string(),
        ),
        (
            "claims".to_string(),
            "export rel input claims: { id: Str, value: Str } key id\nexport rel input registry: { id: Str } key id\n".to_string(),
        ),
        (
            "root".to_string(),
            concat!(
                "use catalogue\nuse identity\nuse claims\n",
                "rel derived a = select { id: x.id } from x in catalogue::motifs\n",
                "rel derived b = select { id: x.id } from x in catalogue::motif_uses\n",
                "rel derived c = select { id: x.id } from x in identity::songs\n",
                "rel derived d = select { id: x.id } from x in claims::claims\n",
                "rel derived e = select { id: x.id } from x in claims::registry\n"
            )
            .to_string(),
        ),
    ]);
    let mut world =
        brix_kb::world::WorldSession::from_program_with_sources(&root, "root", &sources)
            .expect("the minimal program opens");
    world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            ops_of_edits(&diff_edits(&Rows::new(), p0)),
        ))
        .unwrap();
    let q0 = studio_pin(&world);
    world
        .apply_batch(WorldBatch::new(
            1,
            "next",
            ops_of_edits(&diff_edits(p0, p1)),
        ))
        .unwrap();
    let q1 = studio_pin(&world);
    drop(world);
    RealProgram {
        _dir: dir,
        program: WorldProgram { root },
        q0,
        q1,
    }
}

struct F8Fixture {
    real: RealProgram,
    store: PinnedStore,
    program: MemoryProgram,
    edge: Edge,
    q0: Pin,
    q1: Pin,
    p0_rows: Rows,
    managed_before: Rows,
    managed_after: Rows,
}

/// `registry_before`: whether the program's claim registry row exists at the
/// before endpoint (it always exists at the after endpoint).
fn f8_fixture(_verified_with: &ProjectionMap, registry_before: bool) -> F8Fixture {
    // The program world holds what it holds; the map used to VERIFY may be
    // narrower than the world's real correspondence.
    let m = &studio_map();
    let (mb, ma) = managed_pair();
    let (s0, s1) = (dpin(10), dpin(11));
    let store = memory_store((s0, &mb), (s1, &ma));
    let extra = |registry: bool| -> Rows {
        let mut x = Rows::from([(
            id("claims::claims", "occurrence-review"),
            fields(&[("id", "occurrence-review"), ("value", OLD)]),
        )]);
        if registry {
            x.insert(
                id("claims::registry", "uses_of"),
                fields(&[("id", "uses_of")]),
            );
        }
        x
    };
    let mut p0 = m.apply(&mb).rows;
    p0.extend(extra(registry_before));
    let mut p1 = m.apply(&ma).rows;
    p1.extend(extra(true));
    let (q0, q1) = (dpin(1), dpin(2));
    F8Fixture {
        real: real_program(&p0, &p1),
        store,
        program: MemoryProgram(vec![(q0, p0.clone()), (q1, p1)]),
        edge: Edge {
            parent: s0,
            child: s1,
        },
        q0,
        q1,
        p0_rows: p0,
        managed_before: mb,
        managed_after: ma,
    }
}

fn f8_target(fx: &F8Fixture, m: &ProjectionMap) -> ProjectionTarget {
    f8_target_on(fx, m, fx.q0, fx.q1)
}
fn f8_target_on(fx: &F8Fixture, m: &ProjectionMap, q0: Pin, q1: Pin) -> ProjectionTarget {
    ProjectionTarget {
        source: fx.edge,
        program_before: q0,
        program_after: q1,
        mapping: doc_ref(m).unwrap(),
        required_scope: InventoryScope::RegisteredWorld,
    }
}
/// Verify over the REAL journaled program world (authenticated pins).
fn f8_verify_real(fx: &F8Fixture, m: &ProjectionMap) -> VerifiedProjection {
    let (q0, q1) = (fx.real.q0, fx.real.q1);
    let r =
        fin(
            build_projection_receipt(&fx.store, &fx.real.program, m, fx.edge, q0, q1, &mut big())
                .unwrap(),
        );
    let vp = fin(verify_projection(
        &fx.store,
        &fx.real.program,
        &f8_target_on(fx, m, q0, q1),
        &r,
        m,
        &mut big(),
    )
    .unwrap());
    assert!(vp.authenticated_pin_evidence());
    vp
}
fn f8_receipt(fx: &F8Fixture, m: &ProjectionMap) -> ProjectionReceipt {
    fin(
        build_projection_receipt(&fx.store, &fx.program, m, fx.edge, fx.q0, fx.q1, &mut big())
            .unwrap(),
    )
}

#[test]
fn studio_projection_cannot_substitute_empty_map_or_wrong_before_pin() {
    let m = studio_map();
    let fx = f8_fixture(&m, true);
    let t = f8_target(&fx, &m);
    let r = f8_receipt(&fx, &m);
    let verify = |t: &ProjectionTarget, r: &ProjectionReceipt, m: &ProjectionMap| {
        verify_projection(&fx.store, &fx.program, t, r, m, &mut big())
            .map(fin)
            .map_err(|e| format!("{e:?}"))
    };
    // (1) A mapped DELETION verifies: use-a-old is gone from the program too.
    let vp = verify(&t, &r, &m).expect("the genuine receipt verifies");
    let gone = vp
        .mapped_delta()
        .iter()
        .find(|e| e.id == id("catalogue::motif_uses", "use-a-old"))
        .expect("the deletion is in the verified delta");
    assert!(gone.old.is_some() && gone.new.is_none());
    assert!(vp.excluded_relations().contains("cons"));

    // (2) Empty-map substitution: rejected, whether or not the consumer's
    // expectation is talked into naming the empty map as well.
    let empty = ProjectionMap {
        relations: vec![],
        excluded_relations: BTreeSet::new(),
    };
    let e = verify(&t, &r, &empty).unwrap_err();
    assert!(e.contains("mapping_document_mismatch"), "{e}");
    let (mut te, mut re) = (t.clone(), r.clone());
    te.mapping = doc_ref(&empty).unwrap();
    re.mapping = te.mapping.clone();
    let e = verify(&te, &re, &empty).unwrap_err();
    assert!(e.contains("empty_map"), "{e}");

    // (3) Wrong before-pin substitution: the AFTER pin offered as the before
    // pin (the deleted use is already gone there), against the expectation ...
    let mut rw = r.clone();
    rw.program_before = fx.q1;
    let e = verify(&t, &rw, &m).unwrap_err();
    assert!(e.contains("program_before_pin_mismatch"), "{e}");
    // ... and, if the expectation is rewritten to match, on content: the
    // program world at that pin is not the mapped source's before state.
    // (A forward pair needs a later after-pin; add one that only differs by a
    // program-only row.)
    let mut later = fx.program.0[1].1.clone();
    later.insert(id("claims::claims", "later"), fields(&[("id", "later")]));
    let q2 = dpin(3);
    let mut pairs = fx.program.0.clone();
    pairs.push((q2, later));
    let prog2 = MemoryProgram(pairs);
    let mut tw = t.clone();
    tw.program_before = fx.q1;
    tw.program_after = q2;
    let rw2 = fin(
        build_projection_receipt(&fx.store, &prog2, &m, fx.edge, fx.q1, q2, &mut big()).unwrap(),
    );
    let e = verify_projection(&fx.store, &prog2, &tw, &rw2, &m, &mut big())
        .map(fin)
        .map_err(|e| format!("{e:?}"))
        .unwrap_err();
    assert!(
        e.contains("program_before_differs_from_mapped_source"),
        "{e}"
    );

    // (4) A claim outside an EXPLICITLY partial map is Unknown (V-2): the
    // map covers motifs and songs, and declares motif uses excluded.
    let mut partial = studio_map();
    partial.relations.retain(|r| r.source != "use");
    partial.excluded_relations.insert("use".into());
    let fp = f8_fixture(&partial, true);
    let pv = f8_verify_real(&fp, &partial);
    assert!(pv.excluded_relations().contains("use"));
    let uses = BTreeSet::from(["catalogue::motif_uses".to_string()]);
    assert!(matches!(
        pv.footprint(&uses),
        FootprintImpact::Unknown { .. }
    ));
    assert_eq!(
        pv.footprint(&BTreeSet::from(["catalogue::motifs".to_string()])),
        FootprintImpact::Stable
    );
    // The program world DID change inside that footprint, but the verified
    // projection cannot see it: no claim reading it may be Stable. Its
    // dependency records are verified, yet the verdict is Unknown, not Stable.
    let ex = studio_extractors();
    let mut hints = ProgramHints::default();
    hints.retain(&ex, &fp.p0_rows, &Point::Published(fp.real.q0));
    let rep = fin(projected_impact(&pv, &ex, &hints, &mut big()).unwrap());
    let keep = rep
        .claims
        .iter()
        .find(|c| c.key.entity == dkey("song-keep", "alt-motif"))
        .expect("the survivor claim");
    match &keep.value_impact {
        ValueImpact::Unknown { reasons } => assert!(reasons
            .iter()
            .any(|r| r.starts_with("outside_projection:catalogue::motif_uses"))),
        other => panic!("outside the map must be Unknown, got {other:?}"),
    }
    // Control: with the FULL map the same survivor is Stable.
    let mut hints = ProgramHints::default();
    hints.retain(&ex, &fx.p0_rows, &Point::Published(fx.real.q0));
    let vpr = f8_verify_real(&fx, &m);
    let rep = fin(projected_impact(&vpr, &ex, &hints, &mut big()).unwrap());
    let keep = rep
        .claims
        .iter()
        .find(|c| c.key.entity == dkey("song-keep", "alt-motif"))
        .unwrap();
    assert_eq!(keep.value_impact, ValueImpact::Stable, "{keep:?}");
    // The SAME projection over caller-attested rows never reports it settled.
    let mut mem_hints = ProgramHints::default();
    mem_hints.retain(&ex, &fx.p0_rows, &Point::Published(fx.q0));
    let mem_rep = fin(projected_impact(&vp, &ex, &mem_hints, &mut big()).unwrap());
    assert!(!vp.authenticated_pin_evidence());
    assert!(!mem_rep.claims.is_empty());
    assert!(mem_rep.claims.iter().all(|c| matches!(
        &c.value_impact,
        ValueImpact::Unknown { reasons } if reasons.contains("caller_attested")
            || !reasons.is_empty()
    )));
    assert!(mem_rep.claims.iter().any(|c| matches!(
        &c.value_impact,
        ValueImpact::Unknown { reasons } if reasons.contains("caller_attested")
    )));
}

#[test]
fn deleted_claim_and_unrechecked_survivor_have_distinct_wire_membership() {
    let m = studio_map();
    let ex = studio_extractors();
    let report_for = |registry_before: bool| {
        let fx = f8_fixture(&m, registry_before);
        let vp = f8_verify_real(&fx, &m);
        let mut hints = ProgramHints::default();
        hints.retain(&ex, &fx.p0_rows, &Point::Published(fx.real.q0));
        let rep = fin(projected_impact(&vp, &ex, &hints, &mut big()).unwrap());
        (fx, rep)
    };
    let wire = |rep: &brix_kb::world::impact::transport::ImpactReport| -> Value {
        serde_json::to_value(rep).unwrap()
    };
    let claim = |w: &Value, name: &str, entity: &str| -> Value {
        w["claims"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["key"]["name"] == name && c["key"]["entity"] == entity)
            .unwrap_or_else(|| panic!("no claim {name}/{entity}"))
            .clone()
    };

    // ---- Scenario A: both endpoint registries verified.
    let (fx, rep) = report_for(true);
    let w = wire(&rep);
    // Independent endpoint inventories: the expected key sets come from the
    // managed rows directly, not from the production inventory code.
    let expect = |rows: &Rows| -> BTreeSet<(String, String)> {
        let mut out = BTreeSet::new();
        for (i, f) in rows {
            if i.relation == "use" {
                out.insert(("motif_membership".into(), dkey(&f["song"], &f["motif"])));
            }
            if i.relation == "motif" {
                out.insert(("uses_of".into(), i.key.clone()));
            }
        }
        out
    };
    let got = |inv: &Inventory| -> BTreeSet<(String, String)> {
        inv.claims
            .iter()
            .map(|c| (c.key.name.clone(), c.key.entity.clone()))
            .collect()
    };
    assert_eq!(got(&rep.before_inventory), expect(&fx.managed_before));
    assert_eq!(got(&rep.after_inventory), expect(&fx.managed_after));
    assert!(rep.before_inventory.complete && rep.after_inventory.complete);

    let gone = claim(&w, "motif_membership", &dkey("song-a", OLD));
    let appeared = claim(&w, "motif_membership", &dkey("song-a", NEW));
    let survivor = claim(&w, "motif_membership", &dkey("song-keep", "alt-motif"));
    // The DELETED claim, the APPEARED member and the UNRECHECKED survivor are
    // three distinct wire statements.
    assert_eq!(gone["membership"], "disappeared");
    assert_eq!(appeared["membership"], "appeared");
    assert_eq!(survivor["membership"], "present_both");
    assert!(gone["after"].is_null() && !gone["before"].is_null());
    assert!(appeared["before"].is_null() && !appeared["after"].is_null());
    // The survivor's value is Stable, yet nothing is rechecked at the
    // destination: its destination grade is Pending, not Rechecked.
    assert_eq!(survivor["value_impact"]["kind"], "stable");
    assert_eq!(survivor["destination"]["kind"], "pending");
    assert_eq!(
        survivor["destination"]["reason"],
        "destination_check_required"
    );
    // The deleted claim's old receipt is exact-pin at q0, never at q1.
    assert_eq!(gone["receipt_valid_at"]["kind"], "exact_pin");
    assert_eq!(
        gone["receipt_valid_at"]["value"]["revision_seq"],
        fx.real.q0.revision_seq
    );
    assert_ne!(gone["destination"]["kind"], "rechecked");
    // The projected EMPTY aggregate gains members: uses_of(NEW) was 0.
    let agg = claim(&w, "uses_of", NEW);
    assert_eq!(agg["membership"], "present_both");
    assert_eq!(agg["value_impact"]["kind"], "changed", "{agg}");
    assert_ne!(agg["before"]["target_id"], agg["after"]["target_id"]);
    // A draft aggregate that LOSES its only member is also Changed.
    assert_eq!(claim(&w, "uses_of", OLD)["value_impact"]["kind"], "changed");
    // The untouched aggregate stays Stable.
    assert_eq!(
        claim(&w, "uses_of", "alt-motif")["value_impact"]["kind"],
        "stable"
    );
    // The all-stable summary is SUPPRESSED, and says why in numbers.
    let sum = rep.summary();
    assert!(!sum.all_stable);
    assert_eq!((sum.appeared, sum.disappeared), (1, 1));
    assert!(sum.changed >= 2 && sum.stable >= 2);
    assert!(sum.registry_wide);

    // ---- Scenario B: the BEFORE endpoint's claim registry is missing. The
    // after-only members cannot be called "appeared": membership is Unknown,
    // the endpoint is named incomplete, and the summary is not registry-wide.
    let (_, rep_b) = report_for(false);
    let wb = wire(&rep_b);
    assert!(!rep_b.before_inventory.complete && rep_b.after_inventory.complete);
    assert!(rep_b
        .before_inventory
        .missing_scopes
        .iter()
        .any(|s| s.contains("kind_not_enumerable")));
    for c in wb["claims"].as_array().unwrap() {
        assert_ne!(c["membership"], "appeared", "{c}");
    }
    // A claim only the verified AFTER registry lacks is still Disappeared.
    assert_eq!(
        claim(&wb, "motif_membership", &dkey("song-a", OLD))["membership"],
        "disappeared"
    );
    assert_eq!(
        claim(&wb, "motif_membership", &dkey("song-a", NEW))["membership"],
        "unknown"
    );
    let sum_b = rep_b.summary();
    assert!(!sum_b.all_stable && !sum_b.registry_wide);
    assert!(sum_b.membership_unknown >= 1 && !sum_b.before_complete);

    // ---- Control: an unrelated edge (a new song only) with verified
    // registries on both endpoints is genuinely all-stable, so the summary
    // above is suppressed by the data, not by construction.
    let mut mb = fx.managed_before.clone();
    mb.insert(id("song", "song-z"), fields(&[]));
    let (s0, s1) = (dpin(20), dpin(21));
    let store = memory_store((s0, &fx.managed_before), (s1, &mb));
    let prog = {
        let extra = Rows::from([(
            id("claims::registry", "uses_of"),
            fields(&[("id", "uses_of")]),
        )]);
        let mut a = m.apply(&fx.managed_before).rows;
        a.extend(extra.clone());
        let mut b = m.apply(&mb).rows;
        b.extend(extra);
        (real_program(&a, &b), a)
    };
    let (prog, calm_before) = prog;
    let (q0c, q1c) = (prog.q0, prog.q1);
    let edge = Edge {
        parent: s0,
        child: s1,
    };
    let t = ProjectionTarget {
        source: edge,
        program_before: q0c,
        program_after: q1c,
        mapping: doc_ref(&m).unwrap(),
        required_scope: InventoryScope::RegisteredWorld,
    };
    let r = fin(
        build_projection_receipt(&store, &prog.program, &m, edge, q0c, q1c, &mut big()).unwrap(),
    );
    let vp = fin(verify_projection(&store, &prog.program, &t, &r, &m, &mut big()).unwrap());
    let mut hints = ProgramHints::default();
    hints.retain(&ex, &calm_before, &Point::Published(q0c));
    let calm = fin(projected_impact(&vp, &ex, &hints, &mut big()).unwrap());
    assert!(calm.summary().all_stable, "{:?}", calm.summary());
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

#[test]
fn review_aggregate_unmapped_member() {
    let m = studio_map();
    let mut fx = f8_fixture(&m, true);
    for (_, rows) in &mut fx.program.0 {
        rows.insert(
            id("catalogue::motif_uses", "program-only"),
            fields(&[
                ("id", "program-only"),
                ("motif", "alt-motif"),
                ("song", "song-keep"),
            ]),
        );
    }
    // Authenticated pins, so Unknown here is the extent check and not the
    // caller-attested downgrade.
    fx.real = real_program(&fx.program.0[0].1, &fx.program.0[1].1);
    let ex = studio_extractors();
    let mut hints = ProgramHints::default();
    hints.retain(&ex, &fx.program.0[0].1, &Point::Published(fx.real.q0));
    let vp = f8_verify_real(&fx, &m);
    let rep = fin(projected_impact(&vp, &ex, &hints, &mut big()).unwrap());
    let agg = rep
        .claims
        .iter()
        .find(|c| c.key.entity == "alt-motif" && c.key.name == "uses_of")
        .unwrap();
    let use_count = |r: &Rows| {
        r.iter()
            .filter(|(k, f)| {
                k.relation == "catalogue::motif_uses"
                    && f.get("motif").is_some_and(|s| s == "alt-motif")
            })
            .count()
    };
    eprintln!(
        "managed mapped counts {}->{} actual program {}->{} gaps={:?} aggregate={:?}",
        use_count(&m.apply(&fx.managed_before).rows),
        use_count(&m.apply(&fx.managed_after).rows),
        use_count(&fx.program.0[0].1),
        use_count(&fx.program.0[1].1),
        vp.destination_gaps(),
        agg.value_impact
    );
    let ValueImpact::Unknown { reasons } = &agg.value_impact else {
        panic!("{:?}", agg.value_impact);
    };
    assert!(
        reasons.contains("unaccounted_member:catalogue::motif_uses"),
        "{reasons:?}"
    );
}

// ---------------------------------------------------------------------------
// Oracle `goal` versus production `check_goal` on the Studio migration
// ---------------------------------------------------------------------------

fn oracle_goal_doc(
    goal: &Goal,
    frame: &Rows,
    obs: &[brix_kb::world::categorical::plot::Obligation],
) -> serde_json::Value {
    use serde_json::json;
    let rid = |r: &RowId| json!({"relation": r.relation, "key": r.key});
    json!({
        "schema": serde_json::to_value(schema()).unwrap(),
        "frame": frame.iter().map(|(i, f)| json!({"id": rid(i), "fields": f})).collect::<Vec<_>>(),
        "victims": goal.spec.rewires.iter().map(|r| rid(&r.victim)).collect::<Vec<_>>(),
        "retire": goal.spec.retire.iter().map(|r| json!({
            "relation": r.relation, "arrow": r.arrow, "victim": rid(&r.victim)})).collect::<Vec<_>>(),
        "obligations": obs.iter().map(|o| json!({
            "source": rid(&o.source), "successor": rid(&o.successor),
            "successor_fields": o.successor_fields})).collect::<Vec<_>>(),
    })
}

#[test]
fn oracle_goal_agrees_with_check_goal_on_the_studio_migration() {
    use oracle_ops_support::{oracle, result_of, rows_json};
    let s = studio(&[("use-a1-old", "song-a"), ("use-a2-old", "song-a")]);
    let root = s.root();
    let goal = &s.goal;
    let frame = fin(rows_at(&root, goal.dest_origin, &mut big()).unwrap());
    let obs = brix_kb::world::categorical::plot::obligations(
        &schema(),
        goal,
        &[(goal.origin, frame.clone())],
        &mut big(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(obs.len(), 2);
    let prefixes = [
        "frame",
        "retired:",
        "retired-directive:",
        "successor:",
        "source-released:",
        "no-reference-to-victim",
    ];
    let check = |pin: Pin| -> (BTreeMap<String, bool>, bool) {
        let now = fin(rows_at(&root, pin, &mut big()).unwrap());
        let production = fin(check_goal(&root, goal, pin, &[], &mut big()).unwrap());
        let (a, code) = oracle(
            "goal",
            &[
                (
                    "goal",
                    "brix.oracle.goal@1",
                    oracle_goal_doc(goal, &frame, &obs),
                ),
                ("rows", "brix.oracle.rows@1", rows_json(&now)),
            ],
        );
        assert_eq!(code, 0, "{a}");
        let r = result_of(&a);
        let got: BTreeMap<String, bool> = r["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["item"].as_str().unwrap().to_owned(),
                    i["satisfied"].as_bool().unwrap(),
                )
            })
            .collect();
        match production {
            Finish::Satisfied(_) => assert!(got.values().all(|b| *b), "{got:?}"),
            Finish::Remaining(items) => {
                for i in &items {
                    if prefixes.iter().any(|p| i.item.starts_with(p)) {
                        assert_eq!(got.get(&i.item), Some(&i.satisfied), "{}", i.item);
                    }
                }
                let oracle_names: Vec<_> = got.keys().cloned().collect();
                for n in &oracle_names {
                    assert!(items.iter().any(|i| &i.item == n), "oracle-only item {n}");
                }
                assert!(got.values().any(|b| !*b));
            }
        }
        let all = got.values().all(|b| *b);
        (got, all)
    };
    // Seeded: nothing is done yet.
    let (before, all) = check(goal.origin);
    assert!(!all);
    assert!(!before[&format!("retired:motif/{OLD}")]);
    assert!(before["frame"]);
    // Driven to completion: every item holds on both sides.
    let rep = drive(&root, goal, &intent(goal), &mut big(), budget(), 8).unwrap();
    assert!(matches!(rep.outcome, DriveOutcome::Satisfied(_)));
    let (done, all) = check(current_base(&root).unwrap());
    assert!(all, "{done:?}");
    assert!(done[&format!("retired:motif/{OLD}")]);
    // A dangling reference to the victim at the target is caught by both:
    // re-seed the victim's referrer in a copy of the final rows is not
    // expressible through the checked path, so compare the oracle directly.
    let mut tampered = fin(rows_at(&root, current_base(&root).unwrap(), &mut big()).unwrap());
    tampered.insert(id("use", "stray"), use_row(OLD, "song-a"));
    // A successor present but with the wrong content is not satisfied.
    tampered.insert(obs[0].successor.clone(), use_row(OLD, "song-wrong"));
    let (a, _) = oracle(
        "goal",
        &[
            (
                "goal",
                "brix.oracle.goal@1",
                oracle_goal_doc(goal, &frame, &obs),
            ),
            ("rows", "brix.oracle.rows@1", rows_json(&tampered)),
        ],
    );
    let r = result_of(&a);
    let by: BTreeMap<String, bool> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["item"].as_str().unwrap().to_owned(),
                i["satisfied"].as_bool().unwrap(),
            )
        })
        .collect();
    assert!(!by["no-reference-to-victim"], "{by:?}");
    let succ0 = format!(
        "successor:{}/{}",
        obs[0].successor.relation, obs[0].successor.key
    );
    assert!(!by[&succ0], "{by:?}");
}

// ---------------------------------------------------------------------------
// Oracle plot / verify_plan (B30)
// ---------------------------------------------------------------------------

/// Supply the same finite program and input bindings used by the writer.
fn oracle_gates() -> serde_json::Value {
    use brix_kb::world::transition_preview::proof_publication::v2::{Change, Requirement};
    use serde_json::json;
    let mut gates = Vec::new();
    for (name, gate) in studio_policy().gates {
        let on = match gate.on {
            GateOn::Row {
                relation,
                change: Change::Remove,
            } => json!({"relation":relation,"change":"remove"}),
            GateOn::FinishIntegrity => json!("finish"),
            _ => panic!("unexpected Studio trigger"),
        };
        let mut item = json!({"name":name, "role":gate.role, "on":on});
        match &gate.requirement {
            Requirement::DecisionAllows(_) => item["decision"] = json!(gate.requirement),
            Requirement::KernelHolds { prop, .. } => item["formula"] = json!(prop),
        }
        gates.push(item);
    }
    serde_json::Value::Array(gates)
}

fn oracle_plan_call(
    op: &str,
    goal: &Goal,
    now_pin: Pin,
    frame: &Rows,
    now: &Rows,
    gates: serde_json::Value,
    plan: Option<serde_json::Value>,
) -> (serde_json::Value, i32) {
    use oracle_ops_support::{oracle, rows_json};
    use serde_json::json;
    let arr = |r: &Rows| rows_json(r)["rows"].clone();
    let policy = studio_policy();
    let ids = WorldIds {
        schema: policy.schema_identity().unwrap(),
        policy: policy.policy_identity().unwrap(),
        program: policy.digest().unwrap(),
        profile: brix_kb::world::transition_contract::doc_digest(
            &brix_kb::world::transition_contract::ReplayProfile::BETA1,
        )
        .unwrap(),
    };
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
                   "target": serde_json::to_value(now_pin).unwrap()}),
        ),
        (
            "schema",
            "brix.oracle.schema@1",
            serde_json::to_value(schema()).unwrap(),
        ),
        (
            "plan_inputs",
            "brix.oracle.plan@1",
            json!({"sources": [{"seq": goal.origin.revision_seq, "rows": arr(frame)}],
                   "frame": arr(frame), "now": arr(now), "gates": gates, "ids": ids}),
        ),
    ];
    if let Some(p) = plan {
        inputs.push(("plan", "brix.world.migration-plan@1", p));
    }
    oracle(op, &inputs)
}

#[test]
fn oracle_plot_and_verify_plan_agree_with_production_on_the_studio_plan() {
    use oracle_ops_support::result_of;
    let s = studio(&[("use-a1-old", "song-a"), ("use-a2-old", "song-a")]);
    let root = s.root();
    let goal = &s.goal;
    let now = goal.origin;
    let prod = ready(&root, goal, now);
    let rows = fin(rows_at(&root, now, &mut big()).unwrap());
    assert_eq!(
        prod.units.len(),
        2,
        "the original Studio fixture needs two units"
    );
    // plot: the oracle derives the same steps, edges and ordered units.
    let (a, code) = oracle_plan_call("plot", goal, now, &rows, &rows, oracle_gates(), None);
    assert_eq!(code, 0, "{a}");
    let r = result_of(&a);
    assert_eq!(r["outcome"], "ready", "{r}");
    assert_eq!(r["steps"], serde_json::to_value(&prod.steps).unwrap());
    assert_eq!(r["edges"], serde_json::to_value(&prod.edges).unwrap());
    assert_eq!(r["units"], serde_json::to_value(&prod.units).unwrap());
    // Change only the finite source. An unchanged formula cannot stand in for
    // either the status check or the priority order of the proposals.
    let with_decision = |source: String| {
        let mut gates = oracle_gates();
        let decision = gates
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|g| g["name"] == GATE)
            .unwrap();
        decision["decision"]["source"] = serde_json::json!(source);
        gates
    };
    for changed in [
        RETIRE_POLICY.replace("draft", "retired"),
        RETIRE_POLICY.replace("priority 2", "priority 0"),
        RETIRE_POLICY.replace("uses == 0", "uses == 7"),
    ] {
        let (a, code) = oracle_plan_call(
            "plot",
            goal,
            now,
            &rows,
            &rows,
            with_decision(changed.clone()),
            None,
        );
        assert_eq!(code, 0, "{a}");
        assert_eq!(result_of(&a)["outcome"], "blocked", "{a}");
        let (a, _) = oracle_plan_call(
            "verify_plan",
            goal,
            now,
            &rows,
            &rows,
            with_decision(changed),
            Some(serde_json::to_value(&prod).unwrap()),
        );
        assert_eq!(a["status"], "refused", "{a}");
    }
    for bad in [
        RETIRE_POLICY.replace("uses: Int", "uses: Bool"),
        RETIRE_POLICY.replace("&&", "||"),
        format!("{RETIRE_POLICY}commit second from (allow)"),
    ] {
        let (a, _) = oracle_plan_call("plot", goal, now, &rows, &rows, with_decision(bad), None);
        assert_eq!(a["status"], "invalid", "{a}");
    }
    // An Integrity gate at the finish that the final rows cannot satisfy leaves
    // no feasible schedule; so does an Authorization gate on a row action that
    // no parent permits.
    let mut impossible = oracle_gates();
    impossible.as_array_mut().unwrap().push(serde_json::json!({
        "name": "no_use_survives", "role": "integrity", "on": "finish",
        "formula": serde_json::to_value(forall(
            "u", "use", cmp(PropOp::Eq, bound("u", &["motif"], "id"), lit("nowhere")))).unwrap()}));
    let (a, code) = oracle_plan_call("plot", goal, now, &rows, &rows, impossible, None);
    assert_eq!(code, 0, "{a}");
    assert_eq!(result_of(&a)["outcome"], "blocked", "{a}");
    // (A universal over an empty extent holds, so the denying gate is an
    // existential that no parent satisfies.)
    let mut never = serde_json::to_value(forall(
        "u",
        "use",
        cmp(PropOp::Eq, bound("u", &["motif"], "id"), lit("nowhere")),
    ))
    .unwrap();
    never["kind"] = serde_json::json!("exists");
    let mut denied = oracle_gates();
    denied.as_array_mut().unwrap().push(serde_json::json!({
        "name": "no_use_added", "role": "authorization",
        "on": {"relation": "use", "change": "add"}, "formula": never}));
    let (a, _) = oracle_plan_call("plot", goal, now, &rows, &rows, denied, None);
    assert_eq!(result_of(&a)["outcome"], "blocked", "{a}");
    // Without its gates the diff collapses to one unit: the gates decide.
    let (a, _) = oracle_plan_call("plot", goal, now, &rows, &rows, serde_json::json!([]), None);
    assert_eq!(result_of(&a)["units"].as_array().unwrap().len(), 1);

    // verify_plan accepts the production plan.
    let plan_json = serde_json::to_value(&prod).unwrap();
    let verify = |plan: serde_json::Value, gates: serde_json::Value| {
        oracle_plan_call("verify_plan", goal, now, &rows, &rows, gates, Some(plan))
    };
    let (a, code) = verify(plan_json.clone(), oracle_gates());
    assert_eq!(code, 0, "{a}");
    assert_eq!(result_of(&a)["verified"], true, "{a}");
    // The refusal body is only carried by reference, so each case compares the
    // witness digest with the exact expected `brix.oracle.refusal@1` body.
    let refusal = |plan: serde_json::Value,
                   gates: serde_json::Value,
                   why: &str,
                   detail: serde_json::Value| {
        let (a, code) = verify(plan, gates);
        assert_eq!(code, 0, "{a}");
        assert_eq!(a["status"], "refused", "{a}");
        let want = brix_csets_oracle::model::hex(&brix_csets_oracle::model::doc_digest(
            "brix.oracle.refusal@1",
            &oracle_ops_support::oj(&serde_json::json!({"refusal": why, "detail": detail})),
        ));
        assert_eq!(a["witness"]["digest"], want, "expected {why}: {a}");
    };
    let null = serde_json::Value::Null;
    let hexid = |i: usize| plan_json["steps"][i]["id"].clone();
    // A dropped step.
    let mut t = plan_json.clone();
    t["steps"].as_array_mut().unwrap().remove(0);
    refusal(
        t,
        oracle_gates(),
        "steps_missing",
        serde_json::json!([hexid(0)]),
    );
    // An extra step (a valid body under its own digest).
    let mut t = plan_json.clone();
    let mut extra = prod.steps[0].body.clone();
    extra.origins.insert(99);
    let extra = Step {
        id: brix_kb::world::transition_contract::doc_digest(&extra.clone()).unwrap(),
        body: extra,
    };
    t["steps"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::to_value(&extra).unwrap());
    refusal(
        t,
        oracle_gates(),
        "steps_extra",
        serde_json::json!([extra.id.to_hex()]),
    );
    // A step whose id is not the digest of its body.
    let mut t = plan_json.clone();
    t["steps"][0]["body"]["origins"] = serde_json::json!([7]);
    refusal(
        t,
        oracle_gates(),
        "step_id_is_not_its_body_digest",
        hexid(0),
    );
    // Misordered steps.
    let mut t = plan_json.clone();
    t["steps"].as_array_mut().unwrap().swap(0, 1);
    refusal(t, oracle_gates(), "steps_misordered", null.clone());
    // A dropped, a re-kinded and an extra edge.
    let mut t = plan_json.clone();
    t["edges"].as_array_mut().unwrap().remove(0);
    refusal(t, oracle_gates(), "edges_missing", null.clone());
    let mut t = plan_json.clone();
    t["edges"][0]["kind"] = serde_json::json!("because");
    refusal(t, oracle_gates(), "edges_missing", null.clone());
    let mut t = plan_json.clone();
    let mut e = t["edges"][0].clone();
    e["kind"] = serde_json::json!("key_reuse");
    t["edges"].as_array_mut().unwrap().push(e);
    refusal(t, oracle_gates(), "edges_extra", null.clone());
    // Swapped units: the first now needs steps the second establishes.
    let mut t = plan_json.clone();
    t["units"].as_array_mut().unwrap().swap(0, 1);
    refusal(
        t,
        oracle_gates(),
        "unit_order_violates_an_edge",
        serde_json::json!(0),
    );
    // One unit with every digest consistent: the parent still has uses of the
    // motif, so the first guard on a changed row (the directive removal) is
    // violated at the unit's parent.
    let mut t = plan_json.clone();
    let all: Vec<_> = prod.units.iter().flat_map(|u| u.steps.clone()).collect();
    t["units"] = serde_json::json!([{
        "steps": all.iter().map(|d| d.0.to_hex()).collect::<Vec<_>>(),
        "before": prod.units[0].before.0.to_hex(),
        "after": prod.units[1].after.0.to_hex(),
    }]);
    refusal(
        t,
        oracle_gates(),
        "unit_gate_or_application_fails",
        serde_json::json!({"unit": 0, "reason": "gate `directive_removal_guard` is violated"}),
    );
    // A wrong result digest.
    let mut t = plan_json.clone();
    t["units"][1]["after"] = t["units"][0]["after"].clone();
    refusal(
        t,
        oracle_gates(),
        "unit_digest_mismatch",
        serde_json::json!(1),
    );
    // Another intent and another parent.
    let mut t = plan_json.clone();
    t["bindings"] = serde_json::json!([{"x": 1}]);
    refusal(
        t,
        oracle_gates(),
        "plan_is_for_another_intent",
        null.clone(),
    );
    let mut t = plan_json.clone();
    t["current"]["revision_seq"] = serde_json::json!(99);
    refusal(
        t,
        oracle_gates(),
        "plan_is_bound_to_another_parent",
        null.clone(),
    );
    // A valid schedule that is not the fewest-units winner (no gates given).
    refusal(
        plan_json.clone(),
        serde_json::json!([]),
        "not_the_canonical_schedule",
        null.clone(),
    );
}

#[test]
fn review3_caller_attested_projection_issues_grades() {
    // Reuse two authentic program pins with a fictitious extra use on both sides.
    let m = studio_map();
    let mut fx = f8_fixture(&m, true);
    let ex = studio_extractors();
    let (a, b) = (fx.real.q0, fx.real.q1);
    let actual = f8_verify_real(&fx, &m);
    let mut hints = ProgramHints::default();
    for ((_, rows), pin) in fx.program.0.iter().zip([a, b]) {
        hints.retain(&ex, rows, &Point::Published(pin));
    }
    let report = fin(projected_impact(&actual, &ex, &hints, &mut big()).unwrap());
    let find = |rep: &brix_kb::world::impact::transport::ImpactReport| {
        rep.claims
            .iter()
            .find(|c| c.key.entity == "alt-motif" && c.key.name == "uses_of")
            .unwrap()
            .clone()
    };
    assert_eq!(find(&report).source_grade.unwrap().target, count_digest(1));
    let mut fake = ProgramHints::default();
    for ((p, rows), pin) in fx.program.0.iter_mut().zip([a, b]) {
        *p = pin;
        rows.insert(
            id("catalogue::motif_uses", "made-up"),
            fields(&[
                ("id", "made-up"),
                ("motif", "alt-motif"),
                ("song", "song-keep"),
            ]),
        );
        fake.retain(&ex, rows, &Point::Published(pin));
    }
    let receipt =
        fin(
            build_projection_receipt(&fx.store, &fx.program, &m, fx.edge, a, b, &mut big())
                .unwrap(),
        );
    let expected = f8_target_on(&fx, &m, a, b);
    let control = find(&fin(
        projected_impact(&actual, &ex, &fake, &mut big()).unwrap()
    ));
    assert!(
        control.source_grade.is_none()
            && matches!(control.destination, Destination::Pending { .. })
    );
    let vp = fin(
        verify_projection(&fx.store, &fx.program, &expected, &receipt, &m, &mut big()).unwrap(),
    );
    assert!(!vp.authenticated_pin_evidence());
    let c = find(&fin(projected_impact(&vp, &ex, &fake, &mut big()).unwrap()));
    assert!(matches!(c.value_impact, ValueImpact::Unknown { .. }));
    eprintln!(
        "at real pins, source grade for count 2={} destination={:?} receipt={:?}",
        c.source_grade
            .as_ref()
            .is_some_and(|g| g.at == a && g.target == count_digest(2)),
        c.destination,
        c.receipt_valid_at
    );
    assert!(
        c.source_grade.is_none() && matches!(c.destination, Destination::Pending { .. }),
        "unverified program snapshots must not issue grades"
    );
}

#[test]
fn oracle_managed_plan_uses_the_admitted_decision_without_substitute_gates() {
    use brix_kb::world::transition_contract as tc;
    use brix_kb::world::transition_policy as tp;
    use oracle_ops_support::{oracle_with_limits, result_of, rows_json};
    use serde_json::json;

    let mut actions = Vec::new();
    for relation in schema().relations.keys() {
        for change in ["add", "remove", "update"] {
            let guarded = relation == "motif" && change == "remove";
            actions.push(json!({
                "on":{"relation":relation,"change":change},
                "grant":{"kind":"schema_permit","name":"studio"},
                "authorization": if guarded {vec![GATE]} else {vec![]},
                "integrity":[], "successors":[], "selection_guard":null
            }));
        }
    }
    let profile = tc::ReplayProfile::BETA1;
    let document = json!({"format":"brix.world.transition-schema@2","body":{
        "catalogue":{"relations":schema().relations,"equations":[]},
        "policy":{"actions":actions,"immutable_fields":[],"gates":{(GATE):studio_policy().gates[GATE]},"denials":[]},
        "profile":tc::doc_ref(&profile).unwrap()
    }});
    let schema2: tp::Schema2 =
        tc::decode_doc_admit(&serde_json::to_vec(&document).unwrap(), &tc::WireLimits::V1).unwrap();
    let admitted = fin(tp::admit_schema2(&schema2, |_| None, &mut big()).unwrap());
    let fx = Fx::new();
    let root = fx.root();
    let genesis = v2::init(&root, "studio-managed", admitted.policy()).unwrap();
    let seed = add_rule(&seed_rows(&[("u", "song-a")]));
    let rows = rows_json(&seed.right)["rows"].clone();
    let base = publish(&root, genesis, vec![seed], "seed");
    let goal = goal_at(base);
    let prod = ready(&root, &goal, base);
    assert_eq!(prod.units.len(), 2, "the decision requires a cut");
    let policy: Value = serde_json::from_slice(&tc::encode_doc(&schema2).unwrap()).unwrap();
    let check = |policy: Value, work: u64| {
        let inputs = [
            (
                "schema",
                "brix.oracle.schema@1",
                policy["catalogue"].clone(),
            ),
            ("policy", "brix.world.transition-schema@2", policy),
            ("profile", "brix.world.replay-profile@1", json!(profile)),
            ("goal", "brix.world.migration-goal@1", json!(goal)),
            (
                "intent",
                "brix.oracle.intent@1",
                json!({"bindings":[],"adoptions":[],"adoption_refs":[],"target":base}),
            ),
            (
                "plan_inputs",
                "brix.oracle.plan@1",
                json!({
                    "sources":[{"seq":base.revision_seq,"rows":rows}],"frame":rows,"now":rows,"gates":[]
                }),
            ),
        ];
        oracle_with_limits("plot", &inputs, json!({"work":work})).0
    };
    let original = policy["body"].clone();
    let answer = check(original.clone(), u64::MAX);
    assert_eq!(result_of(&answer)["units"], json!(prod.units));
    assert_eq!(check(original.clone(), 1)["status"], "unfinished");
    let mut deny = original.clone();
    deny["policy"]["gates"][GATE]["requirement"]["source"] =
        json!(RETIRE_POLICY.replace("draft", "not-draft"));
    assert_eq!(result_of(&check(deny, u64::MAX))["outcome"], "blocked");
    let mut forged = original;
    forged["policy"]["gates"][GATE]["requirement"]["profile"]["digest"] = json!("00".repeat(32));
    assert_eq!(check(forged, u64::MAX)["status"], "invalid");
}
