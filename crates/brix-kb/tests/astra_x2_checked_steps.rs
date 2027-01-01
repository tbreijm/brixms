//! X2 checks at the boundary between the row algorithms and checked transitions.
use brix_canon::Digest;
use brix_kb::world::categorical::{apply_rule2, independent, scan_at, Catalogue, PinnedStore};
use brix_kb::world::transition_contract as tc;
use brix_kb::world::transition_preview as p;
use brix_kb::world::{RelationDecl, WorldManifest, WorldSession};
use brix_kernel::Budget;
use p::proof_gate::{
    decision::{profile_ref, DecisionInput, DecisionRequirement},
    ProofGateRole,
};
use p::proof_publication::{self, v2 as proof};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("astra-x2-{label}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn meter() -> tc::Meter {
    tc::Meter::new(tc::MeterLimits {
        work: 1_000_000,
        rows: 10_000,
        bytes: 8_388_608,
        ..Default::default()
    })
}

fn id(rel: &str, key: &str) -> p::RowId {
    p::RowId {
        relation: rel.into(),
        key: key.into(),
    }
}

fn plain(key_field: &str) -> p::Schema {
    serde_json::from_value(json!({"relations":{"r":{"key_field":key_field,"attributes":{},"arrows":{}}},"equations":[]})).unwrap()
}

fn rule2(rule: &p::Rule) -> tc::Rule2 {
    let side = |rows: &p::Rows| {
        rows.iter()
            .map(|(id, fields)| tc::Row {
                id: id.clone(),
                fields: fields.clone(),
            })
            .collect()
    };
    tc::Rule2 {
        left: side(&rule.left),
        interface: side(&rule.interface),
        right: side(&rule.right),
    }
}

fn budget() -> Budget {
    Budget::new(5_000_000, 64)
}

fn commit(root: &Path, pin: p::Base, rule: &p::Rule, key: &str) -> p::Base {
    let request = proof::preview_unit(
        root,
        pin,
        vec![rule.clone()],
        key,
        proof::Purpose::Direct,
        budget(),
    )
    .unwrap();
    let receipt = proof::apply_unit(root, &request, budget()).unwrap();
    proof_publication::verify(root, &receipt, budget()).unwrap();
    receipt.child
}

