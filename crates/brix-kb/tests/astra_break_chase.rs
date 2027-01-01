use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, Base, Preview, PreviewError, Relation, RowId, Rows, Rule,
    Schema,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn commit(root: &Path, base: Base, schema: &Schema, rule: &Rule, request: &str) -> Base {
    let Preview::Ready { result_digest, .. } = preview(root, base, schema, rule).unwrap() else {
        panic!("blocked {request}");
    };
    apply(root, base, schema, rule, request, result_digest).unwrap();
    current_base(root).unwrap()
}

// KNOWN GAP A-1: documents current behaviour (sequential key reuse accepted).
#[test]
fn sequential_swap_rejects_reuse_of_freed_key() {
    let schema = Schema {
        relations: BTreeMap::from([(
            "r".into(),
            Relation {
                key_field: "id".into(),
                attributes: BTreeMap::new(),
                arrows: BTreeMap::new(),
            },
        )]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let key = RowId {
        relation: "r".into(),
        key: "k".into(),
    };
    let singleton = Rows::from([(key.clone(), BTreeMap::new())]);
    let insert = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: singleton.clone(),
    };
    let delete = Rule {
        left: singleton,
        interface: Rows::new(),
        right: Rows::new(),
    };
    let dir =
        Scratch(std::env::temp_dir().join(format!("astra-break-swap-{}", std::process::id())));
    std::fs::create_dir(&dir.0).unwrap();
    let root = dir.0.join("world");
    let empty = init(&root, "swap", &schema).unwrap();
    let g = commit(&root, empty, &schema, &insert, "seed");

    // At G, the second rule cannot be moved ahead of the first.
    assert!(
        matches!(preview(&root, g, &schema, &insert), Err(PreviewError::KeyOccupied(row)) if row == key)
    );
    assert_eq!(current_base(&root).unwrap(), g);
    let h = commit(&root, g, &schema, &delete, "free");
    let result = commit(&root, h, &schema, &insert, "reuse");
    assert_eq!(result.revision_seq, g.revision_seq + 2);
}
