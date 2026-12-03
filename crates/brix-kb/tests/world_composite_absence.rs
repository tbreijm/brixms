use brix_canon::{Digest, Domain};
use brix_kb::world::{
    AuthorizedHostScope, HostContextExpectationV2, HostQueryLimitsV1, HostScopeProfileV1,
    NamedQueryArgsV1, RelationDecl, TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldManifest,
    WorldNetwork, WorldSession, HOST_SCOPE_PROFILE_PARTITION_V1,
};
use brix_lower::module_graph::{ModuleGraph, ModuleLoaderLimits};
use brix_semantic::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const SOURCE: &str = r#"
rel input edges: { id: Str, a: Str, b: Str, tenant: Str } key id
rel input known: { id: Str, a: Str, b: Str, tenant: Str } key id
rel derived missing = select { id: e.id, a: e.a, b: e.b, tenant: e.tenant }
  from e in edges where not exists k in known where e.a == k.a && e.b == k.b
query missing_for_tenant() = select { id: m.id }
  from m in missing
"#;

fn record(fields: &[(&str, &str)]) -> brix_kb::world::WorldTuple {
    let mut tuple = TupleRecord::new();
    for (name, value) in fields {
        tuple.set_str(*name, value);
    }
    tuple.to_tuple()
}

fn upsert(relation: &str, id: &str, a: &str, b: &str, tenant: &str) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: format!("root::{relation}"),
        key: WorldKey::from_str(id),
        tuple: record(&[("id", id), ("a", a), ("b", b), ("tenant", tenant)]),
    }
}

fn ids(network: &WorldNetwork) -> BTreeSet<String> {
    network
        .get_derived_tuples("root::missing")
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|row| row.get_str("id").unwrap().to_string())
        .collect()
}

