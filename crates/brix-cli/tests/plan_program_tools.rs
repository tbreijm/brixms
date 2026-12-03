use std::{
    fs,
    path::PathBuf,
    process::Command,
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

    fn run(&self, args: &[&str], code: i32) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_brix"))
            .current_dir(&self.0)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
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
    let result = fixture.run(&["world", "checks", "world"], 1);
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
        fixture.run(&["world", "checks", "world"], 1)["checks"][0]["row_count"],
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
