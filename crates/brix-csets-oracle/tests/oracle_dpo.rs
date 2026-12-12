//! Oracle DPO: universal properties on small instances, and concrete rule
//! application with its refusal classes.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use brix_csets_oracle::dpo::*;
use brix_csets_oracle::model::{Row, Rule2};
use common::*;

// ---- structures and morphisms ------------------------------------------------

fn nid(r: &str, k: &str) -> NodeId {
    (s(r), s(k))
}

fn all_morphisms(a: &Structure, x: &Structure) -> Vec<BTreeMap<NodeId, NodeId>> {
    let nodes: Vec<&NodeId> = a.nodes.iter().collect();
    let mut out = Vec::new();
    let mut cur: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    fn go(
        i: usize,
        nodes: &[&NodeId],
        a: &Structure,
        x: &Structure,
        cur: &mut BTreeMap<NodeId, NodeId>,
        out: &mut Vec<BTreeMap<NodeId, NodeId>>,
    ) {
        if i == nodes.len() {
            if is_morphism(a, x, cur) {
                out.push(cur.clone());
            }
            return;
        }
        for cand in x.nodes.iter().filter(|c| c.0 == nodes[i].0) {
            cur.insert(nodes[i].clone(), cand.clone());
            go(i + 1, nodes, a, x, cur, out);
        }
        cur.remove(nodes[i]);
    }
    go(0, &nodes, a, x, &mut cur, &mut out);
    out
}

fn prime(n: &NodeId) -> NodeId {
    (n.0.clone(), format!("{}'", n.1))
}

/// `s` plus a primed disjoint copy of every node (and its cells).
fn doubled(s0: &Structure) -> Structure {
    let mut d = s0.clone();
    for n in &s0.nodes {
        d.nodes.insert(prime(n));
    }
    for ((n, f), v) in &s0.cells {
        let v2 = match v {
            CellVal::Attr(t) => CellVal::Attr(t.clone()),
            CellVal::Ref(t) => CellVal::Ref(prime(t)),
        };
        d.cells.insert((prime(n), f.clone()), v2);
    }
    d
}

fn union(a: &Structure, b: &Structure) -> Structure {
    let mut u = a.clone();
    u.nodes.extend(b.nodes.iter().cloned());
    for (k, v) in &b.cells {
        u.cells.entry(k.clone()).or_insert_with(|| v.clone());
    }
    u
}

/// Is the commuting square of inclusions `k <= a`, `k <= b`, `a <= p`,
/// `b <= p` a pushout? Checked by the universal property itself: for every
/// test object `x` of a pool and every compatible pair `(f: a->x, g: b->x)`
/// (agreeing on `k`) there is exactly one `h: p->x` extending both.
fn is_pushout(k: &Structure, a: &Structure, b: &Structure, p: &Structure) -> bool {
    // Cells are elements of a second sort whose identity a node map cannot
    // see; colimits in a presheaf category are computed sort by sort, so on
    // the cell sort the square must be a set-level pushout of inclusions:
    // union and intersection exactly.
    let keys = |x: &Structure| x.cells.keys().cloned().collect::<BTreeSet<_>>();
    let (ka, kb, kk, kp) = (keys(a), keys(b), keys(k), keys(p));
    if kp != ka.union(&kb).cloned().collect::<BTreeSet<_>>()
        || ka.intersection(&kb).cloned().collect::<BTreeSet<_>>() != kk
    {
        return false;
    }
    let mut pool: Vec<Structure> = vec![p.clone(), a.clone(), b.clone(), union(a, b), doubled(p)];
    // A twisted double: primed copy glued to the unprimed one along k only,
    // to expose any sharing of a non-k element.
    pool.retain(|x| x.dangling().is_none());
    for x in &pool {
        let mut fs = all_morphisms(a, x);
        let mut gs = all_morphisms(b, x);
        // Add the "primed on non-k" morphism of b into doubled objects.
        let twist: BTreeMap<NodeId, NodeId> = b
            .nodes
            .iter()
            .map(|n| {
                (
                    n.clone(),
                    if k.nodes.contains(n) {
                        n.clone()
                    } else {
                        prime(n)
                    },
                )
            })
            .collect();
        if is_morphism(b, x, &twist) && !gs.contains(&twist) {
            gs.push(twist);
        }
        fs.sort();
        for f in &fs {
            for g in &gs {
                if k.nodes.iter().any(|n| f[n] != g[n]) {
                    continue;
                }
                let hs: Vec<_> = all_morphisms(p, x)
                    .into_iter()
                    .filter(|h| {
                        a.nodes.iter().all(|n| h.get(n) == f.get(n))
                            && b.nodes.iter().all(|n| h.get(n) == g.get(n))
                    })
                    .collect();
                if hs.len() != 1 {
                    return false;
                }
            }
        }
    }
    true
}

