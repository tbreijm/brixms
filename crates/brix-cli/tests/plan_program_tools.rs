use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::{json, Value};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-plan-tools-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("leg")).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, body: &str) {
        fs::write(self.0.join(name), body).unwrap();
    }

    fn command(&self) -> Command {
        let binary = std::env::var_os("CARGO_BIN_EXE_brix")
            .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_brix"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_brix")));
        let mut command = Command::new(binary);
        command.current_dir(&self.0);
        command
    }

    fn run(&self, args: &[&str], code: i32) -> Value {
        let output = self.command().args(args).arg("--json").output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn write_model(&self) {
        self.write(
            "leg/stock.brix",
            r#"/// The inventory source.
export rel input rows: { id: Str, n: Int, valid: Bool } key id
rel derived spare = select { n: a.n } from a in rows
"#,
        );
        self.write("main.brix", r#"use leg::stock
// Makes source values available to the viewer.
export rel derived visible = select { id: a.id, n: a.n } from a in leg::stock::rows
/// Rows that need repair.
rel check bad severity warning message "negative numbers" = select { id: a.id, n: a.n } from a in visible where a.n < 0
rel derived legacy_bad = select { id: a.id, n: a.n } from a in visible where a.n < 0
rel check clear severity error message "number too high" = select { id: a.id } from a in visible where a.n > 1000
query by_id(want: Str) = select { id: a.id } from a in visible where a.id == want
"#);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn declaration<'a>(description: &'a Value, name: &str) -> &'a Value {
    description["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["qualified_name"] == name)
        .unwrap()
}

#[test]
fn describe_and_checks_follow_the_compiler_and_the_current_revision() {
    let fixture = Fixture::new();
    fixture.write_model();
    assert_eq!(fixture.run(&["check", "main.brix"], 0)["ok"], true);
    fixture.write("imports.brix", "use leg::stock\n");
    assert_eq!(fixture.run(&["check", "imports.brix"], 0)["ok"], true);
    assert!(!fixture.0.join("world").exists());
    let plain = fixture.run(&["describe", "main.brix"], 0);
    assert_eq!(plain["schema"], "brix.describe@1");
    assert_eq!(plain["modules"][0]["path"], "leg/stock.brix");
    assert_eq!(plain["modules"][1]["imports"], json!(["leg::stock"]));
    let source = declaration(&plain, "leg::stock::rows");
    assert_eq!(source["doc_comment"], "The inventory source.");
    assert_eq!(source["line"], 2);
    assert_eq!(source["file"], "leg/stock.brix");
    assert_eq!(source["key_fields"], json!(["id"]));
    assert_eq!(
        source["used_by"],
        json!(["leg::stock::spare", "main::visible"])
    );
    assert!(source.get("row_count").is_none());
    let bad = declaration(&plain, "main::bad");
    assert_eq!(bad["kind"], "check");
    assert_eq!(bad["exported"], false);
    assert_eq!(bad["depends_on"], json!(["main::visible"]));
    assert_eq!(
        bad["fields"],
        json!([{"name":"id","type":"Str"},{"name":"n","type":"Int"}])
    );

    fixture.run(&["world", "init", "world", "main.brix"], 0);
    assert_eq!(
        fixture.run(&["world", "checks", "world"], 0)["checks"][0]["status"],
        "pass"
    );
    let operations: Vec<_> = (0..8)
        .map(|i| {
            let id = format!("item-{i}");
            json!({"op":"upsert","relation":"leg::stock::rows","key":id,
            "tuple":{"id":id,"n":-i-1,"valid":true}})
        })
        .collect();
    fixture.write(
        "batch.json",
        &json!({
            "schema":"brix.world.batch@1","expected_base_revision":0,
            "idempotency_key":"seed", "operations":operations,
        })
        .to_string(),
    );
    fixture.run(&["world", "batch", "world", "batch.json"], 0);
    let head = fs::read(fixture.0.join("world/HEAD")).unwrap();
    let result = fixture.run(&["world", "checks", "world"], 0);
    let failed = &result["checks"][0];
    assert_eq!(failed["status"], "fail");
    assert_eq!(failed["row_count"], 8);
    assert_eq!(failed["sample_rows"].as_array().unwrap().len(), 5);
    assert!(failed["sample_rows"][0]["n"].is_number());
    assert_eq!(result["checks"][1]["status"], "pass");
    let handle = failed["handle"].as_str().unwrap();
    let explain = fixture.run(&["world", "explain", "world", handle], 0);
    assert_eq!(explain["expectation"], "empty");
    assert_eq!(explain["check"], *failed);

    let with_world = fixture.run(&["describe", "main.brix", "--world", "world"], 0);
    assert_eq!(declaration(&with_world, "main::bad")["row_count"], 8);
    assert_eq!(
        declaration(&with_world, "main::legacy_bad")["row_count"],
        declaration(&with_world, "main::bad")["row_count"]
    );
    assert_eq!(declaration(&with_world, "leg::stock::rows")["row_count"], 8);
    assert_eq!(
        declaration(&with_world, "leg::stock::spare")["row_count"],
        Value::Null
    );
    let mut edited = fs::read_to_string(fixture.0.join("main.brix")).unwrap();
    edited.push_str("\n// A source-only edit.\n");
    fixture.write("main.brix", &edited);
    assert_eq!(fixture.run(&["check", "main.brix"], 0)["ok"], true);
    assert_eq!(fixture.run(&["describe", "main.brix"], 0)["ok"], true);
    assert_eq!(
        fixture.run(&["describe", "main.brix", "--world", "world"], 1)["errors"][0]["code"],
        "world-program-mismatch"
    );
    assert_eq!(fs::read(fixture.0.join("world/HEAD")).unwrap(), head);
}

#[test]
fn relation_dependencies_agree_when_a_constructor_has_the_same_name() {
    let fixture = Fixture::new();
    fixture.write("leg.brix", "export config stock = Rows | Out\n");
    fixture.write(
        "leg/stock.brix",
        "export rel input Rows: { id: Str } key id\n",
    );
    fixture.write(
        "main.brix",
        "use leg\nuse leg::stock\nrel derived report = select { id: r.id } from r in leg::stock::Rows\n",
    );
    assert_eq!(fixture.run(&["check", "main.brix"], 0)["ok"], true);
    let description = fixture.run(&["describe", "main.brix"], 0);
    assert_eq!(
        declaration(&description, "main::report")["depends_on"],
        json!(["leg::stock::Rows"])
    );
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    let description = fixture.run(&["describe", "main.brix", "--world", "world"], 0);
    assert_eq!(
        declaration(&description, "leg::stock::Rows")["row_count"],
        0
    );
}

#[test]
fn import_only_check_locates_a_missing_module() {
    let fixture = Fixture::new();
    fixture.write("main.brix", "// Plan model entry point.\n  use missing\n");
    for command in ["check", "describe"] {
        let output = fixture.run(&[command, "main.brix"], 1);
        let error = &output["errors"][0];
        assert_eq!(error["code"], "module-not-found");
        assert_eq!(error["file"], "main.brix");
        assert_eq!(error["line"], 2);
        assert_eq!(error["column"], 3);
        assert!(error["message"].as_str().unwrap().contains("missing"));
    }

    fixture.write("main.brix", "use brix.soc\n");
    assert_eq!(fixture.run(&["check", "main.brix"], 0)["ok"], true);
}

#[test]
fn world_free_check_locates_import_and_relation_errors() {
    let fixture = Fixture::new();
    fixture.write_model();
    fixture.write(
        "leg/stock.brix",
        "\nexport rel input rows: { id Str } key id\n",
    );
    let syntax = fixture.run(&["check", "main.brix"], 1);
    assert_eq!(syntax["errors"][0]["file"], "leg/stock.brix");
    assert_eq!(syntax["errors"][0]["line"], 2);
    assert!(syntax["errors"][0]["column"].as_u64().unwrap() > 1);
    assert_eq!(syntax["errors"][0]["code"], "parse-error");
    fixture.write(
        "leg/stock.brix",
        "\nuse missing\nrel input rows: { id: Str } key id\n",
    );
    let missing = fixture.run(&["check", "main.brix"], 1);
    assert_eq!(missing["errors"][0]["file"], "leg/stock.brix");
    assert_eq!(missing["errors"][0]["line"], 2);
    assert_eq!(missing["errors"][0]["code"], "module-not-found");
    fixture.write(
        "leg/stock.brix",
        "\nexport rel derived rows = select { id: x.id } from x in missing_rows\n",
    );
    let name = fixture.run(&["check", "main.brix"], 1);
    assert_eq!(name["errors"][0]["file"], "leg/stock.brix");
    assert_eq!(name["errors"][0]["line"], 2);
    assert_eq!(name["errors"][0]["code"], "unknown-relation");
    fixture.write(
        "leg/stock.brix",
        r#"rel input incoming: { id: Str, n: Int } key id
rel input other: { id: Str } key id
export rel derived rows = select { id: a.id, n: a.n } from a in incoming, b in other
"#,
    );
    let join = fixture.run(&["check", "main.brix"], 1);
    assert_eq!(join["errors"][0]["file"], "leg/stock.brix");
    assert_eq!(join["errors"][0]["line"], 3);
    assert_eq!(join["errors"][0]["code"], "relational-lowering");
    assert!(!fixture.0.join("world").exists());
}

fn sqlite(fixture: &Fixture, sql: &str) {
    let output = Command::new("python3")
        .current_dir(&fixture.0)
        .args([
            "-I",
            "-S",
            "-c",
            "import sqlite3, sys; sqlite3.connect('inputs.sqlite').executescript(sys.argv[1])",
            sql,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn sqlite_sync_matches_column_names_using_sqlite_identifier_rules() {
    let fixture = Fixture::new();
    fixture.write(
        "main.brix",
        "rel input tasks: { id: Str, title: Str } key id\n",
    );
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    sqlite(
        &fixture,
        r#"CREATE TABLE tasks ("ID" TEXT, "é" TEXT, "É" TEXT);
           INSERT INTO tasks VALUES ('one', 'lowercase column', 'uppercase column');"#,
    );
    let mut bindings = json!({
        "schema": "brix.sqlite-bindings@1",
        "database": "inputs.sqlite",
        "relations": {"main::tasks": {"table": "TASKS", "columns": {"title": "é"}}},
    });
    fixture.write("bindings.json", &bindings.to_string());
    let sync = ["world", "sync", "world", "--bindings", "bindings.json"];
    let query = ["world", "query", "world", "main::tasks", "--typed"];
    assert_eq!(fixture.run(&sync, 0)["revision"], 1);
    assert_eq!(
        fixture.run(&query, 0)["entries"][0]["tuple"],
        json!({"id": "one", "title": "lowercase column"})
    );

    sqlite(
        &fixture,
        r#"ALTER TABLE tasks RENAME COLUMN "É" TO "other";"#,
    );
    bindings["relations"]["main::tasks"]["columns"]["title"] = json!("É");
    fixture.write("bindings.json", &bindings.to_string());
    let head_path = fixture.0.join("world/HEAD");
    let head = fs::read(&head_path).unwrap();
    let bad = fixture.run(&sync, 1);
    assert_eq!(bad["errors"][0]["code"], "missing-column");
    assert_eq!(bad["errors"][0]["column"], "É");
    assert_eq!(fs::read(&head_path).unwrap(), head);
    assert_eq!(
        fixture.run(&query, 0)["entries"][0]["tuple"]["title"],
        "lowercase column"
    );
}

#[test]
fn sqlite_sync_validates_before_reconciling_the_world() {
    let fixture = Fixture::new();
    fixture.write_model();
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    fixture.write("bindings.json", &json!({
        "schema": "brix.sqlite-bindings@1",
        "database": "inputs.sqlite",
        "relations": { "leg::stock::rows": { "table": "stock rows", "columns": {"id": "item"} } },
    }).to_string());
    let args = ["world", "sync", "world", "--bindings", "bindings.json"];
    let head_path = fixture.0.join("world/HEAD");
    let empty_head = fs::read(&head_path).unwrap();
    sqlite(&fixture, "CREATE TABLE another (id TEXT)");
    let missing = fixture.run(&args, 1);
    assert_eq!(missing["errors"][0]["code"], "missing-table");
    sqlite(&fixture, "CREATE TABLE \"stock rows\" (item TEXT, n TEXT)");
    let invalid = fixture.run(&args, 1);
    assert_eq!(invalid["errors"][0]["code"], "column-type");
    assert_eq!(invalid["errors"][1]["code"], "missing-column");
    assert_eq!(fs::read(&head_path).unwrap(), empty_head);

    sqlite(
        &fixture,
        "DROP TABLE \"stock rows\";
        CREATE TABLE \"stock rows\" (item TEXT, n INTEGER, valid BOOLEAN);
        INSERT INTO \"stock rows\" VALUES ('aa', -2, 1), ('bb', 8, 0);",
    );
    let good = fixture.run(&args, 0);
    assert_eq!(good["revision"], 1);
    assert_eq!(good["upserts"], 2);
    assert_eq!(
        fixture.run(&["world", "checks", "world"], 0)["checks"][0]["row_count"],
        1
    );
    assert_eq!(fixture.run(&args, 0)["revision"], 1);

    let head = fs::read(&head_path).unwrap();
    sqlite(&fixture, "UPDATE \"stock rows\" SET n = 'bad' WHERE item='bb'; DELETE FROM \"stock rows\" WHERE item='aa';");
    let invalid_row = fixture.run(&args, 1);
    assert_eq!(invalid_row["errors"][0]["code"], "row-type");
    assert_eq!(fs::read(&head_path).unwrap(), head);

    sqlite(&fixture, "UPDATE \"stock rows\" SET n = 9 WHERE item='bb';");
    let fixed = fixture.run(&args, 0);
    assert_eq!(fixed["revision"], 2);
    assert_eq!(fixed["upserts"], 1);
    assert_eq!(fixed["removes"], 1);
    assert_eq!(
        fixture.run(&["world", "checks", "world"], 0)["checks"][0]["row_count"],
        0
    );
}

fn write_batch(fixture: &Fixture, name: &str, base: u64, operations: Value) {
    fixture.write(
        name,
        &json!({
            "schema": "brix.world.batch@1", "expected_base_revision": base,
            "idempotency_key": name, "operations": operations,
        })
        .to_string(),
    );
}

fn query_many(fixture: &Fixture, requests: Value, exit: i32) -> Vec<Value> {
    let mut child = fixture
        .command()
        .args(["world", "query-many", "world", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(requests.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn multi_view_reads_page_typed_rows_and_isolate_item_errors() {
    let fixture = Fixture::new();
    fixture.write_model();
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"leg::stock::rows","key":"one","tuple":{"id":"one","n":-2,"valid":true}},
            {"op":"upsert","relation":"leg::stock::rows","key":"two","tuple":{"id":"two","n":5,"valid":false}}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let response = query_many(
        &fixture,
        json!([
            {"relation":"main::visible","limit":1},
            {"relation":"missing"},
            {"relation":"leg::stock::rows","count_only":true},
            "main::bad",
        ]),
        1,
    );
    assert_eq!(response.len(), 4);
    assert_eq!(
        response[0]["revision_digest"],
        response[3]["revision_digest"]
    );
    assert_eq!(response[0]["row_count"], 2);
    assert_eq!(response[0]["count"], 1);
    assert_eq!(response[1]["ok"], false);
    assert_eq!(response[2]["row_count"], 2);
    assert_eq!(response[2]["entries"], json!([]));
    assert_eq!(
        response[3]["entries"][0]["tuple"],
        json!({"id":"one", "n":-2})
    );
    let cursor = &response[0]["next_cursor"];
    let continued = query_many(
        &fixture,
        json!([
            {"relation":"main::visible","limit":1,"cursor":cursor},
            {"relation":"main::bad","cursor":cursor},
        ]),
        1,
    );
    assert_eq!(continued[1]["ok"], false);
    assert_eq!(continued[0]["has_more"], false);
    let normal = fixture.run(&["world", "query", "world", "main::visible", "--typed"], 0);
    let entries = normal["entries"].as_array().unwrap();
    let first = &response[0]["entries"][0];
    let last = &continued[0]["entries"][0];
    assert_ne!(first, last);
    assert!(entries.contains(first) && entries.contains(last));
}

#[test]
fn scope_and_batch_preview_find_issues_before_commit() {
    let fixture = Fixture::new();
    fixture.write(
        "leg/stock.brix",
        r#"export rel input rows: { id: Str, n: Int } key id
    constraint nonnegative where allowed(n) message "n must be nonnegative"
fn allowed(n: Int): Bool = n >= 0
rel input orphan: { id: Str } key id
rel check too_big severity error message "n is too big" = select { id: a.id } from a in rows where a.n > 3
"#,
    );
    fixture.write(
        "main.brix",
        "use leg::stock\nrel input other: { id: Str } key id\n",
    );
    let pruned = fixture.run(&["check", "main.brix", "--deny-pruned-inputs"], 1);
    assert_eq!(
        pruned["pruned_inputs"][0]["qualified_name"],
        "leg::stock::orphan"
    );
    assert_eq!(pruned["pruned_inputs"][0]["line"], 4);
    let init = fixture.run(
        &[
            "world",
            "init",
            "world",
            "main.brix",
            "--modules",
            "leg::stock",
        ],
        0,
    );
    assert_eq!(
        init["relations"],
        json!(["leg::stock::orphan", "leg::stock::rows"])
    );
    let head_path = fixture.0.join("world/HEAD");
    let head = fs::read(&head_path).unwrap();
    write_batch(
        &fixture,
        "negative.json",
        0,
        json!([
            {"op":"upsert","relation":"leg::stock::rows","key":"item","tuple":{"id":"item","n":-1}}
        ]),
    );
    let bad = fixture.run(&["world", "batch", "world", "negative.json"], 1);
    assert_eq!(bad["status"], "input-constraint");
    assert_eq!(bad["constraint"], "nonnegative");
    write_batch(
        &fixture,
        "oversize.json",
        0,
        json!([
            {"op":"upsert","relation":"leg::stock::rows","key":"item","tuple":{"id":"item","n":4}},
            {"op":"upsert","relation":"main::other","key":"item","tuple":{"id":"item"}}
        ]),
    );
    let preview = fixture.run(
        &[
            "world",
            "check-batch",
            "world",
            "oversize.json",
            "--check",
            "leg::stock::too_big",
            "--skip-unknown-relations",
        ],
        1,
    );
    assert_eq!(preview["checks"][0]["row_count"], 1);
    assert_eq!(preview["skipped_relations"]["main::other"], 1);
    assert_eq!(fs::read(&head_path).unwrap(), head);
    assert_eq!(
        fixture.run(&["world", "checks", "world"], 0)["checks"][0]["row_count"],
        0
    );
    fixture.run(
        &[
            "world",
            "batch",
            "world",
            "oversize.json",
            "--skip-unknown-relations",
        ],
        0,
    );
    assert_eq!(
        fixture.run(&["world", "checks", "world"], 1)["checks"][0]["row_count"],
        1
    );
}

#[test]
fn sqlite_sync_matches_typed_batch_values_and_delta_sync_is_revision_bound() {
    let fixture = Fixture::new();
    fixture.write(
        "main.brix",
        r#"
config Stage = Draft | Done
config MaybeId = None | Some(Str)
rel input rows: { id: Str, amount: F64, stage: Stage, parent: MaybeId } key id
"#,
    );
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    let stage = json!({"type":"sum","nominal":"main::Stage","variant":"Done","args":[]});
    let none = json!({"type":"sum","nominal":"main::MaybeId","variant":"None","args":[]});
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::rows","key":"seed","tuple":{"id":"seed","amount":2.5,"stage":stage,"parent":none}}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    sqlite(
        &fixture,
        r#"CREATE TABLE facts (id TEXT, amount REAL, stage TEXT, parent TEXT);
        INSERT INTO facts VALUES ('seed', 2.5, '{"variant":"Done","nominal":"main::Stage","type":"sum","args":[]}', NULL);"#,
    );
    fixture.write(
        "bindings.json",
        &json!({
            "schema":"brix.sqlite-bindings@1","database":"inputs.sqlite",
            "relations":{"main::rows":{"table":"facts"}},
        })
        .to_string(),
    );
    let unchanged = fixture.run(
        &["world", "sync", "world", "--bindings", "bindings.json"],
        0,
    );
    assert_eq!(unchanged["revision"], 1);
    assert_eq!(unchanged["upserts"], 0);
    write_batch(
        &fixture,
        "delta.json",
        1,
        json!([
            {"op":"remove","relation":"main::rows","key":"seed"}
        ]),
    );
    assert_eq!(
        fixture.run(
            &[
                "world",
                "sync",
                "world",
                "--changes",
                "delta.json",
                "--since-revision",
                "1"
            ],
            0
        )["revision"],
        2
    );
    write_batch(&fixture, "stale.json", 1, json!([]));
    assert_eq!(
        fixture.run(
            &[
                "world",
                "sync",
                "world",
                "--changes",
                "stale.json",
                "--since-revision",
                "1"
            ],
            1
        )["errors"][0]["code"],
        "stale-base-revision"
    );
}

#[test]
fn existence_filters_keep_left_rows_until_the_last_right_match_is_removed() {
    let fixture = Fixture::new();
    fixture.write(
        "main.brix",
        r#"
rel input lefts: { id: Str, audit: Bool, rule: Str } key id
rel input rights: { id: Str, owner: Str } key id
rel derived matched = select { id: l.id, rule: l.rule } from l in lefts
    where (not l.audit or l.rule == "include") and exists r in rights where l.id == r.owner
rel derived absent = select { id: l.id } from l in lefts
    where !l.audit and not exists r in rights where l.id == r.owner
"#,
    );
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::lefts","key":"item","tuple":{"id":"item","audit":false,"rule":"ok"}},
            {"op":"upsert","relation":"main::rights","key":"one","tuple":{"id":"one","owner":"item"}},
            {"op":"upsert","relation":"main::rights","key":"two","tuple":{"id":"two","owner":"item"}}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let response = query_many(&fixture, json!(["matched", "absent"]), 0);
    assert_eq!(response[0]["row_count"], 1);
    assert_eq!(
        response[0]["entries"][0]["tuple"],
        json!({"id":"item","rule":"ok"})
    );
    assert_eq!(response[1]["row_count"], 0);
    for (revision, name, matched) in [(1, "one", 1), (2, "two", 0)] {
        write_batch(
            &fixture,
            name,
            revision,
            json!([
                {"op":"remove","relation":"main::rights","key":name}
            ]),
        );
        fixture.run(&["world", "batch", "world", name], 0);
        let response = query_many(&fixture, json!(["matched", "absent"]), 0);
        assert_eq!(response[0]["row_count"], matched);
        assert_eq!(response[1]["row_count"], 1 - matched);
    }
}

#[test]
fn projected_unions_and_cross_joins_support_grouped_having() {
    let fixture = Fixture::new();
    fixture.write("main.brix", r#"
rel input reports: { id: Str, risk: Int } key id
rel input notices: { name: Str, value: Int } key name
rel input scopes: { scope: Str } key scope
rel derived findings = union
    reports as { id: left.id, risk: left.risk },
    notices as { id: right.name, risk: right.value } key id
rel derived summary = select { scope: s.scope, n: count(), high: count_if(f.risk > 3), risk: sum(f.risk),
    high_risk: sum_if(f.risk, f.risk > 3) }
    from s in scopes cross join f in findings group by s.scope having n > 1
"#);
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::reports","key":"report","tuple":{"id":"report","risk":5}},
            {"op":"upsert","relation":"main::notices","key":"notice","tuple":{"name":"notice","value":2}},
            {"op":"upsert","relation":"main::scopes","key":"global","tuple":{"scope":"global"}}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    fixture.run(&["world", "open-check", "world", "--verify-state"], 0);
    let response = query_many(&fixture, json!(["findings", "summary"]), 0);
    assert_eq!(response[0]["row_count"], 2);
    assert_eq!(
        response[1]["entries"][0]["tuple"],
        json!({"scope":"global","n":2,"high":1,"risk":7,"high_risk":5})
    );
    write_batch(
        &fixture,
        "retract.json",
        1,
        json!([
            {"op":"remove","relation":"main::reports","key":"report"}
        ]),
    );
    fixture.run(&["world", "batch", "world", "retract.json"], 0);
    assert_eq!(
        query_many(&fixture, json!(["summary"]), 0)[0]["row_count"],
        0
    );
}

#[test]
fn string_and_json_path_helpers_evaluate_inside_the_world() {
    let fixture = Fixture::new();
    fixture.write(
        "main.brix",
        r#"
config Stage = Draft | Done
rel input paths: { id: Str, json: Str, stage: Stage } key id
fn normalize(path: Str): Str = replace(path, "[", ".")
rel derived paths_normalized = select {
    id: p.id,
    path: normalize(json_get_str(p.json, ["outer", "0", "a.b"])),
    enum_name: enum_to_string(p.stage),
    parts: split(p.id, ".")
} from p in paths where starts_with(p.id, "api.")
"#,
    );
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::paths","key":"api.foo","tuple":{
                "id":"api.foo", "json":r#"{"outer":[{"a.b":"errors[a.b]"}]}"#,
                "stage":{"type":"sum","nominal":"main::Stage","variant":"Done","args":[]}
            }}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let response = query_many(&fixture, json!(["paths_normalized"]), 0);
    let row = &response[0]["entries"][0]["tuple"];
    assert_eq!(row["path"], "errors.a.b]");
    assert_eq!(row["enum_name"], "Done");
    assert_eq!(row["parts"]["items"][1]["value"], "foo");

    write_batch(
        &fixture,
        "invalid.json",
        1,
        json!([
            {"op":"upsert","relation":"main::paths","key":"api.foo","tuple":{
                "id":"api.foo", "json":r#"{"outer":[{"a.b":"first","a.b":"second"}]}"#,
                "stage":{"type":"sum","nominal":"main::Stage","variant":"Done","args":[]}
            }}
        ]),
    );
    let failure = fixture.run(&["world", "batch", "world", "invalid.json"], 1);
    assert!(failure["errors"][0]
        .as_str()
        .unwrap()
        .contains("duplicate JSON object key"));
    assert_eq!(
        query_many(&fixture, json!(["paths_normalized"]), 0)[0]["revision"],
        1
    );
}

#[test]
fn valid_time_queries_use_half_open_intervals_at_the_selected_revision() {
    let fixture = Fixture::new();
    fixture.write(
        "main.brix",
        r#"
config End = None | Some(Int)
rel input policies: { id: Str, starts: Int, ends: End } key id valid from starts until ends
rel derived active = select { id: p.id, starts: p.starts, ends: p.ends }
    from p in policies valid from starts until ends
rel derived all_policies = select { id: p.id } from p in policies
"#,
    );
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    let earlier = json!({"type":"sum","nominal":"main::End","variant":"Some",
                         "args":[{"type":"int","value":"20"}]});
    let open = json!({"type":"sum","nominal":"main::End","variant":"None","args":[]});
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::policies","key":"old","tuple":{"id":"old","starts":10,"ends":earlier}},
            {"op":"upsert","relation":"main::policies","key":"new","tuple":{"id":"new","starts":20,"ends":open}},
            {"op":"upsert","relation":"main::policies","key":"always","tuple":{"id":"always","starts":0,"ends":open}}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let current = query_many(
        &fixture,
        json!([
            {"relation":"policies","as_of":9,"count_only":true},
            {"relation":"active","as_of":20,"limit":1},
            {"relation":"all_policies","as_of":20},
        ]),
        1,
    );
    assert_eq!(current[0]["row_count"], 1);
    assert_eq!(current[0]["entries"], json!([]));
    assert_eq!(current[1]["row_count"], 2);
    assert_eq!(current[2]["ok"], false);
    let cursor = current[1]["next_cursor"].as_str().unwrap();
    let expected = fixture.run(
        &[
            "world", "query", "world", "active", "--as-of", "20", "--limit", "1", "--cursor",
            cursor,
        ],
        0,
    );
    assert_ne!(expected["entries"][0], current[1]["entries"][0]);
    assert_eq!(expected["has_more"], false);
    assert_eq!(
        fixture.run(
            &["world", "query", "world", "active", "--as-of", "19", "--cursor", cursor],
            1
        )["status"],
        "invalid-cursor"
    );
    write_batch(
        &fixture,
        "remove.json",
        1,
        json!([
            {"op":"remove","relation":"main::policies","key":"always"}
        ]),
    );
    fixture.run(&["world", "batch", "world", "remove.json"], 0);
    assert_eq!(
        fixture.run(&["world", "query", "world", "active", "--as-of", "20"], 0)["row_count"],
        1
    );
    let historical = fixture.run(
        &[
            "world", "query", "world", "active", "--as-of", "20", "--rev", "1", "--limit", "1",
            "--cursor", cursor,
        ],
        0,
    );
    assert_eq!(historical["entries"], expected["entries"]);
}

#[test]
fn positive_length_closure_updates_witnesses_and_cycles_across_commits() {
    let fixture = Fixture::new();
    fixture.write(
        "main.brix",
        r#"
rel input edges: { id: Str, src: Str, dst: Str } key id
rel derived reachable = closure edges from src to dst witness
rel derived has_route = select { target: r.target } from r in reachable where r.source == "a"
"#,
    );
    let init = fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::edges","key":"ac","tuple":{"id":"ac","src":"a","dst":"c"}},
            {"op":"upsert","relation":"main::edges","key":"ab","tuple":{"id":"ab","src":"a","dst":"b"}},
            {"op":"upsert","relation":"main::edges","key":"bd","tuple":{"id":"bd","src":"b","dst":"d"}},
            {"op":"upsert","relation":"main::edges","key":"cd","tuple":{"id":"cd","src":"c","dst":"d"}},
            {"op":"upsert","relation":"main::edges","key":"da","tuple":{"id":"da","src":"d","dst":"a"}}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let response = query_many(&fixture, json!(["reachable", "has_route"]), 0);
    let path = |response: &[Value], source: &str, target: &str| {
        response[0]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["tuple"]["source"] == source && row["tuple"]["target"] == target)
            .map(|row| {
                row["tuple"]["path"]["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|part| part["value"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
    };
    assert_eq!(path(&response, "a", "d").unwrap(), ["a", "b", "d"]);
    assert_eq!(path(&response, "a", "a").unwrap(), ["a", "b", "d", "a"]);
    assert_eq!(response[1]["row_count"], 4);
    fixture.run(&["world", "open-check", "world", "--verify-state"], 0);
    write_batch(
        &fixture,
        "remove.json",
        1,
        json!([
            {"op":"remove","relation":"main::edges","key":"ab"}
        ]),
    );
    fixture.run(&["world", "batch", "world", "remove.json"], 0);
    let changed = query_many(&fixture, json!(["reachable", "has_route"]), 0);
    assert_eq!(path(&changed, "a", "d").unwrap(), ["a", "c", "d"]);
    assert_eq!(path(&changed, "a", "a").unwrap(), ["a", "c", "d", "a"]);
    assert!(path(&changed, "a", "b").is_none());
    assert_eq!(changed[1]["row_count"], 3);
    fixture.run(&["world", "open-check", "world", "--verify-state"], 0);
    let audit = fixture.run(&["world", "audit", "world", "--out", "audit.brix"], 0);
    fixture.run(
        &[
            "world",
            "verify",
            "--expect-head",
            audit["head_digest"].as_str().unwrap(),
            "--expect-program",
            init["program_digest"].as_str().unwrap(),
            "audit.brix",
        ],
        0,
    );
}

#[test]
fn upgrade_dry_run_locates_compatible_output_changes_and_nominal_input_breaks() {
    let fixture = Fixture::new();
    let before = r#"
config Stage = Draft | Done
rel input rows: { id: Str, state: Stage } key id
rel derived kept = select { name: r.id } from r in rows
rel derived removed = select { name: r.id } from r in rows
rel derived changed = select { name: r.id } from r in rows
"#;
    let after = r#"
config Stage = Draft | Done
rel input rows: { id: Str, state: Stage } key id
rel derived added = select { name: r.id } from r in rows
rel derived kept = select { name: r.id } from r in rows
rel derived changed = select { name: r.id } from r in rows where r.id == "one"
"#;
    fixture.write("main.brix", before);
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::rows","key":"one","tuple":{
                "id":"one","state":{"type":"sum","nominal":"main::Stage","variant":"Done","args":[]}
            }}
        ]),
    );
    fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let path = fixture.0.join("world/HEAD");
    let head = fs::read(&path).unwrap();
    fixture.write("main.brix", after);
    let args = ["world", "upgrade", "world", "main.brix", "--dry-run"];
    let result = fixture.run(&args, 0);
    assert_eq!(result["unchanged"], json!(["main::kept", "main::rows"]));
    assert_eq!(result["added"], json!(["main::added"]));
    assert_eq!(result["removed"], json!(["main::removed"]));
    assert_eq!(result["changed"], json!(["main::changed"]));
    fixture.write(
        "main.brix",
        &after.replace("Draft | Done", "Draft | Done | Deferred"),
    );
    let rejected = fixture.run(&args, 1);
    assert_eq!(
        rejected["incompatible_inputs"],
        json!([
            {"relation":"main::rows","field":"state","reason":"field-type-changed"}
        ])
    );
    assert_eq!(fs::read(path).unwrap(), head);
}

#[test]
fn internal_relations_are_readable_by_direct_imports_without_being_exported() {
    let fixture = Fixture::new();
    fixture.write(
        "leg/stock.brix",
        r#"
rel input rows: {id: Str} key id
rel internal derived helper = select {id: r.id} from r in rows
"#,
    );
    fixture.write(
        "main.brix",
        r#"
use leg::stock
rel derived report = select {id: h.id} from h in leg::stock::helper
"#,
    );
    let described = fixture.run(&["describe", "main.brix"], 0);
    let helper = declaration(&described, "leg::stock::helper");
    assert_eq!(helper["exported"], false);
    assert_eq!(helper["internal"], true);
    let world = fixture.run(&["world", "init", "world", "main.brix"], 0);
    assert_eq!(world["relations"], json!(["leg::stock::rows"]));
}

#[test]
fn serve_multi_view_reads_reuse_the_compiled_template_across_requests() {
    let fixture = Fixture::new();
    fixture.write_model();
    fixture.run(&["world", "init", "world", "main.brix"], 0);
    let mut child = fixture
        .command()
        .args(["serve", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for id in 1..=2 {
        writeln!(
            input,
            "{}",
            json!({
                "id": id, "method": "world.query-many",
                "params": {"dir": "world", "requests": [
                    {"relation": "main::visible", "count_only": true},
                    "main::bad"
                ]}
            })
        )
        .unwrap();
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    let first = &lines[0]["result"]["results"][0];
    let second = &lines[1]["result"]["results"][0];
    assert_eq!(first["open"]["compiled_program"], true);
    assert_eq!(second["open"]["program_cache_hit"], true);
    assert_eq!(first["revision_digest"], second["revision_digest"]);
    assert_eq!(second["row_count"], 0);
}

#[test]
fn upgrade_preserves_input_roots_and_verifies_history_across_programs() {
    let fixture = Fixture::new();
    let before = r#"
rel input a_stable: { id: Str, n: Int } key id
rel input rows: { id: Str, n: Int } key id
rel derived a_kept = select { value: r.n } from r in a_stable
rel derived visible = select { value: r.n } from r in rows
rel derived removed = select { id: r.id } from r in rows
"#;
    let after = r#"
rel input a_stable: { id: Str, n: Int } key id
rel input rows: { id: Str, n: Int } key id
rel derived a_kept = select { value: r.n } from r in a_stable
rel derived visible = select { value: r.id } from r in rows
rel derived added = select { id: r.id } from r in rows where r.n > 0
"#;
    fixture.write("main.brix", before);
    let init = fixture.run(&["world", "init", "world", "main.brix"], 0);
    write_batch(
        &fixture,
        "seed.json",
        0,
        json!([
            {"op":"upsert","relation":"main::a_stable","key":"stable","tuple":{"id":"stable","n":3}},
            {"op":"upsert","relation":"main::rows","key":"one","tuple":{"id":"one","n":1}}
        ]),
    );
    let seed = fixture.run(&["world", "batch", "world", "seed.json"], 0);
    let snapshot = |seq| {
        let session =
            brix_kb::world::WorldSession::open_for_views(&fixture.0.join("world")).unwrap();
        session.pin_revision(seq).unwrap()
    };
    let old_snapshot = snapshot(1);
    let head_path = fixture.0.join("world/HEAD");
    let head = fs::read(&head_path).unwrap();
    let upgrade = ["world", "upgrade", "world", "main.brix"];
    fixture.write("main.brix", &before.replace("n: Int", "n: Float"));
    fixture.run(&upgrade, 2);
    assert_eq!(fs::read(&head_path).unwrap(), head);
    fixture.write(
        "main.brix",
        &before.replace(
            "key id",
            "key id constraint large where n > 1 message \"n is too small\"",
        ),
    );
    assert_eq!(fixture.run(&upgrade, 1)["status"], "input-constraint");
    assert_eq!(fs::read(&head_path).unwrap(), head);

    fixture.write("main.brix", after);
    let upgraded = fixture.run(&upgrade, 0);
    assert_eq!(upgraded["revision"], 2);
    assert_ne!(upgraded["program_digest"], init["program_digest"]);
    let session = brix_kb::world::WorldSession::open(fixture.0.join("world")).unwrap();
    session.verify_state().unwrap();
    drop(session);
    let new_snapshot = snapshot(2);
    assert_eq!(
        old_snapshot.revision.relation_roots,
        new_snapshot.revision.relation_roots
    );
    assert_eq!(
        old_snapshot.revision.relation_cardinalities,
        new_snapshot.revision.relation_cardinalities
    );
    let query = |rel, rev| {
        fixture.run(
            &["world", "query", "world", rel, "--typed", "--rev", rev],
            0,
        )
    };
    let old_view = query("visible", "1");
    assert_eq!(old_view["entries"][0]["tuple"], json!({"value":1}));
    assert_eq!(old_view["program"], init["program_digest"]);
    let new_view = query("visible", "2");
    assert_eq!(new_view["entries"][0]["tuple"], json!({"value":"one"}));
    assert_eq!(new_view["program"], upgraded["program_digest"]);
    assert_eq!(query("removed", "1")["count"], 1);
    assert_eq!(query("added", "2")["count"], 1);
    assert_eq!(
        query("a_kept", "2")["entries"][0]["tuple"],
        json!({"value":3})
    );
    fixture.run(&["world", "query", "world", "removed", "--typed"], 1);

    write_batch(
        &fixture,
        "delta.json",
        2,
        json!([{"op":"upsert","relation":"main::rows","key":"two","tuple":{"id":"two","n":2}}]),
    );
    fixture.run(&["world", "batch", "world", "delta.json"], 0);
    assert_eq!(query("added", "3")["count"], 2);
    let audit = fixture.run(
        &[
            "world",
            "audit",
            "world",
            "--out",
            "checkpoint.brix",
            "--from-checkpoint",
            "1",
        ],
        0,
    );
    fixture.run(
        &[
            "world",
            "verify",
            "--expect-head",
            audit["head_digest"].as_str().unwrap(),
            "--expect-program",
            upgraded["program_digest"].as_str().unwrap(),
            "--trust-checkpoint",
            seed["revision_digest"].as_str().unwrap(),
            "checkpoint.brix",
        ],
        0,
    );

    fixture.write("main.brix", before);
    let returned = fixture.run(&upgrade, 0);
    assert_eq!(returned["program_digest"], init["program_digest"]);
    assert_eq!(query("removed", "4")["count"], 2);
    fixture.run(&["world", "gc", "world"], 0);
    assert_eq!(query("added", "3")["count"], 2);
    let audit = fixture.run(&["world", "audit", "world", "--out", "history.brix"], 0);
    fixture.run(
        &[
            "world",
            "verify",
            "--expect-head",
            audit["head_digest"].as_str().unwrap(),
            "--expect-program",
            init["program_digest"].as_str().unwrap(),
            "history.brix",
        ],
        0,
    );
}
