//! Π: right pushforward along a checked schema morphism.
//!
//! `Π_F(I)(d)` is the set of *families* over the comma category `d↓F`: one
//! member `x[c,p] ∈ I(c)` for every object `(c, p: d → F(c))` of the comma
//! category (indexed by path **classes**), natural in the source arrows:
//! `I(a)(x[c,p]) = x[c',p;F(a)]` modulo the target path congruence (CQL `Π`,
//! AlgebraicJulia `ΠMigration`, refimpl). A target arrow `a: d → d'` restricts a
//! family by reading its components at `a;p`. An empty comma has exactly one
//! (empty) family; an empty component carrier gives none.
//!
//! Attributes: a target attribute reached from `d` by a path class `q` is
//! read from a component whose source attribute maps to `q` (C-14). If some
//! `(d, q, attribute)` is determined by no component the result is
//! [`MapResult::Unsupported`] (the right adjoint would need an undetermined,
//! possibly infinite, carrier). Components that disagree on a determined
//! scalar admit no family.
//!
//! Budgets bound path enumeration, compatibility work, family enumeration and
//! output; an exhausted meter is `Run::Unfinished` and never exposes a prefix.
//!
//! # Wire (`brix.world.pi-view@1`, body [`Pi`])
//!
//! `{origin, morphism, families: [Family], deps}`. `families` are sorted by
//! `row.id` (target relation, family key). A family's `row.id.key` is the
//! lowercase hex digest, under `brix.world.pi-family-key@1`, of the document
//! whose body is the JSON array of its `components`, sorted by
//! `(obj, path_class digest, member.relation, member.key)`. Each component is
//! `{obj: source relation, path_class: digest of brix.world.path-class@1 of the
//! least representative path d -> F(obj), member: source row id}`. `row.fields`
//! holds, per target arrow, the key of the restricted family and, per target
//! attribute, its value. `reads` and `deps` list the source relation extents read.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::delta::{row_bytes, rows_of};
use super::morphism::{
    path_class_digest, CheckedMorphism, MapResult, MappingConflict, FORMAT_PI_FAMILY_KEY,
    FORMAT_PI_VIEW,
};
use super::pattern::mapping_stop;
use super::VerifiedInstance;
use crate::world::transition_contract::Id;
use crate::world::transition_contract::{
    digest_hex, doc_digest, doc_ref, pin_strict, Deps, InputError, Limit, Meter, Pin, ReadMode,
    Ref, Row, Run, WireDoc, D,
};
use crate::world::transition_preview::{RowId, Rows};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub obj: String,
    #[serde(with = "digest_hex")]
    pub path_class: D,
    pub member: Id,
}

/// Key preimage: the sorted component array.
impl WireDoc for Vec<Component> {
    const FORMAT: &'static str = FORMAT_PI_FAMILY_KEY;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Family {
    pub row: Row,
    pub components: Vec<Component>,
    pub reads: Deps,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pi {
    #[serde(with = "pin_strict")]
    pub origin: Pin,
    pub morphism: Ref,
    pub families: Vec<Family>,
    pub deps: Deps,
}

impl WireDoc for Pi {
    const FORMAT: &'static str = FORMAT_PI_VIEW;
}

fn family_key(components: &[Component]) -> Result<String, InputError> {
    Ok(doc_digest(&components.to_vec())?.to_hex())
}

type Det = ((usize, String), Vec<(usize, String)>);
type Link = (usize, String, usize);

struct Comma {
    c: String,
    class: usize,
}

struct Ctx<'a> {
    rows: &'a Rows,
    carriers: Vec<Vec<String>>,
    comma_rel: Vec<usize>, // comma idx -> carrier idx
    links: Vec<(usize, String, usize)>,
    /// (class, attr) -> [(comma idx, source attr)]
    dets: Vec<Det>,
    rel_names: Vec<String>,
}

struct Search<'a, 'm> {
    ctx: &'a Ctx<'a>,
    m: &'m mut Meter,
    assign: Vec<String>,
    out: Vec<Vec<String>>,
    reverse: bool,
}

impl Search<'_, '_> {
    fn field(&self, rel: usize, key: &str, arrow: &str) -> Option<&str> {
        self.ctx
            .rows
            .get(&RowId {
                relation: self.ctx.rel_names[rel].clone(),
                key: key.to_string(),
            })
            .and_then(|r| r.get(arrow))
            .map(String::as_str)
    }

