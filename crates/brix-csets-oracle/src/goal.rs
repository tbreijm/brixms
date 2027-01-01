//! Independent goal check over a ground target: item-level results for the
//! declared revisions, denials, EGDs and TGDs (the constraint half of F3's
//! finish predicate), evaluated with the oracle's own Cartesian matcher.
//!
//! Document body (`brix.oracle.goal@1`):
//! `{"schema":S,"revisions":[{"row":{relation,key},"fields":{field:text}|null}],
//! "st":[{"item","relation","key":text|null,"head":{field:text}}],
//! "denials":[{"name","body":Pattern}],
//! "egds":[{"name","body":Pattern,"a":Term,"b":Term}],
//! "tgds":[{"name","body":Pattern,"head":Pattern}]}`.
//!
//! Migration structure (all optional; each section emits its items only when
//! present): `"frame":[{id,fields}]` (the destination-origin rows),
//! `"victims":[RowId]`, `"retire":[{relation,arrow,victim:RowId}]` and
//! `"obligations":[{source:RowId,successor:RowId,successor_fields:{}}]`.
//! Items: `frame` (every frame row is untouched at the target unless it is a
//! source, victim, revised row or retired directive), `retired:R/K`,
//! `retired-directive:R/K`, `successor:R/K`, `source-released:R/K` and
//! `no-reference-to-victim`.
//!
//! A denial is satisfied when its body has no match; an EGD when every body
//! match makes `a` and `b` identical; a TGD when every body match extends to
//! a head match with the body variables the head mentions held fixed; a
//! revision when the row exists holding exactly the revised fields; an ST
//! item when some row of the relation (the keyed row when a key is given)
//! carries every head field.

use std::collections::BTreeMap;

use crate::dpo::GRows;
use crate::gate::GSchema;
use crate::json::{OErr, J};
use crate::matcher::{all_matches_work, Inst, Work};
use crate::model::{
    dec_pattern, dec_term, enc_match, Const, Map, Match, Mode, Pattern, Query, Require, RowKey,
    SymRow, Term, Value,
};

/// One checked item.
pub struct Item {
    pub name: String,
    pub satisfied: bool,
    pub witness: J,
}

pub enum GoalOutcome {
    Checked(Vec<Item>),
    Stopped(&'static str),
}

pub(crate) fn typed_instance(schema: &GSchema, rows: &GRows) -> Inst {
    let value = |sort, text: &str| {
        Value::Const(Const {
            sort,
            text: text.to_owned(),
        })
    };
    Inst {
        rows: rows
            .iter()
            .map(|((rel, key), fields)| SymRow {
                id: RowKey {
                    relation: rel.clone(),
                    key: value(crate::model::Sort::Key(rel.clone()), key),
                },
                fields: fields
                    .iter()
                    .map(|(f, v)| (f.clone(), value(schema.field_sort(rel, f), v)))
                    .collect(),
            })
            .collect(),
    }
}

fn resolve(t: &Term, env: &Map<Value>) -> Option<Value> {
    match t {
        Term::Var(v) => env.get(v).cloned(),
        Term::Const(c) => Some(Value::Const(c.clone())),
    }
}

fn list<'a>(goal: &'a J, key: &str) -> Result<&'a [J], OErr> {
    match goal.get(key) {
        None => Ok(&[]),
        Some(J::Arr(v)) => Ok(v),
        Some(_) => Err(OErr::new(format!("$.goal.{key}"), "expected an array")),
    }
}

fn name_of(j: &J, path: &str) -> Result<String, OErr> {
    match j.get("name") {
        Some(J::Str(s)) => Ok(s.clone()),
        _ => Err(OErr::new(format!("{path}.name"), "expected a string")),
    }
}

fn pattern_of(j: &J, key: &str, path: &str) -> Result<Pattern, OErr> {
    dec_pattern(
        j.get(key)
            .ok_or_else(|| OErr::new(format!("{path}.{key}"), "missing field"))?,
        &format!("{path}.{key}"),
    )
}

