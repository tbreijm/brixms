use super::super::verify;
use super::*;
use crate::world::categorical::chase::ReadOnlyTgd;
use crate::world::transition_contract::{Atom, Attr, Const, Sort, Term};
use crate::world::transition_preview::proof_gate::prop::{
    PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use crate::world::transition_preview::{current_base, AttrType, Relation};
use crate::world::CrashPoint;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-proof-v2-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn root(&self) -> PathBuf {
        self.0.join("world")
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}
fn schema() -> Schema {
    let rel = |attrs: &[(&str, AttrType)], arrows: &[(&str, &str)]| Relation {
        key_field: "id".into(),
        attributes: attrs.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
        arrows: arrows
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
    };
    Schema {
        relations: BTreeMap::from([
            ("motif".into(), rel(&[("label", AttrType::Str)], &[])),
            ("use".into(), rel(&[], &[("motif", "motif")])),
            ("grant".into(), rel(&[("for_motif", AttrType::Str)], &[])),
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
fn r(relation: &str, key: &str, fields: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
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
fn limits() -> ProofLimits {
    ProofLimits {
        nodes: 4096,
        extent_rows: 256,
        bytes: 65536,
        steps: 100_000,
        depth: 64,
    }
}
fn gate(on: GateOn, role: ProofGateRole, formula: Formula) -> GateV2 {
    GateV2 {
        on,
        role,
        formula,
        limits: limits(),
    }
}
fn remove_motif() -> GateOn {
    GateOn::Row {
        relation: "motif".into(),
        change: Change::Remove,
    }
}
fn field(var: VarRef, f: &str) -> PropTerm {
    PropTerm::Field {
        var,
        arrows: vec![],
        field: f.into(),
    }
}
fn granted() -> Formula {
    Formula::Exists {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: field(VarRef::Bound { name: "g".into() }, "for_motif"),
            rhs: field(VarRef::Subject, "id"),
        }),
    }
}
fn no_grants_left() -> Formula {
    Formula::ForAll {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(Formula::False),
    }
}
fn actions(motif_remove: Grant, motif_update: Grant) -> BTreeMap<String, RelationActions> {
    let all = |g| RelationActions {
        add: g,
        remove: g,
        update: g,
    };
    BTreeMap::from([
        (
            "motif".into(),
            RelationActions {
                add: Grant::Permit,
                remove: motif_remove,
                update: motif_update,
            },
        ),
        ("use".into(), all(Grant::Permit)),
        ("grant".into(), all(Grant::Permit)),
    ])
}
fn grant_policy() -> ProofPolicyV2 {
    ProofPolicyV2::new(
        schema(),
        actions(Grant::RequireProof, Grant::Deny),
        BTreeMap::from([(
            "requires-grant".into(),
            gate(remove_motif(), ProofGateRole::Authorization, granted()),
        )]),
        vec![],
    )
}
fn unit(
    root: &Path,
    base: Base,
    steps: Vec<Rule>,
    key: &str,
) -> Result<ProofPublicationReceipt, PreviewError> {
    let request = preview_unit(root, base, steps, key, Purpose::Direct, budget())?;
    apply_unit(root, &request, budget())
}
/// A world with motif m1, m2 and nothing else.
fn seeded(policy: &ProofPolicyV2) -> (TestDir, Base) {
    let dir = TestDir::new();
    let base = init(&dir.root(), "w", policy).unwrap();
    let receipt = unit(
        &dir.root(),
        base,
        vec![add(&[
            r("motif", "m1", &[("label", "a")]),
            r("motif", "m2", &[("label", "b")]),
        ])],
        "seed",
    )
    .unwrap();
    (dir, receipt.child)
}
fn head_bytes(dir: &TestDir) -> Vec<u8> {
    fs::read(dir.root().join("HEAD")).unwrap()
}

/// Rewrite the retained record, child revision and HEAD consistently so that a
/// semantic fault gets past every digest fence.
fn rewrite(
    root: &Path,
    good: &ProofPublicationReceipt,
    edit: impl FnOnce(&mut RecordV2),
) -> ProofPublicationReceipt {
    let world = WorldSession::open_transition_for_views(root).unwrap();
    let child = world.pin_revision(good.child.revision_seq).unwrap();
    let (mut record, _) = retained_record(&world, &child.revision).unwrap();
    edit(&mut record);
    let bytes = encode_document(&record).unwrap();
    let digest = transition_record_digest(&bytes);
    let rewritten = child
        .revision
        .bind_transition(good.child.manifest_digest, Some(digest));
    let seq = rewritten.seq;
    let revision_id = rewritten.revision_digest;
    fs::write(record_path(&world, seq), bytes).unwrap();
    fs::write(
        world.paths.revision_file(seq),
        serde_json::to_vec(&rewritten.to_json()).unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("HEAD"),
        format!("{seq} {}\n", revision_id.to_hex()),
    )
    .unwrap();
    ProofPublicationReceipt {
        child: Base {
            revision_digest: revision_id,
            ..good.child
        },
        record_digest: digest,
        ..good.clone()
    }
}
fn record_of(root: &Path, receipt: &ProofPublicationReceipt) -> RecordV2 {
    let world = WorldSession::open_transition_for_views(root).unwrap();
    let child = world.pin_revision(receipt.child.revision_seq).unwrap();
    retained_record(&world, &child.revision).unwrap().0
}

#[test]
fn unit_publishes_with_site_reports_and_replays() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    // grant exists at the parent: the removal is authorized at that pin.
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "grant",
    )
    .unwrap();
    let removal = preview_unit(
        &root,
        g.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "retire",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = apply_unit(&root, &removal, budget()).unwrap();
    assert!(!receipt.is_idempotent_replay);
    assert_eq!(current_base(&root).unwrap(), receipt.child);
    let record = record_of(&root, &receipt);
    assert_eq!(record.sites.len(), 2, "step 0 and net");
    assert_eq!(record.sites[0].site, Site::Step { index: 0 });
    assert_eq!(record.sites[0].reports.len(), 1);
    let report = &record.sites[0].reports[0];
    assert_eq!(report.gate, "requires-grant");
    assert_eq!(report.subject, Some(id("motif", "m1")));
    assert_eq!(report.evidence.judged_at.side, Side::Parent);
    assert_eq!(report.evidence.grade.as_deref(), Some("proven"));
    assert_eq!(report.evidence.trusted_components, ["brix-kernel", "inst"]);
    assert!(record.sites[1].reports.is_empty());
    assert_eq!(
        verify(&root, &receipt, budget()).unwrap().receipt(),
        &receipt
    );
    // Exact retry replays the same edge; a different intent under the key conflicts.
    let again = apply_unit(&root, &removal, budget()).unwrap();
    assert!(again.is_idempotent_replay);
    assert_eq!(again.child, receipt.child);
    let other = UnitRequest::new(
        removal.base,
        vec![add(&[r("motif", "m9", &[("label", "z")])])],
        "retire",
        removal.expected_result_digest,
        Purpose::Direct,
    )
    .unwrap();
    let head = head_bytes(&dir);
    assert!(matches!(
        apply_unit(&root, &other, budget()),
        Err(PreviewError::World(WorldError::IdempotencyConflict { .. }))
    ));
    assert_eq!(head_bytes(&dir), head);
    // A stale token: the same base after HEAD has moved is refused.
    let stale = preview_unit(
        &root,
        g.child,
        vec![add(&[r("motif", "m3", &[("label", "c")])])],
        "late",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    assert!(matches!(
        apply_unit(&root, &stale, budget()),
        Err(PreviewError::World(WorldError::StaleBaseRevision { .. }))
    ));
    assert_eq!(head_bytes(&dir), head);
}

#[test]
fn checked_split_migration_cannot_mint_its_own_grant() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let head = head_bytes(&dir);
    // One unit mints the grant and uses it: authorization reads the unit parent.
    let combined = preview_unit(
        &root,
        base,
        vec![
            add(&[r("grant", "g1", &[("for_motif", "m1")])]),
            del(&[r("motif", "m1", &[("label", "a")])]),
        ],
        "combined",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(combined, Err(PreviewError::ProofViolated { ref gate, .. }) if gate == "requires-grant")
    );
    // Hand-built, it is refused by the writer as well.
    let hand = UnitRequest::new(
        base,
        vec![
            add(&[r("grant", "g1", &[("for_motif", "m1")])]),
            del(&[r("motif", "m1", &[("label", "a")])]),
        ],
        "hand",
        result_digest(
            &Rows::from([
                r("motif", "m2", &[("label", "b")]),
                r("grant", "g1", &[("for_motif", "m1")]),
            ]),
            &schema(),
        ),
        Purpose::Direct,
    );
    // m1 removed while g1 -> m1 dangles, so the structural check refuses first.
    assert!(apply_unit(&root, &hand.unwrap(), budget()).is_err());
    assert_eq!(head_bytes(&dir), head);
    // Two units: the grant is published first, then genuinely pre-exists.
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let both = vec![
        del(&[r("grant", "g1", &[("for_motif", "m1")])]),
        del(&[r("motif", "m1", &[("label", "a")])]),
    ];
    // The grant exists at this unit's parent and the unit removes it too.
    unit(&root, g.child, both, "retire").unwrap();
}

#[test]
fn net_update_cannot_hide_guarded_remove() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let head = head_bytes(&dir);
    // Remove m1 then re-add it with another label: the net is an Update of a
    // row whose removal is guarded. The step-level Remove gate still runs.
    let steps = vec![
        del(&[r("motif", "m1", &[("label", "a")])]),
        add(&[r("motif", "m1", &[("label", "changed")])]),
    ];
    let mut permit_update = grant_policy();
    permit_update.actions.get_mut("motif").unwrap().update = Grant::Permit;
    drop(permit_update);
    let refused = preview_unit(
        &root,
        base,
        steps.clone(),
        "hide",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(refused, Err(PreviewError::ProofViolated { ref gate, ref subject }) if gate == "requires-grant" && *subject == id("motif", "m1")),
        "{refused:?}"
    );
    assert_eq!(head_bytes(&dir), head);

    // With the grant in place and Update denied, the net Update is refused.
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let refused = preview_unit(
        &root,
        g.child,
        steps.clone(),
        "denied",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(
            refused,
            Err(PreviewError::PolicyDenied {
                change: "update",
                ..
            })
        ),
        "{refused:?}"
    );
}

#[test]
fn net_update_with_grant_and_update_permission_runs_the_remove_gate() {
    let mut policy = grant_policy();
    policy.actions.get_mut("motif").unwrap().update = Grant::Permit;
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let receipt = unit(
        &root,
        g.child,
        vec![
            del(&[r("motif", "m1", &[("label", "a")])]),
            add(&[r("motif", "m1", &[("label", "changed")])]),
        ],
        "rename",
    )
    .unwrap();
    let record = record_of(&root, &receipt);
    // Step 0 carries the Remove authorization; the net Update needs no gate here.
    assert_eq!(record.sites[0].reports.len(), 1);
    assert_eq!(record.sites[0].reports[0].change, Some(Change::Remove));
    verify(&root, &receipt, budget()).unwrap();
    // Dropping that report is caught by independent replay.
    let tampered = rewrite(&root, &receipt, |rec| rec.sites[0].reports.clear());
    assert!(matches!(
        verify(&root, &tampered, budget()),
        Err(PreviewError::InvalidRecord)
    ));
}

#[test]
fn manual_apply_cannot_omit_mandatory_gate() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let head = head_bytes(&dir);
    // A request assembled by hand, never previewed, meets the same gates.
    let steps = vec![del(&[r("motif", "m2", &[("label", "b")])])];
    let mut rows = Rows::from([
        r("motif", "m1", &[("label", "a")]),
        r("grant", "g1", &[("for_motif", "m1")]),
    ]);
    let manual = UnitRequest::new(
        g.child,
        steps.clone(),
        "manual",
        result_digest(&rows, &schema()),
        Purpose::Direct,
    )
    .unwrap();
    assert!(matches!(
        apply_unit(&root, &manual, budget()),
        Err(PreviewError::ProofViolated { .. })
    ));
    assert_eq!(head_bytes(&dir), head);
    // A published edge whose mandatory report is removed fails replay, whether the
    // report or a whole site is dropped, even with every digest re-anchored.
    rows.insert(
        id("motif", "m2"),
        BTreeMap::from([("label".into(), "b".into())]),
    );
    let ok_steps = vec![
        del(&[r("grant", "g1", &[("for_motif", "m1")])]),
        del(&[r("motif", "m1", &[("label", "a")])]),
    ];
    let receipt = unit(&root, g.child, ok_steps, "ok").unwrap();
    verify(&root, &receipt, budget()).unwrap();
    let r1 = rewrite(&root, &receipt, |rec| rec.sites[1].reports.clear());
    assert!(verify(&root, &r1, budget()).is_err());
    let r2 = rewrite(&root, &r1, |rec| {
        rec.sites.pop();
    });
    assert!(verify(&root, &r2, budget()).is_err());
}

#[test]
fn every_unit_gate_runs_on_zero_net_trace() {
    // Net empty: a grant is added then withdrawn. EveryUnit gates still run.
    let policy = |role, formula: Formula| {
        ProofPolicyV2::new(
            schema(),
            actions(Grant::RequireProof, Grant::Deny),
            BTreeMap::from([
                (
                    "requires-grant".into(),
                    gate(remove_motif(), ProofGateRole::Authorization, granted()),
                ),
                (
                    "unit-invariant".into(),
                    gate(GateOn::EveryUnit, role, formula),
                ),
            ]),
            vec![],
        )
    };
    let trace = || {
        vec![
            add(&[r("grant", "g1", &[("for_motif", "m1")])]),
            del(&[r("grant", "g1", &[("for_motif", "m1")])]),
        ]
    };
    // "Every motif at the parent is labelled a": true for the empty seed parent,
    // false for any later parent holding m2. The net delta of the trace is empty.
    let all_a = Formula::ForAll {
        var: "m".into(),
        scope: Scope::All {
            relation: "motif".into(),
        },
        body: Box::new(Formula::Cmp {
            op: PropOp::Eq,
            lhs: field(VarRef::Bound { name: "m".into() }, "label"),
            rhs: PropTerm::Lit {
                value: PropScalar::Str { value: "a".into() },
            },
        }),
    };
    let (dir, base) = seeded(&policy(ProofGateRole::Authorization, all_a));
    let head = head_bytes(&dir);
    let refused = preview_unit(&dir.root(), base, trace(), "t", Purpose::Direct, budget());
    assert!(
        matches!(refused, Err(PreviewError::ProofViolated { ref gate, .. }) if gate == "unit-invariant"),
        "{refused:?}"
    );
    assert_eq!(head_bytes(&dir), head);

    // A passing one is recorded at the net site; the zero-net unit commits.
    let (dir, base) = seeded(&policy(ProofGateRole::Integrity, no_grants_left()));
    let receipt = unit(&dir.root(), base, trace(), "t").unwrap();
    let record = record_of(&dir.root(), &receipt);
    let net = record.sites.last().unwrap();
    assert_eq!(net.site, Site::Net);
    assert_eq!(net.before, net.after);
    assert_eq!(net.reports.len(), 1);
    assert_eq!(net.reports[0].gate, "unit-invariant");
    assert_eq!(net.reports[0].subject, None);
    verify(&dir.root(), &receipt, budget()).unwrap();
    // Dropping the global report fails replay.
    let tampered = rewrite(&dir.root(), &receipt, |rec| {
        rec.sites.last_mut().unwrap().reports.clear()
    });
    assert!(verify(&dir.root(), &tampered, budget()).is_err());
}

#[test]
fn deny_all_policy_cannot_advance_head_with_identity_rule() {
    let all_deny = ProofPolicyV2::new(
        schema(),
        BTreeMap::from([
            (
                "motif".into(),
                RelationActions {
                    add: Grant::Permit,
                    remove: Grant::Deny,
                    update: Grant::Deny,
                },
            ),
            (
                "use".into(),
                RelationActions {
                    add: Grant::Deny,
                    remove: Grant::Deny,
                    update: Grant::Deny,
                },
            ),
            (
                "grant".into(),
                RelationActions {
                    add: Grant::Deny,
                    remove: Grant::Deny,
                    update: Grant::Deny,
                },
            ),
        ]),
        BTreeMap::new(),
        vec![],
    );
    let (dir, base) = seeded(&all_deny);
    let root = dir.root();
    let head = head_bytes(&dir);
    let m1 = r("motif", "m1", &[("label", "a")]);
    let m2 = r("motif", "m2", &[("label", "b")]);
    let identity = |rows: &[(RowId, BTreeMap<String, String>)]| Rule {
        left: rows.iter().cloned().collect(),
        interface: rows.iter().cloned().collect(),
        right: rows.iter().cloned().collect(),
    };
    let empty_context = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    let after = result_digest(&Rows::from([m1.clone(), m2.clone()]), &schema());
    for (i, steps) in [
        vec![empty_context.clone()],
        vec![identity(std::slice::from_ref(&m1))],
        vec![
            identity(std::slice::from_ref(&m1)),
            identity(std::slice::from_ref(&m2)),
            empty_context.clone(),
        ],
    ]
    .into_iter()
    .enumerate()
    {
        for key in ["a", "b", "c"] {
            let request = UnitRequest::new(
                base,
                steps.clone(),
                &format!("{key}{i}"),
                after,
                Purpose::Direct,
            )
            .unwrap();
            assert!(apply_unit(&root, &request, budget()).is_err());
            assert!(
                preview_unit(&root, base, steps.clone(), key, Purpose::Direct, budget()).is_err()
            );
            assert_eq!(head_bytes(&dir), head);
        }
    }
    assert_eq!(current_base(&root).unwrap(), base);

    // An explicitly permitted remove/recreate with effective intermediate
    // changes still runs every step/net/global check, and commits.
    let mut policy = grant_policy();
    policy.actions.get_mut("motif").unwrap().update = Grant::Permit;
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    // Without a grant the effective intermediate Remove is refused.
    let recreate = vec![
        del(std::slice::from_ref(&m1)),
        add(std::slice::from_ref(&m1)),
    ];
    let head = head_bytes(&dir);
    assert!(matches!(
        preview_unit(
            &root,
            base,
            recreate.clone(),
            "rc",
            Purpose::Direct,
            budget()
        ),
        Err(PreviewError::ProofViolated { .. })
    ));
    assert_eq!(head_bytes(&dir), head);
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let receipt = unit(&root, g.child, recreate, "rc").unwrap();
    assert_eq!(receipt.parent, g.child);
    let record = record_of(&root, &receipt);
    assert_eq!(record.sites[0].reports.len(), 1);
    verify(&root, &receipt, budget()).unwrap();
}

fn denial_pattern(cat: &Catalogue, relation: &str, key: &str) -> Pattern {
    Pattern {
        vars: BTreeMap::new(),
        rows: BTreeMap::from([(
            "r".into(),
            Atom {
                relation: relation.into(),
                key: Term::Const(Const::new(cat.key_sort(relation), key).unwrap()),
                fields: BTreeMap::new(),
            },
        )]),
        tests: BTreeSet::new(),
    }
}

#[test]
fn direct_policy_denial_runs_with_no_gate_reports() {
    let cat = Catalogue::new(schema()).unwrap();
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::new(),
        vec![denial_pattern(&cat, "motif", "bad")],
    );
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let head = head_bytes(&dir);
    let bad = r("motif", "bad", &[("label", "x")]);
    // Forbidden add.
    let refused = preview_unit(
        &root,
        base,
        vec![add(std::slice::from_ref(&bad))],
        "bad",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(
            refused,
            Err(PreviewError::PolicyDenied {
                change: "denial",
                ..
            })
        ),
        "{refused:?}"
    );
    // Transient forbidden add then delete: the intermediate result is checked.
    let transient = preview_unit(
        &root,
        base,
        vec![
            add(std::slice::from_ref(&bad)),
            del(std::slice::from_ref(&bad)),
            add(&[r("motif", "ok", &[("label", "y")])]),
        ],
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
    // An interrupted absence search is never a pass.
    let interrupted = preview_unit(
        &root,
        base,
        vec![add(&[r("motif", "ok", &[("label", "y")])])],
        "tiny",
        Purpose::Direct,
        Budget::new(40, 64),
    );
    assert!(
        matches!(interrupted, Err(PreviewError::BudgetExceeded)),
        "{interrupted:?}"
    );
    assert_eq!(head_bytes(&dir), head);
    // An allowed distinct key commits with no gate reports and replays freshly.
    let receipt = unit(
        &root,
        base,
        vec![add(&[r("motif", "good", &[("label", "z")])])],
        "good",
    )
    .unwrap();
    let record = record_of(&root, &receipt);
    assert!(record.sites.iter().all(|s| s.reports.is_empty()));
    verify(&root, &receipt, budget()).unwrap();
}

fn constant_row_pattern(
    cat: &Catalogue,
    relation: &str,
    key: &str,
    fields: &[(&str, &str)],
) -> Pattern {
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

fn finish_spec() -> ReadOnlySpec {
    let cat = Catalogue::new(schema()).unwrap();
    ReadOnlySpec {
        target: vec![ReadOnlyTgd {
            body: constant_row_pattern(&cat, "motif", "m1", &[("label", "a")]),
            head: constant_row_pattern(&cat, "grant", "g1", &[("for_motif", "m1")]),
            exists: BTreeMap::new(),
        }],
        denials: vec![],
        equalities: vec![],
    }
}

#[test]
fn finish_record_requires_recomputed_finish_even_without_gates() {
    // No gates at all: the finish check is still mandatory and recomputed.
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::new(),
        vec![],
    );
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let head = head_bytes(&dir);
    let finish = || Purpose::Finish {
        spec: finish_spec(),
    };
    // The goal is not satisfied by this unit: refused, HEAD unchanged.
    let unmet = preview_unit(
        &root,
        base,
        vec![add(&[r("grant", "gx", &[("for_motif", "m9")])])],
        "unmet",
        finish(),
        budget(),
    );
    assert!(unmet.is_err(), "{unmet:?}");
    assert_eq!(head_bytes(&dir), head);
    // A Direct record may not carry a finish check; a Finish one must.
    let receipt = unit_with(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "fin",
        finish(),
    );
    let record = record_of(&root, &receipt);
    assert_eq!(record.sites.last().unwrap().site, Site::Finish);
    let check = record.finish.clone().unwrap();
    assert_eq!(check.outcome, "satisfied");
    verify(&root, &receipt, budget()).unwrap();
    // Missing check, rehashed canonically: rejected semantically.
    let missing = rewrite(&root, &receipt, |rec| rec.finish = None);
    assert!(matches!(
        verify(&root, &missing, budget()),
        Err(PreviewError::InvalidRecord)
    ));
    // Wrong goal: another spec digest in the check.
    let wrong = rewrite(&root, &missing, |rec| {
        rec.finish = Some(FinishCheck {
            spec: Digest::from_bytes([3; 32]),
            outcome: "satisfied".into(),
        })
    });
    assert!(matches!(
        verify(&root, &wrong, budget()),
        Err(PreviewError::InvalidRecord)
    ));
    // Dropping the Finish site fails too.
    let nosite = rewrite(&root, &wrong, |rec| {
        rec.finish = Some(check.clone());
        rec.sites.pop();
    });
    assert!(verify(&root, &nosite, budget()).is_err());
    // A Direct request with a smuggled finish check is rejected.
    let (dir2, base2) = seeded(&policy);
    let direct = unit(
        &dir2.root(),
        base2,
        vec![add(&[r("grant", "gy", &[("for_motif", "m9")])])],
        "d",
    )
    .unwrap();
    let smuggled = rewrite(&dir2.root(), &direct, |rec| {
        rec.finish = Some(check.clone())
    });
    assert!(verify(&dir2.root(), &smuggled, budget()).is_err());
}

fn unit_with(
    root: &Path,
    base: Base,
    steps: Vec<Rule>,
    key: &str,
    purpose: Purpose,
) -> ProofPublicationReceipt {
    let request = preview_unit(root, base, steps, key, purpose, budget()).unwrap();
    apply_unit(root, &request, budget()).unwrap()
}

#[test]
fn site_record_decodes_before_it_can_be_trusted() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let receipt = unit(
        &root,
        g.child,
        vec![
            del(&[r("grant", "g1", &[("for_motif", "m1")])]),
            del(&[r("motif", "m1", &[("label", "a")])]),
        ],
        "two",
    )
    .unwrap();
    // The real retained bytes strictly round-trip.
    let world = WorldSession::open_transition_for_views(&root).unwrap();
    let bytes = fs::read(record_path(&world, receipt.child.revision_seq)).unwrap();
    let decoded = RecordV2::from_json(&bytes).unwrap();
    assert_eq!(encode_document(&decoded).unwrap(), bytes);
    assert_eq!(decoded.sites.len(), 3);
    // Non-canonical or unknown-field bytes do not decode.
    let mut spaced = bytes.clone();
    spaced.insert(1, b' ');
    assert!(RecordV2::from_json(&spaced).is_err());
    assert!(RecordV2::from_json(&bytes[..bytes.len() - 1]).is_err());
    // Swap two sites in a rehashed record: it decodes, then fails replay.
    let swapped = rewrite(&root, &receipt, |rec| rec.sites.swap(0, 1));
    let bytes = fs::read(record_path(&world, swapped.child.revision_seq)).unwrap();
    assert!(RecordV2::from_json(&bytes).is_ok());
    assert!(matches!(
        verify(&root, &swapped, budget()),
        Err(PreviewError::InvalidRecord)
    ));
}