    fn go(&mut self, idx: usize) -> Result<(), Limit> {
        let ctx = self.ctx;
        if idx == ctx.comma_rel.len() {
            if self.consistent() {
                self.m.charge(Limit::Rows, 1)?;
                self.out.push(self.assign.clone());
            }
            return Ok(());
        }
        let rel = ctx.comma_rel[idx];
        // A member forced by an already chosen predecessor.
        let mut forced: Option<String> = None;
        let mut clash = false;
        for (i, a, j) in &ctx.links {
            if *j == idx && *i < idx {
                let v = self
                    .field(ctx.comma_rel[*i], &self.assign[*i], a)
                    .map(str::to_string);
                match (&forced, v) {
                    (None, v) => forced = v,
                    (Some(p), Some(v)) if *p != v => clash = true,
                    _ => {}
                }
            }
        }
        if clash {
            return Ok(());
        }
        let mut cands: Vec<String> = match forced {
            Some(k) => vec![k],
            None => ctx.carriers[rel].clone(),
        };
        if self.reverse {
            cands.reverse();
        }
        for x in cands {
            self.m.charge(Limit::Work, 1 + ctx.links.len() as u64)?;
            if !ctx.carriers[rel].contains(&x) {
                continue;
            }
            self.assign.push(x);
            if self.links_hold(idx) {
                self.m.enter()?;
                let result = self.go(idx + 1);
                self.m.leave();
                result?;
            }
            self.assign.pop();
        }
        Ok(())
    }

    /// Every link between assigned commas that involves `idx` holds.
    fn links_hold(&self, idx: usize) -> bool {
        self.ctx.links.iter().all(|(i, a, j)| {
            if *i > idx || *j > idx || (*i != idx && *j != idx) {
                return true;
            }
            self.field(self.ctx.comma_rel[*i], &self.assign[*i], a)
                == Some(self.assign[*j].as_str())
        })
    }

    /// Components agree on every determined scalar.
    fn consistent(&self) -> bool {
        self.ctx.dets.iter().all(|(_, srcs)| {
            let mut vals = BTreeSet::new();
            for (i, alpha) in srcs {
                match self.field(self.ctx.comma_rel[*i], &self.assign[*i], alpha) {
                    Some(v) => {
                        vals.insert(v.to_string());
                    }
                    None => return false,
                }
            }
            vals.len() <= 1
        })
    }
}

/// F7 `pi`.
pub fn pi(
    f: &CheckedMorphism,
    i: &VerifiedInstance,
    m: &mut Meter,
) -> Result<Run<MapResult<Pi>>, InputError> {
    pi_ordered(f, i, m, false)
}

