//! X1 public integration tests for structural preview and F1 document identity.

use brix_kb::world::transition_contract as wire;
use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Base, Preview, PreviewError, RowId, Rows, Rule,
    Schema, Violation,
};
use brix_kb::world::{WorldBatchOp, WorldKey};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct World(PathBuf);

impl World {
    fn new(schema: &Schema) -> (Self, Base) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "brix-astra-x1-preview-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let base = init(&dir.join("world"), "preview", schema).unwrap();
        (Self(dir), base)
    }
    fn root(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn schema(key_field: &str) -> Schema {
    serde_json::from_value(json!({
        "relations": {"note": {"key_field":key_field, "attributes":{}, "arrows":{}}},
        "equations": []
    }))
    .unwrap()
}

fn id(key: &str) -> RowId {
    RowId {
        relation: "note".into(),
        key: key.into(),
    }
}

fn insert(rows: Rows) -> Rule {
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows,
    }
}

#[test]
fn preview_delta_and_logical_digest_are_independent_of_row_input_order() {
    let schema = schema("id");
    let (world, base) = World::new(&schema);
    let mut keys = ["é", "", "e\u{301}", "10", "2"];
    let make = |keys: &[&str]| {
        let rows: Vec<_> = keys
            .iter()
            .map(|key| json!({"id": id(key), "fields":{}}))
            .collect();
        Rule::from_json(
            &serde_json::to_vec(&json!({"left":[], "interface":[], "right":rows})).unwrap(),
        )
        .unwrap()
    };
    let ascending = make(&keys);
    keys.reverse();
    let reversed = make(&keys);
    let first = preview(&world.root(), base, &schema, &ascending).unwrap();
    let second = preview(&world.root(), base, &schema, &reversed).unwrap();
    let Preview::Ready { operations, .. } = &first else {
        panic!("expected ready");
    };
    let emitted: Vec<_> = operations
        .iter()
        .map(|op| match op {
            WorldBatchOp::Upsert { key, .. } => key.clone(),
            _ => panic!("expected addition"),
        })
        .collect();
    assert_eq!(
        emitted,
        ["", "10", "2", "e\u{301}", "é"].map(WorldKey::from_str)
    );
    assert_eq!(
        serde_json::to_vec(&ascending).unwrap(),
        serde_json::to_vec(&reversed).unwrap()
    );
    assert_eq!(first, second);
}

#[test]
fn rescanning_multiple_pages_reconstructs_the_previewed_logical_digest() {
    let schema = schema("id");
    let (world, base) = World::new(&schema);
    let batch = insert(
        (0..257)
            .rev()
            .map(|i| (id(&format!("row-{i}")), BTreeMap::new()))
            .collect(),
    );
    let Preview::Ready { result_digest, .. } =
        preview(&world.root(), base, &schema, &batch).unwrap()
    else {
        panic!("expected ready");
    };
    let child = apply(&world.root(), base, &schema, &batch, "seed", result_digest).unwrap();
    assert_eq!(
        verify(
            &world.root(),
            &schema,
            child.revision_seq,
            child.revision_digest
        )
        .unwrap(),
        result_digest
    );
    let head = current_base(&world.root()).unwrap();
    let Preview::Ready {
        result_digest: rescanned,
        operations,
        ..
    } = preview(&world.root(), head, &schema, &insert(Rows::new())).unwrap()
    else {
        panic!("expected ready");
    };
    assert!(operations.is_empty());
    assert_eq!(rescanned, result_digest);
}

#[test]
#[ignore = "X1-7 is fixed on beta1/gate-tests; remove this ignore when lane B rebases onto it"]
fn preview_refuses_candidates_too_large_for_the_pinned_scan_profile() {
    let schema = schema(&"k".repeat(16_384));
    let (world, base) = World::new(&schema);
    let insert = insert(
        (0..512)
            .map(|i| (id(&i.to_string()), BTreeMap::new()))
            .collect(),
    );
    let cap = wire::ReplayProfile::BETA1.scan_bytes as usize;
    match preview(&world.root(), base, &schema, &insert) {
        Err(PreviewError::BudgetExceeded) => {}
        Ok(Preview::Ready { operations, .. }) => {
            let bytes: usize = operations
                .iter()
                .map(|op| match op {
                    WorldBatchOp::Upsert {
                        relation,
                        key,
                        tuple,
                    } => relation.len() + key.as_bytes().len() + tuple.as_bytes().len(),
                    _ => panic!("expected additions"),
                })
                .sum();
            assert!(
                bytes <= cap,
                "preview returned Ready for {bytes} scan bytes; limit is {cap}"
            );
        }
        other => panic!("expected a scan budget result, got {other:?}"),
    }
}

