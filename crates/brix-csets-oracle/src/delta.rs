//! Δ_F: precomposition with ordered per-field lineage (contract F7).
//!
//! Method: direct, per output field, walk of the image path on the pinned
//! D-instance (Catlab `migrate!` for `DeltaMigration`; CQL `DeltaAlgebra`
//! `translate` folding the path). Lineage is first class: each field keeps
//! the single walk that produced it, with every intermediate row.

use std::collections::{BTreeMap, BTreeSet};

use crate::json::J;
use crate::morphism::*;

/// One walked path: start row, arrow names, rows reached after each step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walk {
    pub from: (String, String),
    pub arrows: Vec<String>,
    pub visited: Vec<(String, String)>,
    /// For attribute fields: the terminal attribute read at the last row.
    pub field: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub relation: String,
    pub key: String,
    /// The D row this C row is (`F(c)`, same key).
    pub source: (String, String),
    /// Field name -> ordered walks (exactly one walk per field).
    pub lineage: BTreeMap<String, Vec<Walk>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub instance: Instance,
    pub rows: Vec<ViewRow>,
    /// D relations scanned (one positive scan of `F(c)` per C object).
    pub scans: BTreeSet<String>,
    /// D relations with an arrow into the image of F that are outside it.
    pub uncovered: BTreeSet<String>,
}

/// Rows of a walk, the start row first and the final row last (DISAGREEMENT 1: production's
/// `Walk.visited` includes the start row, so the identity path has `visited == [start]`).
fn start_and_walk(
    j: &Instance,
    obj: &str,
    key: &str,
    t: &Schema,
    path: &[String],
) -> Result<Vec<(String, String)>, Stop> {
    let mut v = vec![(obj.to_owned(), key.to_owned())];
    v.extend(
        j.walk(obj, key, t, path)
            .ok_or_else(|| bad("$.instance", "walk failed on a valid instance"))?,
    );
    Ok(v)
}

pub fn delta_view(
    f: &CheckedMorphism,
    j: &Instance,
    m: &mut Meter,
) -> Result<MapOutcome<View>, Stop> {
    validate_instance(&f.target, j, "$.instance")?;
    let mut inst = Instance::default();
    let mut rows = Vec::new();
    let mut scans = BTreeSet::new();
    for c in &f.source.objects {
        let dobj = f.obj(c).to_owned();
        scans.insert(dobj.clone());
        inst.rows.entry(c.clone()).or_default();
        for key in j.keys(&dobj) {
            m.charge(1)?;
            if inst.total_rows() as u64 >= m.max_rows {
                return Ok(MapOutcome::Unfinished {
                    reason: "row budget exhausted".into(),
                });
            }
            let mut row = Row::default();
            let mut lineage = BTreeMap::new();
            for ((s, a), t) in &f.source.arrows {
                if s != c {
                    continue;
                }
                let path = &f.morphism.arrows[&(s.clone(), a.clone())];
                let visited = start_and_walk(j, &dobj, &key, &f.target, path)?;
                scans.extend(visited.iter().map(|v| v.0.clone()));
                let end = visited
                    .last()
                    .cloned()
                    .unwrap_or((dobj.clone(), key.clone()));
                debug_assert_eq!(&end.0, f.obj(t));
                row.arrows.insert(a.clone(), end.1.clone());
                lineage.insert(
                    a.clone(),
                    vec![Walk {
                        from: (dobj.clone(), key.clone()),
                        arrows: path.clone(),
                        visited,
                        field: None,
                    }],
                );
            }
            for (s, a) in f.source.attrs.keys() {
                if s != c {
                    continue;
                }
                let am = &f.morphism.attributes[&(s.clone(), a.clone())];
                let visited = start_and_walk(j, &dobj, &key, &f.target, &am.path)?;
                scans.extend(visited.iter().map(|v| v.0.clone()));
                let end = visited
                    .last()
                    .cloned()
                    .unwrap_or((dobj.clone(), key.clone()));
                let v = j
                    .row(&end.0, &end.1)
                    .and_then(|r| r.attrs.get(&am.terminal_attr))
                    .ok_or_else(|| bad("$.instance", "terminal attribute missing"))?;
                row.attrs.insert(a.clone(), v.clone());
                lineage.insert(
                    a.clone(),
                    vec![Walk {
                        from: (dobj.clone(), key.clone()),
                        arrows: am.path.clone(),
                        visited,
                        field: Some(am.terminal_attr.clone()),
                    }],
                );
            }
            inst.rows
                .entry(c.clone())
                .or_default()
                .insert(key.clone(), row);
            rows.push(ViewRow {
                relation: c.clone(),
                key: key.clone(),
                source: (dobj.clone(), key.clone()),
                lineage,
            });
        }
    }
    // Revalidate the result against C (defence and functoriality witness).
    validate_instance(&f.source, &inst, "$.view")
        .map_err(|e| bad("$.view", format!("oracle self-check failed: {e}")))?;
    rows.sort_by(|a, b| (&a.relation, &a.key).cmp(&(&b.relation, &b.key)));
    // Coverage gaps: every target relation outside the image of F (the contract's "uncovered
    // inverse relation" is not restricted to those with an arrow into the image; fail-closed,
    // DISAGREEMENT 2).
    let image: BTreeSet<&String> = f.morphism.objects.values().collect();
    let uncovered: BTreeSet<String> = f
        .target
        .objects
        .iter()
        .filter(|o| !image.contains(o))
        .cloned()
        .collect();
    Ok(MapOutcome::Computed(View {
        instance: inst,
        rows,
        scans,
        uncovered,
    }))
}

fn enc_walk(w: &Walk) -> J {
    let mut v = vec![
        ("from", enc_id(&w.from.0, &w.from.1)),
        ("arrows", path_json(&w.arrows)),
        ("visited", enc_ids(&w.visited)),
    ];
    if let Some(a) = &w.field {
        v.push(("field", J::s(a)));
    }
    J::obj(v)
}

pub fn enc_view(v: &View) -> Vec<(&'static str, J)> {
    let rows = v
        .rows
        .iter()
        .map(|r| {
            J::obj(vec![
                ("relation", J::s(&r.relation)),
                ("key", J::s(&r.key)),
                ("source", enc_id(&r.source.0, &r.source.1)),
                (
                    "lineage",
                    J::Obj(
                        r.lineage
                            .iter()
                            .map(|(k, ws)| (k.clone(), J::Arr(ws.iter().map(enc_walk).collect())))
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    vec![
        ("instance", enc_instance(&v.instance)),
        ("rows", J::Arr(rows)),
        ("scans", J::Arr(v.scans.iter().map(|s| J::s(s)).collect())),
        (
            "uncovered",
            J::Arr(v.uncovered.iter().map(|s| J::s(s)).collect()),
        ),
    ]
}

pub fn delta_json(f: &CheckedMorphism, j: &Instance, m: &mut Meter) -> Result<J, Stop> {
    Ok(enc_outcome(&delta_view(f, j, m)?, enc_view))
}
