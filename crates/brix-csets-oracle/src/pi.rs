//! Π_F, the right Kan extension, by brute-force enumeration of compatible
//! families over the comma category `d↓F` (contract F7, ruling C-14).
//!
//! Method (deliberately not a constructive limit): for each target object `d`
//! the comma objects are the pairs `(c, [p])` with `p : d -> F(c)` a class of
//! target paths. A candidate family is *any* choice of one source row per
//! comma object (the full product of carriers); the family is kept iff for
//! every source arrow `f : c -> c'` and comma object `(c,[p])` the chosen row
//! `x` satisfies `I(f)(x) = x[c', [p;F(f)]]`, and every scalar item reached
//! by two components agrees (C-14). An empty comma gives the empty product,
//! hence exactly one (empty) family; an empty carrier gives zero families.
//! This is the limit formula `ΠI(d) = lim_{(d↓F)} I` of Spivak, *Functorial
//! Data Migration*, §4 / CQL `InstExpPi` (via `QueryExpDeltaCoEval`).
//!
//! The product size is checked against the family budget before any
//! enumeration; a shortfall is `Unfinished`, never a truncated result.

use std::collections::{BTreeMap, BTreeSet};

use crate::json::J;
use crate::morphism::*;

/// One coordinate of a family: comma object `(obj, path_class)` and member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub obj: String,
    /// Hex Doc digest of the path class.
    pub path_class: String,
    pub path: Vec<String>,
    pub member: (String, String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FamilyInfo {
    pub relation: String,
    pub key: String,
    pub components: Vec<Component>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiResult {
    pub instance: Instance,
    pub families: Vec<FamilyInfo>,
}

fn comp_cmp(a: &Component, b: &Component) -> std::cmp::Ordering {
    (&a.obj, &a.path_class, &a.member.0, &a.member.1).cmp(&(
        &b.obj,
        &b.path_class,
        &b.member.0,
        &b.member.1,
    ))
}

/// `brix.world.pi-family-key@1` of a component list. Components are sorted by
/// `(obj, path_class digest, member.relation, member.key)` first; a duplicate
/// `(obj, path_class)` coordinate invalidates the family (`None`).
pub fn family_key(components: &[Component]) -> Option<String> {
    let mut cs: Vec<&Component> = components.iter().collect();
    cs.sort_by(|a, b| comp_cmp(a, b));
    for w in cs.windows(2) {
        if w[0].obj == w[1].obj && w[0].path_class == w[1].path_class {
            return None;
        }
    }
    let arr = cs
        .iter()
        .map(|c| {
            J::obj(vec![
                ("member", enc_id(&c.member.0, &c.member.1)),
                ("obj", J::s(&c.obj)),
                ("path_class", J::s(&c.path_class)),
            ])
        })
        .collect();
    Some(doc_hex(F_PI_FAMILY_KEY, &J::Arr(arr)))
}

struct Coord {
    c: String,
    rep: usize,
}

pub fn pi(f: &CheckedMorphism, i: &Instance, m: &mut Meter) -> Result<MapOutcome<PiResult>, Stop> {
    validate_instance(&f.source, i, "$.instance")?;
    let ps = &f.paths;
    let reps = ps.reps();
    // Comma objects per target object, ordered by (source object, path names).
    let mut comma: BTreeMap<String, Vec<Coord>> = BTreeMap::new();
    for d in &f.target.objects {
        let mut v: Vec<Coord> = Vec::new();
        for c in &f.source.objects {
            for &r in &reps {
                if ps.list[r].src == *d && ps.list[r].tgt == f.obj(c) {
                    v.push(Coord {
                        c: c.clone(),
                        rep: r,
                    });
                }
            }
        }
        v.sort_by(|a, b| (&a.c, &ps.list[a.rep].names).cmp(&(&b.c, &ps.list[b.rep].names)));
        comma.insert(d.clone(), v);
    }
    // Scalar determination is a property of the comma category, checked first.
    // item class of component attribute a' at (c,[p]).
    let mut item_of: BTreeMap<(String, usize, String), (usize, String)> = BTreeMap::new();
    for (d, coords) in &comma {
        for co in coords {
            for (s, a) in f.source.attrs.keys() {
                if *s != co.c {
                    continue;
                }
                let am = &f.morphism.attributes[&(s.clone(), a.clone())];
                let mut names = ps.list[co.rep].names.clone();
                names.extend(am.path.iter().cloned());
                let p = ps
                    .lookup(d, &names)
                    .ok_or_else(|| bad("$", "internal: path missing"))?;
                item_of.insert(
                    (co.c.clone(), co.rep, a.clone()),
                    ps.item_class(p, &am.terminal_attr),
                );
            }
        }
    }
    for (d, coords) in &comma {
        for (al, _) in f.target.attrs_of(d) {
            let id = ps
                .lookup(d, &[])
                .ok_or_else(|| bad("$", "internal: identity path"))?;
            let want = ps.item_class(id, al);
            let determined = coords.iter().any(|co| {
                f.source
                    .attrs_of(&co.c)
                    .any(|(a, _)| item_of.get(&(co.c.clone(), co.rep, a.clone())) == Some(&want))
            });
            if !determined {
                return Ok(MapOutcome::Unsupported {
                    reason: format!("scalar {d}.{al} is not determined by any component"),
                    object: d.clone(),
                });
            }
        }
    }

    // ---- brute-force enumeration --------------------------------------
    let mut all: BTreeMap<String, Vec<FamilyInfo>> = BTreeMap::new();
    let mut total_rows: u64 = 0;
    for (d, coords) in &comma {
        let carriers: Vec<Vec<String>> = coords.iter().map(|co| i.keys(&co.c)).collect();
        let mut size: u64 = 1;
        for c in &carriers {
            size = size.saturating_mul(c.len() as u64);
        }
        if size > m.max_families {
            return Ok(MapOutcome::Unfinished {
                reason: format!(
                    "family enumeration for {d} exceeds {} candidates",
                    m.max_families
                ),
            });
        }
        let coord_ix: BTreeMap<(String, usize), usize> = coords
            .iter()
            .enumerate()
            .map(|(k, co)| ((co.c.clone(), co.rep), k))
            .collect();
        let mut fams: Vec<FamilyInfo> = Vec::new();
        if size > 0 {
            let mut odo = vec![0usize; coords.len()];
            'outer: loop {
                m.charge(1 + coords.len() as u64)?;
                if compatible(f, i, ps, d, coords, &coord_ix, &carriers, &odo, &item_of) {
                    let comps: Vec<Component> = coords
                        .iter()
                        .enumerate()
                        .map(|(k, co)| Component {
                            obj: co.c.clone(),
                            path_class: ps.class_digest(co.rep),
                            path: ps.list[co.rep].names.clone(),
                            member: (co.c.clone(), carriers[k][odo[k]].clone()),
                        })
                        .collect();
                    let key = family_key(&comps)
                        .ok_or_else(|| bad("$", "internal: duplicate component coordinate"))?;
                    let mut comps = comps;
                    comps.sort_by(comp_cmp);
                    fams.push(FamilyInfo {
                        relation: d.clone(),
                        key,
                        components: comps,
                    });
                    total_rows += 1;
                    if total_rows > m.max_rows {
                        return Ok(MapOutcome::Unfinished {
                            reason: "row budget exhausted".into(),
                        });
                    }
                }
                // advance odometer
                let mut k = coords.len();
                loop {
                    if k == 0 {
                        break 'outer;
                    }
                    k -= 1;
                    odo[k] += 1;
                    if odo[k] < carriers[k].len() {
                        break;
                    }
                    odo[k] = 0;
                    if k == 0 {
                        break 'outer;
                    }
                }
            }
        }
        fams.sort_by(|a, b| a.key.cmp(&b.key));
        all.insert(d.clone(), fams);
    }

    // ---- rows: attributes and arrows by restriction -------------------
    let mut out = Instance::default();
    for d in &f.target.objects {
        out.rows.entry(d.clone()).or_default();
    }
    let mut families_out = Vec::new();
    for (d, fams) in &all {
        let coords = &comma[d];
        for fam in fams {
            let by_coord: BTreeMap<(String, String), &Component> = fam
                .components
                .iter()
                .map(|c| ((c.obj.clone(), c.path_class.clone()), c))
                .collect();
            let mut row = Row::default();
            for (a, d2) in f.target.arrows_from(d) {
                // Restrict to the comma category of d2 along a.
                let mut sub = Vec::new();
                for co2 in &comma[d2] {
                    let mut names = vec![a.clone()];
                    names.extend(ps.list[co2.rep].names.iter().cloned());
                    let q = ps
                        .class_of(d, &names)
                        .ok_or_else(|| bad("$", "internal: path missing"))?;
                    let base = by_coord
                        .get(&(co2.c.clone(), ps.class_digest(q)))
                        .ok_or_else(|| bad("$", "internal: restriction coordinate missing"))?;
                    sub.push(Component {
                        obj: co2.c.clone(),
                        path_class: ps.class_digest(co2.rep),
                        path: ps.list[co2.rep].names.clone(),
                        member: base.member.clone(),
                    });
                }
                let key = family_key(&sub)
                    .ok_or_else(|| bad("$", "internal: duplicate restricted coordinate"))?;
                if !all[d2].iter().any(|x| x.key == key) {
                    return Err(bad(
                        "$",
                        "oracle self-check failed: restriction is not a family",
                    ));
                }
                row.arrows.insert(a.clone(), key);
            }
            for (al, _) in f.target.attrs_of(d) {
                let id = ps
                    .lookup(d, &[])
                    .ok_or_else(|| bad("$", "internal: identity path"))?;
                let want = ps.item_class(id, al);
                let mut val: Option<String> = None;
                for co in coords {
                    for (a, _) in f.source.attrs_of(&co.c) {
                        if item_of.get(&(co.c.clone(), co.rep, a.clone())) == Some(&want) {
                            let comp = by_coord
                                .get(&(co.c.clone(), ps.class_digest(co.rep)))
                                .ok_or_else(|| bad("$", "internal: coordinate missing"))?;
                            let v = i
                                .row(&comp.member.0, &comp.member.1)
                                .and_then(|r| r.attrs.get(a))
                                .cloned()
                                .ok_or_else(|| bad("$", "internal: attribute missing"))?;
                            match &val {
                                None => val = Some(v),
                                Some(old) if *old == v => {}
                                Some(_) => {
                                    return Err(bad(
                                        "$",
                                        "oracle self-check failed: incompatible family",
                                    ))
                                }
                            }
                        }
                    }
                }
                row.attrs.insert(
                    al.clone(),
                    val.ok_or_else(|| bad("$", "internal: undetermined scalar"))?,
                );
            }
            out.rows
                .entry(d.clone())
                .or_default()
                .insert(fam.key.clone(), row);
            families_out.push(fam.clone());
        }
    }
    validate_instance(&f.target, &out, "$.pi")
        .map_err(|e| bad("$.pi", format!("oracle self-check failed: {e}")))?;
    families_out.sort_by(|a, b| (&a.relation, &a.key).cmp(&(&b.relation, &b.key)));
    Ok(MapOutcome::Computed(PiResult {
        instance: out,
        families: families_out,
    }))
}

#[allow(clippy::too_many_arguments)]
fn compatible(
    f: &CheckedMorphism,
    i: &Instance,
    ps: &Paths,
    d: &str,
    coords: &[Coord],
    coord_ix: &BTreeMap<(String, usize), usize>,
    carriers: &[Vec<String>],
    odo: &[usize],
    item_of: &BTreeMap<(String, usize, String), (usize, String)>,
) -> bool {
    // Arrow compatibility: I(f)(x[c,p]) = x[c', p;F(f)].
    for (k, co) in coords.iter().enumerate() {
        let x = &carriers[k][odo[k]];
        for ((s, fname), c2) in &f.source.arrows {
            if *s != co.c {
                continue;
            }
            let mut names = ps.list[co.rep].names.clone();
            names.extend(
                f.morphism.arrows[&(s.clone(), fname.clone())]
                    .iter()
                    .cloned(),
            );
            let Some(q) = ps.class_of(d, &names) else {
                return false;
            };
            let Some(&k2) = coord_ix.get(&(c2.clone(), q)) else {
                return false;
            };
            let y = &carriers[k2][odo[k2]];
            let got = i.row(&co.c, x).and_then(|r| r.arrows.get(fname));
            if got != Some(y) {
                return false;
            }
        }
    }
    // Scalar items reached twice must agree.
    let mut seen: BTreeMap<&(usize, String), &String> = BTreeMap::new();
    for (k, co) in coords.iter().enumerate() {
        let x = &carriers[k][odo[k]];
        for (a, _) in f.source.attrs_of(&co.c) {
            let Some(item) = item_of.get(&(co.c.clone(), co.rep, a.clone())) else {
                return false;
            };
            let Some(v) = i.row(&co.c, x).and_then(|r| r.attrs.get(a)) else {
                return false;
            };
            match seen.get(item) {
                Some(old) if *old != v => return false,
                Some(_) => {}
                None => {
                    seen.insert(item, v);
                }
            }
        }
    }
    true
}

pub fn enc_pi(p: &PiResult) -> Vec<(&'static str, J)> {
    let fams = p
        .families
        .iter()
        .map(|fa| {
            J::obj(vec![
                ("relation", J::s(&fa.relation)),
                ("key", J::s(&fa.key)),
                (
                    "components",
                    J::Arr(
                        fa.components
                            .iter()
                            .map(|c| {
                                J::obj(vec![
                                    ("obj", J::s(&c.obj)),
                                    ("path_class", J::s(&c.path_class)),
                                    ("path", path_json(&c.path)),
                                    ("member", enc_id(&c.member.0, &c.member.1)),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    vec![
        ("instance", enc_instance(&p.instance)),
        ("families", J::Arr(fams)),
    ]
}

pub fn pi_json(f: &CheckedMorphism, i: &Instance, m: &mut Meter) -> Result<J, Stop> {
    Ok(enc_outcome(&pi(f, i, m)?, enc_pi))
}

/// Set of distinct keys of one relation of a Π result (test helper).
pub fn keys_of(p: &PiResult, rel: &str) -> BTreeSet<String> {
    p.instance.keys(rel).into_iter().collect()
}