// ---- generation of small closed structures -----------------------------------

fn schema() -> OSchema {
    OSchema::from_json(
        br#"{"relations":{"B":{"key_field":"id","attributes":{"n":"int"},"arrows":{}},
        "A":{"key_field":"id","attributes":{"n":"int"},"arrows":{"b":"B"}}},"equations":[],"gates":{}}"#,
    )
    .unwrap()
}

fn gen_g(rng: &mut Rng) -> Structure {
    let mut rows = GRows::new();
    let nb = 1 + rng.below(2);
    for i in 0..nb {
        rows.insert(
            nid("B", &format!("b{i}")),
            BTreeMap::from([(s("n"), format!("{}", rng.below(3)))]),
        );
    }
    for i in 0..(1 + rng.below(2)) {
        rows.insert(
            nid("A", &format!("a{i}")),
            BTreeMap::from([
                (s("n"), format!("{}", rng.below(3))),
                (s("b"), format!("b{}", rng.below(nb))),
            ]),
        );
    }
    Structure::from_rows(&schema(), &rows).unwrap()
}

/// A closed sub-structure of `g` containing `must` (nodes and cells).
fn gen_sub(rng: &mut Rng, g: &Structure, must: &Structure) -> Structure {
    loop {
        let mut sub = Structure {
            nodes: g
                .nodes
                .iter()
                .filter(|n| must.nodes.contains(*n) || rng.chance(1, 2))
                .cloned()
                .collect(),
            cells: BTreeMap::new(),
        };
        for (key, v) in &g.cells {
            if sub.nodes.contains(&key.0) && (must.cells.contains_key(key) || rng.chance(2, 3)) {
                sub.cells.insert(key.clone(), v.clone());
            }
        }
        if sub.dangling().is_none() && must.included_in(&sub) {
            return sub;
        }
    }
}

/// Every closed sub-structure `d` of `g` with `k <= d`.
fn closed_substructures(g: &Structure, k: &Structure) -> Vec<Structure> {
    let free_nodes: Vec<&NodeId> = g.nodes.iter().filter(|n| !k.nodes.contains(*n)).collect();
    let free_cells: Vec<_> = g
        .cells
        .iter()
        .filter(|(c, _)| !k.cells.contains_key(*c))
        .collect();
    let mut out = Vec::new();
    for nm in 0..(1u32 << free_nodes.len()) {
        let mut nodes = k.nodes.clone();
        for (i, n) in free_nodes.iter().enumerate() {
            if nm >> i & 1 == 1 {
                nodes.insert((*n).clone());
            }
        }
        for cm in 0..(1u32 << free_cells.len()) {
            let mut cells = k.cells.clone();
            for (i, (key, v)) in free_cells.iter().enumerate() {
                if cm >> i & 1 == 1 {
                    cells.insert((*key).clone(), (*v).clone());
                }
            }
            let d = Structure {
                nodes: nodes.clone(),
                cells,
            };
            if d.dangling().is_none() {
                out.push(d);
            }
        }
    }
    out
}