/// Check every item of the goal against the ground target `rows`.
pub fn check(goal: &J, rows: &GRows, work: &mut Work) -> Result<GoalOutcome, OErr> {
    let schema = GSchema::decode(
        goal.get("schema")
            .ok_or_else(|| OErr::new("$.goal.schema", "missing field"))?,
    )?;
    let inst = typed_instance(&schema, rows);
    let query = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed: BTreeMap::new(),
    };
    let mut items: Vec<Item> = Vec::new();
    match structure(goal, &schema, rows, work, &mut items) {
        Err(e) if e.reason == "work" => return Ok(GoalOutcome::Stopped("work")),
        other => other?,
    }
    macro_rules! matches_of {
        ($pat:expr, $seed:expr) => {{
            let q = Query {
                seed: $seed,
                ..query.clone()
            };
            match all_matches_work(&inst, $pat, &q, work)? {
                None => return Ok(GoalOutcome::Stopped("work")),
                Some((_, true)) => {
                    return Err(OErr::new("$.goal", "symbolic match outcome is undecided"))
                }
                Some((m, false)) => m,
            }
        }};
    }
    for (i, r) in list(goal, "revisions")?.iter().enumerate() {
        let p = format!("$.goal.revisions[{i}]");
        let row = r
            .get("row")
            .ok_or_else(|| OErr::new(format!("{p}.row"), "missing field"))?;
        let (Some(J::Str(rel)), Some(J::Str(key))) = (row.get("relation"), row.get("key")) else {
            return Err(OErr::new(format!("{p}.row"), "expected a row id"));
        };
        let want: Option<BTreeMap<String, String>> = match r.get("fields") {
            Some(J::Null) => None,
            Some(J::Obj(m)) => Some(
                m.iter()
                    .map(|(k, v)| match v {
                        J::Str(t) => Ok((k.clone(), t.clone())),
                        _ => Err(OErr::new(format!("{p}.fields.{k}"), "expected a string")),
                    })
                    .collect::<Result<_, _>>()?,
            ),
            _ => {
                return Err(OErr::new(
                    format!("{p}.fields"),
                    "expected an object or null",
                ))
            }
        };
        let satisfied =
            matches!((rows.get(&(rel.clone(), key.clone())), &want), (Some(a), Some(b)) if a == b);
        if !work.charge(1) {
            return Ok(GoalOutcome::Stopped("work"));
        }
        items.push(Item {
            name: format!("revised:{rel}/{key}"),
            satisfied,
            witness: J::Null,
        });
    }
    for (i, s) in list(goal, "st")?.iter().enumerate() {
        let p = format!("$.goal.st[{i}]");
        let (Some(J::Str(item)), Some(J::Str(rel)), Some(J::Obj(head))) =
            (s.get("item"), s.get("relation"), s.get("head"))
        else {
            return Err(OErr::new(p, "expected item, relation and head"));
        };
        let head: Vec<(&String, &J)> = head.iter().map(|(k, v)| (k, v)).collect();
        let has = |f: &BTreeMap<String, String>| {
            head.iter()
                .all(|(k, v)| matches!(v, J::Str(t) if f.get(*k) == Some(t)))
        };
        if !work.charge(1 + rows.len() as u64) {
            return Ok(GoalOutcome::Stopped("work"));
        }
        let satisfied = match s.get("key") {
            Some(J::Str(k)) => rows.get(&(rel.clone(), k.clone())).is_some_and(has),
            _ => rows.iter().any(|((r, _), f)| r == rel && has(f)),
        };
        items.push(Item {
            name: item.clone(),
            satisfied,
            witness: J::Null,
        });
    }
    for (i, d) in list(goal, "denials")?.iter().enumerate() {
        let p = format!("$.goal.denials[{i}]");
        let (name, body) = (name_of(d, &p)?, pattern_of(d, "body", &p)?);
        let found = matches_of!(&body, BTreeMap::new());
        items.push(Item {
            name: format!("denial:{name}"),
            satisfied: found.is_empty(),
            witness: found.first().map_or(J::Null, enc_match),
        });
    }
    for (i, e) in list(goal, "egds")?.iter().enumerate() {
        let p = format!("$.goal.egds[{i}]");
        let (name, body) = (name_of(e, &p)?, pattern_of(e, "body", &p)?);
        let term = |k: &str| {
            dec_term(
                e.get(k)
                    .ok_or_else(|| OErr::new(format!("{p}.{k}"), "missing field"))?,
                &format!("{p}.{k}"),
            )
        };
        let (a, b) = (term("a")?, term("b")?);
        let mut bad: Option<Match> = None;
        for m in matches_of!(&body, BTreeMap::new()) {
            let (va, vb) = (resolve(&a, &m.bindings), resolve(&b, &m.bindings));
            if va.is_none() || vb.is_none() || va != vb {
                bad = Some(m);
                break;
            }
        }
        items.push(Item {
            name: format!("egd:{name}"),
            satisfied: bad.is_none(),
            witness: bad.as_ref().map_or(J::Null, enc_match),
        });
    }
    for (i, t) in list(goal, "tgds")?.iter().enumerate() {
        let p = format!("$.goal.tgds[{i}]");
        let (name, body, head) = (
            name_of(t, &p)?,
            pattern_of(t, "body", &p)?,
            pattern_of(t, "head", &p)?,
        );
        let mut bad: Option<Match> = None;
        for m in matches_of!(&body, BTreeMap::new()) {
            let seed: Map<Value> = m
                .bindings
                .iter()
                .filter(|(v, _)| head.vars.contains_key(*v))
                .map(|(v, x)| (v.clone(), x.clone()))
                .collect();
            if matches_of!(&head, seed).is_empty() {
                bad = Some(m);
                break;
            }
        }
        items.push(Item {
            name: format!("tgd:{name}"),
            satisfied: bad.is_none(),
            witness: bad.as_ref().map_or(J::Null, enc_match),
        });
    }
    items.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    Ok(GoalOutcome::Checked(items))
}

