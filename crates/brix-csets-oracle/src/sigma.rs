//! Σ_F, the left Kan extension, by explicit equivalence closure (contract F7,
//! ruling C-14, disposition V-6).
//!
//! Method (deliberately not a chase): the free image is presented as the set
//! of *terms* `(c, x, [p])` for each source element `x` of `c` and each class
//! `[p]` of target paths `p : F(c) -> d`. Naturality generates the
//! identifications `(c, x, [F(f);p']) ~ (c', I(f)(x), [p'])` for every source
//! arrow `f : c -> c'`; the target congruence is already inside the path
//! classes. A union-find over terms gives the entity elements of `ΣI(d)`; a
//! second union-find over *scalar slots* `(c, x, [p;alpha])` with rigid
//! constants (source attribute values) gives the scalar side. This is the
//! colimit formula `ΣI(d) = colim_{(F↓d)} I` of Spivak, *Functorial Data
//! Migration*, §4, and CQL's Carmody–Walters left-Kan (`SigmaLeftKanAlgebra`)
//! rather than the collage chase (Catlab `SigmaMigrationFunctor`).
//!
//! Scalars (V-6): every scalar slot of every element must be fixed by a
//! source constant through naturality and the target equations, otherwise
//! the result is `Unsupported`. Two different constants in one slot class is
//! a witnessed conflict (`Contradicted`).
//!
//! Keys (C-14) are allocated only after the quotient: an original key is
//! reserved only for a class with exactly one distinct candidate key that no
//! other class of the same relation claims; otherwise the key is the full
//! lowercase Doc digest under `brix.world.sigma-class-key@1`.

use std::collections::{BTreeMap, BTreeSet};

