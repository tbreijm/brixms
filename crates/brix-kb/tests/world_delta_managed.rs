//! `world_delta` reads policy-@2 managed worlds through the authenticated proof
//! store (it used to refuse them with "managed world requires the checked
//! transition workflow").
use brix_kb::world::categorical::PinnedStore;
use brix_kb::world::impact::decision::world_delta;
use brix_kb::world::impact::delta::verify_delta;
use brix_kb::world::transition_contract::{DepError, Meter, MeterLimits, Run};
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{Relation, RowId, Rows, Rule, Schema};
use brix_kernel::Budget;
use std::collections::BTreeMap;

#[test]
fn world_delta_reads_a_managed_policy_v2_world_and_matches_the_proof_store_diff() {
    let dir = std::env::temp_dir().join(format!("brix-wd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.join("world");
    let schema = Schema {
        relations: BTreeMap::from([(
            "song".into(),
            Relation {
                key_field: "id".into(),
                attributes: BTreeMap::new(),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let a = RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    let policy = ProofPolicyV2::new(
        schema,
        BTreeMap::from([("song".into(), a)]),
        BTreeMap::new(),
        vec![],
    );
    let b = Budget::new(5_000_000, 64);
    let p0 = v2::init(&root, "w", &policy).unwrap();
    let row = (
        RowId {
            relation: "song".into(),
            key: "s1".into(),
        },
        BTreeMap::new(),
    );
    let req = v2::preview_unit(
        &root,
        p0,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right: [row].into_iter().collect(),
        }],
        "k",
        Purpose::Direct,
        b,
    )
    .unwrap();
    let p1 = v2::apply_unit(&root, &req, b).unwrap().child;
    let delta = world_delta(&root, p0, p1).expect("managed world delta");
    assert_eq!(delta.delta().edits.len(), 1);
    let (store, _) = PinnedStore::open_proof_world(&root).unwrap();
    let mut m = Meter::new(MeterLimits {
        work: 1_000_000,
        bytes: 1_000_000,
        rows: 1_000_000,
        depth: 64,
        ..MeterLimits::default()
    });
    let Run::Finished(reference) = verify_delta(&store, p0, p1, &mut m).unwrap() else {
        panic!("unfinished")
    };
    assert_eq!(delta.delta(), reference.delta());
    // A pin that is not on the journal is still refused, not guessed.
    let mut bogus = p1;
    bogus.revision_seq = 99;
    assert!(matches!(
        world_delta(&root, p0, bogus),
        Err(DepError::Store { .. }) | Err(DepError::Invalid { .. })
    ));
    let _ = std::fs::remove_dir_all(&dir);
}
