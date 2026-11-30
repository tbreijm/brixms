//! Ordinal-prejoined Studio pair maintenance matches the original query after every edit.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use brix_kb::world::{Value as WorldValue, WorldBatch, WorldSession};
use serde_json::{json, Value};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "brix-pair-prejoin-{}-{}",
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

const COMMON: &str = r#"
rel input songs: { id: Str, ordinal: Int } key id
rel input sections: { id: Str, song: Str, signature: Str } key id
rel input motif_uses: { id: Str, song: Str, motif: Str } key id

rel derived progressions_heard = select { song: s.song, signature: s.signature, sections: count() }
  from s in sections group by s.song, s.signature
"#;

const ORIGINAL: &str = r#"
rel derived shared_progressions = select { a: x.song, b: y.song, signature: x.signature }
  from x in progressions_heard, y in progressions_heard, sa in songs, sb in songs
  where x.signature == y.signature && sa.id == x.song && sb.id == y.song && sa.ordinal < sb.ordinal
rel derived motif_via = select { song: p.b, motif: u.motif, via: p.a }
  from p in shared_progressions, u in motif_uses where u.song == p.a
rel derived motif_via_rev = select { song: p.a, motif: u.motif, via: p.b }
  from p in shared_progressions, u in motif_uses where u.song == p.b
rel derived motif_via_both = union distinct motif_via, motif_via_rev
"#;

const PREJOINED: &str = r#"
rel derived progressions_heard_ordered = select { song: p.song, signature: p.signature, sections: p.sections, ordinal: s.ordinal }
  from p in progressions_heard, s in songs where s.id == p.song
rel derived shared_progressions = select { a: x.song, b: y.song, signature: x.signature }
  from x in progressions_heard_ordered, y in progressions_heard_ordered
  where x.signature == y.signature && x.ordinal < y.ordinal
rel derived motif_via = select { song: p.b, motif: u.motif, via: p.a }
  from p in shared_progressions, u in motif_uses where u.song == p.a
rel derived motif_via_rev = select { song: p.a, motif: u.motif, via: p.b }
  from p in shared_progressions, u in motif_uses where u.song == p.b
rel derived motif_via_both = union distinct motif_via, motif_via_rev
"#;

const FACTORED: &str = r#"
rel derived progressions_heard_ordered = select { song: p.song, signature: p.signature, sections: p.sections, ordinal: s.ordinal }
  from p in progressions_heard, s in songs where s.id == p.song
rel derived shared_progressions = select { a: x.song, b: y.song, signature: x.signature }
  from x in progressions_heard_ordered, y in progressions_heard_ordered
  where x.signature == y.signature && x.ordinal < y.ordinal
rel derived shared_progression_neighbors = select { a: p.a, b: p.b } from p in shared_progressions
rel derived motif_via = select { song: p.b, motif: u.motif, via: p.a }
  from p in shared_progression_neighbors, u in motif_uses where u.song == p.a
rel derived motif_via_rev = select { song: p.a, motif: u.motif, via: p.b }
  from p in shared_progression_neighbors, u in motif_uses where u.song == p.b
rel derived motif_via_both = union distinct motif_via, motif_via_rev
"#;

const MOTIF_DECISION: &str = r#"
rel derived motif_suggested = select { song: x.song, motif: x.motif, via: count() }
  from x in motif_via_both group by x.song, x.motif
rel derived motif_known = select { song: u.song, motif: u.motif, via: 0 } from u in motif_uses
rel derived motif_cases = union distinct motif_suggested, motif_known
config Membership = Member | Suggested(Int)
decide motif_membership for c in motif_cases per (song, motif) {
  propose member priority 1 when c.via == 0 = Member
  propose suggested priority 2 when c.via > 0 = Suggested(c.via)
}
"#;

fn open(path: &Path, source: &str) -> WorldSession {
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

struct Prefix {
    shared_rows: usize,
    neighbor_rows: usize,
    suggestions: &'static [(&'static str, &'static str, i64)],
    decisions: &'static [(&'static str, &'static str, &'static str, i64)],
}

