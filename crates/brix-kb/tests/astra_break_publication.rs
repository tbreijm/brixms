use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Preview, PreviewError, Relation, RowId, Rows, Rule,
    Schema,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// KNOWN GAP C-9: documents current behaviour (committed child fails replay budget).
#[test]
fn committed_child_exceeds_the_verifiers_scan_budget() {
    let dir =
        TestDir(std::env::temp_dir().join(format!("astra-scan-footprint-{}", std::process::id())));
    std::fs::create_dir(&dir.0).unwrap();
    let root = dir.0.join("world");
    // The logical size counter omits the key field name stored in every tuple.
    let schema = Schema {
        relations: BTreeMap::from([(
            "r".into(),
            Relation {
                key_field: "i".repeat(8192),
                attributes: BTreeMap::new(),
                arrows: BTreeMap::new(),
            },
        )]),
        gates: BTreeMap::new(),
        equations: Vec::new(),
    };
    let base = init(&root, "footprint", &schema).unwrap();
    let right = (0..1024)
        .map(|key| {
            (
                RowId {
                    relation: "r".into(),
                    key: key.to_string(),
                },
                BTreeMap::new(),
            )
        })
        .collect();
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right,
    };
    let Preview::Ready { result_digest, .. } = preview(&root, base, &schema, &rule).unwrap() else {
        panic!("expected a publishable result")
    };
    let receipt = apply(&root, base, &schema, &rule, "fill", result_digest).unwrap();
    assert_eq!(
        current_base(&root).unwrap().revision_digest,
        receipt.revision_digest
    );
    assert!(matches!(
        verify(
            &root,
            &schema,
            receipt.revision_seq,
            receipt.revision_digest
        ),
        Err(PreviewError::BudgetExceeded)
    ));
}
