//! Δ: pullback of a target instance along a checked schema morphism.
//!
//! `Δ_F(J)(c) = J(F(c))`; a source arrow `a` is read by walking `F(a)` in `J`,
//! a source attribute by walking its image path and reading the terminal
//! attribute (CQL `Instance` pullback, AlgebraicJulia `ΔMigration`; refimpl).
//! Every field keeps its ordered lineage: the walk, every intermediate row, and
//! the relation scans it depended on.
//!
//! # Wire (`brix.world.delta-view@1`, body [`View`])
//!
//! `{base: Pin, morphism: Ref, rows: [ViewRow], deps: Deps, uncovered: [String]}`.
//! `rows` are sorted by `row.id` (source relation, key). A row's key is the key
//! of the target row it was read from (`source`). `lineage` maps each field of
//! the source relation to a one-element `[Walk]`: `from` the target row, `arrows`
//! the mapped path, `visited` every row touched (start and end included), and
//! `field` the terminal attribute for attribute fields (`null` for arrows).
//! `uncovered` lists target relations outside the image of `F`; `Δ` copies
//! nothing from them, and `deps` records a gap for each (so `deps.complete` is
//! false).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::morphism::{CheckedMorphism, MapResult, MappingConflict, FORMAT_DELTA_VIEW};
use super::pattern::mapping_stop;
use super::VerifiedInstance;
use crate::world::transition_contract::Id;
use crate::world::transition_contract::{
    pin_strict, required_option, wire_set_json, Deps, Extent, InputError, Limit, Map, Meter, Pin,
    ReadMode, Ref, Row, Run, ScanRead, Set, WireDoc,
};
use crate::world::transition_preview::{RowId, Rows};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Walk {
    pub from: Id,
    pub arrows: Vec<String>,
    pub visited: Vec<Id>,
    #[serde(deserialize_with = "required_option")]
    pub field: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewRow {
    pub row: Row,
    pub source: Id,
    pub lineage: Map<Vec<Walk>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    #[serde(with = "pin_strict")]
    pub base: Pin,
    pub morphism: Ref,
    pub rows: Vec<ViewRow>,
    pub deps: Deps,
    #[serde(with = "wire_set_json")]
    pub uncovered: Set<String>,
}

impl WireDoc for View {
    const FORMAT: &'static str = FORMAT_DELTA_VIEW;
}

/// Rows of one relation, in key order.
pub(crate) fn rows_of<'a>(
    rows: &'a Rows,
    relation: &'a str,
) -> impl Iterator<Item = (&'a RowId, &'a BTreeMap<String, String>)> + 'a {
    rows.range(
        RowId {
            relation: relation.to_string(),
            key: String::new(),
        }..,
    )
    .take_while(move |(id, _)| id.relation == relation)
}

/// Storage bound for one row: its id plus every field name and value.
pub(crate) fn row_bytes(id: &RowId, fields: Option<&BTreeMap<String, String>>) -> u64 {
    let f: usize = fields.map_or(0, |m| m.iter().map(|(k, v)| k.len() + v.len() + 4).sum());
    (id.relation.len() + id.key.len() + f + 16) as u64
}

/// Follow `path` from `start`; returns every visited row id.
pub(crate) fn walk_rows(
    f: &CheckedMorphism,
    rows: &Rows,
    start: &RowId,
    path: &[String],
) -> Option<Vec<RowId>> {
    let schema = f.target().schema();
    let mut visited = vec![start.clone()];
    for a in path {
        let cur = visited.last()?;
        let rel = schema.relations.get(&cur.relation)?.arrows.get(a)?;
        let key = rows.get(cur)?.get(a)?.clone();
        visited.push(RowId {
            relation: rel.clone(),
            key,
        });
    }
    Some(visited)
}

fn invalid(object: &str, reason: &str) -> MapResult<View> {
    MapResult::Contradicted(MappingConflict {
        kind: "invalid_result".into(),
        object: object.to_string(),
        attribute: None,
        values: vec![reason.to_string()],
        origins: Vec::new(),
    })
}