/// As [`pi`], enumerating components and candidates in reverse internal order.
/// The output must be byte-identical (tested).
#[doc(hidden)]
pub fn pi_ordered(
    f: &CheckedMorphism,
    i: &VerifiedInstance,
    m: &mut Meter,
    reverse: bool,
) -> Result<Run<MapResult<Pi>>, InputError> {
    if i.instance().catalogue_id() != f.source().digest() {
        return Err(InputError::new(
            "$.instance",
            "the instance is not over the morphism's source catalogue",
        ));
    }
    macro_rules! meter {
        ($l:expr, $n:expr) => {
            if let Err(l) = m.charge($l, $n) {
                return Ok(Run::Unfinished(mapping_stop(l, f, i, "pi")));
            }
        };
    }
    let table = f.table();
    let csch = f.source().schema();
    let dsch = f.target().schema();
    let rows = i.rows();
    let src_rels: Vec<String> = csch.relations.keys().cloned().collect();
    let rel_idx: BTreeMap<&str, usize> = src_rels
        .iter()
        .enumerate()
        .map(|(k, r)| (r.as_str(), k))
        .collect();
    let carriers: Vec<Vec<String>> = src_rels
        .iter()
        .map(|r| rows_of(rows, r).map(|(id, _)| id.key.clone()).collect())
        .collect();
    meter!(Limit::Work, 1 + rows.len() as u64);

    // Comma categories d↓F, indexed by path classes.
    let mut commas: BTreeMap<&str, Vec<Comma>> = BTreeMap::new();
    let mut comma_idx: BTreeMap<&str, BTreeMap<(String, usize), usize>> = BTreeMap::new();
    for d in dsch.relations.keys() {
        let mut list: Vec<Comma> = Vec::new();
        let mut seen = BTreeSet::new();
        let recs = table.by_start.get(d).map_or(&[][..], Vec::as_slice);
        meter!(Limit::Work, (recs.len() * src_rels.len()) as u64);
        for c in &src_rels {
            let e = f.object(c).unwrap_or_default();
            for r in recs {
                if table.recs[*r].end == e {
                    let class = table.class_of_rec(*r);
                    if seen.insert((c.clone(), class)) {
                        list.push(Comma {
                            c: c.clone(),
                            class,
                        });
                    }
                }
            }
        }
        list.sort_by(|a, b| {
            (&a.c, &table.rep(a.class).arrows).cmp(&(&b.c, &table.rep(b.class).arrows))
        });
        comma_idx.insert(
            d.as_str(),
            list.iter()
                .enumerate()
                .map(|(k, c)| ((c.c.clone(), c.class), k))
                .collect(),
        );
        commas.insert(d.as_str(), list);
    }

    // The product enumeration reads every comma component's carrier and the
    // compatibility of its rows, including empty and failed alternatives.
    let mut read_rels: BTreeSet<String> = BTreeSet::new();
    for list in commas.values() {
        read_rels.extend(list.iter().map(|c| c.c.clone()));
    }
    meter!(Limit::Work, read_rels.len() as u64);
    meter!(
        Limit::Bytes,
        rows.iter()
            .map(|(id, r)| row_bytes(id, Some(r)))
            .sum::<u64>()
    );

    // Links, determinations and the static scalar check, per target object.
    let mut ctxs: BTreeMap<&str, (Vec<Link>, Vec<Det>)> = BTreeMap::new();
    for d in dsch.relations.keys() {
        let list = &commas[d.as_str()];
        let idx = &comma_idx[d.as_str()];
        let mut links = Vec::new();
        let mut det: BTreeMap<(usize, String), Vec<(usize, String)>> = BTreeMap::new();
        for (k, cm) in list.iter().enumerate() {
            let rep = &table.rep(cm.class).arrows;
            meter!(Limit::Work, 1);
            for (a, c2) in &csch.relations[&cm.c].arrows {
                let path = [rep.as_slice(), f.arrow_path(&cm.c, a).unwrap_or_default()].concat();
                let Some(cl) = table.class(d, &path) else {
                    return Err(InputError::new("$.morphism", "path outside the path table"));
                };
                let Some(j) = idx.get(&(c2.clone(), cl)) else {
                    return Err(InputError::new("$.morphism", "comma object missing"));
                };
                links.push((k, a.clone(), *j));
            }
            for alpha in csch.relations[&cm.c].attributes.keys() {
                let Some((q, gamma)) = f.attr_image(&cm.c, alpha) else {
                    return Err(InputError::new("$.morphism", "attribute without image"));
                };
                let path = [rep.as_slice(), q].concat();
                let Some(cl) = table.class(d, &path) else {
                    return Err(InputError::new("$.morphism", "path outside the path table"));
                };
                det.entry((cl, gamma.to_string()))
                    .or_default()
                    .push((k, alpha.clone()));
            }
        }
        // Every (path class q from d, attribute of its end) must be determined.
        let mut required: BTreeSet<(usize, String)> = BTreeSet::new();
        for r in table.by_start.get(d).map_or(&[][..], Vec::as_slice) {
            for g in dsch.relations[&table.recs[*r].end].attributes.keys() {
                required.insert((table.class_of_rec(*r), g.clone()));
            }
        }
        meter!(Limit::Work, required.len() as u64);
        if let Some((cl, g)) = required.iter().find(|k| !det.contains_key(*k)) {
            let end = &table.rep(*cl).end;
            return Ok(Run::Finished(MapResult::Unsupported {
                reason: format!(
                    "scalar `{end}.{g}` reached from `{d}` is determined by no component of the comma category"
                ),
                object: d.clone(),
            }));
        }
        ctxs.insert(d.as_str(), (links, det.into_iter().collect()));
    }

    // Enumerate families.
    let mut families_of: BTreeMap<&str, Vec<Vec<String>>> = BTreeMap::new();
    for (d, (links, dets)) in &ctxs {
        let list = &commas[*d];
        let mut order: Vec<usize> = (0..list.len()).collect();
        if reverse {
            order.reverse();
        }
        // Reverse enumeration of components: solve in permuted order, then
        // restore canonical component positions.
        let perm_pos: Vec<usize> = {
            let mut p = vec![0; list.len()];
            for (new, old) in order.iter().enumerate() {
                p[*old] = new;
            }
            p
        };
        let ctx = Ctx {
            rows,
            carriers: carriers.clone(),
            comma_rel: order.iter().map(|o| rel_idx[list[*o].c.as_str()]).collect(),
            links: links
                .iter()
                .map(|(a, n, b)| (perm_pos[*a], n.clone(), perm_pos[*b]))
                .collect(),
            dets: dets
                .iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.iter().map(|(i, a)| (perm_pos[*i], a.clone())).collect(),
                    )
                })
                .collect(),
            rel_names: src_rels.clone(),
        };
        let mut s = Search {
            ctx: &ctx,
            m,
            assign: Vec::new(),
            out: Vec::new(),
            reverse,
        };
        if let Err(l) = s.go(0) {
            return Ok(Run::Unfinished(mapping_stop(l, f, i, "pi")));
        }
        let fams: Vec<Vec<String>> = s
            .out
            .into_iter()
            .map(|a| {
                (0..list.len())
                    .map(|old| a[perm_pos[old]].clone())
                    .collect()
            })
            .collect();
        families_of.insert(*d, fams);
    }

    // Build components, keys and rows.
    let comp_of = |d: &str, fam: &[String]| -> Vec<Component> {
        let mut cs: Vec<Component> = commas[d]
            .iter()
            .zip(fam)
            .map(|(cm, x)| {
                let r = table.rep(cm.class);
                Component {
                    obj: cm.c.clone(),
                    path_class: path_class_digest(&r.start, &r.end, &r.arrows),
                    member: Id {
                        relation: cm.c.clone(),
                        key: x.clone(),
                    },
                }
            })
            .collect();
        cs.sort();
        cs
    };
    let mut out: Vec<Family> = Vec::new();
    let mut flat = Rows::new();
    for (d, fams) in &families_of {
        let list = &commas[*d];
        let rel = &dsch.relations[*d];
        // Restriction maps for each target arrow.
        let mut restr: BTreeMap<&str, (&str, Vec<usize>)> = BTreeMap::new();
        for (a, d2) in &rel.arrows {
            let mut v = Vec::new();
            for cm2 in &commas[d2.as_str()] {
                let path = [
                    std::slice::from_ref(a),
                    table.rep(cm2.class).arrows.as_slice(),
                ]
                .concat();
                let Some(cl) = table.class(d, &path) else {
                    return Err(InputError::new("$.morphism", "path outside the path table"));
                };
                let Some(i0) = comma_idx[*d].get(&(cm2.c.clone(), cl)) else {
                    return Err(InputError::new("$.morphism", "comma object missing"));
                };
                v.push(*i0);
            }
            restr.insert(a.as_str(), (d2.as_str(), v));
        }
        let id_class = table.class(d, &[]);
        for fam in fams {
            meter!(Limit::Work, 1 + restr.len() as u64);
            let comps = comp_of(d, fam);
            let key = family_key(&comps)?;
            let mut fields = BTreeMap::new();
            for (a, (d2, idxs)) in &restr {
                let sub: Vec<String> = idxs.iter().map(|k| fam[*k].clone()).collect();
                fields.insert((*a).to_string(), family_key(&comp_of(d2, &sub))?);
            }
            for g in rel.attributes.keys() {
                let Some(cl) = id_class else {
                    return Err(InputError::new("$.morphism", "identity path missing"));
                };
                let dets = &ctxs[*d].1;
                let Some((_, srcs)) = dets.iter().find(|(k, _)| *k == (cl, g.clone())) else {
                    return Err(InputError::new("$.morphism", "undetermined attribute"));
                };
                let (k, alpha) = &srcs[0];
                let v = rows
                    .get(&RowId {
                        relation: list[*k].c.clone(),
                        key: fam[*k].clone(),
                    })
                    .and_then(|r| r.get(alpha))
                    .cloned()
                    .unwrap_or_default();
                fields.insert(g.clone(), v);
            }
            let id = Id {
                relation: (*d).to_string(),
                key,
            };
            let rel_set: BTreeSet<String> = list.iter().map(|c| c.c.clone()).collect();
            flat.insert(id.clone(), fields.clone());
            // The family key already binds its ordered components and path
            // classes. The enclosing Pi binds the full morphism, including
            // diagnostic equation order, which does not change this row.
            let row = Row { id, fields };
            let reads = Deps::for_relations(
                "pi_family",
                &row,
                Some(i.pin()),
                i.instance().catalogue_id(),
                rel_set
                    .into_iter()
                    .map(|relation| (relation, ReadMode::Positive)),
                Vec::new(),
            )?;
            out.push(Family {
                row,
                components: comps,
                reads,
            });
        }
    }
    if dsch.validate_rows(&flat).is_err() {
        return Ok(Run::Finished(MapResult::Contradicted(MappingConflict {
            kind: "invalid_result".into(),
            object: String::new(),
            attribute: None,
            values: vec!["families violate the target catalogue".into()],
            origins: Vec::new(),
        })));
    }
    out.sort_by(|a, b| a.row.id.cmp(&b.row.id));
    let deps = Deps::for_relations(
        "pi",
        f.reference(),
        Some(i.pin()),
        i.instance().catalogue_id(),
        read_rels.into_iter().map(|relation| {
            let empty = carriers[rel_idx[relation.as_str()]].is_empty();
            (
                relation,
                if empty {
                    ReadMode::Negative
                } else {
                    ReadMode::Positive
                },
            )
        }),
        Vec::new(),
    )?;
    let morphism = f.reference().clone();
    let _ = doc_ref::<Pi>;
    let result = Pi {
        origin: i.pin(),
        morphism,
        families: out,
        deps,
    };
    let bytes = crate::world::transition_contract::encode_doc(&result)?;
    meter!(Limit::Bytes, bytes.len() as u64);
    Ok(Run::Finished(MapResult::Computed(result)))
}
