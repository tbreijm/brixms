//! Validation shared by program upgrade preflight and activation.

use super::{WorldError, WorldManifest, WorldNetwork};
use brix_lower::l3_v2::{L3Schema, L3SchemaBody, L3SchemaType};
use brix_lower::relation_dag::{OperatorNode, RelationDag};
use brix_lower::world_expr::CompiledProgramEnv;
use brix_syntax::ast::Ty;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq, Eq)]
pub struct InputSchemaChange {
    pub relation: String,
    pub field: Option<String>,
}

/// Compare the complete key and field schemas, including named types reachable
/// from retained inputs. Reporting and activation use the same checks.
pub fn incompatible_inputs(
    old: &WorldNetwork,
    new: &WorldNetwork,
) -> Result<Vec<InputSchemaChange>, WorldError> {
    compare_inputs(
        &old.dag,
        old.program_env.as_deref(),
        &new.dag,
        new.program_env.as_deref(),
    )
}

fn compare_inputs(
    old: &RelationDag,
    old_env: Option<&CompiledProgramEnv>,
    new: &RelationDag,
    new_env: Option<&CompiledProgramEnv>,
) -> Result<Vec<InputSchemaChange>, WorldError> {
    let (Some(old_env), Some(new_env)) = (old_env, new_env) else {
        return Err(WorldError::InvalidSchema(
            "missing executable program environment".into(),
        ));
    };
    let old_keys = input_keys(old);
    let new_keys = input_keys(new);
    let mut changes = Vec::new();
    for (name, old_key) in old_keys {
        let Some(new_key) = new_keys.get(name) else {
            continue;
        };
        if old_key != *new_key {
            changes.push(InputSchemaChange {
                relation: name.into(),
                field: None,
            });
        }
        let old_fields = &old.relation_schemas[name];
        let new_fields = &new.relation_schemas[name];
        let fields: BTreeSet<_> = old_fields.keys().chain(new_fields.keys()).collect();
        for field in fields {
            if old_fields.get(field) != new_fields.get(field)
                || old_fields
                    .get(field)
                    .is_some_and(|ty| !compatible_type(ty, &old_env.schemas, &new_env.schemas))
            {
                changes.push(InputSchemaChange {
                    relation: name.into(),
                    field: Some(field.clone()),
                });
            }
        }
    }
    Ok(changes)
}

pub(super) fn verify_input_catalog(
    old: &RelationDag,
    old_env: Option<&CompiledProgramEnv>,
    new: &RelationDag,
    new_env: Option<&CompiledProgramEnv>,
    manifest: &WorldManifest,
) -> Result<(), WorldError> {
    if let Some(change) = compare_inputs(old, old_env, new, new_env)?.first() {
        let subject = change.field.as_ref().map_or_else(
            || change.relation.clone(),
            |field| format!("{}.{field}", change.relation),
        );
        return Err(WorldError::InvalidSchema(format!(
            "incompatible input schema at '{subject}'"
        )));
    }
    let keys = input_keys(new);
    if keys.len() != manifest.relations.len()
        || keys.iter().any(|(name, key)| {
            manifest
                .relations
                .get(*name)
                .is_none_or(|relation| relation.key_fields.as_slice() != *key)
        })
    {
        return Err(WorldError::InvalidSchema(
            "program upgrade changes the input catalog".into(),
        ));
    }
    Ok(())
}

fn input_keys(dag: &RelationDag) -> BTreeMap<&str, &[String]> {
    dag.nodes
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
    let Ok(ty) =
        brix_lower::world_expr::contract_with(ty, &|n| old.contains_key(n) || new.contains_key(n))
    else {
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