/// F7 `delta_view`. `j` must be an instance of the morphism's *target*.
pub fn delta_view(
    f: &CheckedMorphism,
    j: &VerifiedInstance,
    m: &mut Meter,
) -> Result<Run<MapResult<View>>, InputError> {
    if j.instance().catalogue_id() != f.target().digest() {
        return Err(InputError::new(
            "$.instance",
            "the instance is not over the morphism's target catalogue",
        ));
    }
    macro_rules! meter {
        ($l:expr, $n:expr) => {
            if let Err(l) = m.charge($l, $n) {
                return Ok(Run::Unfinished(mapping_stop(l, f, j, "delta")));
            }
        };
    }
    let src = f.source().schema();
    let rows = j.rows();
    let mut out_rows: Vec<ViewRow> = Vec::new();
    let mut flat: Rows = Rows::new();
    let mut read: BTreeMap<String, ReadMode> = BTreeMap::new();
    for (c, rel) in &src.relations {
        let Some(dobj) = f.object(c) else { continue };
        // Every relation visit is work, even when the relation is empty.
        meter!(Limit::Work, 1);
        read.insert(dobj.to_string(), ReadMode::Positive);
        let steps: usize = rel
            .arrows
            .keys()
            .map(|a| f.arrow_path(c, a).map_or(0, <[String]>::len) + 1)
            .chain(
                rel.attributes
                    .keys()
                    .map(|a| f.attr_image(c, a).map_or(0, |(p, _)| p.len()) + 1),
            )
            .sum();
        for (id, _) in rows_of(rows, dobj) {
            meter!(Limit::Work, 1 + steps as u64);
            meter!(Limit::Rows, 1);
            // Reserve the copied row's storage before allocating it.
            meter!(Limit::Bytes, row_bytes(id, rows.get(id)));
            let mut fields = Map::new();
            let mut lineage: Map<Vec<Walk>> = Map::new();
            for a in rel.arrows.keys() {
                let Some(path) = f.arrow_path(c, a) else {
                    return Ok(Run::Finished(invalid(c, "arrow without image")));
                };
                let Some(visited) = walk_rows(f, rows, id, path) else {
                    return Ok(Run::Finished(invalid(c, "walk left the instance")));
                };
                for v in &visited {
                    read.insert(v.relation.clone(), ReadMode::Positive);
                }
                let end = visited.last().map(|v| v.key.clone()).unwrap_or_default();
                fields.insert(a.clone(), end);
                lineage.insert(
                    a.clone(),
                    vec![Walk {
                        from: id.clone(),
                        arrows: path.to_vec(),
                        visited,
                        field: None,
                    }],
                );
            }
            for a in rel.attributes.keys() {
                let Some((path, terminal)) = f.attr_image(c, a) else {
                    return Ok(Run::Finished(invalid(c, "attribute without image")));
                };
                let Some(visited) = walk_rows(f, rows, id, path) else {
                    return Ok(Run::Finished(invalid(c, "walk left the instance")));
                };
                for v in &visited {
                    read.insert(v.relation.clone(), ReadMode::Positive);
                }
                let value = visited
                    .last()
                    .and_then(|v| rows.get(v))
                    .and_then(|r| r.get(terminal))
                    .cloned();
                let Some(value) = value else {
                    return Ok(Run::Finished(invalid(c, "terminal attribute missing")));
                };
                fields.insert(a.clone(), value);
                lineage.insert(
                    a.clone(),
                    vec![Walk {
                        from: id.clone(),
                        arrows: path.to_vec(),
                        visited,
                        field: Some(terminal.to_string()),
                    }],
                );
            }
            let row_id = Id {
                relation: c.clone(),
                key: id.key.clone(),
            };
            flat.insert(row_id.clone(), fields.clone());
            out_rows.push(ViewRow {
                row: Row { id: row_id, fields },
                source: id.clone(),
                lineage,
            });
        }
    }
    // Revalidate the result as a C-instance (shape, types, closure, equations).
    if f.source().schema().validate_rows(&flat).is_err() {
        return Ok(Run::Finished(invalid(
            "",
            "pullback violates the source catalogue",
        )));
    }
    out_rows.sort_by(|a, b| a.row.id.cmp(&b.row.id));
    let image: Set<&str> = f.morphism().objects.values().map(String::as_str).collect();
    let uncovered: Set<String> = f
        .target()
        .schema()
        .relations
        .keys()
        .filter(|r| !image.contains(r.as_str()))
        .cloned()
        .collect();
    let scans: Vec<ScanRead> = read
        .into_iter()
        .map(|(relation, mode)| ScanRead {
            extent: Extent::All { relation },
            mode,
        })
        .collect();
    let gaps: Vec<String> = uncovered.iter().map(|r| format!("uncovered:{r}")).collect();
    let view = View {
        base: j.pin(),
        morphism: f.reference().clone(),
        rows: out_rows,
        deps: Deps {
            scans,
            complete: gaps.is_empty(),
            gaps,
        },
        uncovered,
    };
    // The encoded result is charged before it is returned.
    let bytes = crate::world::transition_contract::encode_doc(&view)?;
    meter!(Limit::Bytes, bytes.len() as u64);
    Ok(Run::Finished(MapResult::Computed(view)))
}
