//! Lane F acceptance tests: checked schema morphisms and Δ / Σ / Π.
//!
//! The "(with O)" halves (independent oracle comparison) are NOT here: the
//! brute-force homomorphism enumeration below is a self-contained adjunction
//! check, not the independent oracle lane.

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::Digest;
use brix_kb::world::categorical::delta::{delta_view, View};
use brix_kb::world::categorical::morphism::{
    check_morphism, verify_mapping, ArrowMap, AttrMap, CheckedMorphism, MapCheck, MapResult,
    MappingArtifact, MappingKind, Morphism, MorphismCheckDto, RetainedArtifacts, VerifyContext,
};
use brix_kb::world::categorical::pi::{pi, pi_ordered, Component, Pi};
use brix_kb::world::categorical::sigma::{sigma, sigma_ordered, Sigma};
use brix_kb::world::categorical::{scan_at, Catalogue, PinnedStore, VerifiedInstance};
use brix_kb::world::transition_contract::*;
use brix_kb::world::transition_preview::{AttrType, PathEquation, Relation, RowId, Rows, Schema};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn big() -> MeterLimits {
    MeterLimits {
        work: 1 << 40,
        bytes: 1 << 40,
        firings: 1 << 40,
        unions: 1 << 40,
        rows: 1 << 40,
        nulls: 1 << 40,
        depth: 1 << 10,
        matches: 1 << 40,
        attempts: 1 << 40,
    }
}

fn meter() -> Meter {
    Meter::new(big())
}

type RelSpec<'a> = (&'a str, &'a [(&'a str, AttrType)], &'a [(&'a str, &'a str)]);
type EqSpec<'a> = (&'a str, &'a [&'a str], &'a [&'a str]);

fn v(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| x.to_string()).collect()
}

fn cat(rels: &[RelSpec], eqs: &[EqSpec]) -> Catalogue {
    let relations = rels
        .iter()
        .map(|(n, attrs, arrows)| {
            (
                n.to_string(),
                Relation {
                    key_field: "id".into(),
                    attributes: attrs.iter().map(|(a, t)| (a.to_string(), *t)).collect(),
                    arrows: arrows
                        .iter()
                        .map(|(a, t)| (a.to_string(), t.to_string()))
                        .collect(),
                },
            )
        })
        .collect();
    let equations = eqs
        .iter()
        .map(|(s, l, r)| PathEquation {
            source: s.to_string(),
            left: v(l),
            right: v(r),
        })
        .collect();
    Catalogue::new(Schema {
        relations,
        equations,
        gates: BTreeMap::new(),
    })
    .expect("valid schema")
}