type RowRef = (String, String);

fn row_ref(j: &J, path: &str) -> Result<RowRef, OErr> {
    match (j.get("relation"), j.get("key")) {
        (Some(J::Str(r)), Some(J::Str(k))) => Ok((r.clone(), k.clone())),
        _ => Err(OErr::new(path, "expected a row id")),
    }
}

fn text_map(j: Option<&J>, path: &str) -> Result<BTreeMap<String, String>, OErr> {
    match j {
        Some(J::Obj(m)) => m
            .iter()
            .map(|(k, v)| match v {
                J::Str(t) => Ok((k.clone(), t.clone())),
                _ => Err(OErr::new(format!("{path}.{k}"), "expected a string")),
            })
            .collect(),
        _ => Err(OErr::new(path, "expected an object")),
    }
}

fn structure(
    goal: &J,
    schema: &GSchema,
    now: &GRows,
    work: &mut Work,
    items: &mut Vec<Item>,
) -> Result<(), OErr> {
    let victims: Vec<RowRef> = list(goal, "victims")?
        .iter()
        .enumerate()
        .map(|(i, v)| row_ref(v, &format!("$.goal.victims[{i}]")))
        .collect::<Result<_, _>>()?;
    let revised: Vec<RowRef> = list(goal, "revisions")?
        .iter()
        .enumerate()
        .map(|(i, r)| {
            row_ref(
                r.get("row").unwrap_or(&J::Null),
                &format!("$.goal.revisions[{i}].row"),
            )
        })
        .collect::<Result<_, _>>()?;
    let mut obligations = Vec::new();
    for (i, o) in list(goal, "obligations")?.iter().enumerate() {
        let p = format!("$.goal.obligations[{i}]");
        obligations.push((
            row_ref(o.get("source").unwrap_or(&J::Null), &format!("{p}.source"))?,
            row_ref(
                o.get("successor").unwrap_or(&J::Null),
                &format!("{p}.successor"),
            )?,
            text_map(o.get("successor_fields"), &format!("{p}.successor_fields"))?,
        ));
    }
    let mut retire = Vec::new();
    for (i, r) in list(goal, "retire")?.iter().enumerate() {
        let p = format!("$.goal.retire[{i}]");
        let (Some(J::Str(rel)), Some(J::Str(arrow))) = (r.get("relation"), r.get("arrow")) else {
            return Err(OErr::new(p, "expected relation and arrow"));
        };
        retire.push((
            rel.clone(),
            arrow.clone(),
            row_ref(r.get("victim").unwrap_or(&J::Null), &format!("{p}.victim"))?,
        ));
    }
    if let Some(frame) = goal.get("frame") {
        let J::Arr(frame) = frame else {
            return Err(OErr::new("$.goal.frame", "expected an array"));
        };
        let mut rows: Vec<(RowRef, BTreeMap<String, String>)> = Vec::new();
        for (i, r) in frame.iter().enumerate() {
            let p = format!("$.goal.frame[{i}]");
            rows.push((
                row_ref(r.get("id").unwrap_or(&J::Null), &format!("{p}.id"))?,
                text_map(r.get("fields"), &format!("{p}.fields"))?,
            ));
        }
        let sources: Vec<&RowRef> = obligations.iter().map(|o| &o.0).collect();
        let mut frame_ok = true;
        for (id, fields) in &rows {
            if !work.charge(1) {
                return Err(OErr::new("$.goal", "work"));
            }
            let retiring = retire.iter().any(|(rel, arrow, v)| {
                id.0 == *rel
                    && fields.get(arrow) == Some(&v.1)
                    && schema.arrows(rel).and_then(|a| a.get(arrow)) == Some(&v.0)
            });
            if retiring {
                items.push(Item {
                    name: format!("retired-directive:{}/{}", id.0, id.1),
                    satisfied: !now.contains_key(id),
                    witness: J::Null,
                });
            }
            if !sources.contains(&id)
                && !victims.contains(id)
                && !revised.contains(id)
                && !retiring
                && now.get(id) != Some(fields)
            {
                frame_ok = false;
            }
        }
        items.push(Item {
            name: "frame".into(),
            satisfied: frame_ok,
            witness: J::Null,
        });
    }
    for v in &victims {
        items.push(Item {
            name: format!("retired:{}/{}", v.0, v.1),
            satisfied: !now.contains_key(v),
            witness: J::Null,
        });
    }
    for (src, succ, fields) in &obligations {
        if !work.charge(1 + fields.len() as u64) {
            return Err(OErr::new("$.goal", "work"));
        }
        items.push(Item {
            name: format!("successor:{}/{}", succ.0, succ.1),
            satisfied: now.get(succ) == Some(fields),
            witness: J::Null,
        });
        items.push(Item {
            name: format!("source-released:{}/{}", src.0, src.1),
            satisfied: !now.contains_key(src),
            witness: J::Null,
        });
    }
    if goal.get("victims").is_some() {
        let mut dangling = false;
        for ((rel, _), fields) in now {
            if !work.charge(1) {
                return Err(OErr::new("$.goal", "work"));
            }
            for (arrow, target) in schema.arrows(rel).into_iter().flatten() {
                if let Some(k) = fields.get(arrow) {
                    dangling |= victims.contains(&(target.clone(), k.clone()));
                }
            }
        }
        items.push(Item {
            name: "no-reference-to-victim".into(),
            satisfied: !dangling,
            witness: J::Null,
        });
    }
    Ok(())
}
