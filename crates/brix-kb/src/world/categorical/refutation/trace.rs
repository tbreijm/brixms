//! Translate the independently verified chase prefix into the Lean fragment.
//! Physical labels locate live births. Only source occurrences identify nulls
//! in the certificate, and Lean checks every equality using original rules.

use std::collections::BTreeMap;

use serde::Serialize;

use super::super::migrate_chase::{ClashCause, MEvent, Mode, Origin};
use super::super::migrate_constraints::{PTerm, TraceEgdSorts};
use super::proved::{check_problem, source, Cell, SourcePremise};
use super::{Error, Goal, Meter, MigrateLog, Rows, Schema};
use crate::world::transition_contract::{Limit, D};
use crate::world::transition_preview::{AttrType, RowId};

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum KeySymbol<'a> {
    Rigid { text: &'a str },
    Null { occurrence: usize },
}

#[derive(Clone, Copy, Serialize)]
struct TypedKey<'a> {
    relation: &'a str,
    #[serde(flatten)]
    symbol: KeySymbol<'a>,
}

#[derive(Serialize)]
struct Atom<'a> {
    relation: &'a str,
    key: &'a PTerm,
    fields: Vec<Cell<'a>>,
}

#[derive(Serialize)]
struct Egd<'a> {
    relation: &'a str,
    body: Vec<Atom<'a>>,
    a: &'a PTerm,
    b: &'a PTerm,
}

#[derive(Serialize)]
struct Binding<'a> {
    name: &'a str,
    key: TypedKey<'a>,
}

#[derive(Serialize)]
struct Step<'a> {
    constraint: usize,
    env: Vec<Binding<'a>>,
    keep: TypedKey<'a>,
    victim: TypedKey<'a>,
}

#[derive(Serialize)]
struct Clash<'a> {
    key: TypedKey<'a>,
    field: &'a str,
    a: &'a str,
    b: &'a str,
}

#[derive(Serialize)]
struct Problem<'a> {
    profile: &'static str,
    sources: Vec<SourcePremise<'a>>,
    egds: Vec<Egd<'a>>,
    steps: Vec<Step<'a>>,
    clash: Clash<'a>,
}

#[derive(Default)]
struct Occurrences<'a> {
    sources: Vec<SourcePremise<'a>>,
    indices: BTreeMap<(D, &'a RowId), usize>,
    live: BTreeMap<(&'a str, &'a str), usize>,
}

impl<'a> Occurrences<'a> {
    fn add(
        &mut self,
        goal: &'a Goal,
        origin: &'a Rows,
        rule: D,
        row: &'a RowId,
        meter: &mut Meter,
    ) -> Result<usize, Error> {
        if let Some(&index) = self.indices.get(&(rule, row)) {
            return Ok(index);
        }
        let index = self.sources.len();
        self.sources.push(source(goal, origin, rule, row, meter)?);
        self.indices.insert((rule, row), index);
        Ok(index)
    }

    fn key(&self, relation: &'a str, text: &'a str) -> TypedKey<'a> {
        let symbol = match self.live.get(&(relation, text)) {
            Some(&occurrence) => KeySymbol::Null { occurrence },
            None => KeySymbol::Rigid { text },
        };
        TypedKey { relation, symbol }
    }
}

