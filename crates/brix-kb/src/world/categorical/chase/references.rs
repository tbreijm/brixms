//! Reference totality and path equations on a symbolic chase target.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::{
    doc_digest, stop, Catalogue, EqualityCandidate, InputError, Limit, Meter, Occurrence,
    ReadOnlyEqualityCause, ReadOnlyIssue, RowKey, Run, SymRow, WireDoc, D,
};
use crate::world::transition_preview::{PathEquation, Schema};

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct EquationDoc(PathEquation);

impl WireDoc for EquationDoc {
    const FORMAT: &'static str = "brix.world.path-equation@1";
}

#[derive(Clone, Debug)]
pub(super) struct CheckedEquation {
    id: D,
    paths: PathEquation,
}

pub(super) fn admit(
    catalogue: &Catalogue,
    meter: &mut Meter,
) -> Result<Run<Vec<CheckedEquation>>, InputError> {
    // Catalogue admission already establishes that both paths are typed and parallel.
    let mut checked = Vec::new();
    for paths in &catalogue.schema().equations {
        let cost = 1 + paths.left.len() + paths.right.len();
        if let Err(limit) = meter.charge(Limit::Work, cost as u64) {
            return Ok(Run::Unfinished(stop(limit, vec![])));
        }
        checked.push(CheckedEquation {
            id: doc_digest(&EquationDoc(paths.clone()))?,
            paths: paths.clone(),
        });
    }
    checked.sort_by_key(|equation| equation.id);
    checked.dedup_by_key(|equation| equation.id);
    Ok(Run::Finished(checked))
}

fn target(row: &SymRow, arrow: &str, relation: &str) -> RowKey {
    RowKey {
        relation: relation.into(),
        key: row.fields[arrow].clone(),
    }
}

// FD materialization emits rows in RowKey order.
fn lookup<'a>(rows: &'a [SymRow], id: &RowKey) -> Option<&'a SymRow> {
    let index = rows.binary_search_by(|row| row.id.cmp(id)).ok()?;
    Some(&rows[index])
}

fn trace<'a>(
    schema: &Schema,
    rows: &'a [SymRow],
    mut row: &'a SymRow,
    path: &[String],
    meter: &mut Meter,
) -> Result<Option<Vec<RowKey>>, Limit> {
    let mut visited = vec![row.id.clone()];
    for arrow in path {
        meter.charge(Limit::Work, 1)?;
        let id = target(
            row,
            arrow,
            &schema.relations[&row.id.relation].arrows[arrow],
        );
        let Some(next) = lookup(rows, &id) else {
            return Ok(None);
        };
        visited.push(id);
        row = next;
    }
    Ok(Some(visited))
}

pub(super) fn next_equation(
    catalogue: &Catalogue,
    rows: &[SymRow],
    occurrences: &[Occurrence],
    equations: &[CheckedEquation],
    meter: &mut Meter,
) -> Run<Option<EqualityCandidate>> {
    match first_violated(catalogue.schema(), rows, occurrences, equations, meter) {
        Ok(candidate) => Run::Finished(candidate),
        Err(limit) => Run::Unfinished(stop(limit, vec![])),
    }
}

fn first_violated(
    schema: &Schema,
    rows: &[SymRow],
    occurrences: &[Occurrence],
    equations: &[CheckedEquation],
    meter: &mut Meter,
) -> Result<Option<EqualityCandidate>, Limit> {
    // An equation and source row determine both witnesses, so their order
    // determines the first candidate without retaining a queue.
    for equation in equations {
        meter.charge(Limit::Work, 1)?;
        for row in rows {
            meter.charge(Limit::Work, 1)?;
            if row.id.relation != equation.paths.source {
                continue;
            }
            let Some(left) = trace(schema, rows, row, &equation.paths.left, meter)? else {
                continue;
            };
            let Some(right) = trace(schema, rows, row, &equation.paths.right, meter)? else {
                continue;
            };
            let a = &left.last().expect("path includes its source").key;
            let b = &right.last().expect("path includes its source").key;
            if a == b {
                continue;
            }
            let (a, b) = if a < b {
                (a.clone(), b.clone())
            } else {
                (b.clone(), a.clone())
            };
            let traced: BTreeSet<_> = left.iter().chain(&right).collect();
            let mut support = BTreeSet::new();
            for occurrence in occurrences {
                meter.charge(Limit::Work, 1)?;
                if traced.contains(&occurrence.row.id) {
                    meter.charge(Limit::Work, occurrence.support.len() as u64)?;
                    support.extend(occurrence.support.iter().cloned());
                }
            }
            return Ok(Some(EqualityCandidate {
                cause: ReadOnlyEqualityCause::PathEquation {
                    equation: equation.id,
                    source: row.id.clone(),
                    left,
                    right,
                    support: super::ordered_support(support),
                },
                a,
                b,
            }));
        }
    }
    Ok(None)
}

pub(super) fn missing_targets(
    catalogue: &Catalogue,
    rows: &[SymRow],
    meter: &mut Meter,
) -> Run<Vec<ReadOnlyIssue>> {
    match find_missing(catalogue.schema(), rows, meter) {
        Ok(issues) => Run::Finished(issues),
        Err(limit) => Run::Unfinished(stop(limit, vec![])),
    }
}

fn find_missing(
    schema: &Schema,
    rows: &[SymRow],
    meter: &mut Meter,
) -> Result<Vec<ReadOnlyIssue>, Limit> {
    let mut issues = Vec::new();
    if schema.relations.values().all(|rel| rel.arrows.is_empty()) {
        return Ok(issues);
    }
    for row in rows {
        meter.charge(Limit::Work, 1)?;
        for (arrow, relation) in &schema.relations[&row.id.relation].arrows {
            meter.charge(Limit::Work, 1)?;
            let id = target(row, arrow, relation);
            if lookup(rows, &id).is_none() {
                meter.charge(Limit::Matches, 1)?;
                issues.push(ReadOnlyIssue::DanglingArrow {
                    source: row.id.clone(),
                    arrow: arrow.clone(),
                    target: id,
                });
            }
        }
    }
    Ok(issues)
}