fn assert_decision_equivalence(
    old: &WorldSession,
    new: &WorldSession,
    factored: &WorldSession,
    expected: &[(&str, &str, &str, i64)],
    expected_suggestions: &[(&str, &str, i64)],
    prefix: usize,
) {
    for song in ["a", "b", "c", "tie", "ghost"] {
        for motif in ["m", "n"] {
            let entity = format!("[\"{song}\",\"{motif}\"]");
            let old_explanation = old
                .explain_decision_for("root::motif_membership", &entity)
                .unwrap();
            let new_explanation = new
                .explain_decision_for("root::motif_membership", &entity)
                .unwrap();
            let factored_explanation = factored
                .explain_decision_for("root::motif_membership", &entity)
                .unwrap();
            let expected_value =
                expected
                    .iter()
                    .find_map(|(expected_song, expected_motif, candidate, via)| {
                        (*expected_song == song && *expected_motif == motif)
                            .then_some((*candidate, *via))
                    });
            assert_eq!(
                old_explanation.is_some(),
                new_explanation.is_some(),
                "candidate presence for {entity} at prefix {prefix}"
            );
            assert_eq!(old_explanation.is_some(), factored_explanation.is_some());
            assert_eq!(
                old_explanation.is_some(),
                expected_value.is_some(),
                "hand-expected candidate presence for {entity} at prefix {prefix}"
            );
            let Some(old_explanation) = old_explanation else {
                continue;
            };
            let new_explanation = new_explanation.unwrap();
            let factored_explanation = factored_explanation.unwrap();
            assert_eq!(
                old_explanation.winning_candidate, new_explanation.winning_candidate,
                "winner for {entity} at prefix {prefix}"
            );
            assert_eq!(old_explanation.value, new_explanation.value);
            assert_eq!(
                old_explanation.winning_candidate,
                factored_explanation.winning_candidate
            );
            assert_eq!(old_explanation.value, factored_explanation.value);
            assert_eq!(old_explanation.priority, new_explanation.priority);
            assert_eq!(old_explanation.candidates, new_explanation.candidates);
            assert_eq!(old_explanation.candidates, factored_explanation.candidates);
            assert_eq!(
                old_explanation.contributing_facts, new_explanation.contributing_facts,
                "input fact support for {entity} at prefix {prefix}"
            );
            assert_eq!(
                old_explanation.contributing_facts, factored_explanation.contributing_facts,
                "factored input fact support for {entity} at prefix {prefix}"
            );
            assert_eq!(old_explanation.contributing_facts.len(), {
                let mut unique = BTreeSet::new();
                for fact in &old_explanation.contributing_facts {
                    unique.insert(fact.clone());
                }
                unique.len()
            });

            let Some((candidate, via)) = expected_value else {
                unreachable!("presence was checked above")
            };
            assert_eq!(
                new_explanation.winning_candidate.as_deref(),
                Some(candidate),
                "winning candidate for {entity} at prefix {prefix}"
            );
            if candidate == "member" {
                let suggested =
                    expected_suggestions
                        .iter()
                        .any(|(suggested_song, suggested_motif, count)| {
                            *suggested_song == song && *suggested_motif == motif && *count > 0
                        });
                if suggested {
                    // The known membership and a positive suggestion coexist; priority 1 wins.
                    assert_eq!(
                        new_explanation.winning_candidate.as_deref(),
                        Some("member"),
                        "known membership must win over a suggestion for {entity} at prefix {prefix}"
                    );
                    assert_eq!(
                        factored_explanation.winning_candidate.as_deref(),
                        Some("member"),
                        "factored known membership must win over a suggestion for {entity} at prefix {prefix}"
                    );
                }
                assert!(matches!(
                    &new_explanation.value,
                    Some(WorldValue::Variant { variant, args, .. })
                        if variant == "Member" && args.is_empty()
                ));
                assert!(matches!(
                    &factored_explanation.value,
                    Some(WorldValue::Variant { variant, args, .. })
                        if variant == "Member" && args.is_empty()
                ));
            } else {
                assert!(
                    matches!(
                        &new_explanation.value,
                        Some(WorldValue::Variant { variant, args, .. })
                            if variant == "Suggested" && args == &[WorldValue::Int(via)]
                    ),
                    "decision value for {entity} at prefix {prefix}: {:?}, expected Suggested({via})",
                    new_explanation.value
                );
                assert!(matches!(
                    &factored_explanation.value,
                    Some(WorldValue::Variant { variant, args, .. })
                        if variant == "Suggested" && args == &[WorldValue::Int(via)]
                ));
            }
        }
    }
}

