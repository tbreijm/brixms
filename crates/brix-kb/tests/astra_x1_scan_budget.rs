//! X1-7: preview must account the candidate under the verifier's scan charge.

use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Base, Preview, PreviewError, RowId, Rows, Rule,
    Schema,
};
use brix_kb::world::WorldBatchOp;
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
fn preview_refuses_candidates_too_large_for_the_pinned_scan_profile() {
    let schema = schema(&"k".repeat(16_384));
    let (world, base) = World::new(&schema);
    let insert = insert(
        (0..512)
            .map(|i| (id(&i.to_string()), BTreeMap::new()))
            .collect(),
    );
    let cap = 8 * 1024 * 1024;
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
fn candidate_just_under_the_scan_limit_is_ready_applies_and_verifies() {
    // Per row: relation(4) + key + tuple. Find the largest row count that fits.
    let schema = schema(&"k".repeat(16_384));
    let (world, base) = World::new(&schema);
    let cap = 8 * 1024 * 1024;
    let mut n = 480usize;
    let fits = |n: usize| {
        let rule = insert(
            (0..n)
                .map(|i| (id(&i.to_string()), BTreeMap::new()))
                .collect(),
        );
        match preview(&world.root(), base, &schema, &rule) {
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
                assert!(bytes <= cap);
                Some(rule)
            }
            Err(PreviewError::BudgetExceeded) => None,
            other => panic!("unexpected {other:?}"),
        }
    };
    assert!(fits(n).is_some(), "480 rows must fit");
    while fits(n + 1).is_some() {
        n += 1;
    }
    assert!(n < 512);
    let rule = fits(n).unwrap();
    let Preview::Ready { result_digest, .. } =
        preview(&world.root(), base, &schema, &rule).unwrap()
    else {
        panic!()
    };
    let child = apply(&world.root(), base, &schema, &rule, "k", result_digest).unwrap();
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
    let _ = current_base(&world.root()).unwrap();
}
