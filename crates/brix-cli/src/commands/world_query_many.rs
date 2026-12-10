use std::io::{self, Read, Write};
use std::path::Path;

use brix_kb::world::{WorldError, WorldSession};
use serde::Deserialize;
use serde_json::{json, Value};

use super::world::{print_world_error, query_entries_json};
use crate::cli::{EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS, EXIT_USAGE_OR_IO};

const SCHEMA: &str = "brix.world.query-many@1";
const COMMAND: &str = "world query-many";
const MAX_REQUEST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PAGE_ROWS: usize = brix_kb::world::MAX_SCOPED_QUERY_PAGE_ROWS;

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Relation(String),
    Page(PageRequest),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageRequest {
    relation: String,
    limit: Option<usize>,
    cursor: Option<String>,
    as_of: Option<i64>,
    #[serde(default)]
    count_only: bool,
}

impl From<Request> for PageRequest {
    fn from(request: Request) -> Self {
        match request {
            Request::Relation(relation) => Self {
                relation,
                limit: None,
                cursor: None,
                as_of: None,
                count_only: false,
            },
            Request::Page(page) => page,
        }
    }
}

pub(super) fn execute(dir: &Path) -> u8 {
    let mut bytes = Vec::new();
    if let Err(error) = io::stdin()
        .lock()
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        return print_world_error(COMMAND, &WorldError::Io(error), true);
    }
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return print_world_error(
            COMMAND,
            &WorldError::Json(format!("request exceeds {MAX_REQUEST_BYTES} bytes")),
            true,
        );
    }
    let requests: Vec<Value> = match serde_json::from_slice(&bytes) {
        Ok(requests) => requests,
        Err(error) => {
            return print_world_error(COMMAND, &WorldError::Json(error.to_string()), true)
        }
    };
    let session = match WorldSession::open_for_views(dir) {
        Ok(session) => session,
        Err(error) => return print_world_error(COMMAND, &error, true),
    };
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut ok = true;
    for (index, request) in requests.into_iter().enumerate() {
        let response = response(&session, index, request);
        ok &= response["ok"] == true;
        if serde_json::to_writer(&mut out, &response).is_err() || writeln!(out).is_err() {
            return EXIT_USAGE_OR_IO;
        }
    }
    if out.flush().is_err() {
        return EXIT_USAGE_OR_IO;
    }
    exit_code(ok)
}

pub(crate) fn serve(dir: &Path, requests: Vec<Value>) -> (u8, Value) {
    match WorldSession::open_for_views(dir) {
        Ok(session) => {
            let results: Vec<_> = requests
                .into_iter()
                .enumerate()
                .map(|(index, request)| response(&session, index, request))
                .collect();
            let ok = results.iter().all(|result| result["ok"] == true);
            (
                exit_code(ok),
                json!({ "schema": SCHEMA, "ok": ok, "results": results }),
            )
        }
        Err(error) => {
            let (result, code) =
                crate::json::with_captured_result(|| print_world_error(COMMAND, &error, true));
            (code, result)
        }
    }
}

fn exit_code(ok: bool) -> u8 {
    if ok {
        EXIT_SUCCESS
    } else {
        EXIT_REJECTED_OR_UNKNOWN
    }
}

fn response(session: &WorldSession, index: usize, request: Value) -> Value {
    let mut result = match serde_json::from_value::<Request>(request) {
        Ok(request) => match query(session, request.into()) {
            Ok(result) => result,
            Err(error) => json!({ "ok": false, "error": error.to_string() }),
        },
        Err(error) => json!({ "ok": false, "error": format!("invalid request: {error}") }),
    };
    if index == 0 {
        if let Some(stats) = &session.view_open_stats {
            result["open"] = json!({
                "compiled_program": stats.compiled_program,
                "program_cache_hit": stats.program_cache_hit,
                "pack_indexes_opened": stats.pack_indexes_opened,
                "node_reads": stats.node_reads,
                "elapsed_ms": stats.elapsed_ms,
                "mode": session.open_mode.as_str(),
            });
        }
    }
    result["schema"] = json!(SCHEMA);
    result["command"] = json!(COMMAND);
    result["index"] = json!(index);
    result["revision"] = json!(session.current_revision());
    result["revision_digest"] = json!(session
        .current_revision_digest()
        .map(|digest| digest.to_hex()));
    result
}

fn query(session: &WorldSession, request: PageRequest) -> Result<Value, WorldError> {
    let relation = resolve_relation(session, &request.relation)?;
    let row_count = session.relation_row_count(relation).ok_or_else(|| {
        WorldError::InvalidSchema(format!("missing row count for relation '{relation}'"))
    })?;
    let limit = request.limit.unwrap_or(50);
    if limit == 0 || limit > MAX_PAGE_ROWS {
        return Err(WorldError::InvalidSchema(format!(
            "limit must be in 1..={MAX_PAGE_ROWS}"
        )));
    }
    if request.count_only && request.cursor.is_some() {
        return Err(WorldError::InvalidCursor(
            "count_only does not accept a cursor".into(),
        ));
    }
    if let Some(as_of) = request.as_of {
        let (page, row_count) = session.query_as_of(
            session.current_revision(),
            relation,
            as_of,
            request.cursor.as_deref(),
            if request.count_only { 0 } else { limit },
        )?;
        let entries = query_entries_json(session, &page, true)?;
        return Ok(json!({
            "ok": true, "relation": relation, "row_count": row_count, "as_of": as_of,
            "count": entries.len(), "entries": entries,
            "has_more": page.has_more, "next_cursor": page.next_cursor,
        }));
    }
    if request.count_only {
        return Ok(json!({
            "ok": true, "relation": relation, "row_count": row_count,
            "count": 0, "entries": [], "has_more": false, "next_cursor": null,
        }));
    }
    let cursor = request.cursor.as_deref();
    let page = if session.manifest().relations.contains_key(relation) {
        session.query_page(relation, cursor, limit)?
    } else {
        session.query_derived_trie_page(relation, cursor, limit)?
    };
    let entries = query_entries_json(session, &page, true)?;
    Ok(json!({
        "ok": true, "relation": relation, "row_count": row_count,
        "count": entries.len(), "entries": entries,
        "has_more": page.has_more, "next_cursor": page.next_cursor,
    }))
}

fn resolve_relation<'a>(session: &'a WorldSession, relation: &str) -> Result<&'a str, WorldError> {
    resolve_relation_with_network(session, session.network.as_ref(), relation)
}

pub(super) fn resolve_relation_with_network<'a>(
    session: &'a WorldSession,
    network: Option<&'a brix_kb::world::WorldNetwork>,
    relation: &str,
) -> Result<&'a str, WorldError> {
    let names = || {
        session.manifest().relations.keys().chain(
            network
                .into_iter()
                .flat_map(|network| network.derived_relations.keys()),
        )
    };
    if let Some(name) = names().find(|name| name.as_str() == relation) {
        return Ok(name);
    }
    let suffix = format!("::{relation}");
    let mut matches = names().filter(|name| name.ends_with(&suffix));
    let name = matches
        .next()
        .ok_or_else(|| WorldError::UnknownRelation(relation.into()))?;
    if matches.next().is_some() {
        return Err(WorldError::InvalidSchema(format!(
            "relation '{relation}' is ambiguous, use a qualified name",
        )));
    }
    Ok(name)
}
