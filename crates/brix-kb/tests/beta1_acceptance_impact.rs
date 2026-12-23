//! Beta 1 acceptance scenarios that need the library API: impact columns and
//! inventory coverage, checked-context projection, and what a kernel `Ok`
//! wrapper is worth.
mod oracle_ops_support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use brix_canon::{Canonical, Digest, Domain};
use brix_kb::world::categorical::PinnedStore;
use brix_kb::world::impact::classify::{
    ClaimEvaluator, ClaimKey, ClaimKind, Evaluated, Extractors, ReadView, ValueImpact,
};
use brix_kb::world::impact::delta::verify_delta;
use brix_kb::world::impact::transport::{
    impact, record_deps, verify_deps, ClaimRef, ClaimSource, Destination, EvidenceValidity,
    ImpactReport, Inventory, InventoryScope,
};
use brix_kb::world::transition_contract::{
    DepError, Meter, MeterLimits, Point, Ref, Run, WorldIds,
};
use brix_kb::world::transition_preview::proof_gate::instantiate::{
    self, FormulaInput, Judged, Tweak,
};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::wire::{GateBinding, Site};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Change, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{
    current_base, AttrType, Base, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::KernelAssumptionValidator;
use brix_kernel::{
    acceptance_in_context, check_gate_term, scalar_id, used_hypotheses, Budget, ExplicitTerm,
    ObjectTerm, Prop, Scalar, TermKind, UsedSet, Var, Verdict, GATE_PROFILE_V1, KERNEL_PROFILE_V1,
    KERNEL_PROP_SCHEMA_V1, NO_AXIOMS_PROFILE_V1, PROOF_REGIME_PROFILE_V1,
};
use brix_semantic::{
    encode_context_model_v2, validate_context_model_v2, ArtifactRefV2, CheckedContextV2,
    ContextDimensionsV2, ContextId, ContextModelV2, ContextResolverV2, ModelError, ModelLimits,
    PropositionId, ScenarioModeV2, TypedAssumptionV2,
};
use serde_json::json;

// ---------------------------------------------------------------------------
// Worlds
// ---------------------------------------------------------------------------

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "brix-acc-impact-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Dir {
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
fn row(r: &str, k: &str, f: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    (
        id(r, k),
        f.iter().map(|(a, b)| ((*a).into(), (*b).into())).collect(),
    )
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
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[], &[])),
            ("use".into(), rel(&[], &[("motif", "motif")])),
            ("grant".into(), rel(&["for_row"], &[])),
            ("note".into(), rel(&[], &[])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn policy(gates: BTreeMap<String, GateV2>) -> ProofPolicyV2 {
    let actions = schema()
        .relations
        .keys()
        .map(|r| {
            let remove = if r == "motif" && !gates.is_empty() {
                Grant::RequireProof
            } else {
                Grant::Permit
            };
            let a = RelationActions {
                add: Grant::Permit,
                remove,
                update: Grant::Permit,
            };
            (r.clone(), a)
        })
        .collect();
    ProofPolicyV2::new(schema(), actions, gates, vec![])
}
fn add(rows: Vec<(RowId, BTreeMap<String, String>)>) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.into_iter().collect(),
    }
}
fn publish(root: &std::path::Path, base: Base, rule: Rule, key: &str) -> v2::ApplyReceipt {
    let req = v2::preview_unit(root, base, vec![rule], key, Purpose::Direct, budget()).unwrap();
    v2::apply2(root, &req, budget()).unwrap()
}

// ---------------------------------------------------------------------------
// Claims: one per motif, its value is how many uses point at it
// ---------------------------------------------------------------------------

struct Uses {
    enumerable: bool,
}
impl ClaimEvaluator for Uses {
    fn kind(&self) -> ClaimKind {
        ClaimKind::Decision
    }
    fn identity(&self) -> Digest {
        Digest::from_bytes([9; 32])
    }
    fn enumerate(&self, rows: &Rows) -> Option<Vec<ClaimKey>> {
        self.enumerable.then(|| {
            rows.keys()
                .filter(|r| r.relation == "motif")
                .map(|r| key(&r.key))
                .collect()
        })
    }
    fn evaluate(&self, k: &ClaimKey, view: &mut ReadView<'_>) -> Evaluated {
        if view.get("motif", &k.entity).is_none() {
            return Evaluated::Absent;
        }
        let n = view
            .incoming(
                "use",
                "motif",
                &k.entity,
                brix_kb::world::transition_contract::ReadMode::Aggregate,
            )
            .len();
        Evaluated::Value(Digest::of(Domain::Value, &n.to_be_bytes()))
    }
}
fn key(entity: &str) -> ClaimKey {
    ClaimKey {
        kind: ClaimKind::Decision,
        name: "uses".into(),
        entity: entity.into(),
        params: Digest::from_bytes([0; 32]),
    }
}
fn extractors(enumerable: bool) -> Extractors {
    let mut e = Extractors::new();
    e.register(Box::new(Uses { enumerable }));
    e
}