#[test]
fn kernel_ok_wrapper_is_not_positive_evidence() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let good = unit(
        &root,
        g.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "del",
    )
    .unwrap();
    verify(&root, &good, budget()).unwrap();
    // Each altered form, correctly rehashed, is refused by independent replay.
    type Edit = Box<dyn Fn(&mut RecordV2)>;
    let flip = |c: char| if c == '0' { '1' } else { '0' };
    let edits: Vec<(&str, Edit)> = vec![
        (
            "term",
            Box::new(move |r| {
                let t = &mut r.sites[0].reports[0].evidence.kernel.term_hex;
                let c = t.pop().unwrap();
                t.push(flip(c));
            }),
        ),
        (
            "polarity",
            Box::new(|r| {
                r.sites[0].reports[0].evidence.kernel.polarity = ProofGatePolarity::DualHolds
            }),
        ),
        (
            "context",
            Box::new(|r| {
                r.sites[0].reports[0].evidence.kernel.context_id = Digest::from_bytes([1; 32])
            }),
        ),
        (
            "proposition",
            Box::new(|r| {
                r.sites[0].reports[0].evidence.kernel.proposition_id = Digest::from_bytes([1; 32])
            }),
        ),
        (
            "certificate",
            Box::new(|r| {
                r.sites[0].reports[0].evidence.kernel.certificate_id = Digest::from_bytes([1; 32])
            }),
        ),
        (
            "grade",
            Box::new(|r| r.sites[0].reports[0].evidence.grade = None),
        ),
        (
            "components",
            Box::new(|r| {
                r.sites[0].reports[0]
                    .evidence
                    .trusted_components
                    .pop()
                    .map(|_| ())
                    .unwrap_or(())
            }),
        ),
        (
            "role",
            Box::new(|r| r.sites[0].reports[0].role = ProofGateRole::Integrity),
        ),
        (
            "subject",
            Box::new(|r| r.sites[0].reports[0].subject = Some(id("motif", "m2"))),
        ),
        (
            "site",
            Box::new(|r| r.sites[0].site = Site::Step { index: 1 }),
        ),
        (
            "pin",
            Box::new(|r| r.sites[0].reports[0].evidence.judged_at.parent.revision_seq += 1),
        ),
        (
            "reads",
            Box::new(|r| r.sites[0].reports[0].evidence.reads = Digest::from_bytes([2; 32])),
        ),
        (
            "program",
            Box::new(|r| r.sites[0].reports[0].evidence.gate_program = Digest::from_bytes([2; 32])),
        ),
        (
            "declaration",
            Box::new(|r| r.sites[0].reports[0].declaration = Digest::from_bytes([2; 32])),
        ),
    ];
    let original = record_of(&root, &good);
    let mut current = good.clone();
    for (name, edit) in edits {
        let broken = rewrite(&root, &current, |rec| edit(rec));
        assert!(
            verify(&root, &broken, budget()).is_err(),
            "{name} must fail replay"
        );
        // Restore the genuine record for the next case.
        current = rewrite(&root, &broken, |rec| {
            *rec = original.clone();
        });
        verify(&root, &current, budget()).unwrap();
    }
}

