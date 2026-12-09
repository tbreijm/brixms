use std::path::Path;

use brix_kb::world::{WorldError, WorldNetwork, WorldSession};
use serde_json::{json, Value};

use crate::cli::{EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS};

const CHECK_SCHEMA: &str = "brix.world.checks@1";
pub(super) const HANDLE_PREFIX: &str = "brix-check@1/";
const SAMPLE_LIMIT: usize = 5;

pub(super) fn execute(dir: &Path, json_out: bool) -> u8 {
    emit("world checks", report(dir), json_out)
}

pub(super) fn execute_batch(
    dir: &Path,
    batch_file: &Path,
    checks: &[String],
    skip_unknown_relations: bool,
    json_out: bool,
) -> u8 {
    emit(
        "world check-batch",
        (|| {
            let session = WorldSession::open_for_inspection(dir)?;
            let mut batch = super::world::read_batch_file(batch_file)?;
            let skipped = if skip_unknown_relations {
                super::world::skip_unknown_batch_relations(&session, &mut batch)
            } else {
                Default::default()
            };
            let network = session.preview_batch(&batch)?;
            let preview = results(&session, &network, checks, false)?;
            Ok(json!({
                "schema": "brix.world.check-batch@1", "command": "world check-batch",
                "ok": checks_passed(&preview), "revision": session.current_revision(),
                "revision_digest": session.current_revision_digest().map(|digest| digest.to_hex()),
                "checks": preview, "skipped_relations": skipped,
            }))
        })(),
        json_out,
    )
}

fn emit(command: &str, result: Result<Value, WorldError>, json_out: bool) -> u8 {
    match result {
        Ok(result) => {
            if json_out {
                crate::json::emit_result_json(&result);
            } else {
                for check in result["checks"].as_array().into_iter().flatten() {
                    println!(
                        "{} {} {} ({} rows): {}",
                        check["status"].as_str().unwrap_or_default(),
                        check["severity"].as_str().unwrap_or_default(),
                        check["qualified_name"].as_str().unwrap_or_default(),
                        check["row_count"],
                        check["message"].as_str().unwrap_or_default(),
                    );
                }
            }
            if result["ok"] == true {
                EXIT_SUCCESS
            } else {
                EXIT_REJECTED_OR_UNKNOWN
            }
        }
        Err(error) => super::world::print_world_error(command, &error, json_out),
    }
}

fn report(dir: &Path) -> Result<Value, WorldError> {
    let session = WorldSession::open_for_inspection(dir)?;
    let network = session
        .network
        .as_ref()
        .ok_or_else(|| WorldError::InvalidSchema("world has no executable program".into()))?;
    let checks = results(&session, network, &[], true)?;
    Ok(json!({
        "schema": CHECK_SCHEMA, "command": "world checks",
        "ok": checks_passed(&checks),
        "revision": session.current_revision(), "checks": checks,
    }))
}

fn checks_passed(checks: &[Value]) -> bool {
    checks
        .iter()
        .all(|result| result["passed"] == true || result["severity"] != "error")
}

fn results(
    session: &WorldSession,
    network: &WorldNetwork,
    names: &[String],
    include_handle: bool,
) -> Result<Vec<Value>, WorldError> {
    let names = if names.is_empty() {
        network.dag.relation_checks.keys().collect()
    } else {
        names.iter().collect::<std::collections::BTreeSet<_>>()
    };
    names
        .into_iter()
        .map(|name| check(session, network, name, include_handle))
        .collect()
}

pub(super) fn explain(dir: &Path, handle: &str, rev: Option<u64>, json_out: bool) -> u8 {
    let result = (|| {
        let session = WorldSession::open_for_inspection(dir)?;
        let split = handle
            .strip_prefix(HANDLE_PREFIX)
            .and_then(|value| value.split_once('/'));
        let Some((digest, name)) = split else {
            return Err(WorldError::InvalidSchema("invalid check handle".into()));
        };
        let current = session
            .current_revision_digest()
            .map(|digest| digest.to_hex());
        if current.as_deref() != Some(digest)
            || rev.is_some_and(|seq| seq != session.current_revision())
        {
            return Err(WorldError::InvalidSchema(
                "check handle belongs to a different world revision; run world checks again".into(),
            ));
        }
        let network = session
            .network
            .as_ref()
            .ok_or_else(|| WorldError::InvalidSchema("world has no executable program".into()))?;
        let item = check(&session, network, name, true)?;
        Ok(json!({
            "schema": "brix.world.check-explanation@1", "command": "world explain",
            "ok": true, "revision": session.current_revision(),
            "expectation": "empty", "check": item,
        }))
    })();
    match result {
        Ok(result) => {
            if json_out {
                crate::json::emit_result_json(&result);
            } else {
                println!("{result}");
            }
            EXIT_SUCCESS
        }
        Err(error) => super::world::print_world_error("world explain", &error, json_out),
    }
}

fn check(
    session: &WorldSession,
    network: &WorldNetwork,
    name: &str,
    include_handle: bool,
) -> Result<Value, WorldError> {
    let check = network
        .dag
        .relation_checks
        .get(name)
        .ok_or_else(|| WorldError::InvalidSchema(format!("unknown declared check '{name}'")))?;
    let row_count = network
        .derived_row_count(name)
        .ok_or_else(|| WorldError::UnknownRelation(name.to_owned()))?;
    let digest = session
        .current_revision_digest()
        .ok_or_else(|| WorldError::CorruptedHead("check has no current revision".into()))?;
    let sample_rows = network.sample_derived_rows(name, SAMPLE_LIMIT)?;
    let mut result = json!({
        "qualified_name": name, "severity": check.severity.as_str(), "message": check.message,
        "passed": row_count == 0, "status": if row_count == 0 { "pass" } else { "fail" },
        "row_count": row_count, "sample_rows": sample_rows,
        "depends_on": network.dag.relation_dependencies.get(name),
    });
    if include_handle {
        result["handle"] = json!(format!("{HANDLE_PREFIX}{}/{name}", digest.to_hex()));
    }
    Ok(result)
}
