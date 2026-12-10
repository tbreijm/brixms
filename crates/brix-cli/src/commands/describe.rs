//! Versioned compiler metadata for relational programs.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use brix_kb::world::{WorldSession, WORLD_PROFILE};
use brix_lower::relation_dag::{admit_named_queries_v1, lower_relations_located};
use brix_syntax::ast::{Grade, Item, Ty};
use serde_json::{json, Value};

use super::world_program::{emit_error, SourceError, WorldProgram};
use crate::cli::{EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS, EXIT_USAGE_OR_IO};

const SCHEMA: &str = "brix.describe@1";

pub fn execute(file: &Path, world: Option<&Path>, package_paths: &[PathBuf], json_out: bool) -> u8 {
    match describe(file, world, package_paths) {
        Ok(result) => {
            if json_out {
                crate::json::emit_result_json(&result);
            } else {
                for relation in result["declarations"].as_array().into_iter().flatten() {
                    let kind = relation["kind"].as_str().unwrap_or_default();
                    let name = relation["qualified_name"].as_str().unwrap_or_default();
                    if let Some(severity) = relation["severity"].as_str() {
                        println!("{kind} {name} ({severity})");
                    } else {
                        println!("{kind} {name}");
                    }
                }
            }
            EXIT_SUCCESS
        }
        Err(error) => {
            let code = if error.code == "source-io" {
                EXIT_USAGE_OR_IO
            } else {
                EXIT_REJECTED_OR_UNKNOWN
            };
            emit_error("describe", SCHEMA, error, json_out);
            code
        }
    }
}

fn describe(
    file: &Path,
    world: Option<&Path>,
    package_paths: &[PathBuf],
) -> Result<Value, SourceError> {
    let source = WorldProgram::load(file, package_paths)?;
    let program = source.link()?;
    let dag = lower_relations_located(&program)
        .map_err(|(declaration, error)| source.lower_error(error, declaration.as_deref()))?;
    admit_named_queries_v1(&program).map_err(|error| source.lower_error(error, None))?;
    let manifest = source.graph.manifest(WORLD_PROFILE);
    let digest = manifest.transitive_manifest_digest;
    let world = world
        .map(|dir| {
            let session = WorldSession::open_for_inspection(dir)
                .map_err(|error| source.diagnostic("world-open", error.to_string(), None))?;
            if session.manifest().program_digest != digest {
                return Err(source.diagnostic(
                    "world-program-mismatch",
                    "world was built from a different source closure".into(),
                    None,
                ));
            }
            Ok(session)
        })
        .transpose()?;

    let mut used_by = BTreeMap::<&str, Vec<&str>>::new();
    for (name, refs) in &dag.relation_dependencies {
        for reference in refs {
            used_by.entry(reference).or_default().push(name);
        }
    }
    let modules: Vec<_> = source
        .graph
        .modules
        .iter()
        .map(|(name, module)| {
            json!({
                "name": name, "path": source.paths[name], "imports": module.direct_imports,
            })
        })
        .collect();

    let mut declarations = Vec::new();
    for (module, parsed) in &source.graph.modules {
        let source_lines: Vec<_> = parsed.source.lines().collect();
        for (ast_item, info) in parsed.ast.items.iter().zip(&parsed.source_map.items) {
            let (item, exported) = match ast_item {
                Item::Export(inner) => (inner.as_ref(), true),
                item => (item, false),
            };
            let (name, kind, key_fields) = match item {
                Item::RelInput(rel) => (&rel.name, "input", rel.key_fields.as_slice()),
                Item::RelDerived(rel) => (
                    &rel.name,
                    if rel.check.is_some() {
                        "check"
                    } else {
                        "derived"
                    },
                    &[][..],
                ),
                Item::Decide(decide) => (&decide.name, "derived", &[][..]),
                _ => continue,
            };
            let qualified = format!("{module}::{name}");
            let Some(fields) = dag.relation_schemas.get(&qualified) else {
                continue;
            };
            let fields: Vec<_> = fields
                .iter()
                .map(|(name, ty)| json!({"name": name, "type": render_type(ty)}))
                .collect();
            let mut depends_on = dag
                .relation_dependencies
                .get(&qualified)
                .cloned()
                .unwrap_or_default();
            depends_on.sort_unstable();
            depends_on.dedup();
            let mut reverse = used_by.remove(qualified.as_str()).unwrap_or_default();
            reverse.sort_unstable();
            reverse.dedup();
            let mut entry = json!({
                "name": name, "qualified_name": qualified, "kind": kind, "exported": exported,
                "fields": fields, "key_fields": key_fields,
                "doc_comment": doc_comment(&source_lines, info.span.start_line),
                "file": source.paths[module], "line": info.span.start_line,
                "depends_on": depends_on, "used_by": reverse,
            });
            if let Item::RelDerived(rel) = item {
                if rel.internal {
                    entry["internal"] = json!(true);
                }
                if let Some(check) = &rel.check {
                    entry["severity"] = json!(check.severity.as_str());
                    entry["message"] = json!(check.message);
                }
            }
            if let Some(interval) = dag.relation_valid_time.get(&qualified) {
                entry["valid_time"] = json!({"from": interval.from, "until": interval.until});
            }
            if let Some(session) = &world {
                entry["row_count"] = json!(session.relation_row_count(&qualified));
            }
            declarations.push(entry);
        }
    }

    Ok(json!({
        "schema": SCHEMA, "command": "describe", "ok": true, "root_module": manifest.root_module,
        "program_digest": digest.to_hex(),
        "world_revision": world.as_ref().map(WorldSession::current_revision),
        "modules": modules, "declarations": declarations,
    }))
}

fn doc_comment(source_lines: &[&str], declaration_line: usize) -> Option<String> {
    let mut lines: Vec<_> = source_lines[..declaration_line - 1]
        .iter()
        .rev()
        .map(|line| line.trim_start())
        .map_while(|line| line.strip_prefix("///").or_else(|| line.strip_prefix("//")))
        .map(|line| line.strip_prefix(' ').unwrap_or(line).trim_end())
        .collect();
    lines.reverse();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn render_type(ty: &Ty) -> String {
    match ty {
        Ty::Named(name) => name.clone(),
        Ty::App(name, args) => format!(
            "{name}<{}>",
            args.iter().map(render_type).collect::<Vec<_>>().join(", ")
        ),
        Ty::Record(fields) => format!(
            "{{ {} }}",
            fields
                .iter()
                .map(|field| format!("{}: {}", field.name, render_type(&field.ty)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Ty::Graded(inner, grade) => format!(
            "{} @{}",
            render_type(inner),
            match grade {
                Grade::Derived => "Derived",
                Grade::Audited => "Audited",
                Grade::Proven => "Proven",
            }
        ),
        Ty::Scalar(value) => value.to_string(),
        Ty::Given { inner, assumptions } => {
            format!("{} given {}", render_type(inner), assumptions.join(", "))
        }
        Ty::Refine {
            binder,
            base,
            predicate,
        } => format!("{{ {binder}: {} | {predicate:?} }}", render_type(base)),
    }
}