type ArrowSpec<'a> = (&'a str, &'a str, &'a [&'a str]);
type AttrSpec<'a> = (&'a str, &'a str, &'a [&'a str], &'a str);

fn morph(
    c: &Catalogue,
    d: &Catalogue,
    objects: &[(&str, &str)],
    arrows: &[ArrowSpec],
    attrs: &[AttrSpec],
) -> Morphism {
    Morphism {
        source_schema: c.digest(),
        target_schema: d.digest(),
        objects: objects
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
        arrows: arrows
            .iter()
            .map(|(s, a, p)| ArrowMap {
                source: s.to_string(),
                arrow: a.to_string(),
                path: v(p),
            })
            .collect(),
        attributes: attrs
            .iter()
            .map(|(s, a, p, t)| AttrMap {
                source: s.to_string(),
                attr: a.to_string(),
                path: v(p),
                terminal_attr: t.to_string(),
            })
            .collect(),
    }
}

fn checked(c: &Catalogue, d: &Catalogue, f: &Morphism) -> CheckedMorphism {
    match check_morphism(c, d, f, &mut meter()).expect("admitted") {
        Run::Finished(MapCheck::Preserved(k)) => k,
        other => panic!("expected Preserved, got {other:?}"),
    }
}

type RowSpec<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn rows(spec: &[RowSpec<'_>]) -> Rows {
    spec.iter()
        .map(|(rel, key, fields)| {
            (
                RowId {
                    relation: rel.to_string(),
                    key: key.to_string(),
                },
                fields
                    .iter()
                    .map(|(f, x)| (f.to_string(), x.to_string()))
                    .collect(),
            )
        })
        .collect()
}

fn pin(n: u64) -> Pin {
    Pin {
        manifest_digest: Digest::from_bytes([1; 32]),
        revision_seq: n,
        revision_digest: Digest::from_bytes([n as u8 + 2; 32]),
    }
}

fn ids(c: &Catalogue) -> WorldIds {
    WorldIds {
        schema: c.digest(),
        policy: Digest::from_bytes([0; 32]),
        program: Digest::from_bytes([0; 32]),
        profile: Digest::from_bytes([0; 32]),
    }
}

fn store(c: &Catalogue, r: Rows) -> PinnedStore {
    PinnedStore::in_memory(c.clone(), vec![(pin(1), r)])
}

fn inst(c: &Catalogue, r: Rows) -> VerifiedInstance {
    match scan_at(&store(c, r), pin(1), &ids(c), &mut meter()).expect("scan") {
        Run::Finished(i) => i,
        Run::Unfinished(_) => panic!("unfinished scan"),
    }
}

fn computed<T: std::fmt::Debug>(r: Run<MapResult<T>>) -> T {
    match r {
        Run::Finished(MapResult::Computed(t)) => t,
        other => panic!("expected Computed, got {other:?}"),
    }
}

fn keys_of(rows: &[Row], rel: &str) -> Vec<String> {
    rows.iter()
        .filter(|r| r.id.relation == rel)
        .map(|r| r.id.key.clone())
        .collect()
}

// Parallel arrows: C = S{a,b: T}, T; D = S'{u: T'}, T'; F maps a,b to u.
fn parallel() -> (Catalogue, Catalogue, Morphism) {
    let c = cat(
        &[("S", &[], &[("a", "T"), ("b", "T")]), ("T", &[], &[])],
        &[],
    );
    let d = cat(&[("S2", &[], &[("u", "T2")]), ("T2", &[], &[])], &[]);
    let f = morph(
        &c,
        &d,
        &[("S", "S2"), ("T", "T2")],
        &[("S", "a", &["u"]), ("S", "b", &["u"])],
        &[],
    );
    (c, d, f)
}

// ---------------------------------------------------------------------------
// Morphism admission
// ---------------------------------------------------------------------------

#[test]
fn equation_needs_prefix_and_suffix_closure() {
    let c = cat(
        &[
            ("P", &[], &[("f", "Q")]),
            ("Q", &[], &[("g", "R"), ("g2", "R")]),
            ("R", &[], &[("h", "S")]),
            ("S", &[], &[]),
        ],
        &[("P", &["f", "g", "h"], &["f", "g2", "h"])],
    );
    let d_objects = |eqs: &[EqSpec]| {
        cat(
            &[
                ("A", &[], &[("a", "B")]),
                ("B", &[], &[("b", "C"), ("b2", "C")]),
                ("C", &[], &[("c", "E")]),
                ("E", &[], &[]),
            ],
            eqs,
        )
    };
    let arrows: &[ArrowSpec] = &[
        ("P", "f", &["a"]),
        ("Q", "g", &["b"]),
        ("Q", "g2", &["b2"]),
        ("R", "h", &["c"]),
    ];
    let objs = [("P", "A"), ("Q", "B"), ("R", "C"), ("S", "E")];
    // b ~ b2 holds only in the middle: the mapped equation a;b;c = a;b2;c
    // needs the target equation under prefix `a` and suffix `c`.
    let d = d_objects(&[("B", &["b"], &["b2"])]);
    let f = morph(&c, &d, &objs, arrows, &[]);
    let k = checked(&c, &d, &f);
    assert!(matches!(k.to_dto(), MorphismCheckDto::Preserved { .. }));
    // Without the target equation the same morphism is decisively refused,
    // with the mapped (syntactically different) paths as the witness.
    let d0 = d_objects(&[]);
    let f0 = morph(&c, &d0, &objs, arrows, &[]);
    match check_morphism(&c, &d0, &f0, &mut meter()).unwrap() {
        Run::Finished(MapCheck::NotPreserved { left, right, .. }) => {
            assert_eq!(left, v(&["a", "b", "c"]));
            assert_eq!(right, v(&["a", "b2", "c"]));
        }
        other => panic!("expected NotPreserved, got {other:?}"),
    }
}

#[test]
fn mapping_budget_is_never_nonpreservation() {
    // (1) admission: a preserved and a non-preserved morphism under every
    // small work budget is either Unfinished or the one true answer.
    let c = cat(
        &[
            ("P", &[], &[("f", "Q")]),
            ("Q", &[], &[("g", "R"), ("g2", "R")]),
            ("R", &[], &[]),
        ],
        &[("P", &["f", "g"], &["f", "g2"])],
    );
    let mk = |eqs: &[EqSpec]| {
        cat(
            &[
                ("A", &[], &[("a", "B")]),
                ("B", &[], &[("b", "C"), ("b2", "C")]),
                ("C", &[], &[]),
            ],
            eqs,
        )
    };
    let arrows: &[ArrowSpec] = &[("P", "f", &["a"]), ("Q", "g", &["b"]), ("Q", "g2", &["b2"])];
    let objs = [("P", "A"), ("Q", "B"), ("R", "C")];
    for (eqs, expect_preserved) in [
        (vec![("B", &["b"][..], &["b2"][..])], true),
        (vec![], false),
    ] {
        let d = mk(&eqs);
        let f = morph(&c, &d, &objs, arrows, &[]);
        let (mut unfinished, mut finished) = (0, 0);
        for work in 0..400u64 {
            let mut m = Meter::new(MeterLimits { work, ..big() });
            match check_morphism(&c, &d, &f, &mut m).unwrap() {
                Run::Unfinished(_) => unfinished += 1,
                Run::Finished(MapCheck::Preserved(_)) => {
                    assert!(expect_preserved, "false Preserved at work={work}");
                    finished += 1;
                }
                Run::Finished(MapCheck::NotPreserved { .. }) => {
                    assert!(!expect_preserved, "budget gave NotPreserved at work={work}");
                    finished += 1;
                }
            }
        }
        assert!(unfinished > 0 && finished > 0);
    }
    // (2) Σ and Π: tight budgets are Unfinished, never Unsupported/Contradicted.
    let (c, d, f) = parallel();
    let k = checked(&c, &d, &f);
    let r = rows(&[
        ("T", "t1", &[]),
        ("T", "t2", &[]),
        ("S", "s1", &[("a", "t1"), ("b", "t2")]),
    ]);
    let i = inst(&c, r);
    for work in 0..120u64 {
        let lim = MeterLimits { work, ..big() };
        match sigma(&k, &i, &mut Meter::new(lim)).unwrap() {
            Run::Unfinished(_) | Run::Finished(MapResult::Computed(_)) => {}
            other => panic!("sigma at work={work}: {other:?}"),
        }
        match pi(&k, &i, &mut Meter::new(lim)).unwrap() {
            Run::Unfinished(_) | Run::Finished(MapResult::Computed(_)) => {}
            other => panic!("pi at work={work}: {other:?}"),
        }
    }
    for (name, limit) in [("unions", 0), ("rows", 1), ("nulls", 1)] {
        let lim = match name {
            "unions" => MeterLimits {
                unions: limit,
                ..big()
            },
            "rows" => MeterLimits {
                rows: limit,
                ..big()
            },
            _ => MeterLimits {
                nulls: limit,
                ..big()
            },
        };
        assert!(matches!(
            sigma(&k, &i, &mut Meter::new(lim)).unwrap(),
            Run::Unfinished(_)
        ));
    }
}

#[test]
fn admission_rejects_malformed_morphisms() {
    let (c, d, f) = parallel();
    let drop_arrow = |mut f: Morphism| {
        let first = f.arrows.iter().next().cloned().unwrap();
        f.arrows.remove(&first);
        f
    };
    assert!(check_morphism(&c, &d, &drop_arrow(f.clone()), &mut meter()).is_err());
    let mut wrong_end = f.clone();
    wrong_end.arrows = [
        ArrowMap {
            source: "S".into(),
            arrow: "a".into(),
            path: v(&[]),
        },
        ArrowMap {
            source: "S".into(),
            arrow: "b".into(),
            path: v(&["u"]),
        },
    ]
    .into();
    assert!(check_morphism(&c, &d, &wrong_end, &mut meter()).is_err());
    let mut wrong_schema = f.clone();
    wrong_schema.source_schema = d.digest();
    assert!(check_morphism(&c, &d, &wrong_schema, &mut meter()).is_err());
    // Scalar sorts must match exactly.
    let c2 = cat(&[("A", &[("n", AttrType::Int)], &[])], &[]);
    let d2 = cat(
        &[("B", &[("s", AttrType::Str), ("i", AttrType::Int)], &[])],
        &[],
    );
    let bad = morph(&c2, &d2, &[("A", "B")], &[], &[("A", "n", &[], "s")]);
    assert!(check_morphism(&c2, &d2, &bad, &mut meter()).is_err());
    let good = morph(&c2, &d2, &[("A", "B")], &[], &[("A", "n", &[], "i")]);
    let _ = checked(&c2, &d2, &good);
}

// ---------------------------------------------------------------------------
// Δ
// ---------------------------------------------------------------------------

#[test]
fn delta_lineage_complete() {
    let c = cat(
        &[
            (
                "Item",
                &[("label", AttrType::Str), ("deep", AttrType::Str)],
                &[("owner", "Own")],
            ),
            ("Own", &[], &[]),
        ],
        &[],
    );
    let d = cat(
        &[
            ("Row", &[("name", AttrType::Str)], &[("a", "Mid")]),
            ("Mid", &[], &[("b", "Leaf")]),
            ("Leaf", &[("tag", AttrType::Str)], &[]),
            ("Orphan", &[], &[]),
        ],
        &[],
    );
    let f = morph(
        &c,
        &d,
        &[("Item", "Row"), ("Own", "Leaf")],
        &[("Item", "owner", &["a", "b"])],
        &[
            ("Item", "label", &[], "name"),
            ("Item", "deep", &["a", "b"], "tag"),
        ],
    );
    let k = checked(&c, &d, &f);
    let j = inst(
        &d,
        rows(&[
            ("Leaf", "l1", &[("tag", "T1")]),
            ("Mid", "m1", &[("b", "l1")]),
            ("Row", "r1", &[("name", "N1"), ("a", "m1")]),
            ("Row", "r2", &[("name", "N2"), ("a", "m1")]),
        ]),
    );
    let view: View = computed(delta_view(&k, &j, &mut meter()).unwrap());
    // 2 Item rows (from Row) and 1 Own row (from Leaf).
    assert_eq!(view.rows.len(), 3);
    assert_eq!(view.base, pin(1));
    assert_eq!(
        view.deps.loci,
        vec![Locus {
            side: ReadSide::Source,
            at: Point::Published(view.base)
        }]
    );
    assert!(view.deps.scans.iter().all(|s| s.locus == view.deps.loci[0]));
    assert_eq!(view.morphism, *k.reference());
    for vr in view.rows.iter().filter(|r| r.row.id.relation == "Item") {
        // Every field of the source relation has an ordered walk.
        assert_eq!(
            vr.lineage.keys().cloned().collect::<Vec<_>>(),
            v(&["deep", "label", "owner"])
        );
        let owner = &vr.lineage["owner"][0];
        assert_eq!(owner.from, vr.source);
        assert_eq!(owner.arrows, v(&["a", "b"]));
        let rels: Vec<_> = owner.visited.iter().map(|i| i.relation.as_str()).collect();
        assert_eq!(rels, ["Row", "Mid", "Leaf"]);
        assert_eq!(owner.field, None);
        assert_eq!(vr.row.fields["owner"], "l1");
        let deep = &vr.lineage["deep"][0];
        assert_eq!(deep.field.as_deref(), Some("tag"));
        assert_eq!(deep.visited.len(), 3);
        assert_eq!(vr.row.fields["deep"], "T1");
        let label = &vr.lineage["label"][0];
        assert_eq!(label.visited, vec![vr.source.clone()]);
    }
    assert_eq!(view.rows[0].row.fields["label"], "N1");
    assert_eq!(view.rows[0].row.id.relation, "Item");
    // Relation-scan dependencies cover every relation read, plus a named gap
    // for the relation Δ cannot see.
    let read: BTreeSet<_> = view
        .deps
        .scans
        .iter()
        .map(|s| match &s.extent {
            Extent::All { relation } => relation.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(read, ["Leaf", "Mid", "Row"].map(String::from).into());
    // Mid and Orphan are outside the image of F: nothing of theirs is copied.
    assert_eq!(
        view.uncovered,
        ["Mid".to_string(), "Orphan".to_string()].into()
    );
    assert!(
        !view.deps.complete
            && view.deps.gaps == vec!["uncovered:Mid".to_string(), "uncovered:Orphan".to_string()]
    );
}

// ---------------------------------------------------------------------------
// Σ
// ---------------------------------------------------------------------------

#[test]
fn sigma_parallel_arrow_images_merge_source_keys() {
    let (c, d, f) = parallel();
    let k = checked(&c, &d, &f);
    let i = inst(
        &c,
        rows(&[
            ("T", "t1", &[]),
            ("T", "t2", &[]),
            ("S", "s1", &[("a", "t1"), ("b", "t2")]),
        ]),
    );
    let s: Sigma = computed(sigma(&k, &i, &mut meter()).unwrap());
    // t1 and t2 are identified: one T2 row, one S2 row.
    assert_eq!(keys_of(&s.chase.rows, "T2").len(), 1);
    assert_eq!(keys_of(&s.chase.rows, "S2"), vec!["s1".to_string()]);
    let tclass = s.chase.classes.iter().find(|c| c.relation == "T2").unwrap();
    assert!(!tclass.reserved, "a merged class cannot keep either key");
    let origins: BTreeSet<_> = tclass
        .members
        .iter()
        .map(|m| m.source.key.clone())
        .collect();
    assert!(origins.contains("t1") && origins.contains("t2"));
    let sclass = s.chase.classes.iter().find(|c| c.relation == "S2").unwrap();
    assert!(sclass.reserved);
    // The S2 row points at the merged T2 row.
    let srow = s.chase.rows.iter().find(|r| r.id.relation == "S2").unwrap();
    assert_eq!(srow.fields["u"], tclass.key);
    // Without parallel images, t1 and t2 stay distinct and keep their keys.
    let i2 = inst(
        &c,
        rows(&[
            ("T", "t1", &[]),
            ("T", "t2", &[]),
            ("S", "s1", &[("a", "t1"), ("b", "t1")]),
        ]),
    );
    let s2 = computed(sigma(&k, &i2, &mut meter()).unwrap());
    assert_eq!(
        keys_of(&s2.chase.rows, "T2"),
        vec!["t1".to_string(), "t2".to_string()]
    );
}

#[test]
fn sigma_forgotten_bool_has_no_fixed_scalar_left_adjoint() {
    let c = cat(&[("X", &[], &[])], &[]);
    let d = cat(&[("Y", &[("flag", AttrType::Bool)], &[])], &[]);
    let f = morph(&c, &d, &[("X", "Y")], &[], &[]);
    let k = checked(&c, &d, &f);
    // Σ of a singleton leaves `flag` free: Unsupported, never true/false.
    let one = inst(&c, rows(&[("X", "x", &[])]));
    match sigma(&k, &one, &mut meter()).unwrap() {
        Run::Finished(MapResult::Unsupported { object, .. }) => assert_eq!(object, "Y"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    // A free scalar needs a *present* element: the empty instance is fine.
    let none = inst(&c, Rows::new());
    assert!(computed(sigma(&k, &none, &mut meter()).unwrap())
        .chase
        .rows
        .is_empty());

    // Why no fixed choice can be a left adjoint: test the singleton instance
    // against the two singleton targets and the empty target.
    let target = |flag: Option<&str>| match flag {
        Some(b) => rows(&[("Y", "y", &[("flag", b)])]),
        None => Rows::new(),
    };
    let src_rows = rows(&[("X", "x", &[])]);
    let hom_into_delta = |t: &Rows| homs(&c, &src_rows, &delta_rows(&k, &d, t)).len();
    assert_eq!(hom_into_delta(&target(Some("true"))), 1);
    assert_eq!(hom_into_delta(&target(Some("false"))), 1);
    assert_eq!(hom_into_delta(&target(None)), 0);
    // Every candidate L (up to three Y rows, any flags) violates one of them.
    let mut candidates = vec![Rows::new()];
    for n in 1..=3usize {
        for mask in 0..(1u32 << n) {
            candidates.push(rows_flags(n, mask));
        }
    }
    let mut survivors = 0;
    for l in &candidates {
        let ok = homs(&d, l, &target(Some("true"))).len() == 1
            && homs(&d, l, &target(Some("false"))).len() == 1
            && homs(&d, l, &target(None)).is_empty();
        if ok {
            survivors += 1;
        }
    }
    assert_eq!(survivors, 0, "no instance can represent the free Bool");

    // Positive control: a source-determined Bool is Computed.
    let c2 = cat(&[("X", &[("b", AttrType::Bool)], &[])], &[]);
    let f2 = morph(&c2, &d, &[("X", "Y")], &[], &[("X", "b", &[], "flag")]);
    let k2 = checked(&c2, &d, &f2);
    let i2 = inst(&c2, rows(&[("X", "x", &[("b", "true")])]));
    let s = computed(sigma(&k2, &i2, &mut meter()).unwrap());
    assert_eq!(s.chase.rows.len(), 1);
    assert_eq!(s.chase.rows[0].fields["flag"], "true");
    assert_eq!(s.chase.rows[0].id.key, "x");
}

fn rows_flags(n: usize, mask: u32) -> Rows {
    (0..n)
        .map(|k| {
            (
                RowId {
                    relation: "Y".into(),
                    key: format!("y{k}"),
                },
                BTreeMap::from([(
                    "flag".to_string(),
                    if mask >> k & 1 == 1 { "true" } else { "false" }.to_string(),
                )]),
            )
        })
        .collect()
}

#[test]
fn sigma_scalar_discrepancy_is_contradicted() {
    let c = cat(
        &[
            ("X1", &[("b", AttrType::Bool)], &[]),
            ("Link", &[], &[("x", "X1"), ("y", "X1")]),
        ],
        &[],
    );
    let d = cat(&[("Y", &[("flag", AttrType::Bool)], &[])], &[]);
    let f = morph(
        &c,
        &d,
        &[("X1", "Y"), ("Link", "Y")],
        &[("Link", "x", &[]), ("Link", "y", &[])],
        &[("X1", "b", &[], "flag")],
    );
    let k = checked(&c, &d, &f);
    let mk = |b2: &str| {
        inst(
            &c,
            rows(&[
                ("X1", "u1", &[("b", "true")]),
                ("X1", "u2", &[("b", b2)]),
                ("Link", "l", &[("x", "u1"), ("y", "u2")]),
            ]),
        )
    };
    match sigma(&k, &mk("false"), &mut meter()).unwrap() {
        Run::Finished(MapResult::Contradicted(cf)) => {
            assert_eq!(cf.kind, "scalar_discrepancy");
            assert_eq!(cf.attribute.as_deref(), Some("flag"));
            assert_eq!(cf.values, vec!["false".to_string(), "true".to_string()]);
        }
        other => panic!("expected Contradicted, got {other:?}"),
    }
    let s = computed(sigma(&k, &mk("true"), &mut meter()).unwrap());
    assert_eq!(s.chase.rows.len(), 1);
}

// ---------------------------------------------------------------------------
// Π
// ---------------------------------------------------------------------------

#[test]
fn pi_attribute_projection_is_well_typed() {
    // Dp --e--> Dn{v: Int}; A{n: Int} maps to Dn.
    let c = cat(&[("A", &[("n", AttrType::Int)], &[])], &[]);
    let d = cat(
        &[
            ("Dn", &[("v", AttrType::Int)], &[]),
            ("Dp", &[], &[("e", "Dn")]),
        ],
        &[],
    );
    let f = morph(&c, &d, &[("A", "Dn")], &[], &[("A", "n", &[], "v")]);
    let k = checked(&c, &d, &f);
    let i = inst(
        &c,
        rows(&[("A", "a1", &[("n", "5")]), ("A", "a2", &[("n", "-3")])]),
    );
    let p: Pi = computed(pi(&k, &i, &mut meter()).unwrap());
    let dn: Vec<_> = p
        .families
        .iter()
        .filter(|f| f.row.id.relation == "Dn")
        .collect();
    assert_eq!(dn.len(), 2);
    let mut vals: Vec<_> = dn.iter().map(|f| f.row.fields["v"].clone()).collect();
    vals.sort();
    assert_eq!(vals, ["-3", "5"]);
    // Every projected value is a canonical Int of the target sort, and the
    // member it came from carries that value.
    for fam in &dn {
        assert!(AttrType::Int.accepts(&fam.row.fields["v"]));
        let member = &fam.components[0].member;
        let want = if member.key == "a1" { "5" } else { "-3" };
        assert_eq!(fam.row.fields["v"], want);
    }
    // Dp rows restrict to the Dn family of the same member.
    let dp: Vec<_> = p
        .families
        .iter()
        .filter(|f| f.row.id.relation == "Dp")
        .collect();
    assert_eq!(dp.len(), 2);
    for fam in &dp {
        let target = dn
            .iter()
            .find(|x| x.row.id.key == fam.row.fields["e"])
            .unwrap();
        assert_eq!(target.components[0].member, fam.components[0].member);
    }
    // A target attribute fixed by no component is Unsupported, not defaulted.
    let d2 = cat(
        &[("Dn", &[("v", AttrType::Int), ("w", AttrType::Bool)], &[])],
        &[],
    );
    let f2 = morph(&c, &d2, &[("A", "Dn")], &[], &[("A", "n", &[], "v")]);
    let k2 = checked(&c, &d2, &f2);
    match pi(&k2, &i, &mut meter()).unwrap() {
        Run::Finished(MapResult::Unsupported { object, .. }) => assert_eq!(object, "Dn"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
}

fn pi_key(components: &[Component]) -> String {
    doc_digest(&components.to_vec()).unwrap().to_hex()
}

#[test]
fn pi_empty_comma_has_one_empty_family() {
    let c = cat(&[("A", &[], &[])], &[]);
    let d = cat(
        &[
            ("Z", &[], &[]),
            ("Dn", &[], &[]),
            ("Up", &[], &[("t", "Dn")]),
        ],
        &[],
    );
    let f = morph(&c, &d, &[("A", "Dn")], &[], &[]);
    let k = checked(&c, &d, &f);
    for r in [Rows::new(), rows(&[("A", "a1", &[]), ("A", "a2", &[])])] {
        let n = r.len();
        let p = computed(pi(&k, &inst(&c, r), &mut meter()).unwrap());
        let z: Vec<_> = p
            .families
            .iter()
            .filter(|f| f.row.id.relation == "Z")
            .collect();
        assert_eq!(z.len(), 1, "Z has no path to F(A): one empty family");
        assert!(z[0].components.is_empty());
        assert_eq!(z[0].row.id.key, pi_key(&[]));
        // The empty-carrier comma gives zero families, the others one per member.
        assert_eq!(
            p.families
                .iter()
                .filter(|f| f.row.id.relation == "Dn")
                .count(),
            n
        );
        assert_eq!(
            p.families
                .iter()
                .filter(|f| f.row.id.relation == "Up")
                .count(),
            n
        );
    }
}

// ---------------------------------------------------------------------------
// Exact physical keys, order independence, verify_mapping
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TestClassKey {
    #[serde(with = "pin_strict")]
    origin: Pin,
    morphism: Ref,
    relation: String,
    members: Vec<brix_kb::world::categorical::sigma::ClassMember>,
}

impl WireDoc for TestClassKey {
    const FORMAT: &'static str = "brix.world.sigma-class-key@1";
}

fn two_component() -> (Catalogue, Catalogue, CheckedMorphism, Rows) {
    // Π over S2{u: T2}: comma of S2 is {(S,[]), (T,[u])}: two components.
    let (c, d, f) = parallel();
    let k = checked(&c, &d, &f);
    let r = rows(&[
        ("T", "t1", &[]),
        ("T", "t2", &[]),
        ("S", "s1", &[("a", "t1"), ("b", "t1")]),
        ("S", "s2", &[("a", "t2"), ("b", "t2")]),
        ("S", "s3", &[("a", "t1"), ("b", "t2")]),
    ]);
    (c, d, k, r)
}

#[test]
fn quotient_and_two_component_family_have_exact_physical_keys() {
    let (c, _d, k, r) = two_component();
    let i = inst(&c, r.clone());
    let p: Pi = computed(pi(&k, &i, &mut meter()).unwrap());
    let s: Sigma = computed(sigma(&k, &i, &mut meter()).unwrap());

    // Π: S2 families need a(x)=b(x)=member of T: s1 and s2 only; s3 has none.
    let s2: Vec<_> = p
        .families
        .iter()
        .filter(|f| f.row.id.relation == "S2")
        .collect();
    assert_eq!(s2.len(), 2);
    for fam in &s2 {
        assert_eq!(fam.components.len(), 2);
        let mut sorted = fam.components.clone();
        sorted.sort();
        assert_eq!(
            sorted, fam.components,
            "components are sorted before hashing"
        );
        assert_eq!(fam.row.id.key, pi_key(&fam.components));
        let objs: Vec<_> = fam.components.iter().map(|c| c.obj.clone()).collect();
        assert_eq!(objs, v(&["S", "T"]));
        let expect_path_class = k.path_class("S2", &v(&["u"])).unwrap();
        assert_eq!(fam.components[1].path_class, expect_path_class);
        assert_eq!(
            fam.components[0].path_class,
            k.path_class("S2", &[]).unwrap()
        );
    }
    // Π restriction along u is the family of the T2 comma: key of the T member.
    let t2: Vec<_> = p
        .families
        .iter()
        .filter(|f| f.row.id.relation == "T2")
        .collect();
    assert_eq!(t2.len(), 2);
    for fam in &s2 {
        let t_member = &fam.components[1].member;
        let target = t2
            .iter()
            .find(|x| x.components[0].member == *t_member)
            .unwrap();
        assert_eq!(fam.row.fields["u"], target.row.id.key);
    }

    // Σ: s1,s2,s3 give one merged T class {t1,t2} keyed by the class digest.
    let merged = s.chase.classes.iter().find(|c| c.relation == "T2").unwrap();
    let want = doc_digest(&TestClassKey {
        origin: s.origin,
        morphism: k.reference().clone(),
        relation: "T2".into(),
        members: merged.members.clone(),
    })
    .unwrap()
    .to_hex();
    assert_eq!(merged.key, want);
    let mut sorted = merged.members.clone();
    sorted.sort();
    assert_eq!(sorted, merged.members);
    assert_eq!(keys_of(&s.chase.rows, "S2"), v(&["s1", "s2", "s3"]));

    // Order independence of the internal construction: exact bytes.
    let pr = computed(pi_ordered(&k, &i, &mut meter(), true).unwrap());
    assert_eq!(encode_doc(&pr).unwrap(), encode_doc(&p).unwrap());
    let sr = computed(sigma_ordered(&k, &i, &mut meter(), true).unwrap());
    assert_eq!(encode_doc(&sr.0).unwrap(), encode_doc(&s).unwrap());

    // Reordered source morphism input and reordered constraints (the schema
    // digest changes, so only the morphism ref may differ in the bytes).
    let c2 = cat(
        &[("S", &[], &[("b", "T"), ("a", "T")]), ("T", &[], &[])],
        &[],
    );
    assert_eq!(
        c2.digest(),
        c.digest(),
        "relation maps are canonically ordered"
    );
    let d_eq = |eqs: &[EqSpec]| {
        cat(
            &[("S2", &[], &[("u", "T2"), ("w", "T2")]), ("T2", &[], &[])],
            eqs,
        )
    };
    let e1: EqSpec = ("S2", &["u"], &["w"]);
    let e2: EqSpec = ("S2", &["w"], &["u"]);
    let (da, db) = (d_eq(&[e1, e2]), d_eq(&[e2, e1]));
    assert_ne!(da.digest(), db.digest());
    let run = |dd: &Catalogue| {
        let f = morph(
            &c,
            dd,
            &[("S", "S2"), ("T", "T2")],
            &[("S", "b", &["w"]), ("S", "a", &["u"])],
            &[],
        );
        let kk = checked(&c, dd, &f);
        let ii = inst(
            &c,
            r.iter()
                .rev()
                .map(|(a, b)| (a.clone(), b.clone()))
                .collect(),
        );
        (
            computed(sigma(&kk, &ii, &mut meter()).unwrap()),
            computed(pi(&kk, &ii, &mut meter()).unwrap()),
        )
    };
    let ((sa, pa), (sb, pb)) = (run(&da), run(&db));
    // Σ keys digest the morphism Ref (which binds the schema digest), so only
    // the key-independent structure is comparable across these two catalogues.
    let shape = |s: &Sigma| -> Vec<_> {
        s.chase
            .classes
            .iter()
            .map(|c| (c.relation.clone(), c.reserved, c.members.clone()))
            .collect()
    };
    assert_eq!(shape(&sa), shape(&sb), "Σ classes ignore constraint order");
    assert_eq!(sa.chase.rows.len(), sb.chase.rows.len());
    assert_eq!(
        pa.families, pb.families,
        "Π families and keys ignore constraint order"
    );
    assert!(!sa.chase.rows.is_empty() && !pa.families.is_empty());

    // Exact bytes for EVERY permutation of the mapping input over one pinned
    // schema: arrow/attribute spec order, source row order, and the wire
    // order of the morphism's set arrays. (Equation order is part of the
    // pinned schema digest itself: see LANE-REPORT CONTRACT-QUESTION 4.)
    let arrow_specs: [ArrowSpec; 2] = [("S", "a", &["u"]), ("S", "b", &["w"])];
    let objs = [("S", "S2"), ("T", "T2")];
    let mut baseline: Option<(Vec<u8>, Vec<u8>, Ref)> = None;
    for perm in [[0usize, 1], [1, 0]] {
        for rev_rows in [false, true] {
            let specs: Vec<ArrowSpec> = perm.iter().map(|k| arrow_specs[*k]).collect();
            let mut objs_v = objs.to_vec();
            if perm[0] == 1 {
                objs_v.reverse();
            }
            let f = morph(&c, &da, &objs_v, &specs, &[]);
            let kk = checked(&c, &da, &f);
            let rows_in: Rows = if rev_rows {
                r.iter()
                    .rev()
                    .map(|(a, b)| (a.clone(), b.clone()))
                    .collect()
            } else {
                r.clone()
            };
            let ii = inst(&c, rows_in);
            let sig = computed(sigma(&kk, &ii, &mut meter()).unwrap());
            let pii = computed(pi(&kk, &ii, &mut meter()).unwrap());
            let got = (
                encode_doc(&sig).unwrap(),
                encode_doc(&pii).unwrap(),
                kk.reference().clone(),
            );
            match &baseline {
                None => baseline = Some(got),
                Some(b) => assert_eq!(&got, b, "mapping input order changed bytes"),
            }
        }
    }
    // Wire arrays in any order decode to the same canonical morphism bytes.
    let f = morph(&c, &da, &objs, &arrow_specs, &[]);
    let canonical = encode_doc(&f).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&canonical).unwrap();
    value["body"]["arrows"].as_array_mut().unwrap().reverse();
    let shuffled = serde_json::to_vec(&value).unwrap();
    let decoded: Morphism = decode_doc_admit(&shuffled, &WireLimits::V1).unwrap();
    assert_eq!(encode_doc(&decoded).unwrap(), canonical);
    assert_eq!(doc_ref(&decoded).unwrap(), doc_ref(&f).unwrap());
}

#[test]
fn verify_mapping_rederives_and_rejects_forgeries() {
    let (c, d, k, r) = two_component();
    let src_store = store(&c, r.clone());
    let i = inst(&c, r);
    let p = computed(pi(&k, &i, &mut meter()).unwrap());
    let s = computed(sigma(&k, &i, &mut meter()).unwrap());
    let mut retained = RetainedArtifacts::new();
    let pi_ref = retained.insert_doc(&p).unwrap();
    let sigma_ref = retained.insert_doc(&s).unwrap();
    let id = ids(&c);
    let ctx = VerifyContext {
        ids: &id,
        retained: &retained,
    };
    let verify =
        |kind, art: &Ref, pin_| verify_mapping(&src_store, &ctx, kind, &k, pin_, art, &mut meter());
    // Honest artifacts re-derive.
    match verify(MappingKind::Pi, &pi_ref, pin(1)).unwrap() {
        Run::Finished(MappingArtifact::Pi(q)) => assert_eq!(q, p),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        verify(MappingKind::Sigma, &sigma_ref, pin(1)).unwrap(),
        Run::Finished(MappingArtifact::Sigma(_))
    ));
    // Wrong kind in either direction.
    assert!(verify(MappingKind::Sigma, &pi_ref, pin(1)).is_err());
    assert!(verify(MappingKind::Pi, &sigma_ref, pin(1)).is_err());
    assert!(verify(MappingKind::Delta, &pi_ref, pin(1)).is_err());
    // Wrong source pin.
    assert!(verify(MappingKind::Pi, &pi_ref, pin(9)).is_err());
    // A permutation of the families, rehashed so the Ref matches its bytes.
    let mut perm = p.clone();
    perm.families.reverse();
    let mut forged = RetainedArtifacts::new();
    let perm_ref = forged.insert_doc(&perm).unwrap();
    let ctx2 = VerifyContext {
        ids: &id,
        retained: &forged,
    };
    assert!(verify_mapping(
        &src_store,
        &ctx2,
        MappingKind::Pi,
        &k,
        pin(1),
        &perm_ref,
        &mut meter()
    )
    .is_err());
    // A tampered key, rehashed.
    let mut tampered = s.clone();
    tampered.chase.rows[0].id.key = "forged".into();
    let mut forged3 = RetainedArtifacts::new();
    let t_ref = forged3.insert_doc(&tampered).unwrap();
    let ctx3 = VerifyContext {
        ids: &id,
        retained: &forged3,
    };
    assert!(verify_mapping(
        &src_store,
        &ctx3,
        MappingKind::Sigma,
        &k,
        pin(1),
        &t_ref,
        &mut meter()
    )
    .is_err());
    // A Ref whose digest does not match the retained bytes.
    let mut lying = pi_ref.clone();
    lying.digest = Digest::from_bytes([7; 32]);
    assert!(verify(MappingKind::Pi, &lying, pin(1)).is_err());
    // A store bound to the wrong side of the morphism.
    let dstore = store(&d, Rows::new());
    assert!(verify_mapping(
        &dstore,
        &ctx,
        MappingKind::Pi,
        &k,
        pin(1),
        &pi_ref,
        &mut meter()
    )
    .is_err());
    // A tiny budget is Unfinished, never a refusal of an honest artifact.
    let mut tiny = Meter::new(MeterLimits { work: 3, ..big() });
    assert!(matches!(
        verify_mapping(
            &src_store,
            &ctx,
            MappingKind::Pi,
            &k,
            pin(1),
            &pi_ref,
            &mut tiny
        ),
        Ok(Run::Unfinished(_))
    ));
    // Δ binds the *target* catalogue.
    let jrows = rows(&[("T2", "q", &[]), ("S2", "p", &[("u", "q")])]);
    let dstore = PinnedStore::in_memory(d.clone(), vec![(pin(1), jrows.clone())]);
    let j = inst(&d, jrows);
    let view = computed(delta_view(&k, &j, &mut meter()).unwrap());
    let mut rd = RetainedArtifacts::new();
    let vref = rd.insert_doc(&view).unwrap();
    let did = ids(&d);
    let dctx = VerifyContext {
        ids: &did,
        retained: &rd,
    };
    assert!(matches!(
        verify_mapping(
            &dstore,
            &dctx,
            MappingKind::Delta,
            &k,
            pin(1),
            &vref,
            &mut meter()
        ),
        Ok(Run::Finished(MappingArtifact::Delta(_)))
    ));
    assert!(verify_mapping(
        &src_store,
        &dctx,
        MappingKind::Delta,
        &k,
        pin(1),
        &vref,
        &mut meter()
    )
    .is_err());
}

// ---------------------------------------------------------------------------
// Bounded natural bijections: Σ ⊣ Δ ⊣ Π on small instances
// ---------------------------------------------------------------------------

type Hom = BTreeMap<RowId, RowId>;

/// All homomorphisms `a → b` over `cat`: relation-preserving row maps that
/// commute with every arrow and attribute.
fn homs(cat_: &Catalogue, a: &Rows, b: &Rows) -> Vec<Hom> {
    let ids: Vec<&RowId> = a.keys().collect();
    let mut out = Vec::new();
    fn go(cat_: &Catalogue, a: &Rows, b: &Rows, ids: &[&RowId], cur: &mut Hom, out: &mut Vec<Hom>) {
        let Some((x, rest)) = ids.split_first() else {
            out.push(cur.clone());
            return;
        };
        for y in b.keys().filter(|y| y.relation == x.relation) {
            cur.insert((*x).clone(), y.clone());
            if consistent(cat_, a, b, cur) {
                go(cat_, a, b, rest, cur, out);
            }
            cur.remove(*x);
        }
    }
    fn consistent(cat_: &Catalogue, a: &Rows, b: &Rows, h: &Hom) -> bool {
        h.iter().all(|(x, y)| {
            let rel = &cat_.schema().relations[&x.relation];
            let (fx, fy) = (&a[x], &b[y]);
            rel.attributes.keys().all(|t| fx[t] == fy[t])
                && rel.arrows.iter().all(|(arrow, tr)| {
                    let tx = RowId {
                        relation: tr.clone(),
                        key: fx[arrow].clone(),
                    };
                    let ty = RowId {
                        relation: tr.clone(),
                        key: fy[arrow].clone(),
                    };
                    h.get(&tx).is_none_or(|got| *got == ty)
                })
        })
    }
    go(cat_, a, b, &ids, &mut Hom::new(), &mut out);
    out
}

/// ΔJ as C-rows (via the production Δ).
fn delta_rows(k: &CheckedMorphism, d: &Catalogue, j: &Rows) -> Rows {
    let ji = inst(d, j.clone());
    let view = computed(delta_view(k, &ji, &mut meter()).unwrap());
    view.rows
        .into_iter()
        .map(|r| (r.row.id, r.row.fields))
        .collect()
}

/// Every valid instance of `cat` with at most `n` rows per relation, keys
/// `<rel><k>`; arrows range over the target relation's rows.
fn all_instances(cat_: &Catalogue, n: usize) -> Vec<Rows> {
    let rels: Vec<String> = {
        // targets before sources (acyclic): repeated relaxation
        let mut done: Vec<String> = Vec::new();
        while done.len() < cat_.schema().relations.len() {
            for (r, def) in &cat_.schema().relations {
                if !done.contains(r) && def.arrows.values().all(|t| done.contains(t)) {
                    done.push(r.clone());
                }
            }
        }
        done
    };
    let mut acc: Vec<Rows> = vec![Rows::new()];
    for r in rels {
        let def = &cat_.schema().relations[&r];
        let mut next = Vec::new();
        for base in &acc {
            for count in 0..=n {
                // arrow choices per row
                let choices: Vec<Vec<(String, String)>> = {
                    let mut per_row: Vec<Vec<(String, String)>> = vec![vec![]];
                    for (arrow, tr) in &def.arrows {
                        let tkeys: Vec<_> = base.keys().filter(|i| &i.relation == tr).collect();
                        per_row = per_row
                            .into_iter()
                            .flat_map(|p| {
                                tkeys.iter().map(move |t| {
                                    let mut q = p.clone();
                                    q.push((arrow.clone(), t.key.clone()));
                                    q
                                })
                            })
                            .collect();
                    }
                    per_row
                };
                let rr: &str = &r;
                let mut states: Vec<Rows> = vec![base.clone()];
                for k in 0..count {
                    states = states
                        .into_iter()
                        .flat_map(|s| {
                            choices.iter().map(move |ch| {
                                let mut s2 = s.clone();
                                s2.insert(
                                    RowId {
                                        relation: rr.to_string(),
                                        key: format!("{}{k}", rr.to_lowercase()),
                                    },
                                    ch.iter().cloned().collect(),
                                );
                                s2
                            })
                        })
                        .collect();
                }
                next.extend(states);
            }
        }
        acc = next;
    }
    acc.into_iter()
        .filter(|r| cat_.schema().validate_rows_pub(r))
        .collect()
}

trait ValidateExt {
    fn validate_rows_pub(&self, r: &Rows) -> bool;
}

impl ValidateExt for Schema {
    fn validate_rows_pub(&self, r: &Rows) -> bool {
        // Every arrow target exists by construction; no equations or attributes here.
        r.iter().all(|(id, f)| {
            self.relations[&id.relation].arrows.iter().all(|(a, t)| {
                r.contains_key(&RowId {
                    relation: t.clone(),
                    key: f[a].clone(),
                })
            })
        })
    }
}

fn adjunction_fixture() -> (Catalogue, Catalogue, CheckedMorphism) {
    let (c, d, f) = parallel();
    let k = checked(&c, &d, &f);
    (c, d, k)
}

#[test]
fn sigma_left_adjoint_natural_bijection_bounded() {
    let (c, d, k) = adjunction_fixture();
    let (insts_c, insts_d) = (all_instances(&c, 2), all_instances(&d, 2));
    assert!(insts_c.len() > 20 && insts_d.len() > 5);
    let id_class = |obj: &str| k.path_class(obj, &[]).unwrap();
    let mut checked_pairs = 0;
    for ic in &insts_c {
        let s = computed(sigma(&k, &inst(&c, ic.clone()), &mut meter()).unwrap());
        let sigma_rows: Rows = s
            .chase
            .rows
            .iter()
            .map(|r| (r.id.clone(), r.fields.clone()))
            .collect();
        // Generator x of I sits in the class of (x, identity path).
        let class_of_gen = |x: &RowId| -> RowId {
            let want = id_class(k.object(&x.relation).unwrap());
            let cls = s
                .chase
                .classes
                .iter()
                .find(|cl| {
                    cl.members
                        .iter()
                        .any(|m| m.source == *x && m.path_class == want)
                })
                .expect("generator belongs to a class");
            RowId {
                relation: cls.relation.clone(),
                key: cls.key.clone(),
            }
        };
        for jd in &insts_d {
            let left = homs(&d, &sigma_rows, jd);
            let right = homs(&c, ic, &delta_rows(&k, &d, jd));
            // Transpose h ↦ (x ↦ h(class of x)).
            let transposed: BTreeSet<Hom> = left
                .iter()
                .map(|h| {
                    ic.keys()
                        .map(|x| {
                            let y = &h[&class_of_gen(x)];
                            (
                                x.clone(),
                                RowId {
                                    relation: x.relation.clone(),
                                    key: y.key.clone(),
                                },
                            )
                        })
                        .collect()
                })
                .collect();
            assert_eq!(transposed.len(), left.len(), "transposition is injective");
            assert_eq!(
                transposed,
                right.iter().cloned().collect(),
                "and onto Hom(I, ΔJ)"
            );
            checked_pairs += 1;
        }
    }
    assert!(checked_pairs > 100);
}

#[test]
fn pi_right_adjoint_natural_bijection_bounded() {
    let (c, d, k) = adjunction_fixture();
    let (insts_c, insts_d) = (all_instances(&c, 2), all_instances(&d, 2));
    // All paths from `start` in D, depth-first.
    fn paths(d: &Catalogue, start: &str) -> Vec<(Vec<String>, String)> {
        let mut out = vec![(vec![], start.to_string())];
        let mut i = 0;
        while i < out.len() {
            let (p, e) = out[i].clone();
            for (a, t) in &d.schema().relations[&e].arrows {
                let mut q = p.clone();
                q.push(a.clone());
                out.push((q, t.clone()));
            }
            i += 1;
        }
        out
    }
    let mut pairs = 0;
    for ic in &insts_c {
        let p = computed(pi(&k, &inst(&c, ic.clone()), &mut meter()).unwrap());
        let pi_rows: Rows = p
            .families
            .iter()
            .map(|f| (f.row.id.clone(), f.row.fields.clone()))
            .collect();
        for jd in &insts_d {
            let dj = delta_rows(&k, &d, jd);
            let left = homs(&c, &dj, ic); // Hom(ΔJ, I)
            let right = homs(&d, jd, &pi_rows); // Hom(J, ΠI)
                                                // Transpose g ↦ (y ↦ family with components g(p(y))).
            let transposed: BTreeSet<Hom> = left
                .iter()
                .map(|g| {
                    jd.keys()
                        .map(|y| {
                            let mut comps: BTreeMap<(String, Digest), Component> = BTreeMap::new();
                            for (path, end) in paths(&d, &y.relation) {
                                for (cname, obj) in &k.morphism().objects {
                                    if *obj != end {
                                        continue;
                                    }
                                    // walk p from y in J
                                    let mut cur = y.clone();
                                    for a in &path {
                                        let t = &d.schema().relations[&cur.relation].arrows[a];
                                        cur = RowId {
                                            relation: t.clone(),
                                            key: jd[&cur][a].clone(),
                                        };
                                    }
                                    let member = g[&RowId {
                                        relation: cname.clone(),
                                        key: cur.key.clone(),
                                    }]
                                        .clone();
                                    let pc = k.path_class(&y.relation, &path).unwrap();
                                    comps.insert(
                                        (cname.clone(), pc),
                                        Component {
                                            obj: cname.clone(),
                                            path_class: pc,
                                            member,
                                        },
                                    );
                                }
                            }
                            let list: Vec<Component> = comps.into_values().collect();
                            (
                                y.clone(),
                                RowId {
                                    relation: y.relation.clone(),
                                    key: pi_key(&list),
                                },
                            )
                        })
                        .collect()
                })
                .collect();
            assert_eq!(transposed.len(), left.len(), "transposition is injective");
            assert_eq!(
                transposed,
                right.iter().cloned().collect(),
                "and onto Hom(J, ΠI)"
            );
            pairs += 1;
        }
    }
    assert!(pairs > 100);
}

#[test]
fn dto_matches_checked_morphism() {
    let (c, d, f) = parallel();
    let k = checked(&c, &d, &f);
    match k.to_dto() {
        MorphismCheckDto::Preserved {
            morphism,
            path_classes,
        } => {
            assert_eq!(morphism, doc_ref(&f).unwrap());
            assert_eq!(path_classes, k.path_classes());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn review2_pi_empty_carrier_dependencies() {
    let c = cat(&[("A", &[], &[])], &[]);
    let k = checked(&c, &c, &morph(&c, &c, &[("A", "A")], &[], &[]));
    let empty = computed(pi(&k, &inst(&c, Rows::new()), &mut meter()).unwrap());
    let one = computed(pi(&k, &inst(&c, rows(&[("A", "a", &[])])), &mut meter()).unwrap());
    assert_eq!((empty.families.len(), one.families.len()), (0, 1));
    let locus = Locus {
        side: ReadSide::Source,
        at: Point::Published(one.origin),
    };
    assert_eq!(one.deps.loci, std::slice::from_ref(&locus));
    assert_eq!(one.families[0].reads.loci, [locus]);
    assert_ne!(one.deps.subject, one.families[0].reads.subject);
    assert_eq!(empty.deps.scans[0].mode, ReadMode::Negative);
    assert!(
        !empty.deps.complete
            || empty.deps.scans.iter().any(|s| s.extent
                == Extent::All {
                    relation: "A".into()
                }),
        "an insertion changes the entire view, deps={:?}",
        empty.deps
    );
}

#[test]
fn review2_empty_delta_no_free_scan() {
    let c = cat(&[("A", &[], &[])], &[]);
    let k = checked(&c, &c, &morph(&c, &c, &[("A", "A")], &[], &[]));
    let input = inst(&c, Rows::new());
    let mut m = Meter::new(MeterLimits { work: 0, ..big() });
    let result = delta_view(&k, &input, &mut m).unwrap();
    assert!(
        matches!(result, Run::Unfinished(_)),
        "zero work produced {result:?}"
    );
}

#[test]
fn review2_mapping_zero_byte_budget() {
    let c = cat(&[("A", &[], &[])], &[]);
    let k = checked(&c, &c, &morph(&c, &c, &[("A", "A")], &[], &[]));
    let input = inst(&c, rows(&[("A", "a", &[])]));
    let zero = || Meter::new(MeterLimits { bytes: 0, ..big() });
    let stopped = [
        matches!(
            delta_view(&k, &input, &mut zero()).unwrap(),
            Run::Unfinished(_)
        ),
        matches!(sigma(&k, &input, &mut zero()).unwrap(), Run::Unfinished(_)),
        matches!(pi(&k, &input, &mut zero()).unwrap(), Run::Unfinished(_)),
    ];
    assert_eq!(
        stopped, [true; 3],
        "each construction copies or encodes nonempty rows"
    );
}

/// Pinned byte totals (input reservation + encoded output) of the one-row
/// identity mapping. A complete pinned F6 footprint adds 839 bytes to
/// the former partial scan record, once for Delta and twice for Pi
/// (the family reads and the overall view). Sigma carries neither.
const BYTES_DELTA: u64 = 1448;
const BYTES_SIGMA: u64 = 1412;
const BYTES_PI: u64 = 2527;

#[test]
fn review2_mapping_byte_budget_between_charges() {
    let c = cat(&[("A", &[], &[])], &[]);
    let k = checked(&c, &c, &morph(&c, &c, &[("A", "A")], &[], &[]));
    let input = inst(&c, rows(&[("A", "a", &[])]));
    let with = |bytes: u64| Meter::new(MeterLimits { bytes, ..big() });
    let used = |run: &dyn Fn(&mut Meter) -> bool| {
        let mut m = Meter::new(big());
        assert!(run(&mut m), "the unconstrained run finishes");
        m.used().bytes
    };
    type Op<'a> = &'a dyn Fn(&mut Meter) -> Run<()>;
    let ops: [(&str, u64, Op); 3] = [
        (
            "delta",
            BYTES_DELTA,
            &|m| match delta_view(&k, &input, m).unwrap() {
                Run::Finished(_) => Run::Finished(()),
                Run::Unfinished(s) => Run::Unfinished(s),
            },
        ),
        (
            "sigma",
            BYTES_SIGMA,
            &|m| match sigma(&k, &input, m).unwrap() {
                Run::Finished(_) => Run::Finished(()),
                Run::Unfinished(s) => Run::Unfinished(s),
            },
        ),
        ("pi", BYTES_PI, &|m| match pi(&k, &input, m).unwrap() {
            Run::Finished(_) => Run::Finished(()),
            Run::Unfinished(s) => Run::Unfinished(s),
        }),
    ];
    for (name, total, op) in ops {
        let measured = used(&|m| matches!(op(m), Run::Finished(_)));
        eprintln!("{name}: measured {measured}");
        // The input reservation alone fits strictly below `total`, and the
        // output charge alone is nonzero, so `total - 1` is strictly between
        // the input charge and input + output: dropping either charge lets the
        // operation finish here.
        assert!(total > 1, "{name}: pin the byte total");
        assert_eq!(measured, total, "{name}: charges changed");
        match op(&mut with(total - 1)) {
            Run::Unfinished(stop) => assert_eq!(stop.limit, Limit::Bytes, "{name}"),
            Run::Finished(_) => panic!("{name}: finished below input + output bytes"),
        }
        assert!(
            matches!(op(&mut with(total)), Run::Finished(_)),
            "{name}: input + output bytes suffice"
        );
    }
}

#[test]
fn review3_pi_failed_family_reads_both_sources() {
    let (c, _d, k, _) = two_component();
    let r = rows(&[
        ("T", "t1", &[]),
        ("T", "t2", &[]),
        ("S", "s3", &[("a", "t1"), ("b", "t2")]),
    ]);
    let p = computed(pi(&k, &inst(&c, r), &mut meter()).unwrap());
    assert!(p.families.iter().all(|f| f.row.id.relation != "S2"));
    for relation in ["S", "T"] {
        assert!(
            p.deps.scans.iter().any(|s| s.extent
                == Extent::All {
                    relation: relation.into()
                }),
            "{:?}",
            p.deps
        );
    }
}

#[test]
fn review3_mapping_stops_name_remaining_work() {
    let c = cat(&[("A", &[], &[])], &[]);
    let k = checked(&c, &c, &morph(&c, &c, &[("A", "A")], &[], &[]));
    let input = inst(&c, rows(&[("A", "a", &[])]));
    let zero = || Meter::new(MeterLimits { bytes: 0, ..big() });
    let Run::Unfinished(d) = delta_view(&k, &input, &mut zero()).unwrap() else {
        panic!()
    };
    let Run::Unfinished(s) = sigma(&k, &input, &mut zero()).unwrap() else {
        panic!()
    };
    let Run::Unfinished(p) = pi(&k, &input, &mut zero()).unwrap() else {
        panic!()
    };
    let n = [d, s, p].map(|stop| {
        assert_eq!(stop.limit, Limit::Bytes);
        stop.unsearched.len()
    });
    assert!(
        n.iter().all(|v| *v > 0),
        "remaining ranges for delta, sigma and pi: {n:?}"
    );
}

#[test]
fn review6_morphism_cannot_prove_congruence_at_zero_unions() {
    let objects: &[RelSpec] = &[("A", &[], &[("a", "B"), ("b", "B")]), ("B", &[], &[])];
    let unrestricted = cat(objects, &[]);
    let quotiented = cat(objects, &[("A", &["a"], &["b"])]);
    let map = |d: &Catalogue| {
        morph(
            &quotiented,
            d,
            &[("A", "A"), ("B", "B")],
            &[("A", "a", &["a"]), ("A", "b", &["b"])],
            &[],
        )
    };
    let zero = || Meter::new(MeterLimits { unions: 0, ..big() });
    assert!(matches!(
        check_morphism(&quotiented, &unrestricted, &map(&unrestricted), &mut zero()).unwrap(),
        Run::Finished(MapCheck::NotPreserved { .. })
    ));
    let f = map(&quotiented);
    assert!(matches!(
        check_morphism(
            &quotiented,
            &quotiented,
            &f,
            &mut Meter::new(MeterLimits { unions: 1, ..big() })
        )
        .unwrap(),
        Run::Finished(MapCheck::Preserved(_))
    ));
    let mut m = zero();
    let result = check_morphism(&quotiented, &quotiented, &f, &mut m).unwrap();
    assert!(
        matches!(&result, Run::Unfinished(stop) if stop.limit == Limit::Unions),
        "preservation={} with {} charged unions",
        matches!(result, Run::Finished(MapCheck::Preserved(_))),
        m.used().unions
    );
}

#[test]
fn review6_pi_cannot_descend_at_zero_depth() {
    let c = cat(&[("A", &[], &[])], &[]);
    let f = checked(&c, &c, &morph(&c, &c, &[("A", "A")], &[], &[]));
    let input = inst(&c, rows(&[("A", "member", &[])]));
    let complete = computed(pi(&f, &input, &mut meter()).unwrap());
    assert_eq!(complete.families.len(), 1);
    let mut m = Meter::new(MeterLimits { depth: 0, ..big() });
    let result = pi(&f, &input, &mut m).unwrap();
    assert!(
        matches!(&result, Run::Unfinished(stop) if stop.limit == Limit::Depth),
        "computed={} with peak depth {}",
        matches!(result, Run::Finished(MapResult::Computed(_))),
        m.used().depth
    );
}

#[test]
fn review6_sigma_charges_generated_totality_witnesses() {
    let c = cat(&[("A", &[], &[])], &[]);
    let d = cat(&[("A", &[], &[("to", "B")]), ("B", &[], &[])], &[]);
    let f = checked(&c, &d, &morph(&c, &d, &[("A", "A")], &[], &[]));
    let input = inst(&c, rows(&[("A", "member", &[])]));
    let full = computed(sigma(&f, &input, &mut meter()).unwrap());
    assert_eq!(full.chase.rows.len(), 2);
    let mut m = Meter::new(MeterLimits { nulls: 1, ..big() });
    let result = sigma(&f, &input, &mut m).unwrap();
    assert!(
        matches!(&result, Run::Unfinished(stop) if stop.limit == Limit::Nulls),
        "computed={} with peak nulls {}",
        matches!(result, Run::Finished(MapResult::Computed(_))),
        m.used().nulls
    );
}
