use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use brix_canon::{CanonWriter, Digest, Domain};
use brix_kb::world::{CollectOrdering, WorldError, WorldNetwork, WorldSession, WORLD_PROFILE};
use brix_lower::l3_v2::{L3Schema, L3SchemaBody, L3SchemaType};
use brix_lower::relation_dag::{OperatorId, OperatorNode};
use brix_syntax::ast::Ty;
use serde_json::{json, Value};

use super::world::print_world_error;
use super::world_program::WorldProgram;
use crate::cli::{EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS};

const COMMAND: &str = "world upgrade";

pub(super) fn execute(dir: &Path, file: &Path, package_paths: &[PathBuf], json_out: bool) -> u8 {
    match plan(dir, file, package_paths) {
        Ok(report) => {
            if json_out {
                crate::json::emit_result_json(&report);
            } else {
                println!("{report}");
            }
            if report["ok"] == true {
                EXIT_SUCCESS
            } else {
                EXIT_REJECTED_OR_UNKNOWN
            }
        }
        Err(error) => print_world_error(COMMAND, &error, json_out),
    }
}

fn plan(dir: &Path, file: &Path, package_paths: &[PathBuf]) -> Result<Value, WorldError> {
    let session = WorldSession::open_for_views(dir)?;
    let old = session
        .network
        .as_ref()
        .ok_or_else(|| WorldError::InvalidSchema("upgrade requires an executable world".into()))?;
    let source = WorldProgram::load(file, package_paths).map_err(|error| {
        WorldError::NetworkError(format!(
            "{}:{}:{}: {}",
            error.file.display(),
            error.line,
            error.column,
            error.message
        ))
    })?;
    let linked = source
        .graph
        .link()
        .map_err(|error| WorldError::NetworkError(error.to_string()))?;
    brix_lower::relation_dag::admit_named_queries_v1(&linked)
        .map_err(|error| WorldError::NetworkError(error.to_string()))?;
    let ordering = session
        .exec_profile
        .as_ref()
        .map(|profile| profile.collect_ordering())
        .transpose()?
        .unwrap_or(CollectOrdering::LegacyV1);
    let new = WorldNetwork::from_program_with_collect_ordering(&linked, ordering)?;
    let old_nominal = &old.program_env.as_ref().ok_or_else(missing_env)?.schemas;
    let new_nominal = &new.program_env.as_ref().ok_or_else(missing_env)?.schemas;

    let old_linked = session.load_linked_program()?;
    let revalidate_inputs: Vec<_> = linked
        .rel_inputs
        .iter()
        .filter_map(|(name, input)| {
            old_linked
                .rel_inputs
                .get(name)
                .filter(|old| old.constraints != input.constraints)
                .map(|_| name.to_string())
        })
        .collect();
    let old_input_keys = input_keys(old);
    let new_input_keys = input_keys(&new);
    let mut incompatible = Vec::new();
    for (name, old_keys) in &old_input_keys {
        let Some(new_keys) = new_input_keys.get(name) else {
            continue;
        };
        if old_keys != new_keys {
            incompatible.push(json!({"relation":name,"reason":"key-changed"}));
        }
        let old_fields = &old.dag.relation_schemas[*name];
        let new_fields = &new.dag.relation_schemas[*name];
        let fields: BTreeSet<_> = old_fields.keys().chain(new_fields.keys()).collect();
        for field in fields {
            if old_fields.get(field) != new_fields.get(field)
                || old_fields
                    .get(field)
                    .is_some_and(|ty| !compatible_type(ty, old_nominal, new_nominal))
            {
                incompatible
                    .push(json!({"relation":name,"field":field,"reason":"field-type-changed"}));
            }
        }
    }

    let old_signatures = operator_signatures(old);
    let new_signatures = operator_signatures(&new);
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut unchanged = Vec::new();
    for (name, op) in &new.dag.relation_outputs {
        match old.dag.relation_outputs.get(name) {
            None => added.push(name),
            Some(previous)
                if old_signatures[previous.0] == new_signatures[op.0]
                    && old.dag.relation_schemas.get(name) == new.dag.relation_schemas.get(name)
                    && old.dag.relation_checks.get(name) == new.dag.relation_checks.get(name)
                    && old.dag.relation_valid_time.get(name)
                        == new.dag.relation_valid_time.get(name) =>
            {
                unchanged.push(name)
            }
            Some(_) => changed.push(name),
        }
    }
    for name in old.dag.relation_outputs.keys() {
        if !new.dag.relation_outputs.contains_key(name) {
            removed.push(name);
        }
    }

    Ok(json!({
        "schema":"brix.world.upgrade-plan@1", "command":COMMAND, "ok":incompatible.is_empty(),
        "dry_run":true, "revision":session.current_revision(),
        "revision_digest":session.current_revision_digest().map(|digest| digest.to_hex()),
        "program_digest":session.manifest().program_digest.to_hex(),
        "next_program_digest":source.graph.manifest(WORLD_PROFILE).transitive_manifest_digest.to_hex(),
        "added":added, "removed":removed, "changed":changed, "unchanged":unchanged,
        "incompatible_inputs":incompatible, "revalidate_inputs":revalidate_inputs,
    }))
}

