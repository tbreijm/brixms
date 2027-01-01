//! Oracle-side tests for schema morphisms and Δ / Σ / Π (contract F7, C-14,
//! AR-13, V-6). All fixtures are hand-built from the contract text.

use std::collections::BTreeSet;

use brix_csets_oracle::delta::delta_view;
use brix_csets_oracle::iso::{canonical_iso_form, homs, isomorphic, Hom};
use brix_csets_oracle::json::{canon, parse, Limits, J};
use brix_csets_oracle::morphism::*;
use brix_csets_oracle::pi::{family_key, pi, Component, PiResult};
use brix_csets_oracle::sigma::{class_key_digest, generator_name, sigma, SigmaResult};

// ---------------------------------------------------------------- builders

fn v(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| (*x).to_owned()).collect()
}

type Eq3<'a> = (&'a str, &'a [&'a str], &'a [&'a str], Option<&'a str>);

fn sch(
    objects: &[&str],
    arrows: &[(&str, &str, &str)],
    attrs: &[(&str, &str, &str)],
    eqs: &[Eq3],
) -> Schema {
    let mut s = Schema::default();
    for o in objects {
        s.objects.insert((*o).to_owned());
    }
    for (sr, n, t) in arrows {
        s.arrows
            .insert(((*sr).to_owned(), (*n).to_owned()), (*t).to_owned());
    }
    for (o, n, so) in attrs {
        s.attrs
            .insert(((*o).to_owned(), (*n).to_owned()), (*so).to_owned());
    }
    for (src, l, r, a) in eqs {
        s.equations.push(Equation {
            source: (*src).to_owned(),
            left: v(l),
            right: v(r),
            attr: a.map(str::to_owned),
        });
    }
    s
}

type ArrM<'a> = (&'a str, &'a str, &'a [&'a str]);
type AttM<'a> = (&'a str, &'a str, &'a [&'a str], &'a str);

fn mor(objs: &[(&str, &str)], arrows: &[ArrM], attrs: &[AttM]) -> Morphism {
    let mut m = Morphism::default();
    for (c, d) in objs {
        m.objects.insert((*c).to_owned(), (*d).to_owned());
    }
    for (s, a, p) in arrows {
        m.arrows.insert(((*s).to_owned(), (*a).to_owned()), v(p));
    }
    for (s, a, p, t) in attrs {
        m.attributes.insert(
            ((*s).to_owned(), (*a).to_owned()),
            AttrMap {
                path: v(p),
                terminal_attr: (*t).to_owned(),
            },
        );
    }
    m
}

type RowSpec<'a> = (
    &'a str,
    &'a str,
    &'a [(&'a str, &'a str)],
    &'a [(&'a str, &'a str)],
);

fn inst(rows: &[RowSpec]) -> Instance {
    let mut i = Instance::default();
    for (o, k, ar, at) in rows {
        let mut r = Row::default();
        for (n, t) in *ar {
            r.arrows.insert((*n).to_owned(), (*t).to_owned());
        }
        for (n, x) in *at {
            r.attrs.insert((*n).to_owned(), (*x).to_owned());
        }
        i.rows
            .entry((*o).to_owned())
            .or_default()
            .insert((*k).to_owned(), r);
    }
    i
}

fn checked(c: &Schema, d: &Schema, f: &Morphism) -> CheckedMorphism {
    match admit(c, d, f) {
        Ok(Ok(cm)) => cm,
        other => panic!("expected an admitted morphism, got {other:?}"),
    }
}

fn ctx() -> Context {
    Context {
        origin: "pin-origin".into(),
        morphism: "morphism-ref".into(),
    }
}

fn sig(cm: &CheckedMorphism, i: &Instance) -> MapOutcome<SigmaResult> {
    sigma(cm, i, &ctx(), &mut Meter::default()).unwrap()
}

fn sig_ok(cm: &CheckedMorphism, i: &Instance) -> SigmaResult {
    match sig(cm, i) {
        MapOutcome::Computed(r) => r,
        other => panic!("expected Computed Σ, got {other:?}"),
    }
}

fn pi_ok(cm: &CheckedMorphism, i: &Instance) -> PiResult {
    match pi(cm, i, &mut Meter::default()).unwrap() {
        MapOutcome::Computed(r) => r,
        other => panic!("expected Computed Π, got {other:?}"),
    }
}

fn delta_inst(cm: &CheckedMorphism, j: &Instance) -> Instance {
    match delta_view(cm, j, &mut Meter::default()).unwrap() {
        MapOutcome::Computed(v) => v.instance,
        other => panic!("expected Computed Δ, got {other:?}"),
    }
}

// ----------------------------------------------------------- fixtures

/// C: A with two parallel arrows f,g : A -> B. D: A' -h-> B'. F(f)=F(g)=h.
fn parallel() -> (Schema, Schema, Morphism) {
    let c = sch(&["A", "B"], &[("A", "f", "B"), ("A", "g", "B")], &[], &[]);
    let d = sch(&["A2", "B2"], &[("A2", "h", "B2")], &[], &[]);
    let f = mor(
        &[("A", "A2"), ("B", "B2")],
        &[("A", "f", &["h"]), ("A", "g", &["h"])],
        &[],
    );
    (c, d, f)
}

fn parallel_instance() -> Instance {
    inst(&[
        ("A", "a", &[("f", "b1"), ("g", "b2")], &[]),
        ("B", "b1", &[], &[]),
        ("B", "b2", &[], &[]),
    ])
}

/// C: A, B (no arrows). D: Z with p1 : Z -> A2, p2 : Z -> B2. F = A->A2, B->B2.
fn span() -> (Schema, Schema, Morphism) {
    let c = sch(&["A", "B"], &[], &[("A", "n", "Int")], &[]);
    let d = sch(
        &["A2", "B2", "Z"],
        &[("Z", "p1", "A2"), ("Z", "p2", "B2")],
        &[("A2", "n", "Int")],
        &[],
    );
    let f = mor(&[("A", "A2"), ("B", "B2")], &[], &[("A", "n", &[], "n")]);
    (c, d, f)
}

// ===================================================== 1. morphism admission

#[test]
fn morphism_admission_needs_prefix_and_suffix_closure() {
    // D: X -x-> A -h1,h2-> B -y-> Y with the equation h1 ~ h2 at A.
    let d = sch(
        &["X", "A", "B", "Y"],
        &[
            ("X", "x", "A"),
            ("A", "h1", "B"),
            ("A", "h2", "B"),
            ("B", "y", "Y"),
        ],
        &[],
        &[("A", &["h1"], &["h2"], None)],
    );
    // C: P -u,v-> Q with u ~ v. F(u)=x;h1;y, F(v)=x;h2;y.
    let c = sch(
        &["P", "Q"],
        &[("P", "u", "Q"), ("P", "v", "Q")],
        &[],
        &[("P", &["u"], &["v"], None)],
    );
    let f = mor(
        &[("P", "X"), ("Q", "Y")],
        &[("P", "u", &["x", "h1", "y"]), ("P", "v", &["x", "h2", "y"])],
        &[],
    );
    // Syntactically different images; equal only after prefix x and suffix y.
    let cm = checked(&c, &d, &f);
    assert_eq!(cm.path_classes.len(), 64);
    // Without D's equation the same morphism is decided NotPreserved.
    let d2 = sch(
        &["X", "A", "B", "Y"],
        &[
            ("X", "x", "A"),
            ("A", "h1", "B"),
            ("A", "h2", "B"),
            ("B", "y", "Y"),
        ],
        &[],
        &[],
    );
    match admit(&c, &d2, &f).unwrap() {
        Err(MapCheck::NotPreserved {
            equation,
            left,
            right,
            ..
        }) => {
            assert_eq!(equation, 0);
            assert_eq!(left, v(&["x", "h1", "y"]));
            assert_eq!(right, v(&["x", "h2", "y"]));
        }
        other => panic!("expected NotPreserved, got {other:?}"),
    }
}