fn network() -> WorldNetwork {
    let sources = BTreeMap::from([("root".to_string(), SOURCE.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let program = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .unwrap()
        .link()
        .unwrap();
    WorldNetwork::from_program(&program).unwrap()
}

fn compile(source: &str) -> Result<WorldNetwork, String> {
    let sources = BTreeMap::from([("root".to_string(), source.to_string())]);
    let loader = |name: &str| sources.get(name).cloned();
    let linked = ModuleGraph::load("root", &loader, ModuleLoaderLimits::default())
        .map_err(|error| error.to_string())?
        .link()
        .map_err(|error| error.to_string())?;
    WorldNetwork::from_program(&linked).map_err(|error| error.to_string())
}

struct TestDir(PathBuf);
impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "brix_composite_absence_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn composite_absence_uses_the_complete_key_and_retracts_exactly() {
    let mut net = network();
    let report = net
        .apply_ops(&[
            upsert("edges", "e1", "x", "u", "tenant-a"),
            upsert("edges", "e2", "x", "v", "tenant-a"),
            upsert("edges", "e3", "y", "u", "tenant-a"),
        ])
        .unwrap();
    assert_eq!(
        report.diagnostics.relation_deltas.get("root::missing"),
        Some(&3)
    );
    assert_eq!(
        ids(&net),
        BTreeSet::from(["e1".into(), "e2".into(), "e3".into()])
    );
    net.verify_differential_correctness().unwrap();

    // Matching one component cannot cancel another entity's absence.
    net.apply_ops(&[upsert("known", "k1", "x", "u", "tenant-a")])
        .unwrap();
    assert_eq!(ids(&net), BTreeSet::from(["e2".into(), "e3".into()]));
    net.verify_differential_correctness().unwrap();

    // Independent complete witnesses keep absence suppressed until the last one leaves.
    net.apply_ops(&[upsert("known", "k1b", "x", "u", "tenant-a")])
        .unwrap();
    net.apply_ops(&[WorldBatchOp::Remove {
        relation: "root::known".into(),
        key: WorldKey::from_str("k1"),
    }])
    .unwrap();
    assert_eq!(ids(&net), BTreeSet::from(["e2".into(), "e3".into()]));
    net.apply_ops(&[WorldBatchOp::Remove {
        relation: "root::known".into(),
        key: WorldKey::from_str("k1b"),
    }])
    .unwrap();
    assert_eq!(
        ids(&net),
        BTreeSet::from(["e1".into(), "e2".into(), "e3".into()])
    );
    net.apply_ops(&[upsert("known", "k1", "x", "u", "tenant-a")])
        .unwrap();

    // A different row matching only the other component still has no effect.
    net.apply_ops(&[upsert("known", "k2", "y", "v", "tenant-a")])
        .unwrap();
    assert_eq!(ids(&net), BTreeSet::from(["e2".into(), "e3".into()]));

    // A complete pair suppresses e2; removing its last support restores it.
    net.apply_ops(&[upsert("known", "k3", "x", "v", "tenant-a")])
        .unwrap();
    assert_eq!(ids(&net), BTreeSet::from(["e3".into()]));
    net.verify_differential_correctness().unwrap();
    net.apply_ops(&[WorldBatchOp::Remove {
        relation: "root::known".into(),
        key: WorldKey::from_str("k3"),
    }])
    .unwrap();
    assert_eq!(ids(&net), BTreeSet::from(["e2".into(), "e3".into()]));
    net.verify_differential_correctness().unwrap();
}

#[test]
fn composite_absence_refuses_non_equality_or_type_mismatched_components() {
    let partial = SOURCE.replace("e.a == k.a && e.b == k.b", "e.a == k.a && k.b == \"u\"");
    assert!(
        compile(&partial).is_err(),
        "every anti-join term must correlate by equality"
    );

    let mismatched = SOURCE.replace(
        "rel input known: { id: Str, a: Str, b: Str, tenant: Str } key id",
        "rel input known: { id: Str, a: Str, b: Int, tenant: Str } key id",
    );
    assert!(
        compile(&mismatched).is_err(),
        "every composite key component must have the same type"
    );
}

#[test]
fn composite_absence_is_independent_of_input_insertion_order() {
    let edges = [
        upsert("edges", "e1", "x", "u", "tenant-a"),
        upsert("edges", "e2", "x", "v", "tenant-a"),
    ];
    let known = upsert("known", "k1", "x", "u", "tenant-a");
    let mut edges_first = network();
    edges_first
        .apply_ops(&[edges[0].clone(), edges[1].clone(), known.clone()])
        .unwrap();
    let mut known_first = network();
    known_first
        .apply_ops(&[known, edges[0].clone(), edges[1].clone()])
        .unwrap();
    assert_eq!(ids(&edges_first), ids(&known_first));
    assert_eq!(ids(&edges_first), BTreeSet::from(["e2".into()]));
    edges_first.verify_differential_correctness().unwrap();
    known_first.verify_differential_correctness().unwrap();
}

#[test]
fn composite_absence_survives_cold_reopen_and_audit() {
    let dir = TestDir::new("cold");
    let manifest = WorldManifest::new(
        "composite-absence-cold",
        "2026-11-28T00:00:00Z",
        Digest::of(Domain::Value, b"composite-absence-cold"),
        vec![
            RelationDecl::new("root::edges", vec!["id".into()], vec![], vec![]),
            RelationDecl::new("root::known", vec!["id".into()], vec![], vec![]),
        ],
    );
    let mut session = WorldSession::create(&dir.0, manifest).unwrap();
    session
        .save_program_closure("root", &BTreeMap::from([("root".into(), SOURCE.into())]))
        .unwrap();

    let batches = [
        vec![
            upsert("edges", "e1", "x", "u", "tenant-a"),
            upsert("edges", "e2", "x", "v", "tenant-a"),
        ],
        vec![upsert("known", "k1", "x", "u", "tenant-a")],
        vec![upsert("known", "k2", "x", "v", "tenant-a")],
        vec![WorldBatchOp::Remove {
            relation: "root::known".into(),
            key: WorldKey::from_str("k2"),
        }],
    ];
    let expected = [
        BTreeSet::from(["e1".to_string(), "e2".to_string()]),
        BTreeSet::from(["e2".to_string()]),
        BTreeSet::new(),
        BTreeSet::from(["e2".to_string()]),
    ];
    for (seq, (operations, expected_ids)) in batches.into_iter().zip(expected).enumerate() {
        session
            .apply_batch(WorldBatch::new(
                session.current_revision(),
                format!("composite-{seq}"),
                operations,
            ))
            .unwrap();
        drop(session);
        session = WorldSession::open(&dir.0).unwrap();
        session.verify_state().unwrap();
        let actual: BTreeSet<_> = session
            .get_derived("root::missing")
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|row| row.get_str("id").unwrap().to_string())
            .collect();
        assert_eq!(actual, expected_ids, "after sequence {seq}");
    }
}

struct Artifacts(BTreeMap<Digest, Vec<u8>>);
impl ContextResolverV2 for Artifacts {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }
    fn artifact_bytes(&self, reference: &ArtifactRefV2) -> Option<Vec<u8>> {
        self.0.get(&reference.digest).cloned()
    }
}

