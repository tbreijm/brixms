//! Validate a read-only SQLite snapshot, then submit one ordinary world batch.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use brix_canon::CanonWriter;
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession, WorldTuple};
use brix_syntax::ast::Ty;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::cli::{EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS};

const BINDINGS_SCHEMA: &str = "brix.sqlite-bindings@1";
const RESULT_SCHEMA: &str = "brix.world.sync@1";
const SNAPSHOT_READER: &str = include_str!("sqlite_snapshot.py");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bindings {
    schema: String,
    database: PathBuf,
    relations: BTreeMap<String, Table>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    table: String,
    #[serde(default)]
    columns: BTreeMap<String, String>,
}

pub(super) fn execute(dir: &Path, bindings_file: &Path, json_out: bool) -> u8 {
    let report = sync(dir, bindings_file).unwrap_or_else(|errors| {
        json!({
            "schema": RESULT_SCHEMA, "command": "world sync", "ok": false, "errors": errors,
        })
    });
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

type Errors = Vec<Value>;

fn fail(code: &str, message: impl ToString) -> Errors {
    vec![json!({"code": code, "message": message.to_string()})]
}

fn sync(dir: &Path, bindings_file: &Path) -> Result<Value, Errors> {
    let source = crate::packages::read_source_bounded(bindings_file)
        .map_err(|error| fail("bindings-io", error))?;
    let bindings: Bindings =
        serde_json::from_str(&source).map_err(|error| fail("invalid-bindings", error))?;
    if bindings.schema != BINDINGS_SCHEMA {
        return Err(fail(
            "invalid-bindings",
            format!("expected {BINDINGS_SCHEMA}"),
        ));
    }
    let session = WorldSession::open_read_only(dir).map_err(|error| fail("world-open", error))?;
    let program = session
        .load_linked_program()
        .map_err(|error| fail("world-program", error))?;
    let dag = brix_lower::relation_dag::lower_relations(&program)
        .map_err(|error| fail("world-program", error))?;
    let mut tables = BTreeMap::new();
    let mut errors = Vec::new();
    for relation in bindings.relations.keys() {
        if !session.manifest().relations.contains_key(relation) {
            errors.push(json!({"code": "unknown-input", "relation": relation}));
        }
    }
    for relation in session.manifest().relations.keys() {
        let Some(binding) = bindings.relations.get(relation) else {
            errors.push(json!({"code": "missing-binding", "relation": relation}));
            continue;
        };
        let schema = dag.relation_schemas.get(relation).ok_or_else(|| {
            fail(
                "world-program",
                format!("missing compiler schema for {relation}"),
            )
        })?;
        for field in binding.columns.keys() {
            if !schema.contains_key(field) {
                errors.push(json!({"code": "unknown-field", "relation": relation, "field": field}));
            }
        }
        let mut fields = BTreeMap::new();
        for (field, ty) in schema {
            let Ty::Named(expected) = ty else {
                errors.push(
                    json!({"code": "unsupported-field-type", "relation": relation, "field": field}),
                );
                continue;
            };
            if !matches!(expected.as_str(), "Str" | "Int" | "Bool") {
                errors.push(
                    json!({"code": "unsupported-field-type", "relation": relation,
                    "field": field, "type": expected}),
                );
                continue;
            }
            fields.insert(
                field,
                (binding.columns.get(field).unwrap_or(field), expected),
            );
        }
        tables.insert(relation, json!({"table": binding.table, "fields": fields}));
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let database = bindings_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(bindings.database);
    let response = read_snapshot(&json!({"database": database, "relations": tables}))?;
    if let Some(errors) = response.get("errors").and_then(Value::as_array) {
        return Err(errors.clone());
    }
    let rows = response
        .get("rows")
        .and_then(Value::as_object)
        .ok_or_else(|| fail("sqlite-reader", "snapshot reader returned no rows"))?;
    let mut ops = Vec::new();
    let mut upserts = 0;
    let mut removes = 0;
    for (relation, decl) in &session.manifest().relations {
        let input = rows
            .get(relation)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                fail(
                    "sqlite-reader",
                    format!("snapshot reader omitted {relation}"),
                )
            })?;
        let mut existing = existing_rows(&session, relation, &decl.key_fields)?;
        let physical_keys: BTreeSet<_> = existing.values().map(|(key, _)| key.clone()).collect();
        let mut primary_keys = BTreeSet::new();
        for row in input {
            let record = to_record(row, relation)?;
            let primary = primary_key(&record, &decl.key_fields, relation)?;
            if !primary_keys.insert(primary.clone()) {
                return Err(vec![json!({"code": "duplicate-key", "relation": relation})]);
            }
            let tuple = record.to_tuple();
            let key = if let Some((key, prior)) = existing.remove(&primary) {
                if prior == tuple {
                    continue;
                }
                key
            } else {
                if physical_keys.contains(&primary) {
                    return Err(vec![
                        json!({"code": "world-key-collision", "relation": relation}),
                    ]);
                }
                primary
            };
            ops.push(WorldBatchOp::Upsert {
                relation: relation.clone(),
                key,
                tuple,
            });
            upserts += 1;
        }
        for (key, _) in existing.into_values() {
            ops.push(WorldBatchOp::Remove {
                relation: relation.clone(),
                key,
            });
            removes += 1;
        }
    }
    let written;
    let session = if ops.is_empty() {
        &session
    } else {
        let mut writer = WorldSession::open(dir).map_err(|error| fail("world-open", error))?;
        if writer.current_revision_digest() != session.current_revision_digest() {
            return Err(fail(
                "stale-world",
                "world changed during SQLite validation; run sync again",
            ));
        }
        let mut batch = WorldBatch::new(session.current_revision(), "sqlite-sync", ops);
        batch.idempotency_key = format!("sqlite-sync:{}", batch.digest().to_hex());
        writer
            .apply_batch(batch)
            .map_err(|error| fail("world-commit", error))?;
        written = writer;
        &written
    };
    Ok(json!({
        "schema": RESULT_SCHEMA, "command": "world sync", "ok": true,
        "revision": session.current_revision(),
        "revision_digest": session.current_revision_digest().map(|digest| digest.to_hex()),
        "upserts": upserts, "removes": removes,
    }))
}