#[test]
fn oracle_dpo_universal_properties() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut existed, mut missing, mut glued, mut conflicts) = (0, 0, 0, 0);
    for case in 0..120 {
        let g = gen_g(&mut rng);
        let empty = Structure::default();
        let l = gen_sub(&mut rng, &g, &empty);
        let k = gen_sub(&mut rng, &l, &empty);
        // --- Pushout complement: exists iff closed; then unique.
        let candidates: Vec<Structure> = closed_substructures(&g, &k)
            .into_iter()
            .filter(|d| is_pushout(&k, &l, d, &g))
            .collect();
        match complement(&g, &l, &k) {
            Ok(d) => {
                existed += 1;
                assert!(
                    d.dangling().is_none(),
                    "case {case}: complement must be closed"
                );
                assert!(k.included_in(&d) && d.included_in(&g));
                assert_eq!(
                    candidates,
                    vec![d.clone()],
                    "case {case}: the complement must be the unique pushout complement"
                );
                // --- Gluing along K with a random R containing K.
                let mut r = k.clone();
                // fresh nodes (never in G) and cells, kept closed
                for i in 0..rng.below(3) {
                    let node = if rng.chance(1, 2) {
                        nid("B", &format!("nb{i}"))
                    } else {
                        nid("A", &format!("na{i}"))
                    };
                    r.nodes.insert(node.clone());
                    r.cells.insert(
                        (node.clone(), s("n")),
                        CellVal::Attr(format!("{}", rng.below(3))),
                    );
                    if node.0 == "A" {
                        let targets: Vec<&NodeId> = r.nodes.iter().filter(|x| x.0 == "B").collect();
                        if targets.is_empty() {
                            r.nodes.remove(&node);
                            r.cells.remove(&(node, s("n")));
                            continue;
                        }
                        let t = targets[rng.below(targets.len())].clone();
                        r.cells.insert((node, s("b")), CellVal::Ref(t));
                    }
                }
                // maybe add a cell on a K node that K does not carry (an update)
                for n in k.nodes.clone() {
                    if n.0 == "B" && !k.cells.contains_key(&(n.clone(), s("n"))) && rng.chance(2, 3)
                    {
                        r.cells
                            .insert((n, s("n")), CellVal::Attr(format!("{}", 5 + rng.below(2))));
                    }
                }
                if r.dangling().is_some() {
                    continue;
                }
                match glue(&d, &r) {
                    Ok(h) => {
                        glued += 1;
                        assert!(h.dangling().is_none(), "case {case}: glued result closed");
                        assert!(d.included_in(&h) && r.included_in(&h));
                        assert_eq!(
                            h.nodes,
                            d.nodes.union(&r.nodes).cloned().collect::<BTreeSet<_>>()
                        );
                        assert!(
                            is_pushout(&k, &d, &r, &h),
                            "case {case}: D +_K R is not a pushout"
                        );
                    }
                    Err(_) => {
                        conflicts += 1;
                        // No functional union exists: some slot has two values.
                        assert!(r
                            .cells
                            .iter()
                            .any(|(key, v)| d.cells.get(key).is_some_and(|o| o != v)));
                    }
                }
            }
            Err(_) => {
                missing += 1;
                assert!(
                    candidates.is_empty(),
                    "case {case}: dangling, yet a pushout complement exists"
                );
            }
        }
    }
    // The generator really exercised both branches.
    assert!(
        existed > 20 && missing > 5 && glued > 10,
        "{existed} {missing} {glued} {conflicts}"
    );
}

// ---- concrete rule application ------------------------------------------------

type Spec<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn rows_of(spec: &[Spec]) -> GRows {
    spec.iter()
        .map(|(r, k, f)| (nid(r, k), f.iter().map(|(a, b)| (s(a), s(b))).collect()))
        .collect()
}