struct NoAssumptions;
impl AssumptionValidatorV2 for NoAssumptions {
    fn validate(&self, _: &str, _: &[u8], _: &mut usize) -> bool {
        false
    }
}

#[test]
fn scoped_query_filters_both_composite_absence_inputs_before_matching() {
    let dir = TestDir::new("scope");
    let sources = BTreeMap::from([("root".to_string(), SOURCE.to_string())]);
    let mut world = WorldSession::from_program_with_sources(&dir.0, "root", &sources).unwrap();
    world
        .apply_batch(WorldBatch::new(
            0,
            "seed",
            vec![
                upsert("edges", "visible", "x", "u", "tenant-a"),
                upsert("edges", "other", "x", "v", "tenant-a"),
                upsert("known", "foreign", "x", "v", "tenant-b"),
            ],
        ))
        .unwrap();

    let profile = HostScopeProfileV1 {
        profile_id: HOST_SCOPE_PROFILE_PARTITION_V1.into(),
        partition_fields: BTreeMap::from([
            ("root::edges".into(), "tenant".into()),
            ("root::known".into(), "tenant".into()),
        ]),
        global_relations: BTreeSet::new(),
        query_limits: HostQueryLimitsV1 {
            page_rows: 16,
            max_input_rows: 100,
            max_input_bytes: 100_000,
            max_eval_work: 10_000,
            max_eval_matches: 10_000,
            max_output_rows: 100,
        },
    };
    let revision = world.pin_revision(1).unwrap();
    let program_bytes = world.program_artifact_preimage().unwrap();
    let world_bytes = brix_kb::world::world_revision_artifact_preimage_v1(
        &world.manifest.world_id,
        1,
        revision.revision_digest(),
        world.manifest.program_digest,
    );
    let mut dimensions = ContextDimensionsV2 {
        parent: None,
        program: None,
        world: None,
        namespace: "catalogue".into(),
        tenant: "tenant-a".into(),
        principal: "test-host".into(),
        capability_view: profile.context_capability_view().unwrap(),
        scenario_mode: ScenarioModeV2::Production,
        branch: None,
        valid_time_start: 0,
        valid_time_end: 100,
        transaction_time: None,
        correction_time: None,
        simulation_time: None,
        observation_profile: "none@1".into(),
        redaction_profile: "none@1".into(),
        kernel_profile: "none".into(),
        regime_profile: "none".into(),
        axiom_profile: "none".into(),
        validity_start: 0,
        validity_end: 100,
        step_budget: 50_000,
        depth_budget: 32,
    };
    let program_digest = Digest::of(Domain::Value, &program_bytes);
    let world_digest = Digest::of(Domain::Value, &world_bytes);
    dimensions.program = Some(ArtifactRefV2 {
        kind: "program".into(),
        digest: program_digest,
    });
    dimensions.world = Some(ArtifactRefV2 {
        kind: "world.revision@1".into(),
        digest: world_digest,
    });
    let model = ContextModelV2::new(dimensions.clone(), vec![]).unwrap();
    let context_bytes = encode_context_model_v2(&model);
    let world_id = world.manifest.world_id.clone();
    let resolver = Artifacts(BTreeMap::from([
        (program_digest, program_bytes),
        (world_digest, world_bytes),
    ]));
    let scope = AuthorizedHostScope::authorize(
        profile,
        HostContextExpectationV2 {
            bytes: &context_bytes,
            id: model.id(),
            dimensions: &dimensions,
            limits: ModelLimits::default(),
        },
        &resolver,
        &NoAssumptions,
    )
    .unwrap();
    scope
        .check_execution_bindings(
            &world_id,
            1,
            revision.revision_digest(),
            world.manifest.program_digest,
        )
        .unwrap();

    let page = world
        .query_named_scoped_page(
            &brix_kb::world::ScopedQueryPageRequestV1 {
                query_name: "missing_for_tenant".into(),
                arguments: NamedQueryArgsV1::default(),
                revision: Some(1),
                limit: 16,
                max_input_rows: 100,
                max_input_bytes: 100_000,
                max_eval_work: 10_000,
                max_eval_matches: 10_000,
                max_output_rows: 100,
                cursor: None,
            },
            &scope,
        )
        .unwrap();
    let scoped_ids: BTreeSet<_> = page
        .typed_rows
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        scoped_ids,
        BTreeSet::from(["visible".to_string(), "other".to_string()])
    );
}