use crate::json::J;
use crate::morphism::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub source: (String, String),
    pub path: Vec<String>,
    pub path_class: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassInfo {
    pub relation: String,
    pub key: String,
    /// True if the key is the reserved original key, false if a class digest.
    pub reserved: bool,
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Generator {
    pub source: (String, String),
    pub into_relation: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigmaResult {
    pub instance: Instance,
    pub classes: Vec<ClassInfo>,
    pub generators: Vec<Generator>,
}

/// `brix.world.sigma-generator@1` name of the image generator of a source row.
pub fn generator_name(ctx: &Context, source: &(String, String), into: &str) -> String {
    doc_hex(
        F_SIGMA_GENERATOR,
        &J::obj(vec![
            ("origin", ctx.origin.clone()),
            ("morphism", ctx.morphism.clone()),
            ("source", enc_id(&source.0, &source.1)),
            ("into_relation", J::s(into)),
        ]),
    )
}

/// `brix.world.sigma-class-key@1` digest over `{origin, morphism, relation,
/// members}` with `members` sorted by `(relation, key, path_class)`.
pub fn class_key_digest(ctx: &Context, relation: &str, members: &[Member]) -> String {
    let mut ms: Vec<&Member> = members.iter().collect();
    ms.sort_by(|a, b| (&a.source, &a.path_class).cmp(&(&b.source, &b.path_class)));
    let arr = ms
        .iter()
        .map(|m| {
            J::obj(vec![
                ("path_class", J::s(&m.path_class)),
                ("source", enc_id(&m.source.0, &m.source.1)),
            ])
        })
        .collect();
    doc_hex(
        F_SIGMA_CLASS_KEY,
        &J::obj(vec![
            ("origin", ctx.origin.clone()),
            ("morphism", ctx.morphism.clone()),
            ("relation", J::s(relation)),
            ("members", J::Arr(arr)),
        ]),
    )
}

type Term = (String, String, usize);
type Slot = (String, String, (usize, String));

struct Uf {
    p: Vec<usize>,
}

impl Uf {
    fn new() -> Uf {
        Uf { p: Vec::new() }
    }
    fn make(&mut self) -> usize {
        self.p.push(self.p.len());
        self.p.len() - 1
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.p[x] != x {
            self.p[x] = self.p[self.p[x]];
            x = self.p[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.p[rb.max(ra)] = ra.min(rb);
        }
    }
}

pub fn sigma(
    f: &CheckedMorphism,
    i: &Instance,
    ctx: &Context,
    m: &mut Meter,
) -> Result<MapOutcome<SigmaResult>, Stop> {
    validate_instance(&f.source, i, "$.instance")?;
    let ps = &f.paths;
    let mut reps_from: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for r in ps.reps() {
        reps_from.entry(ps.list[r].src.clone()).or_default().push(r);
    }

    // ---- terms --------------------------------------------------------
    let mut tuf = Uf::new();
    let mut term_ix: BTreeMap<Term, usize> = BTreeMap::new();
    for c in &f.source.objects {
        let dc = f.obj(c);
        for x in i.keys(c) {
            for &p in reps_from.get(dc).map(Vec::as_slice).unwrap_or(&[]) {
                m.charge(1)?;
                let id = tuf.make();
                term_ix.insert((c.clone(), x.clone(), p), id);
            }
        }
    }
    // Naturality identifications and scalar slots, in one pass.
    let mut suf = Uf::new();
    let mut slot_ix: BTreeMap<Slot, usize> = BTreeMap::new();
    let mut const_ix: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut slot =
        |suf: &mut Uf, k: Slot| -> usize { *slot_ix.entry(k).or_insert_with(|| suf.make()) };
    for ((c, fname), c2) in &f.source.arrows {
        let ff = &f.morphism.arrows[&(c.clone(), fname.clone())];
        let (dc, dc2) = (f.obj(c).to_owned(), f.obj(c2).to_owned());
        for x in i.keys(c) {
            let y = i
                .row(c, &x)
                .and_then(|r| r.arrows.get(fname))
                .cloned()
                .ok_or_else(|| bad("$.instance", "missing arrow field"))?;
            for &p2 in reps_from.get(&dc2).map(Vec::as_slice).unwrap_or(&[]) {
                m.charge(1)?;
                let mut names = ff.clone();
                names.extend(ps.list[p2].names.iter().cloned());
                let cls = ps
                    .class_of(&dc, &names)
                    .ok_or_else(|| bad("$", "internal: path missing"))?;
                let (Some(&a), Some(&b)) = (
                    term_ix.get(&(c.clone(), x.clone(), cls)),
                    term_ix.get(&(c2.clone(), y.clone(), p2)),
                ) else {
                    return Err(bad("$", "internal: term missing"));
                };
                tuf.union(a, b);
                // Scalar naturality for every attribute at the path's end.
                let end = ps.list[p2].tgt.clone();
                let attrs: Vec<String> = f.target.attrs_of(&end).map(|(n, _)| n.clone()).collect();
                for al in attrs {
                    let ia = ps.item_class(
                        ps.lookup(&dc, &names)
                            .ok_or_else(|| bad("$", "internal: path missing"))?,
                        &al,
                    );
                    let ib = ps.item_class(p2, &al);
                    let sa = slot(&mut suf, (c.clone(), x.clone(), ia));
                    let sb = slot(&mut suf, (c2.clone(), y.clone(), ib));
                    suf.union(sa, sb);
                }
            }
        }
    }
    // Rigid constants from source attributes.
    for (c, a) in f.source.attrs.keys() {
        let am = &f.morphism.attributes[&(c.clone(), a.clone())];
        let dc = f.obj(c).to_owned();
        let end = f
            .target
            .path_target(&dc, &am.path)
            .ok_or_else(|| bad("$", "internal: attribute path"))?;
        let sort = f.target.attrs[&(end, am.terminal_attr.clone())].clone();
        let pidx = ps
            .lookup(&dc, &am.path)
            .ok_or_else(|| bad("$", "internal: path missing"))?;
        for x in i.keys(c) {
            m.charge(1)?;
            let v = i
                .row(c, &x)
                .and_then(|r| r.attrs.get(a))
                .cloned()
                .ok_or_else(|| bad("$.instance", "missing attribute"))?;
            let item = ps.item_class(pidx, &am.terminal_attr);
            let s = slot(&mut suf, (c.clone(), x.clone(), item));
            let cn = *const_ix
                .entry((sort.clone(), v))
                .or_insert_with(|| suf.make());
            suf.union(s, cn);
        }
    }

    // ---- scalar conflicts (witnessed) ---------------------------------
    let mut consts_of: BTreeMap<usize, BTreeSet<(String, String)>> = BTreeMap::new();
    for ((sort, v), &n) in &const_ix {
        let r = suf.find(n);
        consts_of
            .entry(r)
            .or_default()
            .insert((sort.clone(), v.clone()));
    }
    if let Some((_, set)) = consts_of.iter().find(|(_, s)| s.len() > 1) {
        let vals: Vec<String> = set.iter().map(|(s, v)| format!("{s}:{v}")).collect();
        return Ok(MapOutcome::Contradicted {
            kind: "ScalarConflict".into(),
            detail: vals.join(" != "),
        });
    }

    // ---- elements -----------------------------------------------------
    let mut classes: BTreeMap<usize, Vec<Term>> = BTreeMap::new();
    for (t, &id) in &term_ix {
        let r = tuf.find(id);
        classes.entry(r).or_default().push(t.clone());
    }
    // (relation, class root) listing, deterministic by least member.
    let mut by_rel: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (&r, ts) in &classes {
        let d = ps.list[ts[0].2].tgt.clone();
        by_rel.entry(d).or_default().push(r);
    }
    // Scalars: every attribute of every element must be fixed.
    let mut fixed: BTreeMap<(usize, String), (String, String)> = BTreeMap::new();
    for (d, roots) in &by_rel {
        for &r in roots {
            let (c, x, p) = classes[&r][0].clone();
            for (al, _) in f.target.attrs_of(d) {
                let item = ps.item_class(p, al);
                let s = slot(&mut suf, (c.clone(), x.clone(), item));
                let root = suf.find(s);
                match consts_of.get(&root).and_then(|s| s.iter().next()) {
                    Some(v) => {
                        fixed.insert((r, al.clone()), v.clone());
                    }
                    None => {
                        return Ok(MapOutcome::Unsupported {
                            reason: format!(
                                "scalar {d}.{al} is not fixed by the source data or the target equations"
                            ),
                            object: d.clone(),
                        })
                    }
                }
            }
        }
    }
    if by_rel.values().map(Vec::len).sum::<usize>() as u64 > m.max_rows {
        return Ok(MapOutcome::Unfinished {
            reason: "row budget exhausted".into(),
        });
    }

    // ---- keys, after the quotient -------------------------------------
    let mut infos: BTreeMap<usize, ClassInfo> = BTreeMap::new();
    for (d, roots) in &by_rel {
        let cands: Vec<(usize, BTreeSet<String>)> = roots
            .iter()
            .map(|r| {
                // Candidate keys: the keys of the class's identity-path members, i.e. source rows
                // that land in `d` themselves. Path images of other rows are not candidates
                // (DISAGREEMENT 4).
                let ids: BTreeSet<String> = classes[r]
                    .iter()
                    .filter(|t| ps.list[t.2].names.is_empty())
                    .map(|t| t.1.clone())
                    .collect();
                (*r, ids)
            })
            .collect();
        for (r, cs) in &cands {
            let mut members: Vec<Member> = classes[r]
                .iter()
                .map(|(c, x, p)| Member {
                    source: (c.clone(), x.clone()),
                    path: ps.list[*p].names.clone(),
                    path_class: ps.class_digest(*p),
                })
                .collect();
            members.sort_by(|a, b| (&a.source, &a.path_class).cmp(&(&b.source, &b.path_class)));
            let single = if cs.len() == 1 {
                cs.iter().next()
            } else {
                None
            };
            let (key, reserved) = match single {
                Some(k) if !cands.iter().any(|(r2, c2)| r2 != r && c2.contains(k)) => {
                    (k.clone(), true)
                }
                _ => (class_key_digest(ctx, d, &members), false),
            };
            infos.insert(
                *r,
                ClassInfo {
                    relation: d.clone(),
                    key,
                    reserved,
                    members,
                },
            );
        }
        // Preflight: surviving keys of one relation must be distinct.
        let mut seen = BTreeSet::new();
        for r in roots {
            if !seen.insert(infos[r].key.clone()) {
                return Ok(MapOutcome::Contradicted {
                    kind: "MaterializationConflict".into(),
                    detail: format!("two classes of {d} resolve to key {}", infos[r].key),
                });
            }
        }
    }

    // ---- rows ---------------------------------------------------------
    let mut out = Instance::default();
    for d in &f.target.objects {
        out.rows.entry(d.clone()).or_default();
    }
    for (d, roots) in &by_rel {
        for &r in roots {
            let (c, x, p) = classes[&r][0].clone();
            let mut row = Row::default();
            for (a, _) in f.target.arrows_from(d) {
                let mut names = ps.list[p].names.clone();
                names.push(a.clone());
                let q = ps
                    .class_of(&ps.list[p].src, &names)
                    .ok_or_else(|| bad("$", "internal: path missing"))?;
                let t = term_ix
                    .get(&(c.clone(), x.clone(), q))
                    .copied()
                    .ok_or_else(|| bad("$", "internal: term missing"))?;
                let root = tuf.find(t);
                row.arrows.insert(a.clone(), infos[&root].key.clone());
            }
            for (al, _) in f.target.attrs_of(d) {
                row.attrs
                    .insert(al.clone(), fixed[&(r, al.clone())].1.clone());
            }
            out.rows
                .entry(d.clone())
                .or_default()
                .insert(infos[&r].key.clone(), row);
        }
    }
    validate_instance(&f.target, &out, "$.sigma")
        .map_err(|e| bad("$.sigma", format!("oracle self-check failed: {e}")))?;

    let mut generators = Vec::new();
    for c in &f.source.objects {
        for x in i.keys(c) {
            let src = (c.clone(), x);
            generators.push(Generator {
                name: generator_name(ctx, &src, f.obj(c)),
                into_relation: f.obj(c).to_owned(),
                source: src,
            });
        }
    }
    let mut classes_out: Vec<ClassInfo> = infos.into_values().collect();
    classes_out.sort_by(|a, b| (&a.relation, &a.key).cmp(&(&b.relation, &b.key)));
    Ok(MapOutcome::Computed(SigmaResult {
        instance: out,
        classes: classes_out,
        generators,
    }))
}

pub fn enc_sigma(s: &SigmaResult) -> Vec<(&'static str, J)> {
    let classes = s
        .classes
        .iter()
        .map(|c| {
            J::obj(vec![
                ("relation", J::s(&c.relation)),
                ("key", J::s(&c.key)),
                ("reserved", J::Bool(c.reserved)),
                (
                    "members",
                    J::Arr(
                        c.members
                            .iter()
                            .map(|m| {
                                J::obj(vec![
                                    ("source", enc_id(&m.source.0, &m.source.1)),
                                    ("path", path_json(&m.path)),
                                    ("path_class", J::s(&m.path_class)),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    let gens = s
        .generators
        .iter()
        .map(|g| {
            J::obj(vec![
                ("source", enc_id(&g.source.0, &g.source.1)),
                ("into_relation", J::s(&g.into_relation)),
                ("name", J::s(&g.name)),
            ])
        })
        .collect();
    vec![
        ("instance", enc_instance(&s.instance)),
        ("classes", J::Arr(classes)),
        ("generators", J::Arr(gens)),
    ]
}

pub fn sigma_json(
    f: &CheckedMorphism,
    i: &Instance,
    ctx: &Context,
    m: &mut Meter,
) -> Result<J, Stop> {
    Ok(enc_outcome(&sigma(f, i, ctx, m)?, enc_sigma))
}
