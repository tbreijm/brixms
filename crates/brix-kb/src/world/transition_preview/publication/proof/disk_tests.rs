use super::*;
use crate::world::transition_preview::{current_base, Relation};
use crate::world::CrashPoint;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "brix-proof-publication-crash-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("failed to create test directory: {error}"),
            }
        }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn retire_request(root: &Path, budget: Budget) -> TransitionRequest {
    let policy = ProofWorldPolicy {
        schema: Schema {
            relations: BTreeMap::from([
                (
                    "motifs".into(),
                    Relation {
                        key_field: "id".into(),
                        attributes: BTreeMap::new(),
                        arrows: BTreeMap::new(),
                    },
                ),
                (
                    "uses".into(),
                    Relation {
                        key_field: "id".into(),
                        attributes: BTreeMap::new(),
                        arrows: BTreeMap::from([("motif".into(), "motifs".into())]),
                    },
                ),
            ]),
            equations: Vec::new(),
            gates: BTreeMap::new(),
        },
        actions: BTreeMap::from([
            (
                "motifs".into(),
                ProofActions {
                    add: true,
                    remove: RemovePolicy::RequireProof,
                },
            ),
            (
                "uses".into(),
                ProofActions {
                    add: false,
                    remove: RemovePolicy::Deny,
                },
            ),
        ]),
        gates: BTreeMap::from([(
            "unreferenced".into(),
            ProofGatePolicy {
                name: "unreferenced".into(),
                trigger_relation: "motifs".into(),
                role: ProofGateRole::Authorization,
                incoming_relation: "uses".into(),
                incoming_arrow: "motif".into(),
            },
        )]),
    };
    let origin = init(root, "proof-publication-crash", &policy).unwrap();
    let motif = Rows::from([(
        RowId {
            relation: "motifs".into(),
            key: "draft".into(),
        },
        BTreeMap::new(),
    )]);
    let seed = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: motif.clone(),
    };
    let seed = preview(root, origin, &seed, "seed", budget).unwrap();
    let first = apply(root, &seed, budget).unwrap().child;
    let retire = Rule {
        left: motif,
        interface: Rows::new(),
        right: Rows::new(),
    };
    preview(root, first, &retire, "retire", budget).unwrap()
}

#[test]
fn proof_publication_recovers_the_same_intent_across_head_rename() {
    let budget = Budget::new(100_000, 32);
    for (point, head_advanced) in [
        (CrashPoint::AfterRevisionFsyncBeforeHeadRename, false),
        (CrashPoint::AfterHeadRenameBeforeDirectoryFsync, true),
    ] {
        let world_dir = TestDir::new();
        let root = &world_dir.0;
        let request = retire_request(root, budget);
        let request_id = request.digest().unwrap();
        let original_head = fs::read(root.join("HEAD")).unwrap();
        let interrupted = WorldSession::with_transition_writer(root, |world| {
            world.set_crash_point(Some(point));
            apply_locked(world, &request, budget)
        });
        assert!(matches!(
            interrupted,
            Err(PreviewError::DeliveryIndeterminate { base, request_key, request_digest })
            if *base == request.base && request_key == "retire" && request_digest == request_id
        ));
        assert_eq!(
            fs::read(root.join("HEAD")).unwrap() != original_head,
            head_advanced
        );

        let recovered = apply(root, &request, budget).unwrap();
        assert_eq!(recovered.parent, request.base);
        assert_eq!(recovered.child.revision_seq, request.base.revision_seq + 1);
        assert_eq!(recovered.is_idempotent_replay, head_advanced);
        assert_eq!(recovered.request_digest, request_id);
        assert_eq!(current_base(root).unwrap(), recovered.child);
        assert_eq!(
            verify(root, &recovered, budget).unwrap().receipt(),
            &recovered
        );

        let retry = apply(root, &request, budget).unwrap();
        assert!(retry.is_idempotent_replay);
        assert_eq!(retry.child, recovered.child);
        assert_eq!(retry.record_digest, recovered.record_digest);
        assert_eq!(current_base(root).unwrap(), recovered.child);
    }
}

#[test]
fn replay_rejects_an_omitted_gate_even_when_the_child_anchors_edited_bytes() {
    let budget = Budget::new(100_000, 32);
    let world_dir = TestDir::new();
    let root = &world_dir.0;
    let request = retire_request(root, budget);
    let good = apply(root, &request, budget).unwrap();
    verify(root, &good, budget).unwrap();

    // Rewrite the disposable fixture's record, child and HEAD consistently.
    // This gets past the digest fence and exercises mandatory report replay.
    let world = WorldSession::open_transition_for_views(root).unwrap();
    let child = world.pin_revision(good.child.revision_seq).unwrap();
    let (mut omitted, _) = retained_record(&world, &child.revision).unwrap();
    assert_eq!(omitted.reports.len(), 1);
    omitted.reports.clear();
    let bytes = encode_document(&omitted).unwrap();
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
    let rebound = ProofPublicationReceipt {
        child: Base {
            revision_digest: revision_id,
            ..good.child
        },
        record_digest: digest,
        ..good
    };
    assert_eq!(current_base(root).unwrap(), rebound.child);
    assert!(matches!(
        verify(root, &rebound, budget),
        Err(PreviewError::InvalidRecord)
    ));
}

#[test]
fn explicit_policy_denial_refuses_a_structurally_valid_insert() {
    let budget = Budget::new(100_000, 32);
    let world_dir = TestDir::new();
    let root = &world_dir.0;
    let retirement = retire_request(root, budget);
    let motif = retirement.rule.left;
    let subject = RowId {
        relation: "uses".into(),
        key: "new".into(),
    };
    let mut right = motif.clone();
    right.insert(
        subject.clone(),
        BTreeMap::from([("motif".into(), "draft".into())]),
    );
    let rule = Rule {
        left: motif.clone(),
        interface: motif,
        right,
    };
    let proposed = preview(root, retirement.base, &rule, "use", budget).unwrap();
    let head = fs::read(root.join("HEAD")).unwrap();
    assert!(matches!(
        apply(root, &proposed, budget),
        Err(PreviewError::PolicyDenied { subject: denied, change: "add" }) if denied == subject
    ));
    assert_eq!(fs::read(root.join("HEAD")).unwrap(), head);
}