#[test]
fn morphism_admission_prefix_only_and_suffix_only() {
    // Prefix only: images x;h1 vs x;h2.
    let d = sch(
        &["X", "A", "B"],
        &[("X", "x", "A"), ("A", "h1", "B"), ("A", "h2", "B")],
        &[],
        &[("A", &["h1"], &["h2"], None)],
    );
    let c = sch(
        &["P", "Q"],
        &[("P", "u", "Q"), ("P", "v", "Q")],
        &[],
        &[("P", &["u"], &["v"], None)],
    );
    let f = mor(
        &[("P", "X"), ("Q", "B")],
        &[("P", "u", &["x", "h1"]), ("P", "v", &["x", "h2"])],
        &[],
    );
    checked(&c, &d, &f);
    // Suffix only: images h1;y vs h2;y.
    let d = sch(
        &["A", "B", "Y"],
        &[("A", "h1", "B"), ("A", "h2", "B"), ("B", "y", "Y")],
        &[],
        &[("A", &["h1"], &["h2"], None)],
    );
    let f = mor(
        &[("P", "A"), ("Q", "Y")],
        &[("P", "u", &["h1", "y"]), ("P", "v", &["h2", "y"])],
        &[],
    );
    checked(&c, &d, &f);
}

#[test]
fn morphism_admission_is_transitive_through_equivalence() {
    // h1 ~ h2 and h2 ~ h3 give h1 ~ h3; the source equation relates h1,h3.
    let d = sch(
        &["A", "B"],
        &[("A", "h1", "B"), ("A", "h2", "B"), ("A", "h3", "B")],
        &[],
        &[("A", &["h1"], &["h2"], None), ("A", &["h2"], &["h3"], None)],
    );
    let c = sch(
        &["P", "Q"],
        &[("P", "u", "Q"), ("P", "v", "Q")],
        &[],
        &[("P", &["u"], &["v"], None)],
    );
    let f = mor(
        &[("P", "A"), ("Q", "B")],
        &[("P", "u", &["h1"]), ("P", "v", &["h3"])],
        &[],
    );
    checked(&c, &d, &f);
}

#[test]
fn morphism_identity_paths_are_admitted_and_distinguished_by_object() {
    // u maps to the identity path: F(P) = F(Q) = A.
    let d = sch(&["A"], &[], &[], &[]);
    let c = sch(&["P", "Q"], &[("P", "u", "Q")], &[], &[]);
    let f = mor(&[("P", "A"), ("Q", "A")], &[("P", "u", &[])], &[]);
    let cm = checked(&c, &d, &f);
    // Identity paths at distinct objects are distinct classes.
    let d2 = sch(&["A", "B"], &[], &[], &[]);
    let cm2 = checked(
        &sch(&["P"], &[], &[], &[]),
        &d2,
        &mor(&[("P", "A")], &[], &[]),
    );
    let ids: BTreeSet<String> = cm2
        .paths
        .reps()
        .into_iter()
        .map(|r| cm2.paths.class_digest(r))
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(cm.paths.reps().len(), 1);
}

#[test]
fn morphism_scalar_equation_preservation() {
    // C: P -u-> Q (Q has k:Int) with the scalar equation "u;k == k_p" is not
    // expressible with one attribute name, so use two arrows u,v and the
    // scalar equation u;k == v;k.
    let c = sch(
        &["P", "Q"],
        &[("P", "u", "Q"), ("P", "v", "Q")],
        &[("Q", "k", "Int")],
        &[("P", &["u"], &["v"], Some("k"))],
    );
    // D: A -h1,h2-> B (k on B) with D's scalar equation h1;k == h2;k.
    let with_eq = sch(
        &["A", "B"],
        &[("A", "h1", "B"), ("A", "h2", "B")],
        &[("B", "k", "Int")],
        &[("A", &["h1"], &["h2"], Some("k"))],
    );
    let without_eq = sch(
        &["A", "B"],
        &[("A", "h1", "B"), ("A", "h2", "B")],
        &[("B", "k", "Int")],
        &[],
    );
    let f = mor(
        &[("P", "A"), ("Q", "B")],
        &[("P", "u", &["h1"]), ("P", "v", &["h2"])],
        &[("Q", "k", &[], "k")],
    );
    checked(&c, &with_eq, &f);
    assert!(matches!(
        admit(&c, &without_eq, &f).unwrap(),
        Err(MapCheck::NotPreserved { equation: 0, .. })
    ));
}

#[test]
fn morphism_malformed_maps_are_refused_not_negative() {
    let c = sch(&["P", "Q"], &[("P", "u", "Q")], &[("P", "n", "Int")], &[]);
    let d = sch(
        &["A", "B"],
        &[("A", "h", "B")],
        &[("A", "n", "Int"), ("A", "s", "Str")],
        &[],
    );
    let good = mor(
        &[("P", "A"), ("Q", "B")],
        &[("P", "u", &["h"])],
        &[("P", "n", &[], "n")],
    );
    checked(&c, &d, &good);
    let cases: Vec<Morphism> = vec![
        // unmapped object
        mor(
            &[("P", "A")],
            &[("P", "u", &["h"])],
            &[("P", "n", &[], "n")],
        ),
        // unmapped arrow
        mor(&[("P", "A"), ("Q", "B")], &[], &[("P", "n", &[], "n")]),
        // arrow path not endpoint-typed (wrong end)
        mor(
            &[("P", "A"), ("Q", "A")],
            &[("P", "u", &["h"])],
            &[("P", "n", &[], "n")],
        ),
        // scalar sort mismatch
        mor(
            &[("P", "A"), ("Q", "B")],
            &[("P", "u", &["h"])],
            &[("P", "n", &[], "s")],
        ),
        // unknown extra arrow
        mor(
            &[("P", "A"), ("Q", "B")],
            &[("P", "u", &["h"]), ("P", "w", &["h"])],
            &[("P", "n", &[], "n")],
        ),
    ];
    for bad_f in cases {
        assert!(
            matches!(admit(&c, &d, &bad_f), Err(Stop::Invalid(_))),
            "{bad_f:?}"
        );
    }
    // Cyclic schemas are refused.
    let cyc = sch(&["A"], &[("A", "l", "A")], &[], &[]);
    assert!(matches!(
        admit(
            &sch(&["P"], &[], &[], &[]),
            &cyc,
            &mor(&[("P", "A")], &[], &[])
        ),
        Err(Stop::Invalid(_))
    ));
}

