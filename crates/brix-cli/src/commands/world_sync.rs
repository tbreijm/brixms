//! Validate a read-only SQLite snapshot, then submit one ordinary world batch.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use brix_canon::CanonWriter;
use brix_kb::world::{
    TupleRecord, Value as WorldValue, WorldBatch, WorldBatchOp, WorldKey, WorldSession,
};
use brix_lower::l3_v2::{L3Schema, L3SchemaBody};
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
    emit(sync(dir, bindings_file), json_out)
}

pub(super) fn execute_changes(dir: &Path, path: &Path, since_revision: u64, json_out: bool) -> u8 {
    emit(sync_changes(dir, path, since_revision), json_out)
}

fn sync_changes(dir: &Path, path: &Path, since_revision: u64) -> Result<Value, Errors> {
    let batch =
        super::world::read_batch_file(path).map_err(|error| fail("invalid-changes", error))?;
    if batch.expected_base_revision != since_revision {
        return Err(fail(
            "base-revision-mismatch",
            "--since-revision differs from the batch base",
        ));
    }
    let mut writer = WorldSession::open(dir).map_err(|error| fail("world-open", error))?;
    let receipt = writer.apply_batch(batch).map_err(|error| {
        let code = if matches!(error, brix_kb::world::WorldError::StaleBaseRevision { .. }) {
            "stale-base-revision"
        } else {
            "world-commit"
        };
        fail(code, error)
    })?;
    Ok(json!({
        "schema": RESULT_SCHEMA, "command": "world sync", "ok": true,
        "revision": receipt.revision_seq, "revision_digest": receipt.revision_digest.to_hex(),
        "changed_keys_count": receipt.changed_keys_count,
        "is_idempotent_replay": receipt.is_idempotent_replay,
    }))
}

fn emit(report: Result<Value, Errors>, json_out: bool) -> u8 {
    let report = report.unwrap_or_else(|errors| {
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
    let env = brix_lower::world_expr::CompiledProgramEnv::from_linked_program(&program)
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
            let expected = match ty {
                Ty::Named(name)
                    if matches!(name.as_str(), "Str" | "Int" | "Bool" | "F64" | "Decimal") =>
                {
                    name.as_str()
                }
                _ => "Structured",
            };
            let nullable = none_value(ty, &env.schemas).is_some();
            fields.insert(
                field,
                (
                    binding.columns.get(field).unwrap_or(field),
                    expected,
                    nullable,
                ),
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
        let schema = &dag.relation_schemas[relation];
        let mut existing =
            existing_rows(&session, relation, &decl.key_fields, schema, &env.schemas)?;
        let physical_keys: BTreeSet<_> = existing.values().map(|(key, _)| key.clone()).collect();
        let mut primary_keys = BTreeSet::new();
        for row in input {
            let mut fields = row
                .as_object()
                .cloned()
                .ok_or_else(|| fail("sqlite-reader", format!("invalid {relation} row")))?;
            for (field, value) in &mut fields {
                if value.is_null() {
                    if let Some(none) = none_value(&schema[field], &env.schemas) {
                        *value = none;
                    }
                }
            }
            let record = TupleRecord::from_batch_fields(&fields);
            let canonical = canonical_record(&record, relation, schema, &env.schemas)?;
            let primary = primary_key(&canonical, &decl.key_fields, relation)?;
            if !primary_keys.insert(primary.clone()) {
                return Err(vec![json!({"code": "duplicate-key", "relation": relation})]);
            }
            let tuple = record.to_tuple();
            let key = if let Some((key, prior)) = existing.remove(&primary) {
                if prior == canonical {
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
    schema: &BTreeMap<String, Ty>,
    nominal: &BTreeMap<String, L3Schema>,
) -> Result<BTreeMap<WorldKey, (WorldKey, TupleRecord)>, Errors> {
    let mut existing = BTreeMap::new();
    let mut cursor = None;
    loop {
        let page = session
            .query_page(relation, cursor.as_deref(), 500)
            .map_err(|error| fail("world-read", error))?;
        for (key, tuple) in page.entries {
            let record =
                TupleRecord::from_tuple(&tuple).map_err(|error| fail("world-read", error))?;
            let record = canonical_record(&record, relation, schema, nominal)?;
            let primary = primary_key(&record, key_fields, relation)?;
            if existing.insert(primary, (key, record)).is_some() {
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
            record.get(field).ok_or_else(|| {
                vec![json!({"code": "missing-key-field", "relation": relation, "field": field})]
            })
        })
        .collect::<Result<_, _>>()?;
    if let [part] = parts.as_slice() {
        return Ok(WorldKey::new(part.to_vec()));
    }
    let mut key = CanonWriter::new();
    key.write_list(parts.iter().map(|part| part.to_vec()));
    Ok(WorldKey::new(key.finish()))
}

fn canonical_record(
    record: &TupleRecord,
    relation: &str,
    schema: &BTreeMap<String, Ty>,
    nominal: &BTreeMap<String, L3Schema>,
) -> Result<TupleRecord, Errors> {
    let mut canonical = TupleRecord::new();
    for (field, ty) in schema {
        let bytes = record
            .get(field)
            .ok_or_else(|| fail("row-type", format!("missing {relation}.{field}")))?;
        let typed = WorldValue::from_typed_bytes_with_schemas(bytes, ty, nominal)
            .map_err(|error| fail("row-type", format!("{relation}.{field}: {error}")))?;
        canonical.set(field, typed.to_bytes());
    }
    Ok(canonical)
}

fn none_value(ty: &Ty, nominal: &BTreeMap<String, L3Schema>) -> Option<Value> {
    let Ty::Named(name) = ty else { return None };
    let L3SchemaBody::Sum(variants) = &nominal.get(name)?.body else {
        return None;
    };
    if variants.len() != 2
        || !variants
            .iter()
            .any(|(name, args)| name == "None" && args.is_empty())
        || !variants
            .iter()
            .any(|(name, args)| name == "Some" && args.len() == 1)
    {
        return None;
    }
    Some(json!({"type": "sum", "nominal": name, "variant": "None", "args": []}))
}
