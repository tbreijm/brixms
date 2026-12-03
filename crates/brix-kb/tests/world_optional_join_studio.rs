//! Studio-shaped decision equivalence, independently checked after each edit.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use brix_kb::world::{WorldBatch, WorldSession};
use serde_json::{json, Value};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "brix-optional-studio-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove synthetic fixture");
    }
}

fn open(path: &std::path::Path, source: &str) -> WorldSession {
    WorldSession::from_program_with_sources(
        path,
        "root",
        &BTreeMap::from([("root".into(), source.into())]),
    )
    .unwrap()
}

fn put(relation: &str, key: &str, tuple: Value) -> Value {
    json!({"op":"upsert", "relation":format!("root::{relation}"), "key":key, "tuple":tuple})
}
fn remove(relation: &str, key: &str) -> Value {
    json!({"op":"remove", "relation":format!("root::{relation}"), "key":key})
}

fn compare_prefixes(
    common: &str,
    original: &str,
    optional: &str,
    decision: &str,
    entities: &[&str],
    steps: Vec<(Vec<Value>, Vec<&str>)>,
) {
    let scratch = Scratch::new();
    let old_source = format!("{common}\n{original}");
    let new_source = format!("{common}\n{optional}");
    let old_path = scratch.0.join("original");
    let new_path = scratch.0.join("optional");
    let mut old = open(&old_path, &old_source);
    let mut new = open(&new_path, &new_source);
    for (index, (operations, expected_candidates)) in steps.into_iter().enumerate() {
        let batch = WorldBatch::from_json(&json!({
            "schema":"brix.world.batch@1", "expected_base_revision":index,
            "idempotency_key":format!("edit-{index}"), "operations":operations
        }))
        .unwrap();
        old.apply_batch(batch.clone()).unwrap();
        new.apply_batch(batch).unwrap();
        let name = format!("root::{decision}");
        for (&entity, expected) in entities.iter().zip(expected_candidates) {
            let a = old.explain_decision_for(&name, entity).unwrap().unwrap();
            let b = new.explain_decision_for(&name, entity).unwrap().unwrap();
            assert_eq!(
                a.winning_candidate.as_deref(),
                Some(expected),
                "original {entity}, edit {index}"
            );
            assert_eq!(
                b.winning_candidate, a.winning_candidate,
                "candidate {entity}, edit {index}"
            );
            assert_eq!(b.value, a.value, "value {entity}, edit {index}");
            assert_eq!(
                b.contributing_facts, a.contributing_facts,
                "supporting input facts {entity}, edit {index}"
            );
        }
        new.verify_oracle().unwrap();
    }
    drop(old);
    drop(new);
    let old = open(&old_path, &old_source);
    let new = open(&new_path, &new_source);
    assert_eq!(
        old.get_derived(&format!("root::{decision}")).unwrap(),
        new.get_derived(&format!("root::{decision}")).unwrap()
    );
    new.verify_oracle().unwrap();
}

#[test]
fn belief_keeps_unheard_sole_contested_and_confirmed_entities() {
    let common = r#"
rel input subjects: { id: Str } key id
rel input runs: { id: Str, subject: Str } key id
rel input confirmed: { subject: Str, run: Str } key subject
rel derived top_runs = select { id: r.id, subject: r.subject, one: 1 } from r in runs
rel derived top_count = select { id: s.id, n: count_or_zero() } from s in subjects, r in top_runs where r.subject == s.id group by s.id
rel derived live_confirmed = select { subject: c.subject, run: c.run } from c in confirmed, r in runs, s in subjects where r.id == c.run && r.subject == c.subject && s.id == r.subject
config Belief = Believed(Str) | Contested(Int) | Unheard
"#;
    let decide = r#"
decide belief for c in cases per id {
 propose confirmed priority 1 when c.confirmed != "" = Believed(c.confirmed)
 propose sole priority 2 when c.top == 1 = Believed(c.sole)
 propose contested priority 3 when c.top > 1 = Contested(c.top)
 propose unheard priority 4 when true = Unheard
}

"#;
    let original = format!(
        r#"
rel derived case_confirmed = select {{ id: c.subject, confirmed: c.run, sole: "", top: 0 }} from c in live_confirmed
rel derived case_sole = select {{ id: r.subject, confirmed: "", sole: r.id, top: 1 }} from r in top_runs, n in top_count where n.id == r.subject && n.n == 1 && not exists c in live_confirmed where c.subject == r.subject
rel derived case_other = select {{ id: n.id, confirmed: "", sole: "", top: n.n }} from n in top_count where n.n != 1 && not exists c in live_confirmed where c.subject == n.id
rel derived cases = union distinct case_confirmed, case_sole, case_other
{decide}"#
    );
    let optional = format!(
        r#"
rel derived confirmation_cases = select {{ id: s.id, confirmed: c.run, fallback: false }} from s in subjects optional c in live_confirmed on c.subject == s.id otherwise {{ id: s.id, confirmed: "", fallback: true }}
rel derived fallback_cases = select {{ id: n.id, top: n.n, sole: r.id, eligible: true }} from n in top_count optional r in top_runs on r.subject == n.id && r.one == n.n otherwise {{ id: n.id, top: n.n, sole: "", eligible: true }}
rel derived cases = select {{ id: s.id, top: n.top, sole: n.sole, confirmed: "" }} from s in confirmation_cases optional n in fallback_cases on n.id == s.id && n.eligible == s.fallback otherwise {{ id: s.id, top: 0, sole: "", confirmed: s.confirmed }}
{decide}"#
    );
    compare_prefixes(
        common,
        &original,
        &optional,
        "belief",
        &["a", "b"],
        vec![
            (
                vec![
                    put("subjects", "a", json!({"id":"a"})),
                    put("subjects", "b", json!({"id":"b"})),
                ],
                vec!["unheard", "unheard"],
            ),
            (
                vec![put("runs", "r1", json!({"id":"r1","subject":"a"}))],
                vec!["sole", "unheard"],
            ),
            (
                vec![put("runs", "r2", json!({"id":"r2","subject":"a"}))],
                vec!["contested", "unheard"],
            ),
            (
                vec![put("confirmed", "a", json!({"subject":"a","run":"r2"}))],
                vec!["confirmed", "unheard"],
            ),
            (vec![remove("runs", "r2")], vec!["sole", "unheard"]),
            (
                vec![remove("confirmed", "a"), remove("runs", "r1")],
                vec!["unheard", "unheard"],
            ),
            (
                vec![put("runs", "r3", json!({"id":"r3","subject":"b"}))],
                vec!["unheard", "sole"],
            ),
            (
                vec![put("runs", "r3", json!({"id":"r3","subject":"a"}))],
                vec!["sole", "unheard"],
            ),
        ],
    );
}