/// A provider's claim index and retained records.
#[derive(Default, Clone)]
struct Index {
    at: Vec<(Point, Inventory)>,
    blobs: BTreeMap<Ref, Vec<u8>>,
}
impl Index {
    fn retain(&mut self, rows: &Rows, at: Point) {
        let ex = extractors(true);
        let claims = Uses { enumerable: true }
            .enumerate(rows)
            .unwrap()
            .iter()
            .map(|k| {
                let r = record_deps(&ex, k, rows, &at).unwrap().unwrap();
                self.blobs.insert(r.reference, r.bytes);
                r.claim
            })
            .collect();
        let inventory = Inventory {
            scope: InventoryScope::RegisteredWorld,
            claims,
            complete: true,
            missing_scopes: BTreeSet::new(),
        };
        self.at.push((at, inventory));
    }
    /// Drop exactly one entry of the index at `at`.
    fn drop_entry(&mut self, at: &Point, entity: &str) {
        let claims = &mut self.at.iter_mut().find(|(p, _)| p == at).unwrap().1.claims;
        let before = claims.len();
        claims.retain(|c| c.key.entity != entity);
        assert_eq!(claims.len() + 1, before);
    }
    fn claim(&self, at: &Point, entity: &str) -> ClaimRef {
        let inventory = &self.at.iter().find(|(p, _)| p == at).unwrap().1;
        inventory
            .claims
            .iter()
            .find(|c| c.key.entity == entity)
            .unwrap()
            .clone()
    }
}
impl ClaimSource for Index {
    fn inventory(&self, at: &Point) -> Inventory {
        self.at
            .iter()
            .find(|(p, _)| p == at)
            .map(|(_, i)| i.clone())
            .unwrap_or(Inventory {
                scope: InventoryScope::RegisteredWorld,
                claims: Vec::new(),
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

fn meter() -> Meter {
    Meter::new(MeterLimits {
        work: 50_000_000,
        bytes: 50_000_000,
        rows: 1_000_000,
        ..MeterLimits::default()
    })
}
fn fin<T>(r: Result<Run<T>, DepError>) -> T {
    match r.unwrap() {
        Run::Finished(v) => v,
        Run::Unfinished(_) => panic!("unfinished"),
    }
}

/// Three motifs at `p`; `q` adds one row no claim reads. `index` is complete
/// at `p`; destination records are retained too only when asked.
struct Impacted {
    _dir: Dir,
    store: PinnedStore,
    p: Point,
    q: Point,
    pins: (Base, Base),
    index: Index,
}
impl Impacted {
    fn new() -> Self {
        let dir = Dir::new();
        let root = dir.0.join("world");
        let genesis = v2::init(&root, "w", &policy(BTreeMap::new())).unwrap();
        let rows = vec![
            row("motif", "a", &[]),
            row("motif", "b", &[]),
            row("motif", "c", &[]),
            row("use", "u1", &[("motif", "a")]),
        ];
        let p = publish(&root, genesis, add(rows.clone()), "seed")
            .edge
            .child;
        let q = publish(&root, p, add(vec![row("note", "n", &[])]), "note")
            .edge
            .child;
        let (store, _) = PinnedStore::open_proof_world(&root).unwrap();
        let rows: Rows = rows.into_iter().collect();
        let mut index = Index::default();
        index.retain(&rows, Point::Published(p));
        let mut at_q = rows;
        at_q.extend([row("note", "n", &[])]);
        index.retain(&at_q, Point::Published(q));
        Self {
            _dir: dir,
            store,
            p: Point::Published(p),
            q: Point::Published(q),
            pins: (p, q),
            index,
        }
    }
    /// The destination index lists its claims but holds no evidence: nothing
    /// has been checked at `q` yet.
    fn unchecked_destination(&mut self) {
        let q = self.q.clone();
        let inventory = &mut self.index.at.iter_mut().find(|(p, _)| *p == q).unwrap().1;
        inventory.claims.iter_mut().for_each(|c| c.evidence = None);
    }
    fn report(&self, ex: &Extractors, index: &Index, scope: &InventoryScope) -> ImpactReport {
        let delta = fin(verify_delta(
            &self.store,
            self.pins.0,
            self.pins.1,
            &mut meter(),
        ));
        fin(impact(&self.store, ex, &delta, index, scope, &mut meter()))
    }
}
const REGISTERED: InventoryScope = InventoryScope::RegisteredWorld;

#[test]
fn stable_values_library_report_keeps_the_source_only_receipt() {
    let mut w = Impacted::new();
    w.unchecked_destination();
    let ex = extractors(true);
    let report = w.report(&ex, &w.index, &REGISTERED);
    let summary = report.summary();
    assert!(summary.before_complete && summary.after_complete);
    assert!(summary.registry_wide && summary.all_stable);
    assert_eq!(report.claims.len(), 3);
    for c in &report.claims {
        assert_eq!(c.value_impact, ValueImpact::Stable);
        assert_eq!(
            c.receipt_valid_at,
            EvidenceValidity::ExactPin { value: w.pins.0 }
        );
        assert_eq!(
            c.destination,
            Destination::Pending {
                reason: "destination_check_required".into()
            }
        );
    }
    // The historical receipt verifies at p and fails at q.
    let claim = w.index.claim(&w.p, "a");
    let record = claim.evidence.clone().unwrap();
    fin(verify_deps(
        &w.store,
        &ex,
        &w.index,
        &claim,
        &record,
        &mut meter(),
    ));
    let moved = ClaimRef {
        origin: w.q.clone(),
        ..claim
    };
    let refused = verify_deps(&w.store, &ex, &w.index, &moved, &record, &mut meter());
    assert!(
        matches!(&refused, Err(DepError::Invalid { reason })
            if reason == "record diverges from independent extraction"),
        "{refused:?}"
    );
}

/// F6: "A missing index entry therefore yields a named missing scope or a
/// recovered member."
#[test]
fn missing_claim_index_entry_reports_coverage_gap() {
    let w = Impacted::new();
    let ex = extractors(true);
    // Control: the complete index.
    let full = w.report(&ex, &w.index, &REGISTERED).summary();
    assert!(full.all_stable && full.stable == 3, "{full:?}");

    let explicit = InventoryScope::Explicit {
        keys: ["a", "b", "c"].into_iter().map(key).collect(),
    };
    for scope in [REGISTERED, explicit] {
        // Dropped at the source: the member is recovered from the registry,
        // without evidence, and so it is never Stable.
        let mut index = w.index.clone();
        index.drop_entry(&w.p, "b");
        let r = w.report(&ex, &index, &scope);
        let b = r.claims.iter().find(|c| c.key.entity == "b").unwrap();
        assert!(b.before.as_ref().is_some_and(|c| c.evidence.is_none()));
        assert_eq!(b.value_impact, ValueImpact::unknown("missing_deps"));
        assert_eq!(b.receipt_valid_at, EvidenceValidity::None);
        assert!(b.source_grade.is_none());
        let s = r.summary();
        assert_eq!((s.before_claims, s.stable, s.unknown), (3, 2, 1), "{s:?}");
        assert!(!s.all_stable, "{s:?}");

        // Dropped at the destination: recovered, and nothing is claimed there.
        let mut index = w.index.clone();
        index.drop_entry(&w.q, "b");
        let r = w.report(&ex, &index, &scope);
        let b = r.claims.iter().find(|c| c.key.entity == "b").unwrap();
        assert!(b.after.as_ref().is_some_and(|c| c.evidence.is_none()));
        assert_eq!(
            b.destination,
            Destination::Pending {
                reason: "destination_check_required".into()
            }
        );
    }

    // A registry that cannot enumerate cannot recover the member: the gap is
    // named and the inventory is not complete.
    let partial = extractors(false);
    let mut index = w.index.clone();
    index.drop_entry(&w.p, "b");
    index.drop_entry(&w.q, "b");
    let r = w.report(&partial, &index, &REGISTERED);
    for inventory in [&r.before_inventory, &r.after_inventory] {
        assert!(!inventory.complete, "{inventory:?}");
        assert!(inventory
            .missing_scopes
            .contains("kind_not_enumerable:decision"));
    }
    assert!(r.claims.iter().all(|c| c.key.entity != "b"));
    let s = r.summary();
    assert!(!s.all_stable && !s.registry_wide, "{s:?}");
    assert!(!s.missing_scopes.is_empty());
}

// ---------------------------------------------------------------------------
// Used hypotheses against a checked context
// ---------------------------------------------------------------------------

struct NoStore;
impl ContextResolverV2 for NoStore {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }
    fn artifact_bytes(&self, _: &ArtifactRefV2) -> Option<Vec<u8>> {
        None
    }
}

fn dimensions() -> ContextDimensionsV2 {
    ContextDimensionsV2 {
        parent: None,
        program: None,
        world: None,
        namespace: "n".into(),
        tenant: "t".into(),
        principal: "p".into(),
        capability_view: "c".into(),
        scenario_mode: ScenarioModeV2::Production,
        branch: None,
        valid_time_start: 1,
        valid_time_end: 9,
        transaction_time: None,
        correction_time: None,
        simulation_time: None,
        observation_profile: "obs@1".into(),
        redaction_profile: "redact@1".into(),
        kernel_profile: KERNEL_PROFILE_V1.into(),
        regime_profile: PROOF_REGIME_PROFILE_V1.into(),
        axiom_profile: NO_AXIOMS_PROFILE_V1.into(),
        validity_start: 1,
        validity_end: 9,
        step_budget: 1000,
        depth_budget: 100,
    }
}
fn atom(n: &str) -> Prop {
    Prop::Atom(PropositionId::from_canon(n.as_bytes()))
}
fn gamma(entries: &[(&str, Prop)]) -> CheckedContextV2 {
    let assumptions = entries
        .iter()
        .map(|(name, prop)| TypedAssumptionV2 {
            name: (*name).into(),
            schema: KERNEL_PROP_SCHEMA_V1.into(),
            canonical_value: prop.canon_bytes(),
        })
        .collect();
    let model = ContextModelV2::new(dimensions(), assumptions).unwrap();
    validate_context_model_v2(
        &encode_context_model_v2(&model),
        model.id(),
        model.dimensions(),
        ModelLimits::default(),
        &NoStore,
        &KernelAssumptionValidator,
    )
    .unwrap()
}
fn accepted(context: &CheckedContextV2, prop: &Prop, term: &TermKind) -> bool {
    let model = context.model();
    let result = acceptance_in_context(
        &encode_context_model_v2(model),
        context.id(),
        model.dimensions(),
        ScenarioModeV2::Production,
        ModelLimits::default(),
        &NoStore,
        prop,
        &ExplicitTerm::new(context.id(), term.clone()),
        Budget::new(1000, 100),
    )
    .unwrap();
    matches!(result.verdict(), Verdict::Accepted(_))
}
/// Project `context` to what `term` uses. An escaping positional reference
/// needs every assumption.
fn project(context: &CheckedContextV2, term: &TermKind) -> (CheckedContextV2, BTreeSet<String>) {
    let names = match used_hypotheses(&ExplicitTerm::new(context.id(), term.clone())) {
        UsedSet::Named(names) => names,
        UsedSet::All => context.assumptions_in_scope().into_keys().collect(),
    };
    let (projected, receipt) = context
        .project_assumptions(
            &names,
            ModelLimits::default(),
            &NoStore,
            &KernelAssumptionValidator,
        )
        .unwrap();
    assert_eq!(receipt.source(), context.id());
    assert_eq!(receipt.destination(), projected.id());
    (projected, names)
}
fn hyp(name: &str) -> Box<TermKind> {
    Box::new(TermKind::Hyp(Var::Named(name.into())))
}

#[test]
fn case_binders_and_escaping_index_use_checked_gamma() {
    let (a, extra) = (atom("A"), atom("E"));
    let context = gamma(&[
        (
            "choice",
            Prop::Sum(Box::new(a.clone()), Box::new(a.clone())),
        ),
        ("extra", extra.clone()),
        ("spare", atom("S")),
    ]);
    let prop = Prop::Prod(Box::new(a.clone()), Box::new(extra.clone()));
    let arm = |x: &str| {
        Box::new(TermKind::Pair {
            fst: hyp(x),
            snd: hyp("extra"),
        })
    };
    let case = TermKind::Case {
        discriminant: hyp("choice"),
        left_var: Some("left".into()),
        left_body: arm("left"),
        right_var: Some("right".into()),
        right_body: arm("right"),
    };
    assert!(accepted(&context, &prop, &case), "control in the whole Γ");
    let (projected, names) = project(&context, &case);
    assert_eq!(names, BTreeSet::from(["choice".into(), "extra".into()]));
    assert_eq!(projected.assumptions_in_scope().len(), 2);
    assert!(accepted(&projected, &prop, &case), "recheck in projected Γ");
    // Losing a used assumption is caught by the recheck.
    let (short, _) = project(&context, &hyp("choice"));
    assert!(!accepted(&short, &prop, &case));
    // A name that the checked Γ does not bind cannot be projected.
    assert_eq!(
        context
            .project_assumptions(
                &BTreeSet::from(["right".into()]),
                ModelLimits::default(),
                &NoStore,
                &KernelAssumptionValidator,
            )
            .unwrap_err(),
        ModelError::MissingUsedAssumption("right".into())
    );

    // An escaping index depends on the order of the whole Γ.
    let props = [atom("first"), atom("second"), atom("third")];
    let ordered = gamma(&[
        ("a", props[0].clone()),
        ("b", props[1].clone()),
        ("c", props[2].clone()),
    ]);
    let index = TermKind::Hyp(Var::Index(2));
    let proved: Vec<&Prop> = props
        .iter()
        .filter(|p| accepted(&ordered, p, &index))
        .collect();
    assert_eq!(proved.len(), 1, "the index names one assumption");
    let (whole, names) = project(&ordered, &index);
    assert_eq!(names.len(), 3);
    assert_eq!(whole.assumptions_in_scope(), ordered.assumptions_in_scope());
    assert!(accepted(&whole, proved[0], &index));
    let (dropped, _) = project(&ordered, &hyp("a"));
    assert!(!accepted(&dropped, proved[0], &index));
}

// ---------------------------------------------------------------------------
// A kernel `Ok` wrapper is not positive evidence
// ---------------------------------------------------------------------------

fn limits() -> ProofLimits {
    ProofLimits {
        nodes: 4096,
        extent_rows: 256,
        bytes: 65536,
        steps: 100_000,
        depth: 64,
    }
}
fn digest(n: u8) -> Digest {
    Digest::from_bytes([n; 32])
}
fn binding(formula: &Formula) -> GateBinding {
    GateBinding {
        ids: WorldIds {
            schema: schema().digest().unwrap(),
            policy: digest(8),
            program: digest(7),
            profile: digest(6),
        },
        parent: Base {
            manifest_digest: digest(1),
            revision_seq: 1,
            revision_digest: digest(2),
        },
        request: digest(9),
        site: Site::Step { index: 0 },
        site_before: digest(10),
        site_after: digest(11),
        unit_result: digest(12),
        action: None,
        subject: Some(id("motif", "m1")),
        gate: "g".into(),
        role: ProofGateRole::Authorization,
        gate_program: instantiate::formula_digest(formula).unwrap(),
    }
}

/// One formula grounded over one set of rows.
struct Case {
    schema: Schema,
    formula: Formula,
    binding: GateBinding,
    rows: Rows,
    /// Kept so that a failing assertion can name the case.
    label: &'static str,
}
impl Case {
    fn new(label: &'static str, formula: Formula, rows: Rows) -> Self {
        Self {
            schema: schema(),
            binding: binding(&formula),
            formula,
            rows,
            label,
        }
    }
    fn input(&self) -> FormulaInput<'_> {
        FormulaInput {
            schema: &self.schema,
            binding: &self.binding,
            formula: &self.formula,
            limits: limits(),
            rows: &self.rows,
        }
    }
    fn judge(&self) -> Result<Judged, PreviewError> {
        instantiate::judge(&self.input(), &mut budget())
    }
    fn tweaked(&self, tweak: &Tweak) -> Result<Judged, PreviewError> {
        instantiate::judge_with(&self.input(), &mut budget(), tweak)
    }
    fn verify(&self, j: &Judged) -> Result<(), PreviewError> {
        instantiate::verify(&self.input(), &j.proof, &j.locus, &j.reads, &mut budget())
    }
    /// The oracle's own truth value, or `None` when it cannot resolve it.
    fn oracle(&self) -> Option<bool> {
        let gate = json!({
            "schema": serde_json::to_value(&self.schema).unwrap(),
            "formula": serde_json::to_value(&self.formula).unwrap(),
            "subject": {"relation": "motif", "key": "m1"},
        });
        let (answer, _) = oracle_ops_support::oracle(
            "gate",
            &[
                ("gate", "brix.oracle.gate@1", gate),
                (
                    "rows",
                    "brix.oracle.rows@1",
                    oracle_ops_support::rows_json(&self.rows),
                ),
            ],
        );
        if answer["status"] != "completed" {
            assert_eq!(answer["status"], "refused", "{}: {answer}", self.label);
            return None;
        }
        match oracle_ops_support::result_of(&answer)["verdict"].as_str() {
            Some("satisfied") => Some(true),
            Some("violated") => Some(false),
            other => panic!("{}: verdict {other:?}", self.label),
        }
    }
    /// Production and oracle agree, and the honest evidence replays.
    fn honest(&self, truth: bool) -> Judged {
        let j = self.judge().unwrap();
        assert_eq!(j.holds(), truth, "{}", self.label);
        assert_eq!(j.proof.grade.is_some(), truth, "{}", self.label);
        assert_eq!(self.oracle(), Some(truth), "{}", self.label);
        self.verify(&j).unwrap();
        j
    }
}

fn bound(var: &str, field: &str) -> PropTerm {
    PropTerm::Field {
        var: VarRef::Bound { name: var.into() },
        arrows: vec![],
        field: field.into(),
    }
}
fn eq(lhs: PropTerm, rhs: PropTerm) -> Formula {
    Formula::Cmp {
        op: PropOp::Eq,
        lhs,
        rhs,
    }
}
fn uses() -> Scope {
    Scope::Incoming {
        relation: "use".into(),
        arrow: "motif".into(),
        target: VarRef::Subject,
    }
}
fn forall(var: &str, scope: Scope, body: Formula) -> Formula {
    Formula::ForAll {
        var: var.into(),
        scope,
        body: Box::new(body),
    }
}
fn exists(var: &str, scope: Scope, body: Formula) -> Formula {
    Formula::Exists {
        var: var.into(),
        scope,
        body: Box::new(body),
    }
}
fn kernel_rows(rows: &[(RowId, BTreeMap<String, String>)]) -> Rows {
    let mut out: Rows = [row("motif", "m1", &[])].into_iter().collect();
    out.extend(rows.iter().cloned());
    out
}

fn assert_refused(result: Result<(), PreviewError>, what: &str) {
    assert!(
        matches!(result, Err(PreviewError::InvalidRecord)),
        "{what}: {result:?}"
    );
}

/// Rebuild the gate context from the F4 fields, without the production helper.
fn rebuilt_context(b: &GateBinding) -> (ContextModelV2, Artifacts) {
    let a = |kind: &str, bytes: Vec<u8>| {
        let r = ArtifactRefV2 {
            kind: kind.into(),
            digest: Digest::of(Domain::Value, &bytes),
        };
        (r, bytes)
    };
    let artifacts = Artifacts(vec![
        a(instantiate::PROGRAM_KIND, instantiate::program_bytes(b)),
        a(instantiate::BINDING_KIND, instantiate::binding_bytes(b)),
    ]);
    let d = "brix.world.transition";
    let model = ContextModelV2::new(
        ContextDimensionsV2 {
            parent: None,
            program: Some(artifacts.0[0].0.clone()),
            world: Some(artifacts.0[1].0.clone()),
            namespace: d.into(),
            tenant: d.into(),
            principal: d.into(),
            capability_view: d.into(),
            scenario_mode: ScenarioModeV2::Production,
            branch: None,
            valid_time_start: 0,
            valid_time_end: u64::MAX,
            transaction_time: None,
            correction_time: None,
            simulation_time: None,
            observation_profile: d.into(),
            redaction_profile: d.into(),
            kernel_profile: GATE_PROFILE_V1.into(),
            regime_profile: PROOF_REGIME_PROFILE_V1.into(),
            axiom_profile: NO_AXIOMS_PROFILE_V1.into(),
            validity_start: 0,
            validity_end: u64::MAX,
            step_budget: limits().steps,
            depth_budget: u64::from(limits().depth),
        },
        Vec::new(),
    )
    .unwrap();
    (model, artifacts)
}
struct Artifacts(Vec<(ArtifactRefV2, Vec<u8>)>);
impl ContextResolverV2 for Artifacts {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }
    fn artifact_bytes(&self, r: &ArtifactRefV2) -> Option<Vec<u8>> {
        self.0.iter().find(|(a, _)| a == r).map(|(_, b)| b.clone())
    }
}

#[test]
fn kernel_ok_wrapper_is_not_positive_evidence_full() {
    let two_uses = kernel_rows(&[
        row("use", "u1", &[("motif", "m1")]),
        row("use", "u2", &[("motif", "m1")]),
        row("grant", "g1", &[("for_row", "u1")]),
        row("grant", "g2", &[("for_row", "u2")]),
    ]);

    // The inner verdict, not `Ok`, is the answer.
    let correct = forall(
        "u",
        uses(),
        exists(
            "g",
            Scope::All {
                relation: "grant".into(),
            },
            eq(bound("g", "for_row"), bound("u", "id")),
        ),
    );
    let granted = Case::new("per-use grant", correct, two_uses.clone());
    let honest = granted.honest(true);
    let (model, artifacts) = rebuilt_context(&granted.binding);
    assert_eq!(model.id().digest(), honest.proof.context_id);
    let wrong_prop = atom("brix.kernel.gate.bot@1");
    let wrong_term = ExplicitTerm::new(
        model.id(),
        TermKind::Refl(ObjectTerm::Const(PropositionId::from_canon(b"x"))),
    );
    for (steps, exhausted) in [(1000, false), (0, true)] {
        let wrapper = check_gate_term(
            &encode_context_model_v2(&model),
            model.id(),
            model.dimensions(),
            &wrong_prop,
            &wrong_term,
            &artifacts,
            Budget::new(steps, 64),
        )
        .expect("the wrapper itself is Ok");
        match wrapper.verdict() {
            Verdict::ResourceExhausted(_) => assert!(exhausted),
            Verdict::Accepted(_) => panic!("accepted a false proposition"),
            _ => assert!(!exhausted),
        }
    }
    assert!(matches!(
        granted.tweaked(&Tweak {
            term: Some(wrong_term.kind.clone()),
            ..Default::default()
        }),
        Err(PreviewError::InvalidRecord)
    ));
    assert!(matches!(
        granted.tweaked(&Tweak {
            kernel_steps: Some(0),
            ..Default::default()
        }),
        Err(PreviewError::GateInconclusive { .. })
    ));

    // A wrong quantified binder: the body reads the outer variable where the
    // inner one is meant, or a variable nothing binds.
    let outer = forall(
        "u",
        uses(),
        exists(
            "g",
            Scope::All {
                relation: "grant".into(),
            },
            eq(bound("u", "motif"), bound("u", "id")),
        ),
    );
    let outer = Case::new("outer binder", outer, two_uses.clone());
    outer.honest(false);
    assert_refused(outer.verify(&honest), "evidence of the correct binder");
    // One witness per use: the first grant for `u1`, the second for `u2`.
    let correct_term = TermKind::Pair {
        fst: Box::new(TermKind::Inl(Box::new(refl("u1")))),
        snd: Box::new(TermKind::Inr(Box::new(refl("u2")))),
    };
    assert_eq!(
        term_hex(&granted, correct_term.clone()),
        honest.proof.term_hex
    );
    assert!(matches!(
        outer.tweaked(&Tweak {
            term: Some(correct_term),
            ..Default::default()
        }),
        Err(PreviewError::InvalidRecord)
    ));
    let unbound = forall("u", uses(), eq(bound("h", "for_row"), bound("u", "id")));
    let unbound = Case::new("unbound binder", unbound, two_uses.clone());
    assert!(matches!(
        unbound.judge(),
        Err(PreviewError::GateInconclusive { .. })
    ));
    assert_eq!(unbound.oracle(), None);

    // Empty against singleton extent.
    let empty = kernel_rows(&[]);
    let one = kernel_rows(&[row("use", "u1", &[("motif", "m1")])]);
    for (label, formula, on_empty) in [
        ("forall", forall("u", uses(), Formula::False), true),
        ("exists", exists("u", uses(), Formula::True), false),
    ] {
        let at_empty = Case::new(label, formula.clone(), empty.clone());
        let at_one = Case::new(label, formula, one.clone());
        let from_empty = at_empty.honest(on_empty);
        let from_one = at_one.honest(!on_empty);
        assert_refused(at_one.verify(&from_empty), "empty-extent evidence");
        assert_refused(at_empty.verify(&from_one), "singleton evidence");
        // Both judgments prove the same trivial proposition, so the kernel's
        // acceptance cannot tell them apart; polarity and reads must.
        assert_eq!(
            from_empty.proof.proposition_id,
            from_one.proof.proposition_id
        );
        assert_ne!(from_empty.proof.polarity, from_one.proof.polarity);
    }

    // Two identical true disjuncts: the other branch is a proof the kernel
    // accepts, but it is not the evidence of this gate.
    let leaf = eq(
        PropTerm::Field {
            var: VarRef::Subject,
            arrows: vec![],
            field: "id".into(),
        },
        PropTerm::Field {
            var: VarRef::Subject,
            arrows: vec![],
            field: "id".into(),
        },
    );
    let either = Formula::Or {
        a: Box::new(leaf.clone()),
        b: Box::new(leaf),
    };
    let either = Case::new("identical disjuncts", either, empty.clone());
    let left = either.honest(true);
    let proof = Box::new(refl("m1"));
    assert_eq!(
        term_hex(&either, TermKind::Inl(proof.clone())),
        left.proof.term_hex
    );
    let right = either
        .tweaked(&Tweak {
            term: Some(TermKind::Inr(proof)),
            ..Default::default()
        })
        .expect("the kernel accepts the right branch too");
    assert_eq!(right.proof.proposition_id, left.proof.proposition_id);
    assert_ne!(right.proof.term_hex, left.proof.term_hex);
    assert_refused(either.verify(&right), "right-branch proof");

    // A rehashed context that the kernel may accept, but that is not this
    // gate's context.
    let mut role = granted.binding.clone();
    role.role = ProofGateRole::Integrity;
    let mut program = granted.binding.clone();
    program.gate_program = digest(3);
    let mut subject = granted.binding.clone();
    subject.subject = Some(id("motif", "m2"));
    let with_binding = |b: GateBinding| Tweak {
        binding: Some(b),
        ..Default::default()
    };
    for (name, tweak) in [
        (
            "nonempty Γ",
            Tweak {
                assumptions: vec![TypedAssumptionV2 {
                    name: "a".into(),
                    schema: KERNEL_PROP_SCHEMA_V1.into(),
                    canonical_value: atom("a").canon_bytes(),
                }],
                ..Default::default()
            },
        ),
        (
            "step budget",
            Tweak {
                step_budget: Some(limits().steps - 1),
                ..Default::default()
            },
        ),
        (
            "depth budget",
            Tweak {
                depth_budget: Some(u64::from(limits().depth) - 1),
                ..Default::default()
            },
        ),
        ("role", with_binding(role)),
        ("program", with_binding(program)),
        ("subject", with_binding(subject)),
    ] {
        match granted.tweaked(&tweak) {
            Err(PreviewError::InvalidRecord) => {}
            Err(e) => panic!("{name}: {e:?}"),
            Ok(forged) => assert_refused(granted.verify(&forged), name),
        }
    }

    // A real authorized edge passes and replays; altered forms of it are
    // refused and HEAD does not move.
    let dir = Dir::new();
    let root = dir.0.join("world");
    let authorized = exists(
        "g",
        Scope::All {
            relation: "grant".into(),
        },
        eq(
            bound("g", "for_row"),
            PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        ),
    );
    let gate = GateV2::kernel(
        GateOn::Row {
            relation: "motif".into(),
            change: Change::Remove,
        },
        ProofGateRole::Authorization,
        authorized,
        limits(),
    );
    // A grant row is a state precondition here, so the seed may write it.
    let policy =
        policy(BTreeMap::from([("g".into(), gate)])).with_preconditions(vec!["grant".into()]);
    let genesis = v2::init(&root, "w", &policy).unwrap();
    let seeded = publish(
        &root,
        genesis,
        add(vec![
            row("motif", "m1", &[]),
            row("grant", "g1", &[("for_row", "m1")]),
        ]),
        "seed",
    );
    let removal = Rule {
        left: [row("motif", "m1", &[])].into_iter().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let edge = publish(&root, seeded.edge.child, removal, "remove").edge;
    v2::verify_edge(&root, &edge, budget()).unwrap();
    let head = current_base(&root).unwrap();
    for (name, alter) in [("request", 0), ("record", 1), ("result", 2), ("parent", 3)] {
        let mut forged = edge.clone();
        match alter {
            0 => forged.request = digest(5),
            1 => forged.record = digest(5),
            2 => forged.result = digest(5),
            _ => forged.parent = genesis,
        }
        assert!(
            v2::verify_edge(&root, &forged, budget()).is_err(),
            "{name} altered"
        );
        assert_eq!(current_base(&root).unwrap(), head);
    }
}

/// The canonical proof of a true string equality.
fn refl(value: &str) -> TermKind {
    TermKind::Refl(ObjectTerm::Const(
        scalar_id(&Scalar::Str(value.into())).unwrap(),
    ))
}
/// The retained encoding of `kind` in the context of `case`.
fn term_hex(case: &Case, kind: TermKind) -> String {
    ExplicitTerm::new(rebuilt_context(&case.binding).0.id(), kind)
        .canon_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// F6: source-only receipts, pending destinations and newly established
/// evidence are counted separately.
#[test]
fn summary_counts_receipts_pending_and_new_evidence_separately() {
    let mut w = Impacted::new();
    let ex = extractors(true);
    let columns = |s: brix_kb::world::impact::transport::ImpactSummary| {
        (
            s.source_only_receipts,
            s.pending_destinations,
            s.newly_established,
        )
    };
    // Control: evidence retained and verified at both ends.
    let checked = w.report(&ex, &w.index, &REGISTERED).summary();
    assert_eq!(columns(checked), (0, 0, 3));
    w.unchecked_destination();
    let unchecked = w.report(&ex, &w.index, &REGISTERED).summary();
    assert_eq!(columns(unchecked), (3, 3, 0));
}