#[test]
fn crash_on_both_sides_of_head_recovers_the_same_intent() {
    for (point, head_advanced) in [
        (CrashPoint::AfterRevisionFsyncBeforeHeadRename, false),
        (CrashPoint::AfterHeadRenameBeforeDirectoryFsync, true),
    ] {
        let (dir, base) = seeded(&grant_policy());
        let root = dir.root();
        let request = preview_unit(
            &root,
            base,
            vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
            "g",
            Purpose::Direct,
            budget(),
        )
        .unwrap();
        let id = request.digest().unwrap();
        let original = head_bytes(&dir);
        let interrupted = WorldSession::with_transition_writer(&root, |world| {
            world.set_crash_point(Some(point));
            apply_locked(world, &request, budget())
        });
        assert!(matches!(
            interrupted,
            Err(PreviewError::DeliveryIndeterminate { request_digest, .. }) if request_digest == id
        ));
        assert_eq!(head_bytes(&dir) != original, head_advanced);
        let recovered = apply_unit(&root, &request, budget()).unwrap();
        assert_eq!(recovered.is_idempotent_replay, head_advanced);
        assert_eq!(
            verify(&root, &recovered, budget()).unwrap().receipt(),
            &recovered
        );
        let retry = apply_unit(&root, &request, budget()).unwrap();
        assert!(retry.is_idempotent_replay);
        assert_eq!(retry.child, recovered.child);
    }
}