fn read_snapshot(request: &Value) -> Result<Value, Errors> {
    let mut child = Command::new("python3")
        .args(["-I", "-S", "-c", SNAPSHOT_READER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| fail("sqlite-reader", format!("could not start python3: {error}")))?;
    let bytes = serde_json::to_vec(request).map_err(|error| fail("sqlite-reader", error))?;
    let write = child.stdin.take().expect("piped stdin").write_all(&bytes);
    let result = child
        .wait_with_output()
        .map_err(|error| fail("sqlite-reader", error))?;
    write.map_err(|error| fail("sqlite-reader", error))?;
    if !result.status.success() {
        return Err(fail(
            "sqlite-reader",
            String::from_utf8_lossy(&result.stderr),
        ));
    }
    serde_json::from_slice(&result.stdout).map_err(|error| fail("sqlite-reader", error))
}

fn existing_rows(
    session: &WorldSession,
    relation: &str,
    key_fields: &[String],
) -> Result<BTreeMap<WorldKey, (WorldKey, WorldTuple)>, Errors> {
    let mut existing = BTreeMap::new();
    let mut cursor = None;
    loop {
        let page = session
            .query_page(relation, cursor.as_deref(), 500)
            .map_err(|error| fail("world-read", error))?;
        for (key, tuple) in page.entries {
            let record =
                TupleRecord::from_tuple(&tuple).map_err(|error| fail("world-read", error))?;
            let primary = primary_key(&record, key_fields, relation)?;
            if existing.insert(primary, (key, tuple)).is_some() {
                return Err(vec![
                    json!({"code": "duplicate-world-key", "relation": relation}),
                ]);
            }
        }
        match page.next_cursor {
            Some(next) if page.has_more => cursor = Some(next),
            _ => return Ok(existing),
        }
    }
}

fn primary_key(
    record: &TupleRecord,
    fields: &[String],
    relation: &str,
) -> Result<WorldKey, Errors> {
    let parts: Vec<_> = fields
        .iter()
        .map(|field| {
            record.get_str(field).ok_or_else(|| {
                vec![json!({"code": "missing-key-field", "relation": relation, "field": field})]
            })
        })
        .collect::<Result<_, _>>()?;
    if let [part] = parts.as_slice() {
        return Ok(WorldKey::from_str(part));
    }
    let mut key = CanonWriter::new();
    key.write_list(
        parts
            .iter()
            .map(|part| WorldKey::from_str(part).as_bytes().to_vec()),
    );
    Ok(WorldKey::new(key.finish()))
}

fn to_record(row: &Value, relation: &str) -> Result<TupleRecord, Errors> {
    let object = row
        .as_object()
        .ok_or_else(|| fail("sqlite-reader", format!("invalid {relation} row")))?;
    let mut record = TupleRecord::new();
    for (field, value) in object {
        match value {
            Value::String(value) => record.set_str(field, value),
            Value::Number(_) | Value::Bool(_) => record.set_str(field, &value.to_string()),
            _ => {
                return Err(fail(
                    "sqlite-reader",
                    format!("invalid {relation}.{field} value"),
                ))
            }
        }
    }
    Ok(record)
}