#[test]
fn unfinished_enumeration_is_never_a_negative_result() {
    // The morphism is genuinely NotPreserved, but with a tiny path budget the
    // decision is incomplete and must be Unfinished.
    let d = sch(
        &["X", "A", "B", "Y"],
        &[
            ("X", "x", "A"),
            ("A", "h1", "B"),
            ("A", "h2", "B"),
            ("B", "y", "Y"),
        ],
        &[],
        &[],
    );
    let c = sch(
        &["P", "Q"],
        &[("P", "u", "Q"), ("P", "v", "Q")],
        &[],
        &[("P", &["u"], &["v"], None)],
    );
    let f = mor(
        &[("P", "X"), ("Q", "Y")],
        &[("P", "u", &["x", "h1", "y"]), ("P", "v", &["x", "h2", "y"])],
        &[],
    );
    let mut m = Meter {
        max_paths: 3,
        ..Meter::default()
    };
    assert!(matches!(
        check_morphism(&c, &d, &f, &mut m).unwrap(),
        Err(MapCheck::Unfinished { .. })
    ));
    let mut m = Meter {
        max_work: 5,
        ..Meter::default()
    };
    assert!(matches!(
        check_morphism(&c, &d, &f, &mut m).unwrap(),
        Err(MapCheck::Unfinished { .. })
    ));
    // Full budget decides it.
    assert!(matches!(
        admit(&c, &d, &f).unwrap(),
        Err(MapCheck::NotPreserved { .. })
    ));
}

// ============================================================= 2. Δ