#[test]
fn harmony_preserves_missing_voice_line_permission_and_range_refusals() {
    let common = r#"
rel input asks: { id: Str, voice: Str, line: Str } key id
rel input voices: { voice: Str, low: Int, high: Int } key voice
rel input lines: { id: Str, low: Int, high: Int } key id
rel input permissions: { voice: Str, allowed: Bool } key voice
rel derived line_rows = select { id: l.id, low: l.low, high: l.high, ready: 2 } from l in lines
rel derived permission_rows = select { voice: p.voice, allowed: p.allowed, ready: 2 } from p in permissions
fn line_status(known: Int): Int = match known == 0 { true => 0 false => 1 }
"#;
    let decide = r#"
decide harmony_plan for h in cases per id {
 propose no_voice priority 1 when h.known == 0 = "no voice"
 propose no_line priority 2 when h.known == 1 = "no line"
 propose not_allowed priority 3 when !h.allowed = "not allowed"
 propose third_above priority 10 when h.vlow <= h.llow + 3 && h.vhigh >= h.lhigh + 4 = "third above"
 propose out_of_range priority 20 when true = "out of range"
}
"#;
    let original = format!(
        r#"
rel derived ready = select {{ id: q.id, known: 2, allowed: a.allowed, vlow: v.low, vhigh: v.high, llow: l.low, lhigh: l.high }} from q in asks, a in permission_rows, v in voices, l in line_rows where a.voice == q.voice && v.voice == q.voice && l.id == q.line
rel derived no_voice = select {{ id: q.id, known: 0, allowed: false, vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }} from q in asks where not exists v in voices where v.voice == q.voice
rel derived no_line = select {{ id: q.id, known: 1, allowed: false, vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }} from q in asks, v in voices where v.voice == q.voice && not exists l in line_rows where l.id == q.line
rel derived unasked = select {{ id: q.id, known: 2, allowed: false, vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }} from q in asks, v in voices, l in line_rows where v.voice == q.voice && l.id == q.line && not exists a in permission_rows where a.voice == q.voice
rel derived cases = union distinct ready, no_voice, no_line, unasked
{decide}"#
    );
    let optional = format!(
        r#"
rel derived with_voice = select {{ id: q.id, voice: q.voice, line: q.line, known: 2, vlow: v.low, vhigh: v.high }} from q in asks optional v in voices on v.voice == q.voice otherwise {{ id: q.id, voice: q.voice, line: q.line, known: 0, vlow: 0, vhigh: 0 }}
rel derived with_line = select {{ id: q.id, voice: q.voice, known: 2, vlow: q.vlow, vhigh: q.vhigh, llow: l.low, lhigh: l.high }} from q in with_voice optional l in line_rows on l.id == q.line && l.ready == q.known otherwise {{ id: q.id, voice: q.voice, known: line_status(q.known), vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }}
rel derived cases = select {{ id: q.id, known: q.known, allowed: p.allowed, vlow: q.vlow, vhigh: q.vhigh, llow: q.llow, lhigh: q.lhigh }} from q in with_line optional p in permission_rows on p.voice == q.voice && p.ready == q.known otherwise {{ id: q.id, known: q.known, allowed: false, vlow: 0, vhigh: 0, llow: 0, lhigh: 0 }}
{decide}"#
    );
    compare_prefixes(
        common,
        &original,
        &optional,
        "harmony_plan",
        &["a", "b"],
        vec![
            (
                vec![
                    put("asks", "a", json!({"id":"a","voice":"v","line":"lead"})),
                    put("asks", "b", json!({"id":"b","voice":"w","line":"other"})),
                ],
                vec!["no_voice", "no_voice"],
            ),
            (
                vec![put("voices", "v", json!({"voice":"v","low":50,"high":90}))],
                vec!["no_line", "no_voice"],
            ),
            (
                vec![put(
                    "lines",
                    "lead",
                    json!({"id":"lead","low":60,"high":70}),
                )],
                vec!["not_allowed", "no_voice"],
            ),
            (
                vec![put("permissions", "v", json!({"voice":"v","allowed":true}))],
                vec!["third_above", "no_voice"],
            ),
            (
                vec![put(
                    "permissions",
                    "v",
                    json!({"voice":"v","allowed":false}),
                )],
                vec!["not_allowed", "no_voice"],
            ),
            (vec![remove("lines", "lead")], vec!["no_line", "no_voice"]),
            (vec![remove("voices", "v")], vec!["no_voice", "no_voice"]),
            (
                vec![
                    put("voices", "v", json!({"voice":"v","low":50,"high":90})),
                    put("lines", "lead", json!({"id":"lead","low":60,"high":70})),
                    put("permissions", "v", json!({"voice":"v","allowed":true})),
                ],
                vec!["third_above", "no_voice"],
            ),
            (
                vec![put("voices", "v", json!({"voice":"v","low":80,"high":90}))],
                vec!["out_of_range", "no_voice"],
            ),
            (
                vec![remove("permissions", "v")],
                vec!["not_allowed", "no_voice"],
            ),
        ],
    );
}

