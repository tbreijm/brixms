use brix_kb::world::transition_preview::{
    current_base, init, preview, PreviewError, Relation, RowId, Rows, Rule, Schema,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// CONTROL C-9 (closed by Astra X1-7, commit 0072a01): the oversized child is
// refused at preview and nothing is committed.
#[test]
fn committed_child_cannot_exceed_the_verifiers_scan_budget() {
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
    assert!(matches!(
        preview(&root, base, &schema, &rule),
        Err(PreviewError::BudgetExceeded)
    ));
    assert_eq!(current_base(&root).unwrap(), base);
}