fn missing_env() -> WorldError {
    WorldError::InvalidSchema("missing executable program environment".into())
}

fn input_keys(network: &WorldNetwork) -> BTreeMap<&str, &[String]> {
    network
        .dag
        .nodes
        .iter()
        .filter_map(|node| match node {
            OperatorNode::Scan {
                relation,
                key_fields,
                ..
            } => Some((relation.as_str(), key_fields.as_slice())),
            _ => None,
        })
        .collect()
}

fn compatible_type(
    ty: &Ty,
    old: &BTreeMap<String, L3Schema>,
    new: &BTreeMap<String, L3Schema>,
) -> bool {
    if let Ty::Record(fields) = ty {
        return fields
            .iter()
            .all(|field| compatible_type(&field.ty, old, new));
    }
    let Ok(ty) = brix_lower::world_expr::contract(ty) else {
        return false;
    };
    let mut pending = vec![ty];
    let mut checked = BTreeSet::new();
    while let Some(ty) = pending.pop() {
        match ty {
            L3SchemaType::Named(name) if checked.insert(name.clone()) => {
                let (Some(left), Some(right)) = (old.get(&name), new.get(&name)) else {
                    return false;
                };
                if left != right {
                    return false;
                }
                match &left.body {
                    L3SchemaBody::Record(fields) => pending.extend(fields.values().cloned()),
                    L3SchemaBody::Sum(variants) => pending.extend(
                        variants
                            .iter()
                            .flat_map(|(_, fields)| fields.iter().cloned()),
                    ),
                }
            }
            L3SchemaType::List(element) => pending.push(*element),
            _ => {}
        }
    }
    true
}

fn operator_signatures(network: &WorldNetwork) -> Vec<Digest> {
    // Conservatively invalidate scalar consumers when any helper or nominal
    // declaration changes. These signatures are a dry-run report, not storage identities.
    let scalar_environment = format!(
        "{:?}{:?}",
        network.functions,
        network.program_env.as_ref().map(|env| &env.schemas)
    );
    let scalar_environment = Digest::of(Domain::State, scalar_environment.as_bytes());
    let mut fingerprints: Vec<Digest> = Vec::with_capacity(network.dag.nodes.len());
    for node in &network.dag.nodes {
        let mut shape = node.clone();
        let inputs = match &mut shape {
            OperatorNode::Scan { .. } | OperatorNode::DecisionRows { .. } => vec![],
            OperatorNode::Bind { input, .. }
            | OperatorNode::Filter { input, .. }
            | OperatorNode::Project { input, .. }
            | OperatorNode::Distinct { input }
            | OperatorNode::Reachability { input, .. }
            | OperatorNode::GroupedCount { input, .. } => vec![input],
            OperatorNode::EquiJoin { left, right, .. }
            | OperatorNode::AntiJoin { left, right, .. }
            | OperatorNode::ParentCount { left, right, .. }
            | OperatorNode::DisjointUnion { left, right, .. } => vec![left, right],
            OperatorNode::UnionDistinct { sources } => sources.iter_mut().collect(),
        };
        let mut writer = CanonWriter::new();
        for (index, input) in inputs.into_iter().enumerate() {
            writer.write_bytes(fingerprints[input.0].as_bytes());
            *input = OperatorId(index);
        }
        writer.write_str(&format!("{shape:?}"));
        if matches!(
            node,
            OperatorNode::Filter { .. }
                | OperatorNode::Project { .. }
                | OperatorNode::GroupedCount { .. }
        ) {
            writer.write_bytes(scalar_environment.as_bytes());
        }
        if let OperatorNode::DecisionRows { decide, .. } = node {
            if let Some(decision) = network.decides.get(decide) {
                writer.write_str(&format!("{:?}", decision));
                if let Some(source) = network.dag.relation_outputs.get(&decision.source_relation) {
                    if let Some(fingerprint) = fingerprints.get(source.0) {
                        writer.write_bytes(fingerprint.as_bytes());
                    }
                }
            }
        }
        fingerprints.push(writer.digest(Domain::State));
    }
    fingerprints
}