#[test]
fn lift_goals_preserve_uncertain_unmeasured_met_and_missed_results() {
    let common = r#"
rel input goals: { id: Str, belief: Str } key id
rel input measurements: { id: Str, from_total: Int, to_total: Int, by: Int } key id
rel derived found = select { id: g.id, n: count_or_zero() } from g in goals, m in measurements where m.id == g.id group by g.id
fn sure(b: Str): Bool = b == "confirmed" || b == "sole"
"#;
    let decide = r#"
decide lift_check for e in cases per id {
 propose uncertain priority 1 when !sure(e.belief) = "uncertain"
 propose unmeasured priority 2 when e.found == 0 = "unmeasured"
 propose met priority 3 when e.to_total - e.from_total >= e.by = "met"
 propose missed priority 4 when true = "missed"
}
"#;
    let original = format!(
        r#"
rel derived measured = select {{ id: e.id, belief: g.belief, found: 1, from_total: e.from_total, to_total: e.to_total, by: e.by }} from e in measurements, g in goals where g.id == e.id
rel derived unmeasured = select {{ id: f.id, belief: g.belief, found: 0, from_total: 0, to_total: 0, by: 0 }} from f in found, g in goals where g.id == f.id && f.n == 0
rel derived cases = union distinct measured, unmeasured
{decide}"#
    );
    let optional = format!(
        r#"
rel derived cases = select {{ id: g.id, belief: g.belief, found: 1, from_total: e.from_total, to_total: e.to_total, by: e.by }} from g in goals optional e in measurements on e.id == g.id otherwise {{ id: g.id, belief: g.belief, found: 0, from_total: 0, to_total: 0, by: 0 }}
{decide}"#
    );
    compare_prefixes(
        common,
        &original,
        &optional,
        "lift_check",
        &["a", "b"],
        vec![
            (
                vec![
                    put("goals", "a", json!({"id":"a","belief":"sole"})),
                    put("goals", "b", json!({"id":"b","belief":"contested"})),
                ],
                vec!["unmeasured", "uncertain"],
            ),
            (
                vec![put(
                    "measurements",
                    "a",
                    json!({"id":"a","from_total":10,"to_total":20,"by":5}),
                )],
                vec!["met", "uncertain"],
            ),
            (
                vec![put(
                    "measurements",
                    "a",
                    json!({"id":"a","from_total":10,"to_total":12,"by":5}),
                )],
                vec!["missed", "uncertain"],
            ),
            (
                vec![put("goals", "a", json!({"id":"a","belief":"contested"}))],
                vec!["uncertain", "uncertain"],
            ),
            (
                vec![
                    put("goals", "a", json!({"id":"a","belief":"confirmed"})),
                    remove("measurements", "a"),
                ],
                vec!["unmeasured", "uncertain"],
            ),
        ],
    );
}
