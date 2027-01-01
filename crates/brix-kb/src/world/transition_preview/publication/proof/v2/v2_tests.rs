use super::super::verify;
use super::*;
use crate::world::categorical::chase::ReadOnlyTgd;
use crate::world::transition_contract::{Atom, Attr, Const, Sort, Term};
use crate::world::transition_preview::proof_gate::prop::{
    PropOp, PropScalar, PropTerm, Scope, VarRef,
};
use crate::world::transition_preview::GateSource;
use crate::world::transition_preview::{current_base, AttrType, Relation};
use crate::world::CrashPoint;
use brix_canon::Domain;
use brix_kernel::{TermKind, GATE_PROFILE_V1, NO_AXIOMS_PROFILE_V1, PROOF_REGIME_PROFILE_V1};
use brix_semantic::{
    ArtifactRefV2, ContextDimensionsV2, ContextModelV2, ScenarioModeV2, TypedAssumptionV2,
};
use proof_gate::decision;
use proof_gate::instantiate;
use proof_gate::wire::{DecisionProof, GateEvidence, KernelProof, Side};
use proof_gate::ProofGatePolarity;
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
    GateV2::kernel(on, role, formula, limits())
}
fn kernel(r: &mut RecordV2) -> &mut KernelProof {
    match &mut r.sites[0].reports[0].evidence {
        GateEvidence::Kernel { proof } => proof,
        other => panic!("{other:?}"),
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
    // C-1 l.95-99: credentials are issued by the owner entry point, never by
    // an ordinary managed transition. A unit that writes only grant rows is an
    // issuance; anything else is an ordinary unit.
    let only_grants = steps.iter().all(|r| {
        [&r.left, &r.interface, &r.right]
            .into_iter()
            .all(|side| side.keys().all(|id| id.relation == "grant"))
    });
    if only_grants {
        return issue_credentials(root, base, steps, key, budget());
    }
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
    assert_eq!(report.target.gate, "requires-grant");
    assert_eq!(report.target.subject, Some(id("motif", "m1")));
    assert_eq!(report.judged_at.side, Side::Parent);
    let GateEvidence::Kernel { proof } = &report.evidence else {
        panic!()
    };
    assert_eq!(proof.grade.as_deref(), Some("proven"));
    assert_eq!(proof.trusted_components, ["brix-kernel", "inst"]);
    // The net diff removes m1, so the net site owes its own judgment (F2 l.372).
    assert_eq!(record.sites[1].reports.len(), 1);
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
    // Refused: an ordinary unit may not write the credential (and the gate
    // would read the parent in any case).
    assert!(combined.is_err());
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
    // An ordinary unit cannot issue the credential at all (C-1 l.95-99).
    assert!(matches!(
        preview_unit(
            &root,
            base,
            vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
            "g",
            Purpose::Direct,
            budget(),
        ),
        Err(PreviewError::PolicyDenied { .. })
    ));
    // The owner issues it independently; it then genuinely pre-exists, and the
    // ordinary writer may consume (but never remove) it.
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    assert!(preview_unit(
        &root,
        g.child,
        vec![del(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "withdraw",
        Purpose::Direct,
        budget(),
    )
    .is_err());
    unit(
        &root,
        g.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "retire",
    )
    .unwrap();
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
    assert_eq!(
        record.sites[0].reports[0]
            .target
            .action
            .as_ref()
            .map(|t| t.change),
        Some(Change::Remove)
    );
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
    let ok_steps = vec![del(&[r("motif", "m1", &[("label", "a")])])];
    let receipt = unit(&root, g.child, ok_steps, "ok").unwrap();
    verify(&root, &receipt, budget()).unwrap();
    let r1 = rewrite(&root, &receipt, |rec| rec.sites[1].reports.clear());
    assert!(verify(&root, &r1, budget()).is_err());
    let r2 = rewrite(&root, &r1, |rec| {
        rec.sites.pop();
    });
    assert!(verify(&root, &r2, budget()).is_err());
}

/// M9 (carried over): `recheck_applied_gate` must replay the retained record
/// (`verify_committed`), not trust its bytes. A well-formed record whose gate
/// report is semantically forged (role swapped), with the record, the child
/// revision and HEAD all rehashed consistently, passes every digest fence;
/// only the independent replay refuses it. Mutation: drop the
/// `verify_committed` call in `recheck_applied_gate` and this test fails.
#[test]
fn recheck_applied_gate_replays_and_refuses_a_consistently_rehashed_forgery() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let g = unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "grant",
    )
    .unwrap();
    let receipt = unit(
        &root,
        g.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "retire",
    )
    .unwrap();
    let site = Site::Step { index: 0 };
    let subject = id("motif", "m1");
    // Control: the genuine record answers with the authorization judgment.
    let genuine = recheck_applied_gate(
        &root,
        receipt.parent,
        receipt.child,
        &site,
        "requires-grant",
        Some(&subject),
        budget(),
    )
    .unwrap()
    .unwrap();
    assert!(genuine.positive);
    assert_eq!(genuine.role, ProofGateRole::Authorization);
    // Forge: swap the role in the retained report and rehash everything.
    let forged = rewrite(&root, &receipt, |rec| {
        rec.sites[0].reports[0].target.role = ProofGateRole::Integrity;
    });
    // The forgery decodes and passes the digest fences (the retained record is
    // readable at the forged pin) ...
    let world = WorldSession::open_transition_for_views(&root).unwrap();
    let pinned = world.pin_revision(forged.child.revision_seq).unwrap();
    let (rec, digest) = retained_record(&world, &pinned.revision).unwrap();
    assert_eq!(digest, forged.record_digest);
    assert_eq!(
        rec.sites[0].reports[0].target.role,
        ProofGateRole::Integrity
    );
    // ... but the independent replay refuses it, so no judgment is returned.
    assert!(verify(&root, &forged, budget()).is_err());
    let refused = recheck_applied_gate(
        &root,
        forged.parent,
        forged.child,
        &site,
        "requires-grant",
        Some(&subject),
        budget(),
    );
    assert!(
        matches!(refused, Err(PreviewError::InvalidRecord)),
        "a forged retained gate record must be refused, got {refused:?}"
    );
}

/// Blocker 2 (Astra 6.3): the shared finish-gate verifier replays every policy
/// `FinishIntegrity` gate at an exact published target, with no unit involved.
fn finish_intent(target: Base) -> FinishIntent {
    FinishIntent::new(
        Ref {
            format: "brix.world.goal@1".into(),
            digest: Digest::from_bytes([3; 32]),
        },
        target,
        &[],
        &[],
    )
}

#[test]
fn recheck_finish_gates_replays_policy_finish_gates_at_a_published_pin() {
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::from([
            (
                "always-false".into(),
                gate(
                    GateOn::FinishIntegrity,
                    ProofGateRole::Integrity,
                    Formula::False,
                ),
            ),
            (
                "always-true".into(),
                gate(
                    GateOn::FinishIntegrity,
                    ProofGateRole::Integrity,
                    Formula::True,
                ),
            ),
        ]),
        vec![],
    );
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let head = head_bytes(&dir);
    match recheck_finish_gates(&root, &finish_intent(base), None, &mut budget()).unwrap() {
        FinishGates::Violated(j) => {
            assert_eq!(j.gate, "always-false");
            assert!(!j.positive);
            assert_eq!(j.site, Site::Finish);
            // The dual is retained outside HEAD and replays for its intent only.
            assert_eq!(j.evidence.format, VIOLATION_FORMAT);
            let v =
                verify_finish_violation(&root, &finish_intent(base), &j.evidence, &mut budget())
                    .unwrap();
            assert_eq!(v.gate(), "always-false");
            let mut other = finish_intent(base);
            other.goal.digest = Digest::from_bytes([4; 32]);
            assert!(
                verify_finish_violation(&root, &other, &j.evidence, &mut budget()).is_err(),
                "a dual must not replay under another goal's intent"
            );
            let kept = load_finish_intent(&root, &finish_intent(base).digest().unwrap()).unwrap();
            assert_eq!(kept, finish_intent(base));
        }
        other => panic!("a false finish gate must be violated: {other:?}"),
    }
    match recheck_finish_gates(
        &root,
        &finish_intent(base),
        Some("always-true"),
        &mut budget(),
    )
    .unwrap()
    {
        FinishGates::Holds(js) => {
            assert_eq!(js.len(), 1);
            assert!(js[0].positive);
            assert_eq!(js[0].grade.as_deref(), Some("proven"));
        }
        other => panic!("{other:?}"),
    }
    // A pin that is not the published pin is refused, never judged.
    let wrong = Base {
        revision_digest: Digest::from_bytes([9; 32]),
        ..base
    };
    assert!(recheck_finish_gates(&root, &finish_intent(wrong), None, &mut budget()).is_err());
    assert_eq!(head_bytes(&dir), head);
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
            Rule {
                left: Rows::from([r("motif", "m1", &[("label", "a")])]),
                interface: Rows::from([r("motif", "m1", &[("label", "a")])]),
                right: Rows::from([
                    r("motif", "m1", &[("label", "a")]),
                    r("use", "u1", &[("motif", "m1")]),
                ]),
            },
            Rule {
                left: Rows::from([
                    r("motif", "m1", &[("label", "a")]),
                    r("use", "u1", &[("motif", "m1")]),
                ]),
                interface: Rows::from([r("motif", "m1", &[("label", "a")])]),
                right: Rows::from([r("motif", "m1", &[("label", "a")])]),
            },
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
    assert_eq!(net.reports[0].target.gate, "unit-invariant");
    assert_eq!(net.reports[0].target.subject, None);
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
        goal: Default::default(),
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
            goal: None,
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
        vec![add(&[r("motif", "gy", &[("label", "y")])])],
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
            del(&[r("motif", "m1", &[("label", "a")])]),
            add(&[r("motif", "m5", &[("label", "e")])]),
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
                let t = &mut kernel(r).term_hex;
                let c = t.pop().unwrap();
                t.push(flip(c));
            }),
        ),
        (
            "polarity",
            Box::new(|r| kernel(r).polarity = ProofGatePolarity::DualHolds),
        ),
        (
            "context",
            Box::new(|r| kernel(r).context_id = Digest::from_bytes([1; 32])),
        ),
        (
            "proposition",
            Box::new(|r| kernel(r).proposition_id = Digest::from_bytes([1; 32])),
        ),
        (
            "certificate",
            Box::new(|r| kernel(r).certificate = Digest::from_bytes([1; 32])),
        ),
        ("grade", Box::new(|r| kernel(r).grade = None)),
        (
            "components",
            Box::new(|r| {
                kernel(r).trusted_components.pop();
            }),
        ),
        (
            "role",
            Box::new(|r| r.sites[0].reports[0].target.role = ProofGateRole::Integrity),
        ),
        (
            "subject",
            Box::new(|r| r.sites[0].reports[0].target.subject = Some(id("motif", "m2"))),
        ),
        (
            "site",
            Box::new(|r| r.sites[0].site = Site::Step { index: 1 }),
        ),
        (
            "pin",
            Box::new(|r| r.sites[0].reports[0].judged_at.parent.revision_seq += 1),
        ),
        (
            "reads",
            Box::new(|r| r.sites[0].reports[0].reads.footprint = Digest::from_bytes([2; 32])),
        ),
        (
            "program",
            Box::new(|r| r.sites[0].reports[0].target.gate_program = Digest::from_bytes([2; 32])),
        ),
        (
            "binding",
            Box::new(|r| kernel(r).binding = Digest::from_bytes([2; 32])),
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

    // Sub-cases: the kernel says Ok about a context or verdict that is not the
    // canonical one. None of them is positive evidence.
    let policy = grant_policy();
    let world = WorldSession::open_transition_for_views(&root).unwrap();
    let snap =
        pinned_snapshot_with_program(&world, g.child, &policy.schema, policy.digest().unwrap())
            .unwrap();
    let parent_rows = scan(&snap, &policy.schema).unwrap();
    drop(world);
    let honest_report = original.sites[0].reports[0].clone();
    let binding = honest_report.target.clone();
    let formula = granted();
    let input = instantiate::FormulaInput {
        schema: &policy.schema,
        binding: &binding,
        formula: &formula,
        limits: limits(),
        rows: &parent_rows,
    };
    let honest = instantiate::judge(&input, &mut budget()).unwrap();
    match &honest_report.evidence {
        GateEvidence::Kernel { proof } => assert_eq!(*proof, honest.proof),
        other => panic!("{other:?}"),
    }
    // An independent rebuild of the correct context bytes yields the same id.
    let rebuilt = {
        let a = |kind: &str, bytes: Vec<u8>| ArtifactRefV2 {
            kind: kind.into(),
            digest: Digest::of(Domain::Value, &bytes),
        };
        let d = "brix.world.transition";
        let model = ContextModelV2::new(
            ContextDimensionsV2 {
                parent: None,
                program: Some(a(
                    instantiate::PROGRAM_KIND,
                    instantiate::program_bytes(&binding),
                )),
                world: Some(a(
                    instantiate::BINDING_KIND,
                    instantiate::binding_bytes(&binding),
                )),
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
        model.id().digest()
    };
    assert_eq!(rebuilt, honest.proof.context_id, "independent rebuild");
    assert_eq!(rebuilt, honest.proof.context.digest);
    verify(&root, &current, budget()).unwrap();

    let mut wrong_role = binding.clone();
    wrong_role.role = ProofGateRole::Integrity;
    let mut wrong_program = binding.clone();
    wrong_program.gate_program = Digest::from_bytes([3; 32]);
    let mut wrong_subject = binding.clone();
    wrong_subject.subject = Some(id("motif", "m2"));
    let wrong_budget = |step: Option<u64>, depth: Option<u64>| instantiate::Tweak {
        step_budget: step,
        depth_budget: depth,
        ..Default::default()
    };
    // Context-shaped deviations: the kernel accepts, the evidence differs.
    let context_cases: Vec<(&str, instantiate::Tweak)> = vec![
        (
            "nonempty gamma",
            instantiate::Tweak {
                assumptions: vec![TypedAssumptionV2 {
                    name: "a".into(),
                    schema: "brix.test".into(),
                    canonical_value: vec![1, 2, 3],
                }],
                ..Default::default()
            },
        ),
        ("wrong step budget", wrong_budget(Some(7), None)),
        ("wrong depth budget", wrong_budget(None, Some(7))),
        (
            "wrong role",
            instantiate::Tweak {
                binding: Some(wrong_role),
                ..Default::default()
            },
        ),
        (
            "wrong program",
            instantiate::Tweak {
                binding: Some(wrong_program),
                ..Default::default()
            },
        ),
        (
            "wrong subject",
            instantiate::Tweak {
                binding: Some(wrong_subject),
                ..Default::default()
            },
        ),
    ];
    let mut accepted_by_kernel = 0;
    for (name, tweak) in context_cases {
        match instantiate::judge_with(&input, &mut budget(), &tweak) {
            Err(_) => {}
            Ok(j) => {
                accepted_by_kernel += 1;
                assert_ne!(j.proof, honest.proof, "{name}: evidence must differ");
                assert!(
                    instantiate::verify(&input, &j.proof, &j.locus, &j.reads, &mut budget())
                        .is_err(),
                    "{name}: direct replay"
                );
                let broken = rewrite(&root, &current, |rec| *kernel(rec) = j.proof.clone());
                assert!(
                    verify(&root, &broken, budget()).is_err(),
                    "{name}: publication replay"
                );
                current = rewrite(&root, &broken, |rec| *rec = original.clone());
                verify(&root, &current, budget()).unwrap();
            }
        }
    }
    assert!(
        accepted_by_kernel > 0,
        "at least one deviation must reach the kernel so the check is not vacuous"
    );
    // Injected inner verdicts: a wrong term is Rejected, a tiny kernel budget is
    // Exhausted; neither produces evidence at all.
    let rejected = instantiate::Tweak {
        term: Some(TermKind::Unsupported("forged".into())),
        ..Default::default()
    };
    assert!(
        instantiate::judge_with(&input, &mut budget(), &rejected).is_err(),
        "inner Rejected verdict is no evidence"
    );
    let exhausted = instantiate::Tweak {
        kernel_steps: Some(1),
        ..Default::default()
    };
    assert!(
        instantiate::judge_with(&input, &mut budget(), &exhausted).is_err(),
        "inner ResourceExhausted verdict is no evidence"
    );
    verify(&root, &current, budget()).unwrap();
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
            vec![add(&[r("motif", "m3", &[("label", "c")])])],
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
    // A loser either sees the advanced HEAD (stale) or, under load, times out
    // on the writer lock (`COMMIT_LOCK_WAIT`). Both are clean, retryable
    // refusals that publish nothing; exactly one successor is the invariant.
    assert!(results.iter().filter(|r| r.is_err()).all(|r| matches!(
        r,
        Err(PreviewError::World(
            WorldError::StaleBaseRevision { .. } | WorldError::WorldLocked(_)
        ))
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

// ---------------------------------------------------------------------------
// GP2: DecisionAllows gates, retained violation duals, failure taxonomy
// ---------------------------------------------------------------------------

const ALLOW_LABEL_A: &str = "input name: Str\n\
propose allow() priority 1 when name == \"a\" = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";
const ALLOW_LABEL_B: &str = "input name: Str\n\
propose allow() priority 1 when name == \"b\" = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";

fn decision_req(source: &str, read: GateSource) -> DecisionRequirement {
    DecisionRequirement {
        source: source.into(),
        inputs: BTreeMap::from([(
            "name".to_owned(),
            decision::DecisionInput {
                read,
                ty: AttrType::Str,
            },
        )]),
        profile: decision::profile_ref(),
    }
}
/// Removing a motif is authorized by a finite decision on its label at the
/// parent; an integrity decision keeps m2's label at the result.
fn decision_policy() -> ProofPolicyV2 {
    ProofPolicyV2::new(
        schema(),
        actions(Grant::RequireProof, Grant::Deny),
        BTreeMap::from([
            (
                "retire-a".to_owned(),
                GateV2::decision(
                    remove_motif(),
                    ProofGateRole::Authorization,
                    decision_req(
                        ALLOW_LABEL_A,
                        GateSource::Subject {
                            field: "label".into(),
                        },
                    ),
                ),
            ),
            (
                "m2-stays-b".to_owned(),
                GateV2::decision(
                    GateOn::EveryUnit,
                    ProofGateRole::Integrity,
                    decision_req(
                        ALLOW_LABEL_B,
                        GateSource::Fixed {
                            row: id("motif", "m2"),
                            field: "label".into(),
                        },
                    ),
                ),
            ),
        ]),
        vec![],
    )
}
fn forced_request(root: &Path, base: Base, steps: Vec<Rule>, key: &str) -> UnitRequest {
    let world = WorldSession::open_transition_for_views(root).unwrap();
    let policy = load_v2(&world).unwrap();
    let snap = pinned_snapshot_with_program(&world, base, &policy.schema, policy.digest().unwrap())
        .unwrap();
    let mut rows = scan(&snap, &policy.schema).unwrap();
    for step in &steps {
        rows = stage_rows(rows, &policy.schema, step).unwrap().after;
    }
    UnitRequest::new(
        base,
        steps,
        key,
        result_digest(&rows, &policy.schema),
        Purpose::Direct,
    )
    .unwrap()
}
fn decision_of(r: &mut RecordV2, site: usize, report: usize) -> &mut DecisionProof {
    match &mut r.sites[site].reports[report].evidence {
        GateEvidence::Decision { proof } => proof,
        other => panic!("{other:?}"),
    }
}

#[test]
fn decision_gate_authorizes_at_parent_integrity_at_result_and_replays() {
    let (dir, base) = seeded(&decision_policy());
    let root = dir.root();
    // m1 has label "a": the finite decision allows the removal.
    let receipt = unit(
        &root,
        base,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "retire",
    )
    .unwrap();
    verify(&root, &receipt, budget()).unwrap();
    let record = record_of(&root, &receipt);
    let auth = &record.sites[0].reports[0];
    assert_eq!(auth.target.gate, "retire-a");
    assert_eq!(auth.judged_at.side, Side::Parent);
    assert!(auth.is_positive());
    let GateEvidence::Decision { proof } = &auth.evidence else {
        panic!("decision evidence expected")
    };
    assert!(proof.allowed);
    assert!(auth.blobs.is_some(), "input shard and bundle are retained");
    // The integrity decision ran at the net site against the result.
    let net = record.sites.last().unwrap();
    assert_eq!(net.site, Site::Net);
    let integrity = net
        .reports
        .iter()
        .find(|rep| rep.target.gate == "m2-stays-b")
        .unwrap();
    assert_eq!(integrity.judged_at.side, Side::Result);
    assert_eq!(integrity.target.role, ProofGateRole::Integrity);
    assert!(integrity.is_positive());
}

#[test]
fn decision_refusal_retains_dual_and_never_labels_it_refuted() {
    let (dir, base) = seeded(&decision_policy());
    let root = dir.root();
    let head = head_bytes(&dir);
    // m2 has label "b": the decision denies, so the removal is refused.
    let req = forced_request(
        &root,
        base,
        vec![del(&[r("motif", "m2", &[("label", "b")])])],
        "retire-m2",
    );
    let ApplyError::Refused(refusal) = apply2(&root, &req, budget()).unwrap_err() else {
        panic!("refusal expected")
    };
    assert_eq!(refusal.kind, FailureKind::ProofViolated);
    assert_eq!(head_bytes(&dir), head, "refusal leaves HEAD unchanged");
    let evidence = refusal.evidence.clone().unwrap();
    assert_eq!(evidence.format, VIOLATION_FORMAT);
    let site = refusal.site.clone().unwrap();
    let verified = verify_violation(&root, &req, &site, &evidence, budget()).unwrap();
    assert_eq!(verified.gate(), "retire-a");
    assert_eq!(verified.subject(), Some(&id("motif", "m2")));
    let bytes =
        fs::read(violations_dir(&root).join(format!("{}.json", evidence.digest.to_hex()))).unwrap();
    assert!(!String::from_utf8_lossy(&bytes)
        .to_lowercase()
        .contains("refuted"));
    let blob = GateViolation::from_json(&bytes).unwrap();
    assert!(!blob.report.is_positive());
    let GateEvidence::Decision { proof } = &blob.report.evidence else {
        panic!()
    };
    assert!(!proof.allowed, "the dual is a denied audited decision");
}

#[test]
fn decision_report_forgeries_fail_replay() {
    let (dir, base) = seeded(&decision_policy());
    let root = dir.root();
    let good = unit(
        &root,
        base,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "retire",
    )
    .unwrap();
    verify(&root, &good, budget()).unwrap();
    let original = record_of(&root, &good);
    type Edit = Box<dyn Fn(&mut RecordV2)>;
    let flip = |s: &mut String| {
        let c = s.pop().unwrap();
        s.push(if c == '0' { '1' } else { '0' });
    };
    let edits: Vec<(&str, Edit)> = vec![
        (
            "allowed flipped",
            Box::new(|r| decision_of(r, 0, 0).allowed = false),
        ),
        (
            "bundle bytes",
            Box::new(move |r| flip(&mut r.sites[0].reports[0].blobs.as_mut().unwrap().bundle_hex)),
        ),
        (
            "inputs bytes",
            Box::new(move |r| flip(&mut r.sites[0].reports[0].blobs.as_mut().unwrap().inputs_hex)),
        ),
        (
            "blobs dropped",
            Box::new(|r| r.sites[0].reports[0].blobs = None),
        ),
        (
            "receipt",
            Box::new(|r| decision_of(r, 0, 0).receipt = Digest::from_bytes([4; 32])),
        ),
        (
            "binding",
            Box::new(|r| decision_of(r, 0, 0).binding = Digest::from_bytes([4; 32])),
        ),
        (
            "expected program",
            Box::new(|r| decision_of(r, 0, 0).expected_program = Digest::from_bytes([4; 32])),
        ),
        (
            "role at wrong side",
            Box::new(|r| r.sites[0].reports[0].judged_at.side = Side::Result),
        ),
    ];
    let mut current = good.clone();
    for (name, edit) in edits {
        let broken = rewrite(&root, &current, |rec| edit(rec));
        assert!(
            verify(&root, &broken, budget()).is_err(),
            "{name} must fail replay"
        );
        current = rewrite(&root, &broken, |rec| *rec = original.clone());
        verify(&root, &current, budget()).unwrap();
    }
    // Type confusion: a kernel proof cannot stand in for a decision gate.
    let forged = rewrite(&root, &current, |rec| {
        let report = &mut rec.sites[0].reports[0];
        report.evidence = GateEvidence::Kernel {
            proof: KernelProof {
                binding: Digest::from_bytes([1; 32]),
                context: Ref {
                    format: instantiate::CONTEXT_FORMAT.into(),
                    digest: Digest::from_bytes([1; 32]),
                },
                context_id: Digest::from_bytes([1; 32]),
                proposition_id: Digest::from_bytes([1; 32]),
                polarity: ProofGatePolarity::Holds,
                grade: Some("proven".into()),
                trusted_components: vec!["brix-kernel".into(), "inst".into()],
                term_hex: String::new(),
                verifier: Digest::from_bytes([1; 32]),
                certificate: Digest::from_bytes([1; 32]),
            },
        };
        report.blobs = None;
    });
    assert!(verify(&root, &forged, budget()).is_err(), "type confusion");
}

#[test]
fn violation_blob_is_retained_replayed_and_never_trusted_alone() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let head = head_bytes(&dir);
    let steps = vec![del(&[r("motif", "m1", &[("label", "a")])])];
    let req = forced_request(&root, base, steps.clone(), "early");
    let ApplyError::Refused(refusal) = apply2(&root, &req, budget()).unwrap_err() else {
        panic!("refusal expected")
    };
    assert_eq!(refusal.kind, FailureKind::ProofViolated);
    assert_eq!(refusal.gate.as_deref(), Some("requires-grant"));
    assert_eq!(refusal.site, Some(Site::Step { index: 0 }));
    assert!(refusal.rows.contains(&id("motif", "m1")));
    assert_eq!(head_bytes(&dir), head, "refusal publishes nothing");
    let evidence = refusal.evidence.clone().unwrap();
    assert_eq!(evidence.format, VIOLATION_FORMAT);
    let site = Site::Step { index: 0 };
    let v = verify_violation(&root, &req, &site, &evidence, budget()).unwrap();
    assert_eq!(v.gate(), "requires-grant");
    assert_eq!(v.site(), &site);
    assert_eq!(v.evidence(), &evidence);

    // The retained blob is the dual: a Violated kernel judgment with no grade.
    let path = violations_dir(&root).join(format!("{}.json", evidence.digest.to_hex()));
    let bytes = fs::read(&path).unwrap();
    assert!(!String::from_utf8_lossy(&bytes)
        .to_lowercase()
        .contains("refuted"));
    let blob = GateViolation::from_json(&bytes).unwrap();
    assert_eq!(blob.request, req.digest().unwrap());
    let GateEvidence::Kernel { proof } = &blob.report.evidence else {
        panic!()
    };
    assert_eq!(proof.polarity, ProofGatePolarity::DualHolds);
    assert_eq!(proof.grade, None);
    // A repeated refusal retains the identical blob.
    let ApplyError::Refused(again) = apply2(&root, &req, budget()).unwrap_err() else {
        panic!()
    };
    assert_eq!(again.evidence, Some(evidence.clone()));

    // The blob alone proves nothing: every mismatch is refused.
    let other_req = forced_request(&root, base, steps.clone(), "other-key");
    assert!(verify_violation(&root, &other_req, &site, &evidence, budget()).is_err());
    assert!(verify_violation(&root, &req, &Site::Net, &evidence, budget()).is_err());
    let mut wrong_format = evidence.clone();
    wrong_format.format = "brix.world.gate-violation@2".into();
    assert!(verify_violation(&root, &req, &site, &wrong_format, budget()).is_err());
    let mut wrong_digest = evidence.clone();
    wrong_digest.digest = Digest::from_bytes([9; 32]);
    assert!(verify_violation(&root, &req, &site, &wrong_digest, budget()).is_err());
    // A tampered blob no longer matches its digest.
    let mut tampered = bytes.clone();
    let last = tampered.iter().rposition(|b| b.is_ascii_digit()).unwrap();
    tampered[last] = if tampered[last] == b'0' { b'1' } else { b'0' };
    fs::write(&path, &tampered).unwrap();
    assert!(verify_violation(&root, &req, &site, &evidence, budget()).is_err());
    // A positive report stored under its own digest is never a violation.
    let mut positive = blob.clone();
    let good_world = seeded(&grant_policy());
    let g = unit(
        &good_world.0.root(),
        good_world.1,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let ok = unit(
        &good_world.0.root(),
        g.child,
        vec![del(&[r("motif", "m1", &[("label", "a")])])],
        "del",
    )
    .unwrap();
    positive.report = record_of(&good_world.0.root(), &ok).sites[0].reports[0].clone();
    assert!(positive.report.is_positive());
    let pbytes = encode_document(&positive).unwrap();
    let pdigest = positive.digest().unwrap();
    fs::write(
        violations_dir(&root).join(format!("{}.json", pdigest.to_hex())),
        pbytes,
    )
    .unwrap();
    let pref = Ref {
        format: VIOLATION_FORMAT.into(),
        digest: pdigest,
    };
    assert!(verify_violation(&root, &req, &site, &pref, budget()).is_err());
    // A self-consistent forged dual (right request, site and digest, but a
    // report the gate never produced) is refused by the replay comparison.
    let mut forged = blob.clone();
    forged.report.target.subject = Some(id("motif", "m2"));
    let fdigest = forged.digest().unwrap();
    fs::write(
        violations_dir(&root).join(format!("{}.json", fdigest.to_hex())),
        encode_document(&forged).unwrap(),
    )
    .unwrap();
    let fref = Ref {
        format: VIOLATION_FORMAT.into(),
        digest: fdigest,
    };
    assert!(verify_violation(&root, &req, &site, &fref, budget()).is_err());
    // Restored, the genuine blob replays again, and still does after the parent
    // has moved on: the replay is pinned to the request's own base.
    fs::write(&path, &bytes).unwrap();
    unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    verify_violation(&root, &req, &site, &evidence, budget()).unwrap();
}

#[test]
fn failure_kinds_classify_every_refusal() {
    use PreviewError as E;
    let cases: Vec<(PreviewError, FailureKind)> = vec![
        (E::InvalidSchema, FailureKind::Invalid),
        (E::InvalidRequestKey, FailureKind::Invalid),
        (E::PinMismatch, FailureKind::StaleBase),
        (E::ResultMismatch, FailureKind::Structural),
        (
            E::ProofViolated {
                gate: "g".into(),
                subject: id("motif", "m1"),
            },
            FailureKind::ProofViolated,
        ),
        (
            E::GateInconclusive {
                gate: "g".into(),
                reason: "x".into(),
            },
            FailureKind::Inconclusive,
        ),
        (E::BudgetExceeded, FailureKind::ReplayLimit),
        (E::InvalidRecord, FailureKind::InvalidRecord),
    ];
    for (error, kind) in cases {
        assert_eq!(classify(&error), kind, "{error:?}");
    }
    // End to end through apply2: stale base, policy denial, violated proof.
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let seeded_head = head_bytes(&dir);
    unit(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "g",
    )
    .unwrap();
    let stale = forced_request(
        &root,
        base,
        vec![add(&[r("motif", "m3", &[("label", "c")])])],
        "stale",
    );
    let ApplyError::Refused(stale_refusal) = apply2(&root, &stale, budget()).unwrap_err() else {
        panic!()
    };
    assert_eq!(stale_refusal.kind, FailureKind::StaleBase);
    assert_ne!(head_bytes(&dir), seeded_head);
    let granted_m2 = unit(
        &root,
        current_base(&root).unwrap(),
        vec![add(&[r("grant", "g2", &[("for_motif", "m2")])])],
        "g2",
    )
    .unwrap();
    let head = granted_m2.child;
    // A net Update of motif is Deny in this policy.
    let denied = preview_unit(
        &root,
        head,
        vec![
            del(&[r("motif", "m2", &[("label", "b")])]),
            add(&[r("motif", "m2", &[("label", "z")])]),
        ],
        "upd",
        Purpose::Direct,
        budget(),
    )
    .unwrap_err();
    assert_eq!(classify(&denied), FailureKind::PolicyDenied, "{denied:?}");
    // m3 has no grant: the removal violates its Authorization gate.
    let violating = forced_request(
        &root,
        head,
        vec![
            del(&[r("motif", "m1", &[("label", "a")])]),
            add(&[r("motif", "m3", &[("label", "c")])]),
            del(&[r("motif", "m3", &[("label", "c")])]),
        ],
        "no-grant",
    );
    let ApplyError::Refused(vr) = apply2(&root, &violating, budget()).unwrap_err() else {
        panic!()
    };
    assert_eq!(vr.kind, FailureKind::ProofViolated);
    assert!(vr.evidence.is_some());
    // An exhausted run meter is a replay limit, not a violation.
    let ApplyError::Refused(limited) = apply2(&root, &violating, Budget::new(1, 64)).unwrap_err()
    else {
        panic!()
    };
    assert_eq!(limited.kind, FailureKind::ReplayLimit);
    assert!(limited.evidence.is_none(), "no dual for a limit");
}

#[test]
fn apply2_edge_replays_through_verify_edge() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let req = preview_unit(
        &root,
        base,
        vec![add(&[r("motif", "m3", &[("label", "c")])])],
        "g",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = apply2(&root, &req, budget()).unwrap();
    assert!(!receipt.replay);
    assert_eq!(receipt.edge.request, req.digest().unwrap());
    let verified = verify_edge(&root, &receipt.edge, budget()).unwrap();
    assert_eq!(verified.edge(), &receipt.edge);
    // Idempotent redelivery is reported as a replay of the same edge.
    let again = apply2(&root, &req, budget()).unwrap();
    assert!(again.replay);
    assert_eq!(again.edge, receipt.edge);
    // A forged edge is refused.
    let mut forged = receipt.edge.clone();
    forged.record = Digest::from_bytes([5; 32]);
    assert!(verify_edge(&root, &forged, budget()).is_err());
}

/// Sibling-scope privacy audit. `CheckedTransition` and the managed writer are
/// `pub(in crate::world)`, so a sibling module could in principle name them; the
/// only protection is that the token's constructor is private to `publication`.
/// This test pins the exact set of files allowed to build a token or call the
/// writer, so a new caller anywhere else in the crate fails the build gate.
#[test]
fn checked_constructor_and_writer_have_no_sibling_callers() {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let publication = "world/transition_preview/publication";
    let session = [
        "world/session.rs",
        "world/session/managed.rs",
        "world/session/managed_tests.rs",
    ];
    // (needle, allowed path prefixes or names)
    let rules: [(&str, Vec<&str>); 5] = [
        ("CheckedTransition::new(", vec![publication]),
        (
            "for_managed_tests(",
            vec![publication, "world/session/managed_tests.rs"],
        ),
        (
            "publish_checked_transition(",
            vec![
                publication,
                "world/session/managed.rs",
                "world/session/managed_tests.rs",
            ],
        ),
        (
            "create_proof_transition(",
            vec![
                publication,
                "world/session.rs",
                "world/session/managed_tests.rs",
            ],
        ),
        (
            "with_transition_writer(",
            vec![
                publication,
                "world/session/managed.rs",
                "world/session/managed_tests.rs",
            ],
        ),
    ];
    let _ = session;
    let mut found = 0;
    for file in &files {
        let rel = file
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(file).unwrap();
        for (needle, allowed) in &rules {
            if text.contains(needle) {
                found += 1;
                assert!(
                    allowed.iter().any(|a| rel.starts_with(a)),
                    "{rel} must not use {needle}"
                );
            }
        }
    }
    assert!(found > 0, "the audit must see the real call sites");
    // The token constructor itself stays private to its module.
    let publication_rs =
        fs::read_to_string(src.join("world/transition_preview/publication.rs")).unwrap();
    assert!(publication_rs.contains("    fn new(\n        parent_seq: u64,"));
    assert!(!publication_rs.contains("pub fn new(\n        parent_seq"));
    assert!(!publication_rs.contains("pub(in crate::world) fn new(\n        parent_seq"));
}

#[test]
fn review2_guard_requires_the_exact_rule() {
    let policy = guarded_policy(guard(Require::All, Selection::ForEach));
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let parent = unit(&root, base, vec![add(&[old("x")])], "more")
        .unwrap()
        .child;
    preview_unit(
        &root,
        parent,
        vec![del(&[old("x")])],
        "valid",
        Purpose::Direct,
        budget(),
    )
    .unwrap();
    // The pinned template only deletes x. This different Rule2 also
    // requires an unrelated motif m1 as a match and preserved interface.
    use crate::world::transition_contract::Row;
    let as_row = |(id, fields)| Row { id, fields };
    let context = as_row(r("motif", "m1", &[("label", "a")]));
    let rule = Rule2 {
        left: vec![context.clone(), as_row(old("x"))],
        interface: vec![context.clone()],
        right: vec![context],
    };
    let req = unchecked_steps(
        &root,
        parent,
        vec![StepDto::Rule2(rule)],
        "extra",
        Purpose::Direct,
    )
    .unwrap();
    if let Ok(receipt) = apply2(&root, &req, budget()) {
        verify_edge(&root, &receipt.edge, budget()).unwrap();
        panic!(
            "extra context authorized and verified at {}",
            receipt.edge.child.revision_seq
        );
    }
    assert_eq!(current_base(&root).unwrap(), parent);
}

#[test]
fn review2_guard_seed_admitted_before_init() {
    let mut g = guard(Require::Unique, Selection::Unique);
    g.query.seed.insert(
        "k".into(),
        crate::world::transition_contract::Value::Const(
            Const::new(Sort::Attr { ty: Attr::Str }, "old").unwrap(),
        ),
    );
    let dir = TestDir::new();
    let init_result = init(&dir.root(), "bad-seed", &guarded_policy(g));
    assert!(
        init_result.is_err(),
        "k is a motif key, got {init_result:?}"
    );
}

#[test]
fn review2_rehashed_record_drops_final_goal() {
    use crate::world::categorical::final_goal::FinalRow;
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::new(),
        vec![],
    );
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let obligation = FinalRow {
        relation: "motif".into(),
        key: "m1".into(),
        fields: Some(BTreeMap::from([("label".into(), "a".into())])),
    };
    let good = unit_with(
        &root,
        base,
        vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])],
        "finish",
        Purpose::Finish {
            spec: finish_spec(),
            goal: FinalGoal {
                revisions: vec![obligation],
                ..Default::default()
            },
        },
    );
    verify(&root, &good, budget()).unwrap();
    let mut weaker = rewrite(&root, &good, |record| {
        let Purpose::Finish { goal, .. } = &mut record.request.purpose else {
            panic!()
        };
        goal.revisions.clear();
    });
    let updated = record_of(&root, &weaker);
    assert!(verify(&root, &good, budget()).is_err());
    weaker.request_digest = updated.request.digest().unwrap();
    assert_ne!(weaker.request_digest, good.request_digest);
    assert!(
        verify(&root, &weaker, budget()).is_err(),
        "unchanged FinishCheck {:?} verified for a weaker record",
        updated.finish
    );
}

#[test]
fn continue_or_intent_finish_without_retained_goal_is_refused() {
    use crate::world::categorical::final_goal::FinalGoal;
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::new(),
        vec![],
    );
    let (dir, base) = seeded(&policy);
    let root = dir.root();
    let goal = Ref {
        format: "brix.world.migration-goal@1".into(),
        digest: Digest::from_bytes([9; 32]),
    };
    let step = || vec![add(&[r("grant", "g1", &[("for_motif", "m1")])])];
    // A Continue names a goal it does not retain.
    let cont = unchecked_request(
        &root,
        base,
        step(),
        "c",
        Purpose::Continue {
            goal: goal.clone(),
            bindings: vec![],
            adoptions: vec![],
        },
    )
    .unwrap();
    assert!(apply2(&root, &cont, budget()).is_err());
    // A Finish that claims an intent but retains no goal document.
    let claims = unchecked_request(
        &root,
        base,
        step(),
        "f",
        Purpose::Finish {
            spec: finish_spec(),
            goal: FinalGoal {
                intent: Some(crate::world::categorical::execute::BoundIntent {
                    goal,
                    bindings: vec![],
                    adoptions: vec![],
                }),
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert!(apply2(&root, &claims, budget()).is_err());
    assert_eq!(current_base(&root).unwrap(), base);
}

#[test]
fn review3_completion_requires_finish_replay() {
    use crate::world::categorical::execute::{self as ex, BoundIntent, Completion, Finish, Plot};
    use crate::world::categorical::plot::{Goal, MigrationSpec, Rewire};
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::from([(
            "final".into(),
            gate(
                GateOn::FinishIntegrity,
                ProofGateRole::Integrity,
                Formula::True,
            ),
        )]),
        vec![],
    );
    let (dir, p) = seeded(&policy);
    let root = dir.root();
    let g = Goal {
        origin: p,
        dest_origin: p,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            rewires: vec![Rewire {
                victim: id("motif", "m1"),
                into: id("motif", "m2"),
            }],
            ..Default::default()
        },
    };
    let intent = BoundIntent {
        goal: g.goal_ref().unwrap(),
        bindings: vec![],
        adoptions: vec![],
    };
    let m = || meter_for(5_000_000);
    let Run::Finished(Plot::Ready(plan)) = ex::plot(&root, &g, p, &[], &mut m(), budget()).unwrap()
    else {
        panic!()
    };
    let Run::Finished(good) =
        ex::execute_next(&root, &g, &intent, p, &plan, &mut m(), budget()).unwrap()
    else {
        panic!()
    };
    verify(&root, &good, budget()).unwrap();
    let Run::Finished(Finish::Satisfied(check)) =
        ex::check_goal(&root, &g, good.child, &[], &mut m()).unwrap()
    else {
        panic!()
    };
    let mut c = Completion {
        target: good.child,
        check: *check,
        adoption_docs: vec![],
    };
    assert!(matches!(
        ex::verify_completion(&root, &g, &intent, c.target, &c, &mut m()),
        Ok(Run::Finished(_))
    ));
    let bad = rewrite(&root, &good, |record| {
        assert!(record.finish.take().is_some());
        assert_eq!(record.sites.pop().unwrap().site, Site::Finish);
    });
    let edge_error = verify(&root, &bad, budget()).unwrap_err();
    c.target = bad.child;
    let checked = ex::verify_completion(&root, &g, &intent, c.target, &c, &mut m());
    assert!(
        !matches!(checked, Ok(Run::Finished(_))),
        "edge failed {edge_error:?}, completion verified with no FinishCheck or Finish site"
    );
}

#[test]
fn review3_guard_legacy_order_and_seed() {
    let mut g = guard(Require::All, Selection::ForEach);
    g.query.seed.insert(
        "typo".into(),
        crate::world::transition_contract::Value::Const(
            Const::new(
                Sort::Key {
                    relation: "motif".into(),
                },
                "x",
            )
            .unwrap(),
        ),
    );
    let bad = TestDir::new();
    assert!(init(&bad.root(), "bad", &guarded_policy(g)).is_err());

    let (dir, p) = seeded(&guarded_policy(guard(Require::All, Selection::ForEach)));
    let root = dir.root();
    let q = unit(&root, p, vec![add(&[old("x"), old("y")])], "more")
        .unwrap()
        .child;
    let mut steps = vec![del(&[old("x")]), del(&[old("y")])];
    steps.reverse();
    let bad = unchecked_request(&root, q, steps.clone(), "reverse", Purpose::Direct).unwrap();
    assert!(apply2(&root, &bad, budget()).is_err());
    assert_eq!(current_base(&root).unwrap(), q);
    steps.reverse();
    let good = unit(&root, q, steps, "correct").unwrap();
    verify(&root, &good, budget()).unwrap();
}

#[test]
fn review3_net_report_required_on_replay() {
    let policy = ProofPolicyV2::new(
        schema(),
        actions(Grant::Permit, Grant::Permit),
        BTreeMap::from([(
            "unit".into(),
            gate(
                GateOn::EveryUnit,
                ProofGateRole::Integrity,
                no_grants_left(),
            ),
        )]),
        vec![],
    );
    let (dir, p) = seeded(&policy);
    let root = dir.root();
    let a = unit(
        &root,
        p,
        vec![add(&[old("x")]), del(&[old("x")])],
        "roundtrip",
    )
    .unwrap();
    verify(&root, &a, budget()).unwrap();
    let edited = rewrite(&root, &a, |record| {
        let net = record.sites.last_mut().unwrap();
        assert_eq!(net.site, Site::Net);
        assert_eq!(net.before, net.after);
        assert_eq!(net.reports.len(), 1);
        net.reports.clear();
    });
    assert!(verify(&root, &edited, budget()).is_err());
}

fn exists_over(relation: &str, body: Formula) -> ProofPolicyV2 {
    ProofPolicyV2::new(
        schema(),
        actions(Grant::RequireProof, Grant::Deny),
        BTreeMap::from([(
            "g".into(),
            gate(
                remove_motif(),
                ProofGateRole::Authorization,
                Formula::Exists {
                    var: "g".into(),
                    scope: Scope::All {
                        relation: relation.into(),
                    },
                    body: Box::new(body),
                },
            ),
        )]),
        vec![],
    )
}
fn cmp_lit(f: PropTerm, v: &str) -> Formula {
    Formula::Cmp {
        op: PropOp::Eq,
        lhs: f,
        rhs: PropTerm::Lit {
            value: PropScalar::Str { value: v.into() },
        },
    }
}

#[test]
fn r3_pub_subject_scoped_gates_are_credentials_in_every_shape() {
    let g = || VarRef::Bound { name: "g".into() };
    let and = |a, b| Formula::And {
        a: Box::new(a),
        b: Box::new(b),
    };
    let subject_cmp = |op, f: &str| Formula::Cmp {
        op,
        lhs: field(g(), f),
        rhs: field(VarRef::Subject, "id"),
    };
    let credentials = [
        // key == subject
        subject_cmp(PropOp::Eq, "id"),
        // key == subject and non-key == literal (the R01 shape)
        and(
            subject_cmp(PropOp::Eq, "id"),
            cmp_lit(field(g(), "label"), "yes"),
        ),
        // literal first, then subject
        and(
            cmp_lit(field(g(), "label"), "yes"),
            subject_cmp(PropOp::Eq, "id"),
        ),
        // non-key == subject
        subject_cmp(PropOp::Eq, "for_motif"),
        // any operator
        subject_cmp(PropOp::Ne, "for_motif"),
        // subject on the left
        Formula::Cmp {
            op: PropOp::Eq,
            lhs: field(VarRef::Subject, "id"),
            rhs: field(g(), "for_motif"),
        },
    ];
    for body in credentials {
        let p = exists_over("grant", body.clone());
        assert!(
            p.credential_relations().contains("grant"),
            "not a credential: {body:?}"
        );
        // Explicit preconditions override inference.
        let q = exists_over("grant", body).with_preconditions(vec!["grant".into()]);
        assert!(q.credential_relations().is_empty());
    }
    let mut universal = exists_over("grant", Formula::True);
    let Requirement::KernelHolds { prop, .. } =
        &mut universal.gates.get_mut("g").unwrap().requirement
    else {
        unreachable!()
    };
    *prop = Formula::ForAll {
        var: "g".into(),
        scope: Scope::All {
            relation: "grant".into(),
        },
        body: Box::new(subject_cmp(PropOp::Eq, "id")),
    };
    assert!(universal.credential_relations().contains("grant"));

    // State preconditions: the body never relates the row to the subject.
    for body in [
        Formula::True,
        cmp_lit(field(g(), "label"), "yes"),
        Formula::False,
    ] {
        assert!(
            exists_over("grant", body.clone())
                .credential_relations()
                .is_empty(),
            "wrongly a credential: {body:?}"
        );
    }
    // A nested quantifier may reuse an outer variable name. Its body then
    // refers to the inner relation, and must not make the outer relation look
    // credential-bearing.
    let shadowed = exists_over(
        "grant",
        Formula::Exists {
            var: "g".into(),
            scope: Scope::All {
                relation: "motif".into(),
            },
            body: Box::new(subject_cmp(PropOp::Eq, "id")),
        },
    );
    let shadowed_credentials = shadowed.credential_relations();
    assert!(shadowed_credentials.contains("motif"));
    assert!(!shadowed_credentials.contains("grant"));
    // Reached only through an arrow: structural, as in Studio.
    let through = Formula::Cmp {
        op: PropOp::Eq,
        lhs: PropTerm::Field {
            var: g(),
            arrows: vec!["motif".into()],
            field: "id".into(),
        },
        rhs: field(VarRef::Subject, "id"),
    };
    assert!(exists_over("use", through.clone())
        .credential_relations()
        .is_empty());
    // A direct subject comparison beside the arrow makes it a credential.
    assert!(
        exists_over("use", and(through, subject_cmp(PropOp::Eq, "for_motif")))
            .credential_relations()
            .contains("use")
    );
    // An explicit credential declaration holds regardless of shape.
    assert!(exists_over("grant", Formula::True)
        .with_credentials(vec!["grant".into()])
        .credential_relations()
        .contains("grant"));
    // A relation in both lists is refused.
    grant_policy()
        .with_credentials(vec!["grant".into()])
        .validate()
        .unwrap();
    let both = grant_policy()
        .with_credentials(vec!["grant".into()])
        .with_preconditions(vec!["grant".into()]);
    assert!(both.validate().is_err());
}

#[test]
fn r3_pub_issue_prefix_is_reserved_outside_owner_and_replay() {
    let (dir, base) = seeded(&grant_policy());
    let root = dir.root();
    let steps = vec![add(&[r("grant", "x", &[("for_motif", "m1")])])];
    // Ordinary preview refuses the reserved key; the owner entry derives it.
    assert!(preview_unit(
        &root,
        base,
        steps.clone(),
        "issue:x",
        Purpose::Direct,
        budget()
    )
    .is_err());
    let request =
        unchecked_request(&root, base, steps.clone(), "issue:x", Purpose::Direct).unwrap();
    assert!(apply_unit(&root, &request, budget()).is_err());
    // A proposed request with the reserved key is refused, not judged.
    assert!(recheck_proposed_gate(
        &root,
        &request,
        &Site::Step { index: 0 },
        "requires-grant",
        None,
        budget()
    )
    .is_err());
    // The owner entry point still issues, and the issued unit replays.
    let receipt = issue_credentials(&root, base, steps, "x", budget()).unwrap();
    verify(&root, &receipt, budget()).unwrap();
}

/// A unit that some check refuses is refused, even when a gate on it cannot be
/// decided, wherever in the unit the two are and whichever is asked first.
#[test]
fn a_refusal_outweighs_an_undecided_gate_wherever_they_are() {
    use crate::world::categorical::final_goal::{FinalGoal, FinalRow};
    let sites = || {
        let added = || GateOn::Row {
            relation: "motif".into(),
            change: Change::Add,
        };
        [
            (added(), ProofGateRole::Authorization),
            (added(), ProofGateRole::Integrity),
            (GateOn::EveryUnit, ProofGateRole::Integrity),
            (GateOn::FinishIntegrity, ProofGateRole::Integrity),
        ]
    };
    // No proof is this small.
    let undecided = |(on, role)| {
        let small = ProofLimits {
            bytes: 1,
            ..limits()
        };
        GateV2::kernel(on, role, Formula::True, small)
    };
    // Adds a motif, then removes it if `removes`.
    let judge = |gates: BTreeMap<String, GateV2>, removes: bool, goal: FinalGoal| {
        let mut actions = actions(Grant::Deny, Grant::Deny);
        // An authorization gate is what grants the change it is on.
        if gates
            .values()
            .any(|g| g.role == ProofGateRole::Authorization)
        {
            actions.get_mut("motif").unwrap().add = Grant::RequireProof;
        }
        let policy = ProofPolicyV2::new(schema(), actions, gates, vec![]);
        let dir = TestDir::new();
        let root = dir.root();
        let base = init(&root, "w", &policy).unwrap();
        let new = [r("motif", "m1", &[("label", "a")])];
        let mut steps = vec![add(&new)];
        steps.extend(removes.then(|| del(&new)));
        let purpose = Purpose::Finish {
            spec: ReadOnlySpec {
                target: vec![],
                denials: vec![],
                equalities: vec![],
            },
            goal,
        };
        let preview = preview_unit(&root, base, steps.clone(), "u", purpose.clone(), budget());
        let request = unchecked_request(&root, base, steps, "u", purpose).unwrap();
        let head = head_bytes(&dir);
        let refusal = match apply2(&root, &request, budget()) {
            Err(ApplyError::Refused(refusal)) => refusal,
            other => panic!("{other:?}"),
        };
        assert_eq!(head_bytes(&dir), head, "nothing is published");
        assert_eq!(classify(&preview.unwrap_err()), refusal.kind);
        if let Some(evidence) = &refusal.evidence {
            let site = refusal.site.as_ref().unwrap();
            let found = verify_violation(&root, &request, site, evidence, budget()).unwrap();
            assert_eq!(Some(found.gate()), refusal.gate.as_deref());
        }
        (refusal.kind, refusal.gate.clone())
    };
    for open in sites() {
        let open = |name: &str| (name.to_owned(), undecided(open.clone()));
        // With nothing to refuse the unit, the gate is what it is.
        let alone = judge([open("a")].into(), false, FinalGoal::default());
        assert_eq!(alone, (FailureKind::Inconclusive, Some("a".into())));
        for name in ["a", "z"] {
            for (on, role) in sites() {
                let refuses = ("m".to_owned(), gate(on, role, Formula::False));
                let both = judge([open(name), refuses].into(), false, FinalGoal::default());
                assert_eq!(both, (FailureKind::ProofViolated, Some("m".into())));
            }
        }
        // Checks that are no gates count as much.
        let denied = judge([open("a")].into(), true, FinalGoal::default());
        assert_eq!(denied, (FailureKind::PolicyDenied, None));
        let unmet = FinalGoal {
            revisions: vec![FinalRow {
                relation: "motif".into(),
                key: "m1".into(),
                fields: Some(BTreeMap::from([("label".into(), "other".into())])),
            }],
            ..Default::default()
        };
        let unmet = judge([open("a")].into(), false, unmet);
        assert_eq!(unmet, (FailureKind::Structural, None));
    }
    // The same holds when the finish gates alone are asked about a published pin.
    for name in ["a", "z"] {
        let [.., finish] = sites();
        let refuses = gate(finish.0.clone(), finish.1, Formula::False);
        let gates = [(name.to_owned(), undecided(finish)), ("m".into(), refuses)];
        let policy = actions(Grant::Permit, Grant::Permit);
        let policy = ProofPolicyV2::new(schema(), policy, gates.into(), vec![]);
        let (dir, base) = seeded(&policy);
        let intent = finish_intent(base);
        match recheck_finish_gates(&dir.root(), &intent, None, &mut budget()).unwrap() {
            FinishGates::Violated(found) => assert_eq!(found.gate, "m"),
            other => panic!("{other:?}"),
        }
        let alone = recheck_finish_gates(&dir.root(), &intent, Some(name), &mut budget());
        assert!(matches!(alone, Err(PreviewError::GateInconclusive { .. })));
    }
}
