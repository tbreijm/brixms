//! The writable chase uses the same canonical catalogue equation IDs as the
//! read-only chase. A path is defined only when every arrow and row exists.

use super::{Births, EgdValue, EquationWitness, Fields, MigrateError, RowId, Schema};
use crate::world::transition_contract::{doc_digest, Limit, Meter, Sort, D};
use crate::world::transition_preview::PathEquation;

pub(super) fn catalogue_equations<'a>(
    schema: &'a Schema,
    meter: &mut Meter,
) -> Result<Vec<(D, &'a PathEquation)>, MigrateError> {
    let mut equations = Vec::new();
    for equation in &schema.equations {
        meter
            .charge(
                Limit::Work,
                (1 + equation.left.len() + equation.right.len()) as u64,
            )
            .map_err(MigrateError::Limit)?;
        equations.push((doc_digest(equation)?, equation));
    }
    equations.sort_by_key(|(id, _)| *id);
    equations.dedup_by_key(|(id, _)| *id);
    Ok(equations)
}

fn follow<'a>(
    schema: &Schema,
    source: &RowId,
    path: &[String],
    lookup: &impl Fn(&RowId) -> Option<&'a Fields>,
    meter: &mut Meter,
) -> Result<Option<Vec<RowId>>, Limit> {
    let mut current = source.clone();
    let mut visited = vec![current.clone()];
    for arrow in path {
        meter.charge(Limit::Work, 1)?;
        let Some(relation) = schema
            .relations
            .get(&current.relation)
            .and_then(|r| r.arrows.get(arrow))
        else {
            return Ok(None);
        };
        let Some(key) = lookup(&current).and_then(|row| row.get(arrow)) else {
            return Ok(None);
        };
        current = RowId {
            relation: relation.clone(),
            key: key.clone(),
        };
        if lookup(&current).is_none() {
            return Ok(None);
        }
        visited.push(current.clone());
    }
    Ok(Some(visited))
}

pub(super) struct Violation {
    pub witness: EquationWitness,
    pub a: EgdValue,
    pub b: EgdValue,
}

pub(super) fn next<'a>(
    schema: &Schema,
    equations: &[(D, &PathEquation)],
    sources: impl Iterator<Item = &'a RowId> + Clone,
    lookup: impl Fn(&RowId) -> Option<&'a Fields>,
    live: &Births,
    meter: &mut Meter,
) -> Result<Option<Violation>, Limit> {
    for (id, equation) in equations {
        meter.charge(Limit::Work, 1)?;
        for source in sources.clone() {
            meter.charge(Limit::Work, 1)?;
            if source.relation != equation.source {
                continue;
            }
            let Some(left) = follow(schema, source, &equation.left, &lookup, meter)? else {
                continue;
            };
            let Some(right) = follow(schema, source, &equation.right, &lookup, meter)? else {
                continue;
            };
            let (l, r) = (left.last().unwrap(), right.last().unwrap());
            if l == r {
                continue;
            }
            let value = |row: &RowId| {
                let sort = Sort::Key {
                    relation: row.relation.clone(),
                };
                EgdValue {
                    text: row.key.clone(),
                    birth: live.get(&sort, &row.key).copied(),
                    sort,
                }
            };
            let (a, b) = (value(l), value(r));
            return Ok(Some(Violation {
                witness: EquationWitness {
                    equation: *id,
                    source: source.clone(),
                    left,
                    right,
                },
                a,
                b,
            }));
        }
    }
    Ok(None)
}