#[test]
fn concurrent_writers_from_one_parent_publish_at_most_one_successor() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let requests: Vec<_> = (0..4)
        .map(|i| {
            preview_unit(
                &root,
                base,
                vec![add(&[r("motif", &format!("n{i}"), &[("label", "x")])])],
                &format!("k{i}"),
                Purpose::Direct,
                budget(),
            )
            .unwrap()
        })
        .collect();
    let results: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = requests
            .iter()
            .map(|req| {
                let root = root.clone();
                s.spawn(move || apply_unit(&root, req, budget()))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results.iter().filter(|r| r.is_err()).all(|r| matches!(
        r,
        Err(PreviewError::World(WorldError::StaleBaseRevision { .. }))
    )));
    assert_eq!(
        current_base(&root).unwrap().revision_seq,
        base.revision_seq + 1
    );
}

#[test]
fn missing_foreign_or_orphan_record_blobs_fail_closed() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let receipt = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    verify(&root, &receipt, budget()).unwrap();
    let world = WorldSession::open_transition_for_views(&root).unwrap();
    let path = record_path(&world, receipt.child.revision_seq);
    let good = fs::read(&path).unwrap();
    // Foreign blob: another world's valid record under this digest slot.
    let (other_dir, other_base) = seeded(&grant_policy());
    let other = unit(
        &other_dir.root(),
        other_base,
        vec![add(&[r("motif", "m7", &[("label", "q")])])],
        "o",
    )
    .unwrap();
    let other_world = WorldSession::open_transition_for_views(&other_dir.root()).unwrap();
    let foreign = fs::read(record_path(&other_world, other.child.revision_seq)).unwrap();
    fs::write(&path, foreign).unwrap();
    assert!(verify(&root, &receipt, budget()).is_err());
    // Missing blob.
    fs::remove_file(&path).unwrap();
    assert!(verify(&root, &receipt, budget()).is_err());
    fs::write(&path, &good).unwrap();
    verify(&root, &receipt, budget()).unwrap();
    // Orphan: a record file for a revision that was never published is inert.
    let orphan = record_path(&world, receipt.child.revision_seq + 5);
    fs::write(&orphan, &good).unwrap();
    verify(&root, &receipt, budget()).unwrap();
    assert_eq!(current_base(&root).unwrap(), receipt.child);
}

