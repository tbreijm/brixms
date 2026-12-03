use brix_kb::world::WorldNetwork;
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};
use std::collections::BTreeMap;

#[test]
fn optional_join_rejects_any_nested_in_derived_composite_key() {
    let source = r#"
rel input rows: { id: Str } key id
rel derived left_keys = select { id: x.id, key: [] } from x in rows
rel derived right_keys = select { id: x.id, key: [] } from x in rows
rel derived result = select { id: l.id }
  from l in left_keys optional r in right_keys on l.id == r.id && l.key == r.key
  otherwise { id: l.id }
"#;
    let sources = BTreeMap::from([("root".to_string(), source.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    let error = WorldNetwork::from_program(&linked)
        .expect_err("an unresolved Any inside an optional join key must be refused");
    assert!(
        format!("{error:?}").contains("optional join key"),
        "{error:?}"
    );
}