#[test]
fn ill_typed_fragment_reports_the_exact_field_and_preserves_the_pin() {
    let schema = serde_json::from_value(json!({
        "relations": {"note": {"key_field":"id", "attributes":{"flag":"bool"}, "arrows":{}}},
        "equations": []
    }))
    .unwrap();
    let (world, base) = World::new(&schema);
    let insert = insert(Rows::from([(
        id("one"),
        BTreeMap::from([("flag".into(), "TRUE".into())]),
    )]));
    assert!(matches!(preview(&world.root(), base, &schema, &insert),
        Err(PreviewError::InvalidFragment(v)) if matches!(*v, Violation::AttributeType {ref row, ref field, ..} if *row == id("one") && field == "flag")));
    assert_eq!(current_base(&world.root()).unwrap(), base);
}

fn rule2(keys: &[&str]) -> wire::Rule2 {
    let rows = keys
        .iter()
        .map(|key| wire::Row {
            id: id(key),
            fields: BTreeMap::new(),
        })
        .collect();
    wire::Rule2 {
        left: vec![],
        interface: vec![],
        right: rows,
    }
}

#[test]
fn concrete_rule_document_identity_is_invariant_under_row_permutation() {
    let sorted = rule2(&["a", "z"]);
    let reversed = rule2(&["z", "a"]);
    assert_eq!(
        wire::doc_digest(&sorted).unwrap().to_hex(),
        wire::doc_digest(&reversed).unwrap().to_hex(),
        "same right-hand row map"
    );
    assert_eq!(
        wire::encode_doc(&sorted).unwrap(),
        wire::encode_doc(&reversed).unwrap()
    );
}

#[test]
fn canonical_concrete_rule_document_refuses_duplicate_row_ids() {
    let bytes = br#"{"body":{"interface":[],"left":[],"right":[{"fields":{},"id":{"key":"a","relation":"note"}},{"fields":{},"id":{"key":"a","relation":"note"}}]},"format":"brix.world.rule@2"}"#;
    assert!(
        wire::decode_doc_canonical::<wire::Rule2>(bytes, &wire::WireLimits::V1).is_err(),
        "canonical decoder accepted two occurrences of note/a on the right"
    );
}

fn alias_template() -> wire::Template {
    let labels = ["left_a", "left_b", "right_a", "right_b"];
    let rows = labels
        .iter()
        .map(|label| {
            (
                label.to_string(),
                wire::Atom {
                    relation: "note".into(),
                    key: wire::Term::Var(label.to_string()),
                    fields: BTreeMap::new(),
                },
            )
        })
        .collect();
    let vars = labels
        .iter()
        .map(|label| {
            (
                label.to_string(),
                wire::Sort::Key {
                    relation: "note".into(),
                },
            )
        })
        .collect();
    wire::Template {
        left: wire::Pattern {
            vars,
            rows,
            tests: Default::default(),
        },
        keep: labels.iter().map(|label| label.to_string()).collect(),
        set_attrs: BTreeMap::new(),
        add: BTreeMap::new(),
        preserved_alias_groups: labels
            .chunks(2)
            .map(|pair| pair.iter().map(|s| s.to_string()).collect())
            .collect(),
    }
}

#[test]
fn template_identity_is_invariant_under_alias_partition_permutation() {
    let first = alias_template();
    let mut second = first.clone();
    second.preserved_alias_groups.reverse();
    assert_eq!(
        wire::doc_digest(&first).unwrap().to_hex(),
        wire::doc_digest(&second).unwrap().to_hex(),
        "same two disjoint alias groups"
    );
    assert_eq!(
        wire::encode_doc(&first).unwrap(),
        wire::encode_doc(&second).unwrap()
    );
}

#[test]
fn explicit_selection_has_a_registered_match_document_format() {
    assert!(
        wire::FORMAT_TAGS.contains(&"brix.world.match@1"),
        "brix.world.match@1 missing from F0/F1 format registry"
    );
}

#[test]
fn unfinished_match_and_completed_absence_stay_distinct_on_the_wire() {
    let input = br#"{"kind":"unfinished","value":{"checkpoint":null,"contradicted":[],"found":[],"limit":"work","outstanding":[],"unsearched":[{"phase":"head_extension","scope":{"end":3,"first":1,"kind":"range","list":{"digest":"0000000000000000000000000000000000000000000000000000000000000000","format":"range"}}}]}}"#;
    let stopped: wire::Run<wire::Matches> =
        wire::decode_canonical(input, &wire::WireLimits::V1).unwrap();
    assert!(matches!(&stopped, wire::Run::Unfinished(stop) if stop.unsearched.len() == 1));
    let none = wire::Run::Finished(wire::Matches::NoMatch);
    assert_ne!(stopped, none);
    assert_eq!(wire::canonical_json(&stopped).unwrap(), input);
}