#[test]
fn independent_requires_both_orders_to_pass_the_parent_gate() {
    let dir = Scratch::new("gate-swap");
    let schema: p::Schema = serde_json::from_value(json!({
        "relations":{
            "item":{"key_field":"id","attributes":{},"arrows":{}},
            "flag":{"key_field":"id","attributes":{"enabled":"bool"},"arrows":{}}
        }, "equations":[],
        "gates":{"remove_item":{
            "on":{"remove":"item"},
            "source":"input enabled: Bool\npropose yes() priority 1 when enabled = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n",
            "inputs":{"enabled":{"snapshot":"parent","ty":"bool","source":{
                "kind":"fixed","row":{"relation":"flag","key":"f"},"field":"enabled"
            }}}
        }}
    })).unwrap();
    let item = p::Rows::from([(id("item", "a"), BTreeMap::new())]);
    let flag = |v: &str| {
        p::Rows::from([(
            id("flag", "f"),
            BTreeMap::from([("enabled".into(), v.into())]),
        )])
    };
    let mut parent_rows = flag("true");
    parent_rows.extend(item.clone());
    let seed = p::Rule {
        left: p::Rows::new(),
        interface: p::Rows::new(),
        right: parent_rows.clone(),
    };
    let remove = p::Rule {
        left: item,
        interface: p::Rows::new(),
        right: p::Rows::new(),
    };
    let disable = p::Rule {
        left: flag("true"),
        interface: p::Rows::new(),
        right: p::Rows::new(),
    };

    let forward = dir.0.join("forward");
    assert!(matches!(
        p::init(&forward, "forward", &schema),
        Err(p::PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));
    let mut managed = schema.clone();
    let legacy = managed.gates.remove("remove_item").unwrap();
    let gate = proof::GateV2::decision(
        proof::GateOn::Row {
            relation: "item".into(),
            change: proof::Change::Remove,
        },
        ProofGateRole::Authorization,
        DecisionRequirement {
            source: legacy.source,
            inputs: BTreeMap::from([(
                "enabled".into(),
                DecisionInput {
                    read: legacy.inputs["enabled"].source.clone(),
                    ty: p::AttrType::Bool,
                },
            )]),
            profile: profile_ref(),
        },
    );
    let actions = |remove| proof::RelationActions {
        add: proof::Grant::Permit,
        remove,
        update: proof::Grant::Deny,
    };
    let policy = proof::ProofPolicyV2::new(
        managed,
        BTreeMap::from([
            ("flag".into(), actions(proof::Grant::Permit)),
            ("item".into(), actions(proof::Grant::RequireProof)),
        ]),
        BTreeMap::from([("remove_item".into(), gate)]),
        Vec::new(),
    );
    let pin = proof::init(&forward, "forward", &policy).unwrap();
    let parent = commit(&forward, pin, &seed, "seed");
    let child = commit(&forward, parent, &remove, "remove");
    commit(&forward, child, &disable, "disable");

    let reverse = dir.0.join("reverse");
    let pin = proof::init(&reverse, "reverse", &policy).unwrap();
    let base = commit(&reverse, pin, &seed, "seed");
    let disabled = commit(&reverse, base, &disable, "disable");
    assert!(
        matches!(proof::preview_unit(&reverse, disabled, vec![remove.clone()], "remove", proof::Purpose::Direct,budget()),
        Err(p::PreviewError::GateInconclusive { gate, .. }) if gate == "remove_item")
    );
    assert_eq!(p::current_base(&reverse).unwrap(), disabled);

    let store =
        PinnedStore::in_memory(Catalogue::new(schema).unwrap(), vec![(parent, parent_rows)]);
    let outcomes = [tc::OrderMode::Sequential, tc::OrderMode::Parallel].map(|mode| {
        independent(
            &store,
            parent,
            &rule2(&remove),
            &rule2(&disable),
            mode,
            &mut meter(),
        )
        .unwrap()
    });
    assert!(
        outcomes
            .iter()
            .all(|r| matches!(r, tc::Run::Finished(tc::Indep::Conflict { .. }))),
        "reverse order has an inconclusive remove_item gate; [sequential, parallel] = {outcomes:?}"
    );
}

#[test]
fn concrete_rule_result_must_fit_the_checked_scan_profile() {
    let dir = Scratch::new("rule2-size");
    let schema = plain(&"k".repeat(8192));
    let root = dir.0.join("world");
    let parent = p::init(&root, "footprint", &schema).unwrap();
    let add = p::Rule {
        left: p::Rows::new(),
        interface: p::Rows::new(),
        right: (0..1024)
            .map(|key| (id("r", &key.to_string()), BTreeMap::new()))
            .collect(),
    };
    assert!(matches!(
        p::preview(&root, parent, &schema, &add),
        Err(p::PreviewError::BudgetExceeded)
    ));
    assert_eq!(p::current_base(&root).unwrap(), parent);
    let concrete = apply_rule2(&schema, &p::Rows::new(), &rule2(&add));
    assert!(
        concrete.is_err(),
        "checked preview exceeds scan_bytes; concrete DPO returned {} rows",
        concrete.unwrap().len()
    );
}

#[test]
fn verified_scan_refuses_contradictory_expected_identities() {
    let dir = Scratch::new("scan-ids");
    let schema = plain("id");
    let cat = Catalogue::new(schema).unwrap();
    let manifest = WorldManifest::new(
        "ids",
        "genesis",
        cat.digest(),
        vec![RelationDecl::new("r", vec!["id".into()], vec![], vec![])],
    );
    let world = WorldSession::create(dir.0.join("world"), manifest).unwrap();
    let pin = p::Base {
        manifest_digest: world.manifest().digest(),
        revision_seq: world.current_revision(),
        revision_digest: world.current_revision_digest().unwrap(),
    };
    let ids = tc::WorldIds {
        schema: cat.digest(),
        policy: Digest::from_bytes([1; 32]),
        program: world.manifest().program_digest,
        profile: tc::doc_digest(&tc::ReplayProfile::BETA1).unwrap(),
    };
    let store = PinnedStore::from_world(cat, world);
    let mut accepted = Vec::new();
    for field in ["program", "policy", "profile"] {
        // At most one of two unequal expected values can identify this world's coordinate.
        let both = [2, 3].iter().all(|byte| {
            let mut expected = ids;
            let different = Digest::from_bytes([*byte; 32]);
            match field {
                "program" => expected.program = different,
                "policy" => expected.policy = different,
                "profile" => expected.profile = different,
                _ => unreachable!(),
            };
            matches!(
                scan_at(&store, pin, &expected, &mut meter()),
                Ok(tc::Run::Finished(_))
            )
        });
        if both {
            accepted.push(field);
        }
    }
    assert!(
        accepted.is_empty(),
        "the same stored pin verified contradictory values for {accepted:?}"
    );
}

#[test]
fn verified_scan_refuses_an_incorrect_revision_digest_or_schema() {
    let cat = Catalogue::new(plain("id")).unwrap();
    let d = |n| Digest::from_bytes([n; 32]);
    let pin = p::Base {
        manifest_digest: d(1),
        revision_seq: 2,
        revision_digest: d(2),
    };
    let ids = tc::WorldIds {
        schema: cat.digest(),
        program: d(3),
        policy: d(4),
        profile: d(5),
    };
    let store = PinnedStore::in_memory(cat, vec![(pin, p::Rows::new())]);
    assert!(scan_at(
        &store,
        p::Base {
            revision_digest: d(9),
            ..pin
        },
        &ids,
        &mut meter()
    )
    .is_err());
    assert!(scan_at(
        &store,
        pin,
        &tc::WorldIds {
            schema: d(9),
            ..ids
        },
        &mut meter()
    )
    .is_err());
}
