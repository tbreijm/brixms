use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Base, Preview, PreviewError, RowId, Rows, Rule,
    Schema,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn gate(remove: &str, required: &str) -> Value {
    json!({
        "on": {"remove": remove},
        "source": "input ok: Bool\npropose yes() priority 1 when ok = true\npropose no() priority 2 when true = false\ncommit c from (yes, no)\n",
        "inputs": {"ok": {"snapshot": "parent", "ty": "bool", "source": {
            "kind": "fixed", "row": {"relation": required, "key": "k"}, "field": "ok"
        }}}
    })
}

fn rows(relations: &[&str]) -> Rows {
    relations
        .iter()
        .map(|name| {
            (
                RowId {
                    relation: (*name).into(),
                    key: "k".into(),
                },
                BTreeMap::from([("ok".into(), "true".into())]),
            )
        })
        .collect()
}

fn change(left: Rows, right: Rows) -> Rule {
    Rule {
        left,
        interface: Rows::new(),
        right,
    }
}

fn commit(
    root: &Path,
    schema: &Schema,
    base: Base,
    rule: Rule,
    key: &str,
    checked_gates: usize,
) -> Base {
    let Preview::Ready {
        result_digest,
        gate_reports,
        ..
    } = preview(root, base, schema, &rule).unwrap()
    else {
        panic!("blocked {key}");
    };
    assert_eq!(
        gate_reports.iter().filter(|r| r.audited.is_some()).count(),
        checked_gates
    );
    let receipt = apply(root, base, schema, &rule, key, result_digest).unwrap();
    verify(root, schema, receipt.revision_seq, receipt.revision_digest).unwrap();
    let child = current_base(root).unwrap();
    assert_eq!(child.revision_digest, receipt.revision_digest);
    child
}

// KNOWN GAP V-17: documents current behaviour (joint removal only).
#[test]
fn mutually_guarded_removals_replay_together_and_fail_after_either_split() {
    let rel = json!({"key_field": "id", "attributes": {"ok": "bool"}, "arrows": {}});
    let schema: Schema = serde_json::from_value(json!({
        "relations": {"a": rel, "b": rel}, "equations": [],
        "gates": {"remove_a": gate("a","b"), "remove_b": gate("b","a")}
    }))
    .unwrap();
    let dir =
        Scratch(std::env::temp_dir().join(format!("astra-parent-barrier-{}", std::process::id())));
    std::fs::create_dir(&dir.0).unwrap();
    for (world, first, second) in [
        ("joint", "a", "b"),
        ("a-first", "a", "b"),
        ("b-first", "b", "a"),
    ] {
        let root = dir.0.join(world);
        let base = init(&root, world, &schema).unwrap();
        let parent = commit(
            &root,
            &schema,
            base,
            change(Rows::new(), rows(&["a", "b"])),
            "seed",
            0,
        );
        if world == "joint" {
            commit(
                &root,
                &schema,
                parent,
                change(rows(&["a", "b"]), Rows::new()),
                "remove-both",
                2,
            );
            continue;
        }
        let child = commit(
            &root,
            &schema,
            parent,
            change(rows(&[first]), Rows::new()),
            "first",
            1,
        );
        let blocked = preview(&root, child, &schema, &change(rows(&[second]), Rows::new()));
        assert!(
            matches!(blocked, Err(PreviewError::GateInconclusive { gate, .. }) if gate == format!("remove_{second}"))
        );
        assert_eq!(current_base(&root).unwrap(), child);
    }
}
