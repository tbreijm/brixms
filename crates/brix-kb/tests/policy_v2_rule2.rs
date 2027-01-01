//! Policy @2 carries real in-place updates (`Rule2` steps) next to the legacy
//! delete+add step form. Public-API view, including a fresh-process replay.
use brix_kb::world::categorical::chase::{ReadOnlySpec, ReadOnlyTgd};
use brix_kb::world::categorical::Catalogue;
use brix_kb::world::transition_contract::{Atom, Const, Pattern, Row, Rule2, Term};
use brix_kb::world::transition_preview::proof_gate::prop::{
    Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use brix_kb::world::transition_preview::proof_gate::wire::{GateEvidence, Site};
use brix_kb::world::transition_preview::proof_gate::ProofGateRole;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, ApplyError, Change, FailureKind, GateOn, GateV2, Grant, ProofPolicyV2, Purpose, RecordV2,
    RelationActions, StepDto, UnitRequest,
};
use brix_kb::world::transition_preview::{
    AttrType, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use brix_kernel::Budget;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD_ROOT: &str = "BRIX_RULE2_ROOT";
const CHILD_EDGE: &str = "BRIX_RULE2_EDGE";

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn schema() -> Schema {
    Schema {
        relations: BTreeMap::from([
            (
                "motif".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::from([("label".into(), AttrType::Str)]),
                    arrows: BTreeMap::new(),
                },
            ),
            (
                "use".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::new(),
                    arrows: BTreeMap::from([("motif".into(), "motif".into())]),
                },
            ),
            (
                "grant".into(),
                Relation {
                    key_field: "id".into(),
                    attributes: BTreeMap::from([("for_motif".into(), AttrType::Str)]),
                    arrows: BTreeMap::new(),
                },
            ),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    }
}
fn id(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}
fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    (
        id(relation, key),
        fields
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
    )
}
fn add(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.iter().cloned().collect(),
    }
}
fn del(rows: &[(RowId, BTreeMap<String, String>)]) -> Rule {
    Rule {
        left: rows.iter().cloned().collect(),
        interface: Rows::new(),
        right: Rows::new(),
    }
}
/// Same-key in-place update of motif `m1` from label `a` to `b`.
fn update_m1(from: &str, to: &str) -> StepDto {
    let r = |label: Option<&str>| Row {
        id: id("motif", "m1"),
        fields: label
            .map(|l| BTreeMap::from([("label".to_owned(), l.to_owned())]))
            .unwrap_or_default(),
    };
    StepDto::Rule2(Rule2 {
        left: vec![r(Some(from))],
        interface: vec![r(None)],
        right: vec![r(Some(to))],
    })
}
fn actions(add: Grant, remove: Grant, update: Grant) -> BTreeMap<String, RelationActions> {
    let all = |g| RelationActions {
        add: g,
        remove: g,
        update: g,
    };
    BTreeMap::from([
        (
            "motif".into(),
            RelationActions {
                add,
                remove,
                update,
            },
        ),
        ("use".into(), all(Grant::Permit)),
        ("grant".into(), all(Grant::Permit)),
    ])
}
fn granted() -> Formula {
    Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "g".into() },
                arrows: vec![],
                field: "for_motif".into(),
            },
            rhs: PropTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "id".into(),
            },
        }),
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
fn world(
    name: &str,
    policy: &ProofPolicyV2,
) -> (PathBuf, PathBuf, brix_kb::world::transition_preview::Base) {
    let dir = std::env::temp_dir().join(format!("brix-rule2-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let root = dir.join("world");
    let base = v2::init(&root, "w", policy).unwrap();
    let seed = v2::preview_unit(
        &root,
        base,
        vec![add(&[
            row("motif", "m1", &[("label", "a")]),
            row("use", "u1", &[("motif", "m1")]),
        ])],
        "seed",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let base = v2::apply2(&root, &seed, budget()).unwrap().edge.child;
    (dir, root, base)
}
#[test]
fn fresh_process_rule2_replay_helper() {
    let (Ok(root), Ok(edge)) = (std::env::var(CHILD_ROOT), std::env::var(CHILD_EDGE)) else {
        return;
    };
    let edge: v2::Edge = serde_json::from_slice(&fs::read(edge).unwrap()).unwrap();
    v2::verify_edge(Path::new(&root), &edge, budget()).unwrap();
    println!("RULE2_CHILD_REPLAY_OK");
}

#[test]
fn same_key_update_through_policy_v2_keeps_incoming_references() {
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Deny, Grant::RequireProof),
        BTreeMap::from([(
            "update-needs-grant".into(),
            GateV2::kernel(
                GateOn::Row {
                    relation: "motif".into(),
                    change: Change::Update,
                },
                ProofGateRole::Authorization,
                granted(),
                limits(),
            ),
        )]),
        vec![],
    );
    let (dir, root, base) = world("keep", &policy);
    // No grant at the parent: the in-place update is refused, HEAD unchanged.
    let head = fs::read(root.join("HEAD")).unwrap();
    let early = v2::unchecked_steps(
        &root,
        base,
        vec![update_m1("a", "b")],
        "early",
        Purpose::Direct,
    )
    .unwrap();
    let ApplyError::Refused(refusal) = v2::apply2(&root, &early, budget()).unwrap_err() else {
        panic!()
    };
    assert_eq!(refusal.kind, FailureKind::ProofViolated);
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    // Grant, then the update commits in place: the referencing `use` survives.
    // The credential is issued by the owner entry point (C-1 l.95-99).
    let g = v2::issue_credentials(
        &root,
        base,
        vec![add(&[row("grant", "g1", &[("for_motif", "m1")])])],
        "grant",
        budget(),
    )
    .unwrap();
    let req = v2::preview_steps(
        &root,
        g.child,
        vec![update_m1("a", "b")],
        "update",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    // The legacy lowering of the same change dangles the referencing child.
    assert!(v2::unchecked_request(
        &root,
        g.child,
        vec![
            del(&[row("motif", "m1", &[("label", "a")])]),
            add(&[row("motif", "m1", &[("label", "b")])])
        ],
        "lowered",
        Purpose::Direct
    )
    .is_err());
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    // The retained record is the Rule2 form, judged as an Update at the parent.
    let bytes = fs::read(
        root.join("revisions")
            .join(format!("{}.transition", receipt.edge.child.revision_seq)),
    )
    .unwrap();
    let record = RecordV2::from_json(&bytes).unwrap();
    assert!(matches!(record.request.steps[0], StepDto::Rule2(_)));
    let report = &record.sites[0].reports[0];
    assert_eq!(report.target.site, Site::Step { index: 0 });
    assert_eq!(
        report.target.action.as_ref().unwrap().change,
        Change::Update
    );
    assert!(matches!(report.evidence, GateEvidence::Kernel { .. }));
    assert!(report.is_positive());
    assert_eq!(
        UnitRequest::from_json(&serde_json::to_vec(&record.request).unwrap()).unwrap(),
        record.request
    );
    // Fresh process.
    let edge_path = dir.join("edge.json");
    fs::write(&edge_path, serde_json::to_vec(&receipt.edge).unwrap()).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("fresh_process_rule2_replay_helper")
        .arg("--nocapture")
        .env(CHILD_ROOT, &root)
        .env(CHILD_EDGE, &edge_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("RULE2_CHILD_REPLAY_OK"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_grant_authorizes_only_the_in_place_update_not_remove_plus_add() {
    // Update permitted; Remove denied. The in-place update commits; the
    // delete+add lowering needs Remove and is refused at its first step.
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Deny, Grant::Permit),
        BTreeMap::new(),
        vec![],
    );
    let (dir, root, base) = world("grants", &policy);
    let lowered = v2::preview_unit(
        &root,
        base,
        vec![
            del(&[row("motif", "m1", &[("label", "a")])]),
            add(&[row("motif", "m1", &[("label", "b")])]),
        ],
        "lowered",
        Purpose::Direct,
        budget(),
    );
    assert!(lowered.is_err(), "{lowered:?}");
    let req = v2::preview_steps(
        &root,
        base,
        vec![update_m1("a", "b")],
        "inplace",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    let _ = fs::remove_dir_all(&dir);

    // Update denied: the in-place step is refused as policy denial.
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit, Grant::Deny),
        BTreeMap::new(),
        vec![],
    );
    let (dir, root, base) = world("denied", &policy);
    let denied = v2::preview_steps(
        &root,
        base,
        vec![update_m1("a", "b")],
        "inplace",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(denied, Err(PreviewError::PolicyDenied { .. })),
        "{denied:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_step_form_keeps_its_wire_bytes_and_still_replays() {
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit, Grant::Permit),
        BTreeMap::new(),
        vec![],
    );
    let (dir, root, base) = world("legacy", &policy);
    let req = v2::preview_unit(
        &root,
        base,
        vec![add(&[row("motif", "m2", &[("label", "z")])])],
        "legacy",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    assert!(matches!(req.steps[0], StepDto::Rule(_)));
    let step = serde_json::to_value(&req.steps[0]).unwrap();
    assert!(step.get("form").is_none(), "legacy bytes carry no form tag");
    assert!(step.get("left").is_some());
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Net, Finish and denial coverage for Rule2 steps
// ---------------------------------------------------------------------------

/// Rule2 same-key label update of `m1`.
fn relabel(from: &str, to: &str) -> StepDto {
    update_m1(from, to)
}
fn add_grant_step() -> StepDto {
    StepDto::Rule2(Rule2 {
        left: vec![],
        interface: vec![],
        right: vec![Row {
            id: id("grant", "g1"),
            fields: BTreeMap::from([("for_motif".to_owned(), "m1".to_owned())]),
        }],
    })
}
fn all_motifs(op: PropOp, label: &str) -> Formula {
    Formula::ForAll {
        var: "m".into(),
        scope: Scope::All {
            relation: "motif".into(),
        },
        body: Box::new(Formula::Cmp {
            op,
            lhs: PropTerm::Field {
                var: VarRef::Bound { name: "m".into() },
                arrows: vec![],
                field: "label".into(),
            },
            rhs: PropTerm::Lit {
                value: PropScalar::Str {
                    value: label.into(),
                },
            },
        }),
    }
}
fn permissive(gates: BTreeMap<String, GateV2>, denials: Vec<Pattern>) -> ProofPolicyV2 {
    ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit, Grant::Permit),
        gates,
        denials,
    )
}
fn every_unit(role: ProofGateRole, f: Formula) -> BTreeMap<String, GateV2> {
    BTreeMap::from([(
        "unit-invariant".into(),
        GateV2::kernel(GateOn::EveryUnit, role, f, limits()),
    )])
}
fn refused_gate(
    root: &Path,
    base: brix_kb::world::transition_preview::Base,
    steps: Vec<StepDto>,
    key: &str,
) -> Option<String> {
    match v2::preview_steps(root, base, steps, key, Purpose::Direct, budget()) {
        Err(PreviewError::ProofViolated { gate, .. }) => Some(gate),
        Err(other) => panic!("{other:?}"),
        Ok(_) => None,
    }
}

#[test]
fn net_site_gates_run_over_rule2_units_including_zero_net_traces() {
    // Two Rule2 steps a -> b -> c: net Update a -> c. The every-unit Integrity
    // gate is judged ONLY at the result, so the transient label b is invisible
    // to it, while a gate that the final rows violate refuses at the net site.
    let (dir, root, base) = world(
        "net-fail",
        &permissive(
            every_unit(ProofGateRole::Integrity, all_motifs(PropOp::Eq, "a")),
            vec![],
        ),
    );
    let head = fs::read(root.join("HEAD")).unwrap();
    assert_eq!(
        refused_gate(
            &root,
            base,
            vec![relabel("a", "b"), relabel("b", "c")],
            "net"
        )
        .as_deref(),
        Some("unit-invariant")
    );
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    let _ = fs::remove_dir_all(&dir);

    let (dir, root, base) = world(
        "net-pass",
        &permissive(
            every_unit(ProofGateRole::Integrity, all_motifs(PropOp::Ne, "b")),
            vec![],
        ),
    );
    let req = v2::preview_steps(
        &root,
        base,
        vec![relabel("a", "b"), relabel("b", "c")],
        "net",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    let record = record_at(&root, &receipt.edge);
    let sites: Vec<_> = record.sites.iter().map(|s| s.site.clone()).collect();
    assert_eq!(
        sites,
        [Site::Step { index: 0 }, Site::Step { index: 1 }, Site::Net]
    );
    let net = record.sites.last().unwrap();
    assert_ne!(net.before, net.after);
    assert_eq!(net.reports.len(), 1);
    assert_eq!(net.reports[0].target.gate, "unit-invariant");
    assert!(record.sites[0].reports.is_empty() && record.sites[1].reports.is_empty());
    let _ = fs::remove_dir_all(&dir);

    // Zero-net trace a -> b -> a: effective, net delta empty, gate still runs.
    let (dir, root, base) = world(
        "zero-fail",
        &permissive(
            every_unit(ProofGateRole::Authorization, all_motifs(PropOp::Eq, "zzz")),
            vec![],
        ),
    );
    let head = fs::read(root.join("HEAD")).unwrap();
    assert_eq!(
        refused_gate(
            &root,
            base,
            vec![relabel("a", "b"), relabel("b", "a")],
            "zero"
        )
        .as_deref(),
        Some("unit-invariant"),
        "an empty net delta must not skip the every-unit gate"
    );
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    let _ = fs::remove_dir_all(&dir);

    let (dir, root, base) = world(
        "zero-pass",
        &permissive(
            every_unit(ProofGateRole::Integrity, all_motifs(PropOp::Eq, "a")),
            vec![],
        ),
    );
    let req = v2::preview_steps(
        &root,
        base,
        vec![relabel("a", "b"), relabel("b", "a")],
        "zero",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    let record = record_at(&root, &receipt.edge);
    let net = record.sites.last().unwrap();
    assert_eq!(net.site, Site::Net);
    assert_eq!(net.before, net.after, "zero-net");
    assert_eq!(net.reports.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

fn record_at(root: &Path, edge: &v2::Edge) -> RecordV2 {
    let bytes = fs::read(
        root.join("revisions")
            .join(format!("{}.transition", edge.child.revision_seq)),
    )
    .unwrap();
    RecordV2::from_json(&bytes).unwrap()
}

fn const_row(cat: &Catalogue, relation: &str, key: &str, fields: &[(&str, &str)]) -> Pattern {
    let sorts = cat.value_fields(relation).unwrap();
    Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::from([(
            "r".into(),
            Atom {
                relation: relation.into(),
                key: Term::Const(Const::new(cat.key_sort(relation), key).unwrap()),
                fields: fields
                    .iter()
                    .map(|(f, v)| {
                        (
                            (*f).into(),
                            Term::Const(Const::new(sorts[*f].clone(), *v).unwrap()),
                        )
                    })
                    .collect(),
            },
        )]),
        tests: BTreeSet::new(),
    }
}

#[test]
fn finish_unit_of_rule2_steps_recomputes_the_goal() {
    // Goal: a motif m1 labelled b must have its grant g1.
    let cat = Catalogue::new(schema()).unwrap();
    let spec = ReadOnlySpec {
        target: vec![ReadOnlyTgd {
            body: const_row(&cat, "motif", "m1", &[("label", "b")]),
            head: const_row(&cat, "grant", "g1", &[("for_motif", "m1")]),
            exists: BTreeMap::new(),
        }],
        denials: vec![],
        equalities: vec![],
    };
    let finish = || Purpose::Finish {
        spec: spec.clone(),
        goal: Default::default(),
    };
    let (dir, root, base) = world("finish", &permissive(BTreeMap::new(), vec![]));
    let head = fs::read(root.join("HEAD")).unwrap();
    // The Rule2 update makes the goal body true but the head is missing.
    let unmet = v2::preview_steps(
        &root,
        base,
        vec![relabel("a", "b")],
        "unmet",
        finish(),
        budget(),
    );
    assert!(unmet.is_err(), "{unmet:?}");
    let forced =
        v2::unchecked_steps(&root, base, vec![relabel("a", "b")], "unmet", finish()).unwrap();
    assert!(matches!(
        v2::apply2(&root, &forced, budget()),
        Err(ApplyError::Refused(_))
    ));
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head, "HEAD unchanged");
    // With the grant step the goal is satisfied and the unit finishes.
    let req = v2::preview_steps(
        &root,
        base,
        vec![relabel("a", "b"), add_grant_step()],
        "met",
        finish(),
        budget(),
    )
    .unwrap();
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    let record = record_at(&root, &receipt.edge);
    assert_eq!(record.sites.last().unwrap().site, Site::Finish);
    assert_eq!(record.finish.as_ref().unwrap().outcome, "satisfied");
    assert!(matches!(record.request.steps[0], StepDto::Rule2(_)));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn denial_pattern_is_checked_on_intermediate_rule2_results() {
    let cat = Catalogue::new(schema()).unwrap();
    // Forbidden state: m1 labelled b.
    let denial = const_row(&cat, "motif", "m1", &[("label", "b")]);
    let (dir, root, base) = world("denial", &permissive(BTreeMap::new(), vec![denial]));
    let head = fs::read(root.join("HEAD")).unwrap();
    // a -> b -> c: the final rows are allowed, the intermediate result is not.
    let transient = v2::preview_steps(
        &root,
        base,
        vec![relabel("a", "b"), relabel("b", "c")],
        "transient",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(
            transient,
            Err(PreviewError::PolicyDenied {
                change: "denial",
                ..
            })
        ),
        "{transient:?}"
    );
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
    // Control: the in-place update straight to c passes and replays.
    let req = v2::preview_steps(
        &root,
        base,
        vec![relabel("a", "c")],
        "direct",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &receipt.edge, budget()).unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review2_impact_replays_published_steps_only() {
    use brix_kb::world::categorical::PinnedStore;
    use brix_kb::world::impact::delta::VerifiedEdge;
    use brix_kb::world::transition_contract::{Meter, MeterLimits, Run};
    let (dir, root, base) = world("real-steps", &permissive(BTreeMap::new(), vec![]));
    let req = v2::preview_steps(
        &root,
        base,
        vec![update_m1("a", "b"), update_m1("b", "a")],
        "real",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let rec = v2::apply2(&root, &req, budget()).unwrap();
    v2::verify_edge(&root, &rec.edge, budget()).unwrap();
    assert_eq!(record_at(&root, &rec.edge).request.steps.len(), 2);
    let (store, _) = PinnedStore::open_proof_world(&root).unwrap();
    let x = row("motif", "fake", &[("label", "z")]);
    let fake = vec![add(std::slice::from_ref(&x)), del(&[x])];
    let mut m = Meter::new(MeterLimits {
        work: 10_000_000,
        rows: 10000,
        bytes: 10_000_000,
        ..Default::default()
    });
    let replay = VerifiedEdge::replay(&store, base, Some(rec.edge.child), &fake, &mut m);
    drop(store);
    fs::remove_dir_all(&dir).unwrap();
    if let Ok(Run::Finished(edge)) = replay {
        assert!(
            !edge.rows(1).contains_key(&id("motif", "fake")),
            "a different trace with the same net was authenticated for the published pins"
        );
    }
}

#[test]
fn published_steps_replay_with_their_real_intermediate_states() {
    use brix_kb::world::categorical::PinnedStore;
    use brix_kb::world::impact::delta::VerifiedEdge;
    use brix_kb::world::transition_contract::{Meter, MeterLimits, Run};
    let (dir, root, base) = world("real-trace", &permissive(BTreeMap::new(), vec![]));
    let steps = vec![update_m1("a", "b"), update_m1("b", "a")];
    let req = v2::preview_steps(&root, base, steps, "real", Purpose::Direct, budget()).unwrap();
    let rec = v2::apply2(&root, &req, budget()).unwrap();
    let (store, _) = PinnedStore::open_proof_world(&root).unwrap();
    let mut m = Meter::new(MeterLimits {
        work: 10_000_000,
        rows: 10000,
        bytes: 10_000_000,
        ..Default::default()
    });
    let edge = match VerifiedEdge::published(&store, base, rec.edge.child, &mut m) {
        Ok(Run::Finished(e)) => e,
        other => panic!("{other:?}"),
    };
    assert_eq!(edge.steps(), 2);
    assert_ne!(edge.rows(1), edge.rows(0));
    assert_eq!(edge.rows(2), edge.rows(0));
    drop(store);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn review3_published_and_supplied_impact_maps() {
    use brix_kb::world::categorical::PinnedStore;
    use brix_kb::world::impact::delta::{EdgeProvenance, VerifiedEdge};
    use brix_kb::world::transition_contract::{Meter, MeterLimits, Run};
    let (dir, root, p) = world("review3-traces", &permissive(BTreeMap::new(), vec![]));
    let mut m = Meter::new(MeterLimits {
        work: 10_000_000,
        rows: 10000,
        bytes: 10_000_000,
        ..Default::default()
    });
    let mut pins = vec![p];
    for key in ["one", "two"] {
        let req = v2::preview_steps(
            &root,
            *pins.last().unwrap(),
            vec![update_m1("a", "b"), update_m1("b", "a")],
            key,
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        pins.push(v2::apply2(&root, &req, budget()).unwrap().edge.child);
    }
    let (store, _) = PinnedStore::open_proof_world(&root).unwrap();
    assert!(VerifiedEdge::published(&store, p, pins[2], &mut m).is_err());
    let Run::Finished(e) = VerifiedEdge::published(&store, p, pins[1], &mut m).unwrap() else {
        panic!()
    };
    assert_eq!(e.provenance(), EdgeProvenance::PublishedTrace);
    let mut fake = e.rows(0).clone();
    fake.insert(
        id("motif", "fake"),
        BTreeMap::from([("label".into(), "z".into())]),
    );
    let maps = vec![e.rows(0).clone(), fake, e.rows(2).clone()];
    for (child, expected) in [
        (Some(pins[1]), EdgeProvenance::CallerAttested),
        (None, EdgeProvenance::Preview),
    ] {
        if let Ok(Run::Finished(supplied)) =
            VerifiedEdge::from_maps(&store, p, child, maps.clone(), &mut m)
        {
            assert_eq!(supplied.provenance(), expected);
            assert_ne!(supplied.rows(1), e.rows(1));
        }
    }
    drop(store);
    fs::remove_dir_all(dir).unwrap();
}