pub(super) fn check(
    goal: &Goal,
    origin: &Rows,
    schema: &Schema,
    log: &MigrateLog,
    meter: &mut Meter,
) -> Result<(), Error> {
    if log.current != goal.dest_origin
        || !log.bindings.is_empty()
        || !log.adoptions.is_empty()
        || !goal.enrolled.is_empty()
    {
        return Err(Error::Refused(
            "Lean trace requires the original unbound intent",
        ));
    }
    let Some((
        MEvent::Clash {
            cause:
                ClashCause::KeyFd {
                    relation,
                    key,
                    field,
                },
            a,
            b,
            origins,
            under_inputs: false,
        },
        prefix,
    )) = log.events.split_last()
    else {
        return Err(Error::Refused(
            "clash is outside the Lean key-FD trace fragment",
        ));
    };
    if schema
        .relations
        .get(relation)
        .and_then(|r| r.attributes.get(field))
        != Some(&AttrType::Str)
    {
        return Err(Error::Refused(
            "Lean trace requires a rigid Str clash field",
        ));
    }

    let mut indices = BTreeMap::new();
    let mut sorts = Vec::new();
    let mut egds = Vec::new();
    for egd in &goal.spec.egds {
        let id = egd.id().map_err(|_| Error::Refused("invalid trace EGD"))?;
        let signature = egd
            .trace_sorts(schema)
            .map_err(|_| Error::Refused("invalid trace EGD sorts"))?;
        let mut body = Vec::new();
        for atom in &egd.body {
            meter
                .charge(Limit::Work, 1 + atom.fields.len() as u64)
                .map_err(Error::Limit)?;
            let fields = atom
                .fields
                .iter()
                .map(|(field, term)| match term {
                    PTerm::Const { value } => Ok(Cell { field, value }),
                    PTerm::Var { .. } => Err(Error::Refused(
                        "trace EGD field is outside the literal fragment",
                    )),
                })
                .collect::<Result<_, _>>()?;
            body.push(Atom {
                relation: &atom.relation,
                key: &atom.key,
                fields,
            });
        }
        indices.insert(id, egds.len());
        egds.push(Egd {
            relation: signature.equality,
            body,
            a: &egd.a,
            b: &egd.b,
        });
        sorts.push(signature);
    }

    let mut occurrences = Occurrences::default();
    let mut steps = Vec::new();
    for event in prefix {
        meter.charge(Limit::Work, 1).map_err(Error::Limit)?;
        match event {
            MEvent::Fire {
                rule,
                source,
                row,
                mode: mode @ (Mode::Source | Mode::Generated),
                ..
            } => {
                let index = occurrences.add(goal, origin, *rule, source, meter)?;
                if *mode == Mode::Generated
                    && occurrences
                        .live
                        .insert((&row.relation, &row.key), index)
                        .is_some()
                {
                    return Err(Error::Refused("two live trace occurrences share a label"));
                }
            }
            MEvent::Equate {
                constraint,
                witness,
                a,
                b,
                representative,
            } => {
                let index = *indices
                    .get(constraint)
                    .ok_or(Error::Refused("trace EGD is not declared"))?;
                let TraceEgdSorts {
                    equality,
                    variables,
                } = &sorts[index];
                let env = variables
                    .iter()
                    .map(|(&name, &relation)| {
                        let text = witness
                            .get(name)
                            .ok_or(Error::Refused("incomplete trace witness"))?;
                        Ok(Binding {
                            name,
                            key: occurrences.key(relation, text),
                        })
                    })
                    .collect::<Result<_, _>>()?;
                let removed = match (representative == a, representative == b) {
                    (true, false) => b,
                    (false, true) => a,
                    _ => {
                        return Err(Error::Refused(
                            "trace equality has ambiguous physical labels",
                        ))
                    }
                };
                let keep = occurrences.key(equality, representative);
                let victim = occurrences.key(equality, removed);
                if occurrences.live.remove(&(*equality, removed)).is_none() {
                    return Err(Error::Refused("trace equality removes a rigid key"));
                }
                steps.push(Step {
                    constraint: index,
                    env,
                    keep,
                    victim,
                });
            }
            MEvent::Satisfied { .. } | MEvent::Conflict { .. } => {}
            _ => {
                return Err(Error::Refused(
                    "event is outside the Lean key-FD trace fragment",
                ))
            }
        }
    }
    for support in origins {
        let Origin::Source { rule, source } = support else {
            return Err(Error::Refused(
                "trace clash support is outside the pinned source",
            ));
        };
        occurrences.add(goal, origin, *rule, source, meter)?;
    }

    // Lean scans projected rows and their fields for each instantiated atom.
    // All source premises are available from the start of the logical trace.
    let row_count = occurrences.sources.len() as u64;
    let field_count = goal
        .spec
        .st
        .iter()
        .map(|r| r.fields.len() as u64)
        .max()
        .unwrap_or(0);
    for step in &steps {
        let comparisons = egds[step.constraint].body.iter().fold(1u64, |work, atom| {
            work.saturating_add(1 + (atom.fields.len() as u64).saturating_mul(1 + field_count))
        });
        meter
            .charge(Limit::Work, row_count.saturating_mul(comparisons))
            .map_err(Error::Limit)?;
    }
    meter
        .charge(Limit::Work, row_count.saturating_mul(1 + field_count))
        .map_err(Error::Limit)?;
    let key = occurrences.key(relation, key);
    let problem = Problem {
        profile: "lean_trace_v1",
        sources: occurrences.sources,
        egds,
        steps,
        clash: Clash { key, field, a, b },
    };
    check_problem(&problem, meter)
}