fn assert_relations_equal(
    old: &WorldSession,
    new: &WorldSession,
    factored: &WorldSession,
    expected_suggestions: &[(&str, &str, i64)],
    prefix: usize,
) {
    // Compare extensional tuples. The raw derived proof/program ids are expected
    // to differ because the relational source plans differ.
    for relation in [
        "progressions_heard",
        "shared_progressions",
        "motif_via",
        "motif_via_rev",
        "motif_via_both",
        "motif_suggested",
        "motif_known",
        "motif_cases",
    ] {
        let name = format!("root::{relation}");
        let old_rows = old.get_derived(&name).unwrap().unwrap_or_default();
        let new_rows = new.get_derived(&name).unwrap().unwrap_or_default();
        let factored_rows = factored.get_derived(&name).unwrap().unwrap_or_default();
        assert_eq!(old_rows, new_rows, "{relation} rows at prefix {prefix}");
        assert_eq!(
            old_rows, factored_rows,
            "factored {relation} rows at prefix {prefix}"
        );
        if relation == "shared_progressions" {
            assert_eq!(
                old_rows.len(),
                EXPECTED[prefix].shared_rows,
                "pair row count"
            );
        }
        if relation == "motif_suggested" {
            let actual: BTreeMap<_, _> = new_rows
                .iter()
                .map(|row| {
                    (
                        (
                            row.get_str("song").unwrap().to_owned(),
                            row.get_str("motif").unwrap().to_owned(),
                        ),
                        row.get_str("via").unwrap().parse::<i64>().unwrap(),
                    )
                })
                .collect();
            let expected: BTreeMap<_, _> = expected_suggestions
                .iter()
                .map(|(song, motif, via)| (((*song).to_owned(), (*motif).to_owned()), *via))
                .collect();
            assert_eq!(
                actual, expected,
                "hand-expected suggestions at prefix {prefix}"
            );
        }
    }
    let neighbor_rows = factored
        .get_derived("root::shared_progression_neighbors")
        .unwrap()
        .unwrap_or_default();
    assert_eq!(neighbor_rows.len(), EXPECTED[prefix].neighbor_rows);
}

fn assert_historical_decision_equivalence(
    old: &WorldSession,
    new: &WorldSession,
    factored: &WorldSession,
    revision: u64,
) {
    for song in ["a", "b", "c", "tie", "ghost"] {
        for motif in ["m", "n"] {
            let entity = format!("[\"{song}\",\"{motif}\"]");
            let old_explanation = old
                .historical_explain_decision_for(revision, "root::motif_membership", &entity)
                .unwrap();
            let new_explanation = new
                .historical_explain_decision_for(revision, "root::motif_membership", &entity)
                .unwrap();
            let factored_explanation = factored
                .historical_explain_decision_for(revision, "root::motif_membership", &entity)
                .unwrap();
            assert_eq!(old_explanation.is_some(), new_explanation.is_some());
            assert_eq!(old_explanation.is_some(), factored_explanation.is_some());
            if let (Some(old), Some(new), Some(factored)) =
                (old_explanation, new_explanation, factored_explanation)
            {
                assert_eq!(old.winning_candidate, new.winning_candidate);
                assert_eq!(old.winning_candidate, factored.winning_candidate);
                assert_eq!(old.value, new.value);
                assert_eq!(old.value, factored.value);
                assert_eq!(old.candidates, new.candidates);
                assert_eq!(old.candidates, factored.candidates);
                assert_eq!(old.contributing_facts, new.contributing_facts);
                assert_eq!(old.contributing_facts, factored.contributing_facts);
            }
        }
    }
}

