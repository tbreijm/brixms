use brix_canon::{CanonWriter, Date, ScalarError};
use brix_kb::world::transition_contract::{Attr, Const, Sort};
use brix_kb::world::transition_preview::AttrType;
use brix_kb::world::{WorldBatch, WorldSession};
use brix_lower::input::{canonicalize_input_shards, decode_input_shard, InputLimits, InputValue};
use brix_lower::l3_v2::L3ValueV2;
use brix_lower::{
    check_module, finite_decision_program_id, lower_finite_decision_plan, FiniteDecisionRuntime,
    Outcome, FINITE_DECISION_PROFILE,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::PathBuf};

#[test]
fn attributes_constants_and_date_bytes_agree_over_a_gregorian_cycle() {
    let mut previous = None;
    let mut count = 0;
    for year in 1600..2000 {
        for month in 1..=12 {
            for day in 1..=31 {
                let text = format!("{year:04}-{month:02}-{day:02}");
                let date = Date::parse_iso(&text);
                assert_eq!(date, Date::from_ymd(year, month, day), "{text}");
                assert_eq!(AttrType::Date.accepts(&text), date.is_ok(), "{text}");
                let scalar = Const::new(Sort::Attr { ty: Attr::Date }, &text);
                assert_eq!(scalar.is_ok(), date.is_ok(), "{text}");
                if let Ok(date) = date {
                    let mut writer = CanonWriter::new();
                    date.write_canon(&mut writer);
                    let bytes = writer.finish();
                    let scalar = scalar.unwrap();
                    if let Some((old_date, old_bytes, old_scalar)) = &previous {
                        assert!(old_date < &date && old_bytes < &bytes && old_scalar < &scalar);
                    }
                    assert_eq!(date.as_iso(), text);
                    previous = Some((date, bytes, scalar));
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, 146_097);
}

#[test]
fn date_boundaries_and_malformed_text_agree_at_each_admission() {
    for (text, expected) in [
        ("0001-01-01", Ok(Date::MIN)),
        ("9999-12-31", Ok(Date::MAX)),
        ("0000-01-01", Err(ScalarError::InvalidDate)),
        ("1900-02-29", Err(ScalarError::InvalidDate)),
        ("2023-04-31", Err(ScalarError::InvalidDate)),
        ("2024-02-00", Err(ScalarError::InvalidDate)),
        ("2024-02-２", Err(ScalarError::TooLong)),
        ("2024-2-29", Err(ScalarError::NonCanonical)),
        ("", Err(ScalarError::InvalidDate)),
        ("2024/02/29", Err(ScalarError::InvalidDate)),
        ("2024-02-29\0", Err(ScalarError::TooLong)),
    ] {
        assert_eq!(Date::parse_iso(text), expected, "{text:?}");
        assert_eq!(AttrType::Date.accepts(text), expected.is_ok(), "{text:?}");
        let constant = Const::new(Sort::Attr { ty: Attr::Date }, text);
        assert_eq!(constant, expected.map(Const::date).map_err(Into::into));
    }
}

#[test]
fn legacy_date_function_preserves_its_frozen_identity_and_call_result() {
    // Frozen program ID is from the lab's pre-X1 astra_date_binding control.
    let source = r#"
fn date(s: Str): Int = 7
rule r() = date("2024-02-29")
propose p(r) priority 1 when r == 7 = true
commit c from (p)
"#;
    let module = brix_syntax::parse(source).unwrap();
    let plan = lower_finite_decision_plan(&module, FINITE_DECISION_PROFILE).unwrap();
    assert_eq!(
        finite_decision_program_id(&plan).to_hex(),
        "b620564f5df98b20ddbda208c0901793026c848df1a34b759b42162dd5cbc4ef"
    );
    let run = FiniteDecisionRuntime::build(&plan).unwrap().run();
    assert!(run.is_selected());
    assert_eq!(run.facts[0].value, L3ValueV2::Int(7));
}

#[test]
fn legacy_comparison_checks_types_and_caps_opaque_evidence() {
    for source in [
        "let x = true < false",
        "let x = 1 < 2",
        "let x = \"a\" == \"b\"",
    ] {
        let module = brix_syntax::parse(source).unwrap();
        assert_eq!(
            check_module(&module)[0].as_ref().unwrap().outcome,
            Outcome::Audited
        );
    }
    let mixed = brix_syntax::parse("let x = \"2000-02-29\" <= 20000229").unwrap();
    assert!(check_module(&mixed)[0].is_err());
}

#[test]
fn date_input_retains_its_sort_through_the_native_shard_round_trip() {
    let limits = InputLimits::default();
    let bytes =
        br#"{"schema":"brix.input@6","values":{"start":{"type":"date","value":"2000-02-29"}}}"#;
    let shard = decode_input_shard(bytes, &limits).expect("native Date input admission");
    let values = canonicalize_input_shards(vec![shard], &limits).unwrap();
    let date = values.get("start").unwrap();
    assert_ne!(date, &InputValue::Str("2000-02-29".into()));
    assert_eq!(
        InputValue::from_l3_value(&date.to_l3_value()).as_ref(),
        Some(date)
    );
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir();
        for index in 0.. {
            let path = base.join(format!("astra-x1-{label}-{}-{index}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("creating scratch directory: {e}"),
            }
        }
        unreachable!()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const GROUPS: &str = r#"
rel input songs: { id: Str } key id
rel input plays: { id: Str, song: Str } key id
rel derived totals = select { id: s.id, n: count_or_zero() }
  from s in songs, p in plays where p.song == s.id group by s.id
rel derived silent = select { id: s.id } from s in songs
  where not exists p in plays where p.song == s.id
decide total for t in totals per id { propose count priority 1 when true = t.n }
decide quiet for t in silent per id { propose yes priority 1 when true = true }
"#;

fn batch(base: u64, operations: Value) -> WorldBatch {
    WorldBatch::from_json(&json!({
        "schema":"brix.world.batch@1", "expected_base_revision":base,
        "idempotency_key":format!("batch-{base}"), "operations":operations
    }))
    .unwrap()
}

fn with_song(dir: &Scratch) -> WorldSession {
    let sources = BTreeMap::from([("root".into(), GROUPS.into())]);
    let mut world = WorldSession::from_program_with_sources(&dir.0, "root", &sources).unwrap();
    world
        .apply_batch(batch(
            0,
            json!([
                {"op":"upsert","relation":"root::songs","key":"s","tuple":{"id":"s"}}
            ]),
        ))
        .unwrap();
    world
}

fn play(key: &str) -> Value {
    json!({"op":"upsert","relation":"root::plays","key":key,"tuple":{"id":key,"song":"s"}})
}

#[test]
fn same_count_member_replacement_changes_the_reported_aggregate_contributors() {
    let dir = Scratch::new("group");
    let mut world = with_song(&dir);
    world
        .apply_batch(batch(
            1,
            json!([
                play("first"),
                {"op":"upsert","relation":"root::songs","key":"other","tuple":{"id":"other"}},
                {"op":"upsert","relation":"root::plays","key":"unrelated","tuple":{"id":"unrelated","song":"other"}}
            ]),
        ))
        .unwrap();
    let before = world
        .explain_decision_for("root::total", "s")
        .unwrap()
        .unwrap()
        .to_json();
    world
        .apply_batch(batch(
            2,
            json!([
                {"op":"remove","relation":"root::plays","key":"first"}, play("second")
            ]),
        ))
        .unwrap();
    let after = world
        .explain_decision_for("root::total", "s")
        .unwrap()
        .unwrap()
        .to_json();
    assert_eq!(before["value"], after["value"]);
    let plays = |explanation: &Value| {
        explanation["contributing_facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["relation"] == "root::plays")
            .map(|f| f["key"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        [plays(&before), plays(&after)],
        [vec!["first"], vec!["second"]]
    );

    drop(world);
    let restored = WorldSession::open_for_inspection(&dir.0).unwrap();
    for (revision, expected) in [(1, vec![]), (2, vec!["first"]), (3, vec!["second"])] {
        let historical = restored
            .historical_explain_decision_for(revision, "root::total", "s")
            .unwrap()
            .unwrap();
        assert_eq!(plays(&historical.to_json()), expected);
    }
    let reopened = restored
        .explain_decision_for("root::total", "s")
        .unwrap()
        .unwrap();
    assert_eq!(plays(&reopened.to_json()), vec!["second"]);
}

#[test]
fn insertion_expires_absence_and_aggregate_receipts_at_the_new_pin() {
    let dir = Scratch::new("expiry");
    let mut world = with_song(&dir);
    let quiet = world
        .request_decision_evidence(1, "root::quiet", "s", vec![], true)
        .unwrap();
    let count = world
        .request_decision_evidence(1, "root::total", "s", vec![], true)
        .unwrap();
    world.apply_batch(batch(1, json!([play("first")]))).unwrap();
    assert!(world
        .historical_settlement(2, Some("root::quiet"), "s")
        .unwrap()
        .is_none());
    assert_ne!(
        world
            .decision_target(2, "root::total", "s", vec![])
            .unwrap()
            .value_digest,
        count.target.value_digest
    );
    for (decide, receipt) in [("root::quiet", &quiet), ("root::total", &count)] {
        world
            .use_decision_evidence(receipt, 1, decide, "s", vec![])
            .unwrap();
        assert!(world
            .use_decision_evidence(receipt, 2, decide, "s", vec![])
            .is_err());
    }
}
