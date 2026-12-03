use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use brix_canon::{Digest, Domain};
use brix_kb::world::{
    RelationDecl, TupleRecord, Value, WorldBatch, WorldBatchOp, WorldKey, WorldManifest,
    WorldNetwork, WorldSession, WorldTuple,
};
use brix_lower::l3_v2::{L3Schema, L3SchemaBody, L3SchemaType};
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};
use brix_syntax::ast::Ty;

const SOURCE: &str = r#"
config Confirmation = ConfirmedRun(Str) | NoConfirmation
rel input subjects: { id: Str } key id
rel input runs: { id: Str, subject: Str, run: Str } key id
rel derived confirmation_by_subject =
    select { id: s.id, confirmation: ConfirmedRun(r.run) }
    from s in subjects optional r in runs on s.id == r.subject
    otherwise { id: s.id, confirmation: NoConfirmation }
"#;

fn network() -> WorldNetwork {
    compile_network(SOURCE).expect("valid optional-join program")
}

fn compile_network(source: &str) -> Result<WorldNetwork, String> {
    let sources = BTreeMap::from([("root".to_string(), source.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .map_err(|err| err.to_string())?
        .link()
        .map_err(|err| err.to_string())?;
    WorldNetwork::from_program(&linked).map_err(|err| err.to_string())
}

fn row(fields: &[(&str, &str)]) -> WorldTuple {
    let mut record = TupleRecord::new();
    for (name, value) in fields {
        record.set_str(*name, value);
    }
    record.to_tuple()
}

fn upsert(relation: &str, key: &str, fields: &[(&str, &str)]) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str(key),
        tuple: row(fields),
    }
}

fn remove(relation: &str, key: &str) -> WorldBatchOp {
    WorldBatchOp::Remove {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str(key),
    }
}

fn apply(net: &mut WorldNetwork, revision: u64, ops: Vec<WorldBatchOp>) {
    net.apply_batch(&WorldBatch::new(revision, format!("r{revision}"), ops))
        .expect("batch");
    net.verify_differential_correctness()
        .expect("fresh-network recomputation agrees");
    let sources = BTreeMap::from([("root".to_string(), SOURCE.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    let reference = brix_kb::world::reference::from_program(&linked).unwrap();
    let actual = net.current_state().unwrap();
    let expected = brix_kb::world::reference::evaluate(&reference, &actual.base_relations)
        .expect("independent optional-join evaluation");
    assert_eq!(actual.derived_relations, expected.derived_relations);
}

fn confirmations(net: &WorldNetwork) -> Vec<(String, Value)> {
    let schemas = BTreeMap::from([(
        "root::Confirmation".into(),
        L3Schema {
            name: "root::Confirmation".into(),
            body: L3SchemaBody::Sum(vec![
                ("ConfirmedRun".into(), vec![L3SchemaType::Str]),
                ("NoConfirmation".into(), vec![]),
            ]),
        },
    )]);
    let mut rows = net
        .get_derived_tuples("root::confirmation_by_subject")
        .unwrap()
        .expect("optional relation")
        .into_iter()
        .map(|row| {
            let id = row.get_str("id").unwrap().to_string();
            let confirmation = Value::from_typed_bytes_with_schemas(
                row.get("confirmation").unwrap(),
                &Ty::Named("root::Confirmation".into()),
                &schemas,
            )
            .unwrap();
            (id, confirmation)
        })
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

#[test]
fn optional_join_tracks_zero_one_multiple_one_zero_and_independent_supports() {
    let mut net = network();
    apply(&mut net, 0, vec![upsert("subjects", "s1", &[("id", "s1")])]);
    assert_eq!(
        confirmations(&net),
        [(
            "s1".into(),
            Value::Variant {
                nominal: "root::Confirmation".into(),
                variant: "NoConfirmation".into(),
                args: vec![],
            }
        )]
    );

    apply(
        &mut net,
        1,
        vec![upsert(
            "runs",
            "r1",
            &[("id", "r1"), ("subject", "s1"), ("run", "first")],
        )],
    );
    assert_eq!(
        confirmations(&net),
        [(
            "s1".into(),
            Value::Variant {
                nominal: "root::Confirmation".into(),
                variant: "ConfirmedRun".into(),
                args: vec![Value::Str("first".into())],
            }
        )]
    );

    apply(
        &mut net,
        2,
        vec![upsert(
            "runs",
            "r2",
            &[("id", "r2"), ("subject", "s1"), ("run", "second")],
        )],
    );
    assert_eq!(confirmations(&net).len(), 2);
    apply(&mut net, 3, vec![remove("runs", "r1")]);
    assert_eq!(confirmations(&net).len(), 1);
    apply(&mut net, 4, vec![remove("runs", "r2")]);
    assert_eq!(
        confirmations(&net),
        [(
            "s1".into(),
            Value::Variant {
                nominal: "root::Confirmation".into(),
                variant: "NoConfirmation".into(),
                args: vec![],
            }
        )]
    );

    // Two distinct witnesses for the same projection keep the matched row
    // alive until the last support is removed.
    apply(
        &mut net,
        5,
        vec![
            upsert(
                "runs",
                "r3",
                &[("id", "r3"), ("subject", "s1"), ("run", "same")],
            ),
            upsert(
                "runs",
                "r4",
                &[("id", "r4"), ("subject", "s1"), ("run", "same")],
            ),
        ],
    );
    assert_eq!(confirmations(&net).len(), 1);
    apply(&mut net, 6, vec![remove("runs", "r3")]);
    assert_eq!(confirmations(&net).len(), 1);
    apply(&mut net, 7, vec![remove("runs", "r4")]);
    assert!(
        matches!(&confirmations(&net)[0].1, Value::Variant { variant, .. } if variant == "NoConfirmation")
    );
    apply(
        &mut net,
        8,
        vec![
            upsert("subjects", "s2", &[("id", "s2")]),
            upsert(
                "runs",
                "r5",
                &[("id", "r5"), ("subject", "s1"), ("run", "moving")],
            ),
        ],
    );
    apply(
        &mut net,
        9,
        vec![upsert(
            "runs",
            "r5",
            &[("id", "r5"), ("subject", "s2"), ("run", "moving")],
        )],
    );
    let moved = confirmations(&net);
    assert!(matches!(&moved[0].1, Value::Variant { variant, .. } if variant == "NoConfirmation"));
    assert!(
        matches!(&moved[1].1, Value::Variant { variant, args, .. } if variant == "ConfirmedRun" && args == &[Value::Str("moving".into())])
    );
    apply(&mut net, 10, vec![remove("subjects", "s1")]);
    assert_eq!(confirmations(&net).len(), 1);
    apply(&mut net, 11, vec![remove("subjects", "s2")]);
    assert!(confirmations(&net).is_empty());
}

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("brix_a10_optional_join_{}", std::process::id())))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn optional_join_persists_cold_reopen_and_independent_audit() {
    let dir = TestDir::new();
    let manifest = WorldManifest::new(
        "a10-optional-join",
        "2026-11-28T00:00:00Z",
        Digest::of(Domain::Value, b"a10 optional join"),
        vec![
            RelationDecl::new("root::subjects", vec!["id".into()], vec![], vec![]),
            RelationDecl::new(
                "root::runs",
                vec!["id".into()],
                vec!["subject".into(), "run".into()],
                vec![],
            ),
        ],
    );
    let sources = BTreeMap::from([("root".to_string(), SOURCE.to_string())]);
    let mut session = WorldSession::create(&dir.0, manifest).expect("create");
    session
        .save_program_closure("root", &sources)
        .expect("bind program");
    session
        .apply_batch(WorldBatch::new(
            0,
            "add subject",
            vec![upsert("subjects", "s1", &[("id", "s1")])],
        ))
        .expect("commit missing branch");
    session
        .apply_batch(WorldBatch::new(
            1,
            "add matching run",
            vec![upsert(
                "runs",
                "r1",
                &[("id", "r1"), ("subject", "s1"), ("run", "persisted")],
            )],
        ))
        .expect("commit matched branch");
    session.verify_oracle().expect("oracle before close");
    drop(session);

    let reopened = WorldSession::open(&dir.0).expect("cold reopen");
    reopened.verify_oracle().expect("oracle after cold reopen");
    assert_eq!(reopened.current_revision(), 2);
    let rows = reopened
        .get_derived("root::confirmation_by_subject")
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get_str("id"), Some("s1"));
    let schemas = BTreeMap::from([(
        "root::Confirmation".into(),
        L3Schema {
            name: "root::Confirmation".into(),
            body: L3SchemaBody::Sum(vec![
                ("ConfirmedRun".into(), vec![L3SchemaType::Str]),
                ("NoConfirmation".into(), vec![]),
            ]),
        },
    )]);
    assert_eq!(
        Value::from_typed_bytes_with_schemas(
            rows[0].get("confirmation").unwrap(),
            &Ty::Named("root::Confirmation".into()),
            &schemas,
        )
        .unwrap(),
        Value::Variant {
            nominal: "root::Confirmation".into(),
            variant: "ConfirmedRun".into(),
            args: vec![Value::Str("persisted".into())],
        }
    );
}

#[test]
fn optional_join_rejects_unresolved_fallback_and_incompatible_projection_schemas() {
    let unresolved_fallback = SOURCE.replace(
        "otherwise { id: s.id, confirmation: NoConfirmation }",
        "otherwise { id: s.id, confirmation: ConfirmedRun(r.run) }",
    );
    assert!(
        compile_network(&unresolved_fallback).is_err(),
        "fallback cannot reference the optional right binding"
    );

    let incompatible = SOURCE.replace(
        "otherwise { id: s.id, confirmation: NoConfirmation }",
        "otherwise { id: 42, confirmation: NoConfirmation }",
    );
    assert!(
        compile_network(&incompatible).is_err(),
        "matched and fallback records must have identical field types"
    );

    let duplicate_field = SOURCE.replace(
        "otherwise { id: s.id, confirmation: NoConfirmation }",
        "otherwise { id: s.id, id: s.id, confirmation: NoConfirmation }",
    );
    assert!(
        compile_network(&duplicate_field).is_err(),
        "a fallback record cannot repeat a field"
    );

    let mismatched_constructor_argument = SOURCE.replace("ConfirmedRun(r.run)", "ConfirmedRun(42)");
    assert!(
        compile_network(&mismatched_constructor_argument).is_err(),
        "sum constructor arguments must match their declared payload type"
    );

    let bad_operator = SOURCE
        .replace("{ id: Str } key id", "{ id: Str, value: Int } key id")
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: 1 + \"bad\", confirmation: ConfirmedRun(r.run) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: 1, confirmation: NoConfirmation }",
        );
    assert!(compile_network(&bad_operator).is_err());

    let bad_helper = SOURCE
        .replace(
            "rel input subjects:",
            "fn identity(x: Int): Int = x\nrel input subjects:",
        )
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: identity(\"wrong\"), confirmation: ConfirmedRun(r.run) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: identity(1), confirmation: NoConfirmation }",
        );
    assert!(compile_network(&bad_helper).is_err());

    let bad_builtin = SOURCE
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: len(42), confirmation: ConfirmedRun(r.run) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: len(43), confirmation: NoConfirmation }",
        );
    assert!(compile_network(&bad_builtin).is_err());

    let valid_match_helper = SOURCE
        .replace("ConfirmedRun(Str)", "ConfirmedRun(Int)")
        .replace(
            "rel input subjects:",
            "fn line_status(known: Int): Int = match known == 0 { true => 0 false => 1 }\nrel input subjects:",
        )
        .replace("{ id: Str } key id", "{ id: Str, value: Int } key id")
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: s.id, confirmation: ConfirmedRun(line_status(s.value)) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: s.id, confirmation: ConfirmedRun(line_status(s.value)) }",
        );
    assert!(compile_network(&valid_match_helper).is_ok());

    let invalid_record_field_helper = SOURCE
        .replace(
            "config Confirmation = ConfirmedRun(Str) | NoConfirmation",
            "config Confirmation = ConfirmedRun(Str) | NoConfirmation\nconfig Boxed = { n: Int }\nfn box_int(x: Int): Boxed = Boxed { n: x }",
        )
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: box_int(\"oops\").n, confirmation: ConfirmedRun(r.run) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: box_int(1).n, confirmation: NoConfirmation }",
        );
    assert!(compile_network(&invalid_record_field_helper).is_err());

    let invalid_nullary_pattern = SOURCE
        .replace(
            "config Confirmation = ConfirmedRun(Str) | NoConfirmation",
            "config Confirmation = ConfirmedRun(Str) | NoConfirmation\nconfig Marker = Marked(Int) | NoneMark\nfn classify(m: Marker): Int = match m { Marked => 1 NoneMark => 0 }",
        )
        .replace("{ id: Str } key id", "{ id: Str, marker: Marker } key id")
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: s.id, confirmation: ConfirmedRun(r.run), status: classify(s.marker) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: s.id, confirmation: NoConfirmation, status: classify(s.marker) }",
        );
    assert!(compile_network(&invalid_nullary_pattern).is_err());

    let valid_payload_pattern = SOURCE
        .replace(
            "config Confirmation = ConfirmedRun(Str) | NoConfirmation",
            "config Confirmation = ConfirmedRun(Int) | NoConfirmation\nconfig Marker = Marked(Int) | NoneMark\nfn classify(m: Marker): Int = match m { Marked(n) => n NoneMark => 0 }",
        )
        .replace("{ id: Str } key id", "{ id: Str, marker: Marker } key id")
        .replace(
            "select { id: s.id, confirmation: ConfirmedRun(r.run) }",
            "select { id: s.id, confirmation: ConfirmedRun(classify(s.marker)) }",
        )
        .replace(
            "otherwise { id: s.id, confirmation: NoConfirmation }",
            "otherwise { id: s.id, confirmation: ConfirmedRun(classify(s.marker)) }",
        );
    assert!(compile_network(&valid_payload_pattern).is_ok());
}