static EXPECTED: [Prefix; 13] = [
    Prefix {
        shared_rows: 6,
        neighbor_rows: 5,
        suggestions: &[
            ("a", "m", 1),
            ("b", "m", 2),
            ("c", "m", 1),
            ("tie", "m", 1),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 2),
            ("tie", "n", 1),
        ],
        decisions: &[
            ("a", "m", "member", 0),
            ("b", "m", "suggested", 2),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 2),
            ("tie", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 6,
        neighbor_rows: 5,
        suggestions: &[
            ("a", "m", 1),
            ("b", "m", 2),
            ("c", "m", 1),
            ("tie", "m", 1),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 2),
            ("tie", "n", 1),
        ],
        decisions: &[
            ("a", "m", "member", 0),
            ("b", "m", "suggested", 2),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 2),
            ("tie", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 10,
        neighbor_rows: 9,
        suggestions: &[
            ("a", "m", 1),
            ("b", "m", 2),
            ("c", "m", 1),
            ("tie", "m", 1),
            ("ghost", "m", 2),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 2),
            ("tie", "n", 1),
            ("ghost", "n", 2),
        ],
        decisions: &[
            ("a", "m", "member", 0),
            ("b", "m", "suggested", 2),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("ghost", "m", "suggested", 2),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 2),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 2),
        ],
    },
    Prefix {
        shared_rows: 10,
        neighbor_rows: 9,
        suggestions: &[
            ("a", "m", 1),
            ("b", "m", 2),
            ("c", "m", 1),
            ("tie", "m", 1),
            ("ghost", "m", 2),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 2),
            ("tie", "n", 1),
            ("ghost", "n", 2),
        ],
        decisions: &[
            ("a", "m", "member", 0),
            ("b", "m", "suggested", 2),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("ghost", "m", "suggested", 2),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 2),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 2),
        ],
    },
    Prefix {
        shared_rows: 7,
        neighbor_rows: 7,
        suggestions: &[
            ("b", "m", 2),
            ("tie", "m", 1),
            ("ghost", "m", 1),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 1),
            ("tie", "n", 1),
            ("ghost", "n", 1),
        ],
        decisions: &[
            ("a", "m", "member", 0),
            ("b", "m", "suggested", 2),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("ghost", "m", "suggested", 1),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 7,
        neighbor_rows: 7,
        suggestions: &[
            ("b", "m", 2),
            ("tie", "m", 1),
            ("ghost", "m", 1),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 1),
            ("tie", "n", 1),
            ("ghost", "n", 1),
        ],
        decisions: &[
            ("a", "m", "member", 0),
            ("b", "m", "suggested", 2),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("ghost", "m", "suggested", 1),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 7,
        neighbor_rows: 7,
        suggestions: &[
            ("b", "m", 1),
            ("tie", "m", 1),
            ("ghost", "m", 1),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 1),
            ("tie", "n", 1),
            ("ghost", "n", 1),
        ],
        decisions: &[
            ("b", "m", "suggested", 1),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("ghost", "m", "suggested", 1),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 7,
        neighbor_rows: 7,
        suggestions: &[
            ("b", "m", 1),
            ("tie", "m", 1),
            ("ghost", "m", 1),
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 1),
            ("tie", "n", 1),
            ("ghost", "n", 1),
        ],
        decisions: &[
            ("b", "m", "suggested", 1),
            ("c", "m", "member", 0),
            ("tie", "m", "suggested", 1),
            ("ghost", "m", "suggested", 1),
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 7,
        neighbor_rows: 7,
        suggestions: &[
            ("a", "n", 1),
            ("b", "n", 1),
            ("c", "n", 1),
            ("tie", "n", 1),
            ("ghost", "n", 1),
        ],
        decisions: &[
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
            ("ghost", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 4,
        neighbor_rows: 4,
        suggestions: &[("a", "n", 1), ("b", "n", 1), ("c", "n", 1), ("tie", "n", 1)],
        decisions: &[
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 3,
        neighbor_rows: 3,
        suggestions: &[("c", "n", 1), ("tie", "n", 1)],
        decisions: &[
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
            ("tie", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 1,
        neighbor_rows: 1,
        suggestions: &[("c", "n", 1)],
        decisions: &[
            ("a", "n", "member", 0),
            ("b", "n", "member", 0),
            ("c", "n", "suggested", 1),
        ],
    },
    Prefix {
        shared_rows: 0,
        neighbor_rows: 0,
        suggestions: &[],
        decisions: &[("a", "n", "member", 0), ("b", "n", "member", 0)],
    },
];

#[test]
fn ordinal_prejoin_matches_studio_pairs_and_motif_decisions_through_edits() {
    let scratch = Scratch::new();
    let old_source = format!("{COMMON}\n{ORIGINAL}\n{MOTIF_DECISION}");
    let new_source = format!("{COMMON}\n{PREJOINED}\n{MOTIF_DECISION}");
    let factored_source = format!("{COMMON}\n{FACTORED}\n{MOTIF_DECISION}");
    let old_path = scratch.0.join("original");
    let new_path = scratch.0.join("prejoined");
    let factored_path = scratch.0.join("factored");
    let mut old = open(&old_path, &old_source);
    let mut new = open(&new_path, &new_source);
    let mut factored = open(&factored_path, &factored_source);

    let prefixes = vec![
        vec![
            put("songs", "a", json!({"id":"a","ordinal":10})),
            put("songs", "b", json!({"id":"b","ordinal":30})),
            put("songs", "c", json!({"id":"c","ordinal":20})),
            put("songs", "tie", json!({"id":"tie","ordinal":10})),
            put(
                "sections",
                "a1",
                json!({"id":"a1","song":"a","signature":"one"}),
            ),
            put(
                "sections",
                "a1-duplicate",
                json!({"id":"a1-duplicate","song":"a","signature":"one"}),
            ),
            put(
                "sections",
                "b1",
                json!({"id":"b1","song":"b","signature":"one"}),
            ),
            put(
                "sections",
                "c1",
                json!({"id":"c1","song":"c","signature":"one"}),
            ),
            put(
                "sections",
                "t1",
                json!({"id":"t1","song":"tie","signature":"one"}),
            ),
            put(
                "sections",
                "a2",
                json!({"id":"a2","song":"a","signature":"two"}),
            ),
            put(
                "sections",
                "b2",
                json!({"id":"b2","song":"b","signature":"two"}),
            ),
            put(
                "motif_uses",
                "a-m1",
                json!({"id":"a-m1","song":"a","motif":"m"}),
            ),
            put(
                "motif_uses",
                "a-m2",
                json!({"id":"a-m2","song":"a","motif":"m"}),
            ),
            put(
                "motif_uses",
                "c-m1",
                json!({"id":"c-m1","song":"c","motif":"m"}),
            ),
            put(
                "motif_uses",
                "c-m2",
                json!({"id":"c-m2","song":"c","motif":"m"}),
            ),
            put(
                "motif_uses",
                "a-n1",
                json!({"id":"a-n1","song":"a","motif":"n"}),
            ),
            put(
                "motif_uses",
                "b-n1",
                json!({"id":"b-n1","song":"b","motif":"n"}),
            ),
            put(
                "motif_uses",
                "b-n2",
                json!({"id":"b-n2","song":"b","motif":"n"}),
            ),
        ],
        vec![put(
            "sections",
            "ghost1",
            json!({"id":"ghost1","song":"ghost","signature":"one"}),
        )],
        vec![put("songs", "ghost", json!({"id":"ghost","ordinal":5}))],
        vec![remove("sections", "a1-duplicate")],
        vec![remove("sections", "a1")],
        vec![remove("motif_uses", "a-m2")],
        vec![remove("motif_uses", "a-m1")],
        vec![remove("motif_uses", "c-m2")],
        vec![remove("motif_uses", "c-m1")],
        vec![remove("sections", "ghost1")],
        vec![remove("sections", "b2")],
        vec![remove("sections", "t1")],
        vec![remove("sections", "c1")],
    ];

    for (index, operations) in prefixes.into_iter().enumerate() {
        let batch = WorldBatch::from_json(&json!({
            "schema":"brix.world.batch@1",
            "expected_base_revision":index,
            "idempotency_key":format!("pair-edit-{index}"),
            "operations":operations
        }))
        .unwrap();
        old.apply_batch(batch.clone()).unwrap();
        new.apply_batch(batch.clone()).unwrap();
        factored.apply_batch(batch).unwrap();
        assert_relations_equal(&old, &new, &factored, EXPECTED[index].suggestions, index);
        assert_decision_equivalence(
            &old,
            &new,
            &factored,
            EXPECTED[index].decisions,
            EXPECTED[index].suggestions,
            index,
        );
        old.verify_oracle().unwrap();
        new.verify_oracle().unwrap();
        factored.verify_oracle().unwrap();
    }

    drop(old);
    drop(new);
    drop(factored);
    let old = open(&old_path, &old_source);
    let new = open(&new_path, &new_source);
    let factored = open(&factored_path, &factored_source);
    assert_relations_equal(
        &old,
        &new,
        &factored,
        EXPECTED[EXPECTED.len() - 1].suggestions,
        EXPECTED.len() - 1,
    );
    assert_decision_equivalence(
        &old,
        &new,
        &factored,
        EXPECTED[EXPECTED.len() - 1].decisions,
        EXPECTED[EXPECTED.len() - 1].suggestions,
        EXPECTED.len() - 1,
    );
    old.verify_oracle().unwrap();
    new.verify_oracle().unwrap();
    factored.verify_oracle().unwrap();
    for revision in 1..=EXPECTED.len() as u64 {
        assert_historical_decision_equivalence(&old, &new, &factored, revision);
    }
}