fn rl(spec: &[Spec]) -> Vec<Row> {
    spec.iter()
        .map(|(r, k, f)| Row {
            relation: s(r),
            key: s(k),
            fields: f.iter().map(|(a, b)| (s(a), s(b))).collect(),
        })
        .collect()
}

#[test]
fn concrete_rule_application_and_refusal_classes() {
    let sch = schema();
    let g = rows_of(&[
        ("B", "b0", &[("n", "1")]),
        ("B", "b1", &[("n", "2")]),
        ("A", "a0", &[("n", "7"), ("b", "b0")]),
    ]);
    // Update an attribute of b1: K omits n.
    let upd = Rule2 {
        left: rl(&[("B", "b1", &[("n", "2")])]),
        interface: rl(&[("B", "b1", &[])]),
        right: rl(&[("B", "b1", &[("n", "9")])]),
    };
    let out = apply(&sch, &g, &upd).unwrap();
    assert_eq!(out[&nid("B", "b1")][&s("n")], "9");
    assert_eq!(out.len(), 3);
    // Delete the leaf a0 (with its context b0 preserved) and add a new A.
    let del = Rule2 {
        left: rl(&[
            ("A", "a0", &[("n", "7"), ("b", "b0")]),
            ("B", "b0", &[("n", "1")]),
        ]),
        interface: rl(&[("B", "b0", &[("n", "1")])]),
        right: rl(&[
            ("B", "b0", &[("n", "1")]),
            ("A", "a1", &[("n", "3"), ("b", "b0")]),
        ]),
    };
    let out = apply(&sch, &g, &del).unwrap();
    assert!(!out.contains_key(&nid("A", "a0")) && out.contains_key(&nid("A", "a1")));
    // Dangling: delete b0 while a0 still points at it.
    let dangling = Rule2 {
        left: rl(&[("B", "b0", &[("n", "1")])]),
        interface: vec![],
        right: vec![],
    };
    assert_eq!(apply(&sch, &g, &dangling), Err(Refusal::ComplementDangling));
    // Left mismatch, key occupied, interface problems.
    let mismatch = Rule2 {
        left: rl(&[("B", "b1", &[("n", "3")])]),
        interface: vec![],
        right: vec![],
    };
    assert_eq!(
        apply(&sch, &g, &mismatch),
        Err(Refusal::LeftMismatch(nid("B", "b1")))
    );
    let occupied = Rule2 {
        left: vec![],
        interface: vec![],
        right: rl(&[("B", "b1", &[("n", "5")])]),
    };
    assert_eq!(
        apply(&sch, &g, &occupied),
        Err(Refusal::KeyOccupied(nid("B", "b1")))
    );
    let arrow_missing = Rule2 {
        left: rl(&[
            ("A", "a0", &[("n", "7"), ("b", "b0")]),
            ("B", "b0", &[("n", "1")]),
        ]),
        interface: rl(&[("A", "a0", &[("n", "7")]), ("B", "b0", &[("n", "1")])]),
        right: rl(&[
            ("A", "a0", &[("n", "8"), ("b", "b0")]),
            ("B", "b0", &[("n", "1")]),
        ]),
    };
    assert_eq!(
        apply(&sch, &g, &arrow_missing),
        Err(Refusal::InterfaceInvalid)
    );
    // A freed key may not be reused in the same step.
    let reuse = Rule2 {
        left: rl(&[("B", "b1", &[("n", "2")])]),
        interface: vec![],
        right: rl(&[("B", "b1", &[("n", "2")])]),
    };
    assert_eq!(
        apply(&sch, &g, &reuse),
        Err(Refusal::KeyOccupied(nid("B", "b1")))
    );
    // An ill-typed addition fails at the fragment.
    let bad_type = Rule2 {
        left: vec![],
        interface: vec![],
        right: rl(&[("B", "b9", &[("n", "x")])]),
    };
    assert_eq!(apply(&sch, &g, &bad_type), Err(Refusal::FragmentInvalid));
}