#[test]
fn delta_walks_paths_with_complete_ordered_lineage() {
    // D: Emp -dept-> Dept -org-> Org (name:Str).  C: Emp' -o-> Org' (nm:Str).
    // F(o) = dept;org, F(nm) = (empty path at Org) name.
    let d = sch(
        &["Emp", "Dept", "Org"],
        &[("Emp", "dept", "Dept"), ("Dept", "org", "Org")],
        &[("Org", "name", "Str")],
        &[],
    );
    let c = sch(&["E", "G"], &[("E", "o", "G")], &[("G", "nm", "Str")], &[]);
    let f = mor(
        &[("E", "Emp"), ("G", "Org")],
        &[("E", "o", &["dept", "org"])],
        &[("G", "nm", &[], "name")],
    );
    let cm = checked(&c, &d, &f);
    let j = inst(&[
        ("Emp", "e1", &[("dept", "d1")], &[]),
        ("Emp", "e2", &[("dept", "d1")], &[]),
        ("Dept", "d1", &[("org", "o1")], &[]),
        ("Org", "o1", &[], &[("name", "Acme")]),
        ("Org", "o2", &[], &[("name", "Zed")]),
    ]);
    let MapOutcome::Computed(view) = delta_view(&cm, &j, &mut Meter::default()).unwrap() else {
        panic!()
    };
    // Rows of C relation are rows of F(c), same keys; arrows by walking.
    assert_eq!(view.instance.keys("E"), v(&["e1", "e2"]));
    assert_eq!(view.instance.keys("G"), v(&["o1", "o2"]));
    assert_eq!(view.instance.row("E", "e1").unwrap().arrows["o"], "o1");
    assert_eq!(view.instance.row("G", "o2").unwrap().attrs["nm"], "Zed");
    // Lineage: the start row, the intermediate row d1 and the final row, in walk order.
    let r = view
        .rows
        .iter()
        .find(|r| r.relation == "E" && r.key == "e2")
        .unwrap();
    assert_eq!(r.source, ("Emp".into(), "e2".into()));
    let w = &r.lineage["o"][0];
    assert_eq!(w.from, ("Emp".into(), "e2".into()));
    assert_eq!(w.arrows, v(&["dept", "org"]));
    assert_eq!(
        w.visited,
        vec![
            ("Emp".into(), "e2".into()),
            ("Dept".into(), "d1".into()),
            ("Org".into(), "o1".into())
        ]
    );
    // Attribute lineage: empty walk (visited is just the start row), with the terminal attribute named.
    let g = view
        .rows
        .iter()
        .find(|r| r.relation == "G" && r.key == "o1")
        .unwrap();
    let wa = &g.lineage["nm"][0];
    assert!(wa.arrows.is_empty());
    assert_eq!(wa.visited, vec![("Org".to_string(), "o1".to_string())]);
    assert_eq!(wa.field.as_deref(), Some("name"));
    // Every output field carries a walk.
    for r in &view.rows {
        let want =
            cm.source.arrows_from(&r.relation).count() + cm.source.attrs_of(&r.relation).count();
        assert_eq!(r.lineage.len(), want);
    }
    // Scans: every relation read, including the traversed Dept; Dept is outside the image,
    // hence an uncovered coverage gap.
    assert_eq!(
        view.scans,
        ["Dept", "Emp", "Org"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    assert!(view.uncovered.contains("Dept") && !view.uncovered.contains("Emp"));
}

#[test]
fn delta_precomposition_preserves_equations_and_non_injective_objects() {
    // F not injective on objects: both source relations read the same D rows.
    let c = sch(&["P", "Q"], &[], &[], &[]);
    let d = sch(&["A"], &[], &[], &[]);
    let f = mor(&[("P", "A"), ("Q", "A")], &[], &[]);
    let cm = checked(&c, &d, &f);
    let j = inst(&[("A", "k1", &[], &[]), ("A", "k2", &[], &[])]);
    let out = delta_inst(&cm, &j);
    assert_eq!(out.keys("P"), v(&["k1", "k2"]));
    assert_eq!(out.keys("Q"), v(&["k1", "k2"]));
}

// ============================================================= 3. Σ

#[test]
fn sigma_parallel_arrow_images_merge_source_keys() {
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let i = parallel_instance();
    let r = sig_ok(&cm, &i);
    // b1 and b2 are forced equal (f(a) and g(a) both land on h(a')).
    assert_eq!(r.instance.keys("A2").len(), 1);
    assert_eq!(r.instance.keys("B2").len(), 1);
    let b_class = r.classes.iter().find(|c| c.relation == "B2").unwrap();
    let origins: BTreeSet<(String, String)> =
        b_class.members.iter().map(|m| m.source.clone()).collect();
    assert_eq!(
        origins,
        [("A", "a"), ("B", "b1"), ("B", "b2")]
            .iter()
            .map(|(r, k)| (r.to_string(), k.to_string()))
            .collect()
    );
    // Three distinct candidate keys: no original key is reserved; the key is
    // the class-key digest of exactly this member list.
    assert!(!b_class.reserved);
    assert_eq!(b_class.key.len(), 64);
    assert_eq!(
        b_class.key,
        class_key_digest(&ctx(), "B2", &b_class.members)
    );
    // The A2 class has one origin key "a", unclaimed: reserved.
    let a_class = r.classes.iter().find(|c| c.relation == "A2").unwrap();
    assert!(a_class.reserved);
    assert_eq!(a_class.key, "a");
    // The arrow h lands on the merged key.
    assert_eq!(r.instance.row("A2", "a").unwrap().arrows["h"], b_class.key);
}

#[test]
fn sigma_key_rule_is_exact_for_hand_built_preimages() {
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let r = sig_ok(&cm, &parallel_instance());
    let b = r.classes.iter().find(|c| c.relation == "B2").unwrap();
    // Rebuild the digest by hand from the contract text: Doc under
    // brix.world.sigma-class-key@1 over {origin, morphism, relation, members},
    // members sorted by (source Id, path class), path class = Doc digest of
    // {path, source, target} of the least representative.
    let pc = |path: &[&str], s: &str, t: &str| {
        doc_hex(
            F_PATH_CLASS,
            &J::obj(vec![
                ("from", J::s(s)),
                ("to", J::s(t)),
                ("arrows", J::Arr(path.iter().map(|x| J::s(x)).collect())),
            ]),
        )
    };
    let id = |r: &str, k: &str| J::obj(vec![("relation", J::s(r)), ("key", J::s(k))]);
    let mem =
        |r: &str, k: &str, p: String| J::obj(vec![("path_class", J::s(&p)), ("source", id(r, k))]);
    let members = J::Arr(vec![
        mem("A", "a", pc(&["h"], "A2", "B2")),
        mem("B", "b1", pc(&[], "B2", "B2")),
        mem("B", "b2", pc(&[], "B2", "B2")),
    ]);
    let body = J::obj(vec![
        ("origin", J::s("pin-origin")),
        ("morphism", J::s("morphism-ref")),
        ("relation", J::s("B2")),
        ("members", members),
    ]);
    assert_eq!(b.key, doc_hex(F_SIGMA_CLASS_KEY, &body));
    // Generators are named by {origin, morphism, source, into_relation}.
    let g = r
        .generators
        .iter()
        .find(|g| g.source == ("A".into(), "a".into()))
        .unwrap();
    assert_eq!(g.into_relation, "A2");
    assert_eq!(
        g.name,
        doc_hex(
            F_SIGMA_GENERATOR,
            &J::obj(vec![
                ("origin", J::s("pin-origin")),
                ("morphism", J::s("morphism-ref")),
                ("source", id("A", "a")),
                ("into_relation", J::s("A2")),
            ])
        )
    );
    assert_eq!(g.name, generator_name(&ctx(), &g.source, "A2"));
}

#[test]
fn sigma_reserves_original_keys_only_when_unclaimed() {
    // Two source relations into one target relation.
    let c = sch(&["X", "Y"], &[], &[], &[]);
    let d = sch(&["Z"], &[], &[], &[]);
    let f = mor(&[("X", "Z"), ("Y", "Z")], &[], &[]);
    let cm = checked(&c, &d, &f);
    // Distinct keys: both reserved.
    let r = sig_ok(&cm, &inst(&[("X", "k", &[], &[]), ("Y", "m", &[], &[])]));
    assert_eq!(r.instance.keys("Z"), v(&["k", "m"]));
    assert!(r.classes.iter().all(|c| c.reserved));
    // Same key claimed by two classes: neither reserves it; digest keys.
    let r = sig_ok(&cm, &inst(&[("X", "k", &[], &[]), ("Y", "k", &[], &[])]));
    assert_eq!(r.instance.keys("Z").len(), 2);
    assert!(r.classes.iter().all(|c| !c.reserved && c.key.len() == 64));
    let keys: BTreeSet<&String> = r.classes.iter().map(|c| &c.key).collect();
    assert_eq!(keys.len(), 2);
}

#[test]
fn sigma_is_free_extension_with_path_images_and_empty_source() {
    // C: A only; D: A2 -p-> B2: Σ must supply the generated image of the path.
    let c = sch(&["A"], &[], &[], &[]);
    let d = sch(&["A2", "B2"], &[("A2", "p", "B2")], &[], &[]);
    let f = mor(&[("A", "A2")], &[], &[]);
    let cm = checked(&c, &d, &f);
    let r = sig_ok(&cm, &inst(&[("A", "a", &[], &[])]));
    assert_eq!(r.instance.keys("A2"), v(&["a"]));
    // The generated B2 element exists. It has no identity-path member (no source row of B lands
    // in it), so it has no candidate key and gets a class-digest key, never `a`.
    let b2 = r.instance.keys("B2");
    assert_eq!(b2.len(), 1);
    assert_ne!(b2[0], "a");
    assert_eq!(b2[0].len(), 64);
    assert_eq!(r.instance.row("A2", "a").unwrap().arrows["p"], b2[0]);
    // Empty source: empty target.
    let r = sig_ok(&cm, &Instance::default());
    assert_eq!(r.instance.total_rows(), 0);
}

#[test]
fn sigma_applies_target_path_equations() {
    // D: A -h1,h2-> B with h1 ~ h2. Images of the two source arrows coincide.
    let d = sch(
        &["A", "B"],
        &[("A", "h1", "B"), ("A", "h2", "B")],
        &[],
        &[("A", &["h1"], &["h2"], None)],
    );
    let c = sch(&["A", "B"], &[("A", "u", "B")], &[], &[]);
    let f = mor(&[("A", "A"), ("B", "B")], &[("A", "u", &["h1"])], &[]);
    let cm = checked(&c, &d, &f);
    let r = sig_ok(
        &cm,
        &inst(&[("A", "a", &[("u", "b")], &[]), ("B", "b", &[], &[])]),
    );
    let row = r.instance.row("A", "a").unwrap();
    assert_eq!(row.arrows["h1"], row.arrows["h2"]);
}

#[test]
fn sigma_forgotten_bool_has_no_fixed_scalar_left_adjoint() {
    // C: A (no scalar). D: A2 with flag:Bool. F(A)=A2; the Bool is forgotten.
    let c = sch(&["A"], &[], &[], &[]);
    let d = sch(&["A2"], &[], &[("A2", "flag", "Bool")], &[]);
    let f = mor(&[("A", "A2")], &[], &[]);
    let cm = checked(&c, &d, &f);
    let i = inst(&[("A", "a", &[], &[])]);
    match sig(&cm, &i) {
        MapOutcome::Unsupported { object, .. } => assert_eq!(object, "A2"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    // Brute-force witness that no fixed-scalar left adjoint exists: test the
    // three targets J_true, J_false, J_empty against every candidate ΣI with
    // at most one A2 row. Hom(K, J) must equal Hom(I, ΔJ) (counts) for all J.
    let jt = inst(&[("A2", "t", &[], &[("flag", "true")])]);
    let jf = inst(&[("A2", "t", &[], &[("flag", "false")])]);
    let je = Instance::default();
    let want: Vec<usize> = [&jt, &jf, &je]
        .iter()
        .map(|j| {
            homs(&cm.source, &i, &delta_inst(&cm, j), 100)
                .unwrap()
                .len()
        })
        .collect();
    assert_eq!(want, vec![1, 1, 0]);
    let candidates = [
        Instance::default(),
        inst(&[("A2", "k", &[], &[("flag", "true")])]),
        inst(&[("A2", "k", &[], &[("flag", "false")])]),
    ];
    for k in &candidates {
        let got: Vec<usize> = [&jt, &jf, &je]
            .iter()
            .map(|j| homs(&cm.target, k, j, 100).unwrap().len())
            .collect();
        assert_ne!(got, want, "candidate {k:?} would be a left adjoint");
    }
    // Same verdict with an empty source instance? Nothing is forgotten: the
    // empty source has a (vacuous) fixed-scalar Σ.
    match sig(&cm, &Instance::default()) {
        MapOutcome::Computed(r) => assert_eq!(r.instance.total_rows(), 0),
        other => panic!("{other:?}"),
    }
}

#[test]
fn sigma_source_determined_bool_is_computed() {
    let c = sch(&["A"], &[], &[("A", "b", "Bool")], &[]);
    let d = sch(&["A2"], &[], &[("A2", "flag", "Bool")], &[]);
    let f = mor(&[("A", "A2")], &[], &[("A", "b", &[], "flag")]);
    let cm = checked(&c, &d, &f);
    let r = sig_ok(
        &cm,
        &inst(&[
            ("A", "a1", &[], &[("b", "true")]),
            ("A", "a2", &[], &[("b", "false")]),
        ]),
    );
    assert_eq!(r.instance.row("A2", "a1").unwrap().attrs["flag"], "true");
    assert_eq!(r.instance.row("A2", "a2").unwrap().attrs["flag"], "false");
}

#[test]
fn sigma_scalar_fixed_through_naturality_and_equations() {
    // The Bool lives on the far end of the forgotten arrow image: the
    // generated B2 element's scalar is fixed by naturality from B's rows.
    let c = sch(&["A", "B"], &[("A", "f", "B")], &[("B", "b", "Bool")], &[]);
    let d = sch(
        &["A2", "B2"],
        &[("A2", "h", "B2")],
        &[("B2", "flag", "Bool")],
        &[],
    );
    let f = mor(
        &[("A", "A2"), ("B", "B2")],
        &[("A", "f", &["h"])],
        &[("B", "b", &[], "flag")],
    );
    let cm = checked(&c, &d, &f);
    let r = sig_ok(
        &cm,
        &inst(&[
            ("A", "a", &[("f", "x")], &[]),
            ("B", "x", &[], &[("b", "true")]),
        ]),
    );
    let k = &r.instance.row("A2", "a").unwrap().arrows["h"];
    assert_eq!(r.instance.row("B2", k).unwrap().attrs["flag"], "true");
}

#[test]
fn sigma_conflicting_scalars_are_witnessed() {
    // f,g : B -> A both image to h; a1 (n=1) and a2 (n=2) are forced equal.
    let c = sch(
        &["B", "A"],
        &[("B", "f", "A"), ("B", "g", "A")],
        &[("A", "n", "Int")],
        &[],
    );
    let d = sch(
        &["B2", "A2"],
        &[("B2", "h", "A2")],
        &[("A2", "n", "Int")],
        &[],
    );
    let f = mor(
        &[("B", "B2"), ("A", "A2")],
        &[("B", "f", &["h"]), ("B", "g", &["h"])],
        &[("A", "n", &[], "n")],
    );
    let cm = checked(&c, &d, &f);
    let i = inst(&[
        ("B", "b", &[("f", "a1"), ("g", "a2")], &[]),
        ("A", "a1", &[], &[("n", "1")]),
        ("A", "a2", &[], &[("n", "2")]),
    ]);
    match sig(&cm, &i) {
        MapOutcome::Contradicted { kind, detail } => {
            assert_eq!(kind, "ScalarConflict");
            assert!(
                detail.contains("Int:1") && detail.contains("Int:2"),
                "{detail}"
            );
        }
        other => panic!("expected a witnessed conflict, got {other:?}"),
    }
}

// ============================================================= 4. Π

#[test]
fn pi_empty_comma_has_one_empty_family() {
    // C: A. D: A2 and an unrelated Z (no path Z -> A2). Comma at Z is empty.
    let c = sch(&["A"], &[], &[], &[]);
    let d = sch(&["A2", "Z"], &[], &[], &[]);
    let f = mor(&[("A", "A2")], &[], &[]);
    let cm = checked(&c, &d, &f);
    let r = pi_ok(&cm, &inst(&[("A", "a", &[], &[]), ("A", "b", &[], &[])]));
    assert_eq!(r.instance.keys("A2").len(), 2);
    let zs: Vec<_> = r.families.iter().filter(|f| f.relation == "Z").collect();
    assert_eq!(zs.len(), 1);
    assert!(zs[0].components.is_empty());
    assert_eq!(zs[0].key, family_key(&[]).unwrap());
    // Even with an empty source instance the empty product is one family,
    // while the non-empty comma at A2 has zero (empty carrier).
    let r = pi_ok(&cm, &Instance::default());
    assert_eq!(r.instance.keys("A2").len(), 0);
    assert_eq!(r.instance.keys("Z").len(), 1);
}

#[test]
fn pi_attribute_projection_is_well_typed() {
    // C: A (n:Int). D: A2 (n:Int) -p-> B2 (no attrs). F(n) = n.
    let c = sch(&["A"], &[], &[("A", "n", "Int")], &[]);
    let d = sch(
        &["A2", "B2"],
        &[("A2", "p", "B2")],
        &[("A2", "n", "Int")],
        &[],
    );
    let f = mor(&[("A", "A2")], &[], &[("A", "n", &[], "n")]);
    let cm = checked(&c, &d, &f);
    let r = pi_ok(
        &cm,
        &inst(&[
            ("A", "a", &[], &[("n", "7")]),
            ("A", "b", &[], &[("n", "8")]),
        ]),
    );
    // The attribute of a Π(A2) element is read from its determining component.
    let mut ns: Vec<String> = r.instance.rows["A2"]
        .values()
        .map(|row| row.attrs["n"].clone())
        .collect();
    ns.sort();
    assert_eq!(ns, v(&["7", "8"]));
    // Arrow p restricts to the one empty family of B2 (comma of B2 is empty).
    let b_key = family_key(&[]).unwrap();
    assert_eq!(r.instance.keys("B2"), vec![b_key.clone()]);
    assert!(r.instance.rows["A2"]
        .values()
        .all(|row| row.arrows["p"] == b_key));

    // A target attribute no component determines is Unsupported (even though
    // a naive `p;a` would not type-check: here the component attribute lands
    // at A2.n, not at B2.m).
    let d2 = sch(
        &["A2", "B2"],
        &[("A2", "p", "B2")],
        &[("A2", "n", "Int"), ("B2", "m", "Int")],
        &[],
    );
    let cm2 = checked(&c, &d2, &f);
    match pi(
        &cm2,
        &inst(&[("A", "a", &[], &[("n", "7")])]),
        &mut Meter::default(),
    )
    .unwrap()
    {
        MapOutcome::Unsupported { object, .. } => assert_eq!(object, "B2"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    // A component at a non-identity path does not determine the source object's
    // own attribute either: d=Z reaches A2 by p1, so Z.n would need p1;n.
    let (c3, d3, f3) = span();
    let mut d3 = d3;
    d3.attrs.insert(("Z".into(), "w".into()), "Int".into());
    let cm3 = checked(&c3, &d3, &f3);
    assert!(matches!(
        pi(
            &cm3,
            &inst(&[("A", "a", &[], &[("n", "1")])]),
            &mut Meter::default()
        )
        .unwrap(),
        MapOutcome::Unsupported { .. }
    ));
}

#[test]
fn pi_two_component_families_have_exact_physical_keys() {
    let (c, d, f) = span();
    let cm = checked(&c, &d, &f);
    let i = inst(&[
        ("A", "a1", &[], &[("n", "1")]),
        ("A", "a2", &[], &[("n", "2")]),
        ("B", "b1", &[], &[]),
        ("B", "b2", &[], &[]),
        ("B", "b3", &[], &[]),
    ]);
    let r = pi_ok(&cm, &i);
    let zs: Vec<_> = r.families.iter().filter(|f| f.relation == "Z").collect();
    assert_eq!(zs.len(), 6); // |A| x |B|
    let pc = |p: &str, t: &str| {
        doc_hex(
            F_PATH_CLASS,
            &J::obj(vec![
                ("from", J::s("Z")),
                ("to", J::s(t)),
                ("arrows", J::Arr(vec![J::s(p)])),
            ]),
        )
    };
    let fam = zs
        .iter()
        .find(|f| {
            f.components
                .iter()
                .any(|c| c.member == ("A".to_string(), "a2".to_string()))
                && f.components
                    .iter()
                    .any(|c| c.member == ("B".to_string(), "b3".to_string()))
        })
        .unwrap();
    // Sorted by (obj, path_class digest, member.relation, member.key).
    let comp = |obj: &str, p: &str, t: &str, k: &str| {
        J::obj(vec![
            (
                "member",
                J::obj(vec![("relation", J::s(obj)), ("key", J::s(k))]),
            ),
            ("obj", J::s(obj)),
            ("path_class", J::s(&pc(p, t))),
        ])
    };
    let expect = doc_hex(
        F_PI_FAMILY_KEY,
        &J::Arr(vec![
            comp("A", "p1", "A2", "a2"),
            comp("B", "p2", "B2", "b3"),
        ]),
    );
    assert_eq!(fam.key, expect);
    // Duplicate coordinates invalidate a family.
    let c1 = Component {
        obj: "A".into(),
        path_class: "x".into(),
        path: vec![],
        member: ("A".into(), "a1".into()),
    };
    let mut c2 = c1.clone();
    c2.member = ("A".into(), "a2".into());
    assert_eq!(family_key(&[c1.clone(), c2]), None);
    // Order of the input list never matters.
    let mut c3 = c1.clone();
    c3.obj = "B".into();
    assert_eq!(family_key(&[c1.clone(), c3.clone()]), family_key(&[c3, c1]));
}

#[test]
fn pi_compatibility_filters_by_source_arrows_and_scalar_agreement() {
    // C: A -g-> B. D: Z -p1-> A2 -e-> B2 and Z -p2-> B2 (p2 not ~ p1;e).
    let c = sch(&["A", "B"], &[("A", "g", "B")], &[], &[]);
    let d = sch(
        &["A2", "B2", "Z"],
        &[("A2", "e", "B2"), ("Z", "p1", "A2"), ("Z", "p2", "B2")],
        &[],
        &[],
    );
    let f = mor(&[("A", "A2"), ("B", "B2")], &[("A", "g", &["e"])], &[]);
    let cm = checked(&c, &d, &f);
    let i = inst(&[
        ("A", "a1", &[("g", "b1")], &[]),
        ("A", "a2", &[("g", "b2")], &[]),
        ("B", "b1", &[], &[]),
        ("B", "b2", &[], &[]),
    ]);
    let r = pi_ok(&cm, &i);
    // Comma at Z: (A,[p1]), (B,[p1;e]), (B,[p2]); g forces x[B,p1;e] = g(x[A,p1]),
    // leaving |A| * |B| = 4 families.
    assert_eq!(r.families.iter().filter(|f| f.relation == "Z").count(), 4);
    // A2's comma: (A,[id]), (B,[e]) -> determined by a: 2 families.
    assert_eq!(r.families.iter().filter(|f| f.relation == "A2").count(), 2);

    // Scalar agreement: Z -p1,p2-> A2 with the D-scalar equation p1;n == p2;n.
    let c = sch(&["A"], &[], &[("A", "n", "Int")], &[]);
    let d = sch(
        &["A2", "Z"],
        &[("Z", "p1", "A2"), ("Z", "p2", "A2")],
        &[("A2", "n", "Int")],
        &[("Z", &["p1"], &["p2"], Some("n"))],
    );
    let f = mor(&[("A", "A2")], &[], &[("A", "n", &[], "n")]);
    let cm = checked(&c, &d, &f);
    let i = inst(&[
        ("A", "a1", &[], &[("n", "1")]),
        ("A", "a2", &[], &[("n", "2")]),
        ("A", "a3", &[], &[("n", "1")]),
    ]);
    let r = pi_ok(&cm, &i);
    // (a1,a1),(a1,a3),(a3,a1),(a3,a3),(a2,a2)
    assert_eq!(r.families.iter().filter(|f| f.relation == "Z").count(), 5);
}

#[test]
fn pi_budget_exhaustion_is_unfinished_never_a_prefix() {
    let (c, d, f) = span();
    let cm = checked(&c, &d, &f);
    let i = inst(&[
        ("A", "a1", &[], &[("n", "1")]),
        ("A", "a2", &[], &[("n", "2")]),
        ("B", "b1", &[], &[]),
        ("B", "b2", &[], &[]),
    ]);
    for (mf, mr, mw) in [
        (3u64, 1000u64, 1_000_000u64),
        (1000, 2, 1_000_000),
        (1000, 1000, 6),
    ] {
        let mut m = Meter {
            max_families: mf,
            ..Meter::default()
        };
        m.max_rows = mr;
        m.max_work = mw;
        match pi(&cm, &i, &mut m) {
            Ok(MapOutcome::Unfinished { .. }) | Err(Stop::Unfinished(_)) => {}
            other => panic!("expected Unfinished, got {other:?}"),
        }
    }
}

#[test]
fn sigma_and_delta_budget_exhaustion_is_unfinished() {
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let mut m = Meter {
        max_work: 2,
        ..Meter::default()
    };
    assert!(matches!(
        sigma(&cm, &parallel_instance(), &ctx(), &mut m),
        Err(Stop::Unfinished(_))
    ));
    let mut m = Meter {
        max_rows: 0,
        ..Meter::default()
    };
    let j = inst(&[("A2", "x", &[("h", "y")], &[]), ("B2", "y", &[], &[])]);
    assert!(matches!(
        delta_view(&cm, &j, &mut m).unwrap(),
        MapOutcome::Unfinished { .. }
    ));
}

// ====================================================== 5. adjunction checks

/// Exhaustive enumeration of all valid instances of a schema with at most
/// `max_rows` rows per object. Scalars range over a tiny pool.
fn all_instances(s: &Schema, max_rows: usize) -> Vec<Instance> {
    let objs: Vec<String> = s.objects.iter().cloned().collect();
    let mut sizes_all: Vec<Vec<usize>> = vec![vec![]];
    for _ in &objs {
        sizes_all = sizes_all
            .into_iter()
            .flat_map(|p| {
                (0..=max_rows).map(move |n| {
                    let mut q = p.clone();
                    q.push(n);
                    q
                })
            })
            .collect();
    }
    let pool = |sort: &str| -> Vec<String> {
        match sort {
            "Bool" => v(&["true", "false"]),
            "Int" => v(&["0", "1"]),
            _ => v(&["s", "t"]),
        }
    };
    let mut out = Vec::new();
    for sizes in sizes_all {
        let keys: Vec<(String, Vec<String>)> = objs
            .iter()
            .zip(&sizes)
            .map(|(o, n)| {
                (
                    o.clone(),
                    (0..*n)
                        .map(|i| format!("{}{i}", o.to_lowercase()))
                        .collect(),
                )
            })
            .collect();
        // Slots to fill: (obj, key, field, domain).
        let mut slots: Vec<(String, String, String, bool, Vec<String>)> = Vec::new();
        for (o, ks) in &keys {
            for k in ks {
                for (n, t) in s.arrows_from(o) {
                    let dom = keys
                        .iter()
                        .find(|(x, _)| x == t)
                        .map(|(_, k)| k.clone())
                        .unwrap();
                    slots.push((o.clone(), k.clone(), n.clone(), true, dom));
                }
                for (n, so) in s.attrs_of(o) {
                    slots.push((o.clone(), k.clone(), n.clone(), false, pool(so)));
                }
            }
        }
        let mut idx = vec![0usize; slots.len()];
        if slots.iter().any(|sl| sl.4.is_empty()) {
            continue;
        }
        loop {
            let mut i = Instance::default();
            for (o, ks) in &keys {
                i.rows.entry(o.clone()).or_default();
                for k in ks {
                    i.rows.get_mut(o).unwrap().insert(k.clone(), Row::default());
                }
            }
            for (sl, &n) in slots.iter().zip(&idx) {
                let row = i.rows.get_mut(&sl.0).unwrap().get_mut(&sl.1).unwrap();
                if sl.3 {
                    row.arrows.insert(sl.2.clone(), sl.4[n].clone());
                } else {
                    row.attrs.insert(sl.2.clone(), sl.4[n].clone());
                }
            }
            if validate_instance(s, &i, "$").is_ok() {
                out.push(i);
            }
            let mut k = slots.len();
            let mut wrapped = true;
            while k > 0 {
                k -= 1;
                idx[k] += 1;
                if idx[k] < slots[k].4.len() {
                    wrapped = false;
                    break;
                }
                idx[k] = 0;
            }
            if wrapped {
                break;
            }
        }
    }
    out
}

fn all_instances_complete(s: &Schema, max_rows: usize) -> Vec<Instance> {
    all_instances(s, max_rows)
}

/// Σ ⊣ Δ: Hom(ΣI, J) ≅ Hom(I, ΔJ), with the explicit unit-induced bijection
/// Φ(h) = h∘η and inverse Ψ(g)(e) = walk of the member path from g(member).
fn check_sigma_delta(cm: &CheckedMorphism, i: &Instance, js: &[Instance]) {
    let r = sig_ok(cm, i);
    let mut tested = 0;
    for j in js {
        let dj = delta_inst(cm, j);
        let left = homs(&cm.target, &r.instance, j, 100_000).unwrap();
        let right = homs(&cm.source, i, &dj, 100_000).unwrap();
        assert_eq!(left.len(), right.len(), "J = {j:?}");
        let mut images: BTreeSet<Hom> = BTreeSet::new();
        for h in &left {
            // Φ(h)(c,x) = h(class of (c,x,id)).
            let mut g = Hom::new();
            for c in &cm.source.objects {
                for x in i.keys(c) {
                    let cls = r
                        .classes
                        .iter()
                        .find(|k| {
                            k.relation == cm.obj(c)
                                && k.members.iter().any(|m| {
                                    m.source == (c.clone(), x.clone()) && m.path.is_empty()
                                })
                        })
                        .unwrap();
                    g.insert(
                        (c.clone(), x.clone()),
                        h[&(cls.relation.clone(), cls.key.clone())].clone(),
                    );
                }
            }
            assert!(right.contains(&g), "Φ(h) is not a hom I -> ΔJ");
            // Ψ(Φ(h)) = h.
            for k in &r.classes {
                let m = &k.members[0];
                let start = g[&m.source].clone();
                let end = if m.path.is_empty() {
                    start
                } else {
                    j.walk(&k.relation_src(cm, m), &start, &cm.target, &m.path)
                        .unwrap()
                        .last()
                        .unwrap()
                        .1
                        .clone()
                };
                assert_eq!(h[&(k.relation.clone(), k.key.clone())], end, "Ψ∘Φ != id");
            }
            images.insert(g);
        }
        // Φ is injective and onto Hom(I, ΔJ).
        assert_eq!(images.len(), left.len());
        assert_eq!(images, right.iter().cloned().collect::<BTreeSet<_>>());
        tested += 1;
    }
    assert!(tested > 0);
}

trait Origin {
    fn relation_src(&self, cm: &CheckedMorphism, m: &brix_csets_oracle::sigma::Member) -> String;
}

impl Origin for brix_csets_oracle::sigma::ClassInfo {
    fn relation_src(&self, cm: &CheckedMorphism, m: &brix_csets_oracle::sigma::Member) -> String {
        cm.obj(&m.source.0).to_owned()
    }
}

/// Δ ⊣ Π: Hom(ΔJ, I) ≅ Hom(J, ΠI), explicit Φ and Ψ.
fn check_delta_pi(cm: &CheckedMorphism, i: &Instance, js: &[Instance]) {
    let r = pi_ok(cm, i);
    let mut tested = 0;
    for j in js {
        let dj = delta_inst(cm, j);
        let left = homs(&cm.source, &dj, i, 100_000).unwrap();
        let right = homs(&cm.target, j, &r.instance, 100_000).unwrap();
        assert_eq!(left.len(), right.len(), "J = {j:?}");
        let mut images: BTreeSet<Hom> = BTreeSet::new();
        for h in &left {
            // Φ(h)(d,y) = the family whose component at (c,[p]) is h(walk p from y).
            let mut g = Hom::new();
            for d in &cm.target.objects {
                for y in j.keys(d) {
                    let mut comps = Vec::new();
                    for co in comma_of(cm, d) {
                        let (c, names, class) = co;
                        let end = if names.is_empty() {
                            y.clone()
                        } else {
                            j.walk(d, &y, &cm.target, &names)
                                .unwrap()
                                .last()
                                .unwrap()
                                .1
                                .clone()
                        };
                        let img = h[&(c.clone(), end)].clone();
                        comps.push(Component {
                            obj: c.clone(),
                            path_class: class,
                            path: names,
                            member: (c, img),
                        });
                    }
                    let key = family_key(&comps).unwrap();
                    assert!(r.instance.row(d, &key).is_some(), "Φ(h)(y) is not a family");
                    g.insert((d.clone(), y.clone()), key);
                }
            }
            assert!(right.contains(&g), "Φ(h) is not a hom J -> ΠI");
            // Ψ(Φ(h)) = h: component at the identity path of F(c).
            for ((d, y), key) in &g {
                let fam = r
                    .families
                    .iter()
                    .find(|f| f.relation == *d && f.key == *key)
                    .unwrap();
                for c in &cm.source.objects {
                    if cm.obj(c) == d {
                        let comp = fam
                            .components
                            .iter()
                            .find(|k| k.obj == *c && k.path.is_empty())
                            .unwrap();
                        assert_eq!(h[&(c.clone(), y.clone())], comp.member.1);
                    }
                }
            }
            images.insert(g);
        }
        assert_eq!(images.len(), left.len());
        assert_eq!(images, right.iter().cloned().collect::<BTreeSet<_>>());
        tested += 1;
    }
    assert!(tested > 0);
}

fn comma_of(cm: &CheckedMorphism, d: &str) -> Vec<(String, Vec<String>, String)> {
    let mut v = Vec::new();
    for c in &cm.source.objects {
        for r in cm.paths.reps() {
            if cm.paths.list[r].src == d && cm.paths.list[r].tgt == cm.obj(c) {
                v.push((
                    c.clone(),
                    cm.paths.list[r].names.clone(),
                    cm.paths.class_digest(r),
                ));
            }
        }
    }
    v
}

#[test]
fn natural_bijection_sigma_delta_on_parallel_arrows() {
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let js = all_instances_complete(&d, 2);
    assert!(js.len() == 11);
    for i in [
        parallel_instance(),
        inst(&[
            ("A", "a", &[("f", "b"), ("g", "b")], &[]),
            ("B", "b", &[], &[]),
        ]),
        inst(&[("B", "b", &[], &[])]),
        Instance::default(),
    ] {
        check_sigma_delta(&cm, &i, &js);
    }
}

#[test]
fn natural_bijection_sigma_delta_with_target_equation() {
    let d = sch(
        &["A", "B"],
        &[("A", "h1", "B"), ("A", "h2", "B")],
        &[],
        &[("A", &["h1"], &["h2"], None)],
    );
    let c = sch(&["A", "B"], &[("A", "u", "B")], &[], &[]);
    let f = mor(&[("A", "A"), ("B", "B")], &[("A", "u", &["h1"])], &[]);
    let cm = checked(&c, &d, &f);
    let js = all_instances_complete(&d, 2);
    check_sigma_delta(
        &cm,
        &inst(&[("A", "a", &[("u", "b")], &[]), ("B", "b", &[], &[])]),
        &js,
    );
}

#[test]
fn natural_bijection_sigma_delta_with_fixed_scalars() {
    let c = sch(&["A"], &[], &[("A", "b", "Bool")], &[]);
    let d = sch(&["A2"], &[], &[("A2", "flag", "Bool")], &[]);
    let f = mor(&[("A", "A2")], &[], &[("A", "b", &[], "flag")]);
    let cm = checked(&c, &d, &f);
    let js = all_instances_complete(&d, 2);
    check_sigma_delta(
        &cm,
        &inst(&[
            ("A", "x", &[], &[("b", "true")]),
            ("A", "y", &[], &[("b", "false")]),
        ]),
        &js,
    );
}

#[test]
fn natural_bijection_delta_pi_on_span_and_parallel() {
    let (c, d, f) = span();
    let cm = checked(&c, &d, &f);
    let js = all_instances_complete(&d, 2);
    assert!(js.len() > 20);
    for i in [
        inst(&[
            ("A", "a1", &[], &[("n", "0")]),
            ("A", "a2", &[], &[("n", "1")]),
            ("B", "b1", &[], &[]),
            ("B", "b2", &[], &[]),
        ]),
        inst(&[("A", "a1", &[], &[("n", "0")])]),
        Instance::default(),
    ] {
        check_delta_pi(&cm, &i, &js);
    }
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let js = all_instances_complete(&d, 2);
    check_delta_pi(&cm, &parallel_instance(), &js);
    check_delta_pi(&cm, &Instance::default(), &js);
}

#[test]
fn natural_bijection_delta_pi_with_path_images() {
    // C: A -g-> B mapped to the path e;e2 through an intermediate object.
    let c = sch(&["A", "B"], &[("A", "g", "B")], &[], &[]);
    let d = sch(
        &["A2", "M", "B2"],
        &[("A2", "e", "M"), ("M", "e2", "B2")],
        &[],
        &[],
    );
    let f = mor(
        &[("A", "A2"), ("B", "B2")],
        &[("A", "g", &["e", "e2"])],
        &[],
    );
    let cm = checked(&c, &d, &f);
    let js = all_instances_complete(&d, 2);
    check_delta_pi(
        &cm,
        &inst(&[
            ("A", "a1", &[("g", "b1")], &[]),
            ("A", "a2", &[("g", "b1")], &[]),
            ("B", "b1", &[], &[]),
        ]),
        &js,
    );
}

// ====================================================== 6. isomorphism tools

#[test]
fn isomorphism_and_canonical_form_agree_on_all_small_instances() {
    let (_, d, _) = parallel();
    let all = all_instances_complete(&d, 2);
    let forms: Vec<Vec<u8>> = all
        .iter()
        .map(|i| canonical_iso_form(&d, i).unwrap())
        .collect();
    for (x, ix) in all.iter().enumerate() {
        for (y, iy) in all.iter().enumerate() {
            let iso = isomorphic(&d, ix, iy).unwrap();
            assert_eq!(iso, forms[x] == forms[y], "{ix:?} vs {iy:?}");
        }
    }
    // Relabelling keeps the form.
    let a = inst(&[("A2", "p", &[("h", "q")], &[]), ("B2", "q", &[], &[])]);
    let b = inst(&[("A2", "zz", &[("h", "yy")], &[]), ("B2", "yy", &[], &[])]);
    assert_eq!(canonical_iso_form(&d, &a), canonical_iso_form(&d, &b));
    assert_eq!(isomorphic(&d, &a, &b), Some(true));
}

#[test]
fn sigma_and_pi_results_compare_up_to_isomorphism_not_keys() {
    // The same Σ under a different origin has different physical keys but is
    // isomorphic; a different instance is not.
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let i = parallel_instance();
    let r1 = sig_ok(&cm, &i);
    let other = Context {
        origin: "other".into(),
        morphism: "morphism-ref".into(),
    };
    let MapOutcome::Computed(r2) = sigma(&cm, &i, &other, &mut Meter::default()).unwrap() else {
        panic!()
    };
    assert_ne!(
        canon(&enc_instance(&r1.instance)),
        canon(&enc_instance(&r2.instance))
    );
    assert_eq!(isomorphic(&d, &r1.instance, &r2.instance), Some(true));
    assert_eq!(
        canonical_iso_form(&d, &r1.instance),
        canonical_iso_form(&d, &r2.instance)
    );
    let r3 = sig_ok(&cm, &inst(&[("B", "b1", &[], &[])]));
    assert_eq!(isomorphic(&d, &r1.instance, &r3.instance), Some(false));
}

// ====================================================== 7. JSON runner

fn req(op: &str, extra: &str) -> String {
    format!(
        r#"{{"op":"{op}","source_schema":{{"objects":["A","B"],"arrows":[{{"name":"f","source":"A","target":"B"}},{{"name":"g","source":"A","target":"B"}}],"attributes":[],"equations":[]}},"target_schema":{{"objects":["A2","B2"],"arrows":[{{"name":"h","source":"A2","target":"B2"}}],"attributes":[],"equations":[]}},"morphism":{{"objects":{{"A":"A2","B":"B2"}},"arrows":[{{"source":"A","arrow":"f","path":["h"]}},{{"source":"A","arrow":"g","path":["h"]}}],"attributes":[]}}{extra}}}"#
    )
}

fn run(text: &str) -> J {
    let out = run_request(text.as_bytes());
    // Output is canonical: parse then re-canonicalise gives identical bytes.
    let j = parse(&out, &Limits::BETA1).unwrap();
    assert_eq!(canon(&j), out);
    j
}

#[test]
fn json_runner_is_canonical_deterministic_and_strict() {
    let inst_json = r#","instance":{"rows":[{"object":"A","key":"a","arrows":{"f":"b1","g":"b2"},"attrs":{}},{"object":"B","key":"b1","arrows":{},"attrs":{}},{"object":"B","key":"b2","arrows":{},"attrs":{}}]},"context":{"origin":"pin-origin","morphism":"morphism-ref"}"#;
    let a = run_request(req("sigma", inst_json).as_bytes());
    let b = run_request(req("sigma", inst_json).as_bytes());
    assert_eq!(a, b);
    let j = run(&req("sigma", inst_json));
    assert_eq!(j.get("status"), Some(&J::s("Computed")));
    // Same key as the typed API.
    let (c, d, f) = parallel();
    let cm = checked(&c, &d, &f);
    let r = sig_ok(&cm, &parallel_instance());
    let bkey = &r.classes.iter().find(|c| c.relation == "B2").unwrap().key;
    assert!(String::from_utf8(a).unwrap().contains(bkey.as_str()));
    // check, delta, pi respond.
    assert_eq!(
        run(&req("check", "")).get("status"),
        Some(&J::s("Preserved"))
    );
    assert_eq!(
        run(&req("pi", inst_json)).get("status"),
        Some(&J::s("Computed"))
    );
    // Strictness: unknown field, duplicate key, missing instance.
    assert_eq!(
        run(&req("check", r#","bogus":1"#)).get("status"),
        Some(&J::s("Invalid"))
    );
    assert_eq!(
        run(r#"{"op":"check","op":"check"}"#).get("status"),
        Some(&J::s("Invalid"))
    );
    assert_eq!(run(&req("delta", "")).get("status"), Some(&J::s("Invalid")));
    // Budget in the request produces Unfinished, not a verdict.
    let tiny = r#","budget":{"max_paths":1}"#;
    assert_eq!(
        run(&req("check", tiny)).get("status"),
        Some(&J::s("Unfinished"))
    );
}
