//! F8 `plot` on a contradicted migration goal (slice 5a): two directives force
//! one successor key to two rigid values. The CLI must exit 1, carry BOTH
//! origins and the `under_inputs` scope on the wire, and change nothing.
use brix_kb::world::categorical::migrate_chase::{HeadVal, KeyPolicy, StTgd};
use brix_kb::world::categorical::plot::{Goal, MigrationSpec, RefutationProfile};
use brix_kb::world::transition_contract::encode_doc;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, Grant, ProofPolicyV2, Purpose, RelationActions,
};
use brix_kb::world::transition_preview::{AttrType, Relation, RowId, Rows, Rule, Schema};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

fn rel(attrs: &[&str]) -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: attrs
            .iter()
            .map(|a| ((*a).to_owned(), AttrType::Str))
            .collect(),
        arrows: BTreeMap::new(),
    }
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                out.push((
                    p.strip_prefix(base).unwrap().display().to_string(),
                    fs::read(&p).unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

fn studio() -> StTgd {
    StTgd {
        name: "studio".into(),
        source_relation: "dir".into(),
        head_relation: "succ".into(),
        slot: "k".into(),
        key: KeyPolicy::Source {
            field: Some("target".into()),
        },
        fields: BTreeMap::from([(
            "value".to_owned(),
            HeadVal::SourceField {
                field: "value".into(),
            },
        )]),
    }
}

fn dir(k: &str, target: &str, value: &str) -> (RowId, BTreeMap<String, String>) {
    (
        RowId {
            relation: "dir".into(),
            key: k.into(),
        },
        BTreeMap::from([
            ("target".to_owned(), target.to_owned()),
            ("value".to_owned(), value.to_owned()),
        ]),
    )
}

fn run(root: &Path, scratch: &Path, cmd: &str, input: &Value) -> (i32, Value) {
    let file = scratch.join(format!("{cmd}.json"));
    fs::write(&file, input.to_string()).unwrap();
    let binary = std::env::var_os("CARGO_BIN_EXE_brix")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_brix").into());
    let out = Command::new(binary)
        .args(["world", "transition", cmd, "--world"])
        .arg(root)
        .arg("--input")
        .arg(&file)
        .output()
        .unwrap();
    let json = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "not JSON ({e}): {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap(), json)
}

#[test]
fn plot_contradicted_exits_one_with_both_origins_and_leaves_the_tree_unchanged() {
    let scratch = std::env::temp_dir().join(format!("brix-f8-contra-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).unwrap();
    let root = scratch.join("world");
    let schema = Schema {
        relations: BTreeMap::from([
            ("dir".into(), rel(&["target", "value"])),
            ("succ".into(), rel(&["value"])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let act = RelationActions {
        add: Grant::Permit,
        remove: Grant::Permit,
        update: Grant::Permit,
    };
    let policy = ProofPolicyV2::new(
        schema.clone(),
        schema
            .relations
            .keys()
            .map(|k| (k.clone(), act.clone()))
            .collect(),
        BTreeMap::new(),
        vec![],
    );
    let budget = Budget::new(5_000_000, 64);
    let genesis = v2::init(&root, "w", &policy).unwrap();
    let rows: Rows = [dir("d1", "s", "A"), dir("d2", "s", "B")]
        .into_iter()
        .collect();
    let req = v2::preview_unit(
        &root,
        genesis,
        vec![Rule {
            left: Rows::new(),
            interface: Rows::new(),
            right: rows,
        }],
        "seed",
        Purpose::Direct,
        budget,
    )
    .unwrap();
    let seeded = v2::apply_unit(&root, &req, budget).unwrap().child;
    let mut goal = Goal {
        origin: seeded,
        dest_origin: seeded,
        enrolled: vec![],
        spec_ref: None,
        spec: MigrationSpec {
            refutation_profile: Default::default(),
            target_births: Default::default(),
            egd_order: Default::default(),
            st: vec![studio()],
            ..Default::default()
        },
    };
    let goal_doc: Value = serde_json::from_slice(&encode_doc(&goal).unwrap()).unwrap();
    let input =
        json!({"goal": goal_doc, "target": serde_json::to_value(seeded).unwrap(), "bindings": []});

    let before = tree(&root);
    let (code, out) = run(&root, &scratch, "plot", &input);
    assert_eq!(code, 1, "{out}");
    assert_eq!(out["format"], "brix.cli.transition-error@2");
    assert_eq!(out["body"]["error"]["reason"], "contradicted");
    let residual = &out["body"]["residual"];
    assert_eq!(residual["kind"], "contradicted");
    // Both source directives are origins, and nothing else.
    let origins = residual["origins"].as_array().unwrap();
    assert_eq!(origins.len(), 2, "{residual}");
    let mut keys: Vec<&str> = origins
        .iter()
        .map(|o| {
            assert_eq!(o["kind"], "source");
            o["source"]["key"].as_str().unwrap()
        })
        .collect();
    keys.sort();
    assert_eq!(keys, ["d1", "d2"]);
    assert_eq!(residual["under_inputs"], false);
    assert_eq!(residual["clash"]["kind"], "clash");
    assert_eq!(residual["clash"]["origins"], residual["origins"]);
    assert_eq!(residual["constraints_unexamined"], false);
    assert_eq!(out["body"]["run"]["committed"], json!([]));
    for profile in [RefutationProfile::LeanFdV1, RefutationProfile::LeanTraceV1] {
        goal.spec.refutation_profile = profile;
        let goal_doc: Value = serde_json::from_slice(&encode_doc(&goal).unwrap()).unwrap();
        let (code, checked) = run(
            &root,
            &scratch,
            "plot",
            &json!({"goal": goal_doc, "target": seeded, "bindings": []}),
        );
        assert_eq!(code, 1, "{checked}");
        if cfg!(feature = "lean-chase-refutation") {
            assert_eq!(
                checked["body"]["error"]["reason"], "contradicted",
                "{checked}"
            );
            assert_eq!(checked["body"]["residual"]["clash"], residual["clash"]);
        } else {
            assert_eq!(checked["body"]["error"]["reason"], "refused", "{checked}");
            assert!(
                checked.to_string().contains("checker is unavailable"),
                "{checked}"
            );
        }
    }
    assert_eq!(tree(&root), before, "a contradiction publishes nothing");
    let _ = fs::remove_dir_all(&scratch);
}