#[test]
fn checked_publish_refuses_child_outside_replay_profile() {
    // A child the verifier's scan footprint could not replay is refused up front.
    let big = Schema {
        relations: BTreeMap::from([(
            "r".into(),
            Relation {
                key_field: "k".repeat(65536),
                attributes: BTreeMap::new(),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let policy = ProofPolicyV2::new(
        big,
        BTreeMap::from([(
            "r".into(),
            RelationActions {
                add: Grant::Permit,
                remove: Grant::Permit,
                update: Grant::Permit,
            },
        )]),
        BTreeMap::new(),
        vec![],
    );
    let dir = TestDir::new();
    let base = init(&dir.root(), "big", &policy).unwrap();
    let rows: Vec<_> = (0..128).map(|k| r("r", &k.to_string(), &[])).collect();
    let head = head_bytes(&dir);
    assert!(matches!(
        preview_unit(
            &dir.root(),
            base,
            vec![add(&rows)],
            "big",
            Purpose::Direct,
            budget()
        ),
        Err(PreviewError::BudgetExceeded)
    ));
    assert_eq!(head_bytes(&dir), head);
    // Unit shape bounds: no steps, or too many, are not a replayable profile.
    assert!(UnitRequest::new(
        base,
        vec![],
        "k",
        Digest::from_bytes([0; 32]),
        Purpose::Direct
    )
    .is_err());
    let many = vec![add(&[r("r", "1", &[])]); MAX_STEPS + 1];
    assert!(UnitRequest::new(
        base,
        many,
        "k",
        Digest::from_bytes([0; 32]),
        Purpose::Direct
    )
    .is_err());
}

/// Delete every motif labelled `old`, one rule per match.
fn retire_old_template() -> Template {
    Template {
        left: Pattern {
            vars: BTreeMap::from([(
                "k".into(),
                Sort::Key {
                    relation: "motif".into(),
                },
            )]),
            rows: BTreeMap::from([(
                "m".into(),
                Atom {
                    relation: "motif".into(),
                    key: Term::Var("k".into()),
                    fields: BTreeMap::from([(
                        "label".into(),
                        Term::Const(Const::new(Sort::Attr { ty: Attr::Str }, "old").unwrap()),
                    )]),
                },
            )]),
            tests: BTreeSet::new(),
        },
        keep: BTreeSet::new(),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::new(),
        preserved_alias_groups: Vec::new(),
    }
}
fn guard(require: Require, selection: Selection) -> TemplateGuard {
    TemplateGuard {
        relation: "motif".into(),
        change: Change::Remove,
        template: retire_old_template(),
        query: Query {
            mode: Mode::Arbitrary,
            require,
            seed: BTreeMap::new(),
        },
        selection,
    }
}
fn guarded_policy(g: TemplateGuard) -> ProofPolicyV2 {
    ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::new(),
        vec![],
    )
    .with_guards(vec![g])
}
fn old(key: &str) -> (RowId, BTreeMap<String, String>) {
    r("motif", key, &[("label", "old")])
}

#[test]
fn exists_witness_cannot_authorize_unique_or_foreach() {
    // Only Unique/Unique, All/ForEach and All/Explicit are admitted pairings.
    let dir = TestDir::new();
    for (i, (require, selection)) in [
        (Require::Exists, Selection::Unique),
        (Require::Exists, Selection::ForEach),
        (
            Require::Exists,
            Selection::Explicit(Digest::from_bytes([1; 32])),
        ),
        (Require::Absent, Selection::Unique),
        (Require::Unique, Selection::ForEach),
        (Require::All, Selection::Unique),
        (
            Require::Unique,
            Selection::Explicit(Digest::from_bytes([1; 32])),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let bad = guarded_policy(guard(require, selection));
        assert!(
            matches!(
                init(&dir.0.join(format!("bad{i}")), "w", &bad),
                Err(PreviewError::InvalidSchema)
            ),
            "{require:?}/{selection:?}"
        );
    }

    // Unique: two matches are ambiguous. Even the least witness authorizes nothing.
    let unique = guarded_policy(guard(Require::Unique, Selection::Unique));
    let (dir, base) = seeded(&unique);
    let root = dir.root();
    let two = unit(&root, base, vec![add(&[old("a"), old("b")])], "two").unwrap();
    let head = head_bytes(&dir);
    for key in ["a", "b"] {
        let refused = preview_unit(
            &root,
            two.child,
            vec![del(&[old(key)])],
            key,
            Purpose::Direct,
            budget(),
        );
        assert!(
            matches!(
                refused,
                Err(PreviewError::PolicyDenied {
                    change: "guard",
                    ..
                })
            ),
            "{refused:?}"
        );
    }
    assert_eq!(head_bytes(&dir), head);
    // A genuine unique match is the only thing that is authorized.
    let (dir1, base1) = seeded(&unique);
    let one = unit(&dir1.root(), base1, vec![add(&[old("a")])], "one").unwrap();
    let ok = unit(&dir1.root(), one.child, vec![del(&[old("a")])], "retire").unwrap();
    verify(&dir1.root(), &ok, budget()).unwrap();
    // A different row at a unique-match parent is not the instantiation.
    let (dir2, base2) = seeded(&unique);
    let one = unit(&dir2.root(), base2, vec![add(&[old("a")])], "one").unwrap();
    let other = preview_unit(
        &dir2.root(),
        one.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "x",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(
            other,
            Err(PreviewError::PolicyDenied {
                change: "guard",
                ..
            })
        ),
        "{other:?}"
    );

    // ForEach: the request must be the entire expansion, in order.
    let each = guarded_policy(guard(Require::All, Selection::ForEach));
    let (dir, base) = seeded(&each);
    let root = dir.root();
    let three = unit(
        &root,
        base,
        vec![add(&[old("a"), old("b"), old("c")])],
        "three",
    )
    .unwrap();
    let head = head_bytes(&dir);
    let full = || vec![del(&[old("a")]), del(&[old("b")]), del(&[old("c")])];
    let attempts: Vec<(&str, Vec<Rule>)> = vec![
        ("partial", vec![del(&[old("a")]), del(&[old("b")])]),
        (
            "reordered",
            vec![del(&[old("b")]), del(&[old("a")]), del(&[old("c")])],
        ),
        ("merged", vec![del(&[old("a"), old("b"), old("c")])]),
        (
            "extra",
            vec![
                del(&[old("a")]),
                del(&[old("b")]),
                del(&[old("c")]),
                del(&[r("motif", "m1", &[("label", "a")])]),
            ],
        ),
    ];
    for (name, steps) in attempts {
        let refused = preview_unit(&root, three.child, steps, name, Purpose::Direct, budget());
        assert!(refused.is_err(), "{name}: {refused:?}");
        assert_eq!(head_bytes(&dir), head, "{name}");
    }
    // Stop before exhaustion preserves HEAD.
    let tiny = preview_unit(
        &root,
        three.child,
        full(),
        "tiny",
        Purpose::Direct,
        Budget::new(30, 64),
    );
    assert!(
        matches!(tiny, Err(PreviewError::BudgetExceeded)),
        "{tiny:?}"
    );
    assert_eq!(head_bytes(&dir), head);
    // The exact full expansion is accepted and freshly replayed.
    let receipt = unit(&root, three.child, full(), "full").unwrap();
    verify(&root, &receipt, budget()).unwrap();
    // NoMatch under ForEach is an empty expansion: nothing mutating is authorized.
    let refused = preview_unit(
        &root,
        receipt.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "nomatch",
        Purpose::Direct,
        budget(),
    );
    assert!(
        matches!(
            refused,
            Err(PreviewError::PolicyDenied {
                change: "guard",
                ..
            })
        ),
        "{refused:?}"
    );
}

#[test]
fn direct_rule_cannot_bypass_pinned_template() {
    let policy = guarded_policy(guard(Require::All, Selection::ForEach));
    let setup = || {
        let (dir, base) = seeded(&policy);
        let receipt = unit(&dir.root(), base, vec![add(&[old("a"), old("b")])], "more").unwrap();
        (dir, receipt.child)
    };
    let (dir, parent) = setup();
    let root = dir.root();
    // The template's own instance is accepted and replayed.
    let good = vec![del(&[old("a")]), del(&[old("b")])];
    let request = preview_unit(
        &root,
        parent,
        good.clone(),
        "inst",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    // A hand-altered instance of the same effect class: one row too few.
    let altered = vec![del(&[old("a")])];
    // Equivalent fresh parents: the identical altered request is refused on each,
    // before and after the instance was published elsewhere, with HEAD unchanged.
    for _ in 0..2 {
        let (fresh, fparent) = setup();
        assert_eq!(fparent.revision_seq, parent.revision_seq);
        let head = head_bytes(&fresh);
        let refused = preview_unit(
            &fresh.root(),
            fparent,
            altered.clone(),
            "alt",
            Purpose::Direct,
            budget(),
        );
        assert!(
            matches!(
                refused,
                Err(PreviewError::PolicyDenied {
                    change: "guard",
                    ..
                })
            ),
            "{refused:?}"
        );
        // Hand-built request that never saw preview: the writer refuses it too.
        let rows = Rows::from([
            r("motif", "m1", &[("label", "a")]),
            r("motif", "m2", &[("label", "b")]),
            old("b"),
        ]);
        let hand = UnitRequest::new(
            fparent,
            altered.clone(),
            "hand",
            result_digest(&rows, &schema()),
            Purpose::Direct,
        )
        .unwrap();
        assert!(apply_unit(&fresh.root(), &hand, budget()).is_err());
        assert_eq!(head_bytes(&fresh), head);
    }
    let receipt = apply_unit(&root, &request, budget()).unwrap();
    verify(&root, &receipt, budget()).unwrap();
    // The guard is policy: deleting it from the retained record changes nothing,
    // and a record for an altered instance cannot be forged by rewriting.
    let forged = rewrite(&root, &receipt, |rec| rec.request.steps.truncate(1));
    assert!(verify(&root, &forged, budget()).is_err());
}
