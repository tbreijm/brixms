//! Independent ground-formula evaluator for GatePropV1 (F4/F5): conjunction,
//! disjunction, bounded universal/existential quantification over finite
//! relation extents, typed scalar comparisons, no negation.
//!
//! Written from the contract, not from the production grounding: a direct
//! recursive truth evaluation with a witness, no proof terms, no balanced
//! folding. Evaluation is strict (both operands of a connective, every
//! element of an extent) so an unresolved read anywhere is reported, exactly
//! as the contract's "resolve the whole formula" rule requires.
//!
//! Wire formulas are the production serde shapes:
//! `{"kind":"and","a":F,"b":F}`, `{"kind":"for_all","var","scope","body"}`,
//! `{"kind":"cmp","op":"lt|le|gt|ge|eq|ne","lhs":T,"rhs":T}`, terms
//! `lit | field | fixed`, scopes `all | incoming`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::dpo::{decode_equations, CatalogueEquation, GRows};
use crate::json::{OErr, J};
use crate::matcher::Work;
use crate::model::{canonical_i64, valid_date};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ty {
    Str,
    Int,
    Bool,
    Date,
}

/// The schema part a gate reads: key field, attribute types, arrows.
pub struct GSchema {
    relations: BTreeMap<String, GRel>,
    pub(crate) equations: Vec<CatalogueEquation>,
}

struct GRel {
    key_field: String,
    attributes: BTreeMap<String, Ty>,
    arrows: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Sc {
    Int(i64),
    Str(String),
    Bool(bool),
    Date(String),
}

fn obj<'a>(j: &'a J, path: &str) -> Result<&'a Vec<(String, J)>, OErr> {
    match j {
        J::Obj(m) => Ok(m),
        _ => Err(OErr::new(path, "expected an object")),
    }
}

fn str_of<'a>(j: Option<&'a J>, path: &str) -> Result<&'a str, OErr> {
    match j {
        Some(J::Str(s)) => Ok(s),
        _ => Err(OErr::new(path, "expected a string")),
    }
}

impl GSchema {
    /// The oracle sort of a stored field: an arrow is a key of its target.
    pub fn field_sort(&self, relation: &str, field: &str) -> crate::model::Sort {
        use crate::model::{Attr, Sort};
        let Some(r) = self.relations.get(relation) else {
            return Sort::Attr(Attr::Str);
        };
        if let Some(t) = r.arrows.get(field) {
            return Sort::Key(t.clone());
        }
        Sort::Attr(match r.attributes.get(field) {
            Some(Ty::Int) => Attr::Int,
            Some(Ty::Bool) => Attr::Bool,
            Some(Ty::Date) => Attr::Date,
            _ => Attr::Str,
        })
    }

    /// The arrows of `relation` (field name to target relation).
    pub fn arrows(&self, relation: &str) -> Option<&BTreeMap<String, String>> {
        self.relations.get(relation).map(|r| &r.arrows)
    }

    /// Every declared relation name, in order.
    pub fn relation_names(&self) -> Vec<String> {
        self.relations.keys().cloned().collect()
    }

    /// Whether the relation declares the attribute (arrows are not attributes).
    pub fn has_attribute(&self, relation: &str, field: &str) -> bool {
        self.relations
            .get(relation)
            .is_some_and(|r| r.attributes.contains_key(field))
    }

    pub fn decode(j: &J) -> Result<GSchema, OErr> {
        let rels = obj(
            j.get("relations")
                .ok_or_else(|| OErr::new("$.schema.relations", "missing field"))?,
            "$.schema.relations",
        )?;
        let mut relations = BTreeMap::new();
        for (name, r) in rels {
            let p = format!("$.schema.relations.{name}");
            let key_field = str_of(r.get("key_field"), &format!("{p}.key_field"))?.to_owned();
            let mut attributes = BTreeMap::new();
            for (f, t) in obj(
                r.get("attributes")
                    .ok_or_else(|| OErr::new(format!("{p}.attributes"), "missing field"))?,
                &format!("{p}.attributes"),
            )? {
                let ty = match str_of(Some(t), &format!("{p}.attributes.{f}"))? {
                    "str" => Ty::Str,
                    "int" => Ty::Int,
                    "bool" => Ty::Bool,
                    "date" => Ty::Date,
                    _ => return Err(OErr::new(format!("{p}.attributes.{f}"), "unknown type")),
                };
                attributes.insert(f.clone(), ty);
            }
            let mut arrows = BTreeMap::new();
            for (f, t) in obj(
                r.get("arrows")
                    .ok_or_else(|| OErr::new(format!("{p}.arrows"), "missing field"))?,
                &format!("{p}.arrows"),
            )? {
                arrows.insert(
                    f.clone(),
                    str_of(Some(t), &format!("{p}.arrows.{f}"))?.to_owned(),
                );
            }
            relations.insert(
                name.clone(),
                GRel {
                    key_field,
                    attributes,
                    arrows,
                },
            );
        }
        Ok(GSchema {
            relations,
            equations: decode_equations(j)?,
        })
    }
}

#[derive(Debug)]
enum Stop {
    Unresolved(String),
    Work,
    Extent,
    Depth,
}

type Row = (String, String);

struct Ev<'a> {
    schema: &'a GSchema,
    rows: &'a GRows,
    subject: Option<Row>,
    env: Vec<(String, Row)>,
    work: &'a mut Work,
    extent_cap: u64,
    extent_seen: u64,
    depth_cap: u64,
}

fn unresolved<T>(why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Unresolved(why.into()))
}

impl Ev<'_> {
    fn var(&self, v: &J, path: &str) -> Result<Row, Stop> {
        match v.get("kind") {
            Some(J::Str(k)) if k == "subject" => self
                .subject
                .clone()
                .ok_or_else(|| Stop::Unresolved("subject variable without a subject".into())),
            Some(J::Str(k)) if k == "bound" => {
                let Some(J::Str(name)) = v.get("name") else {
                    return unresolved(format!("{path}: bound variable needs a name"));
                };
                self.env
                    .iter()
                    .rev()
                    .find(|(n, _)| n == name)
                    .map(|(_, r)| r.clone())
                    .ok_or_else(|| Stop::Unresolved(format!("unbound variable {name}")))
            }
            _ => unresolved(format!("{path}: unknown variable reference")),
        }
    }

    fn lookup(&mut self, row: &Row, field: &str) -> Result<String, Stop> {
        if !self.work.charge(1) {
            return Err(Stop::Work);
        }
        self.rows
            .get(row)
            .and_then(|f| f.get(field))
            .cloned()
            .ok_or_else(|| Stop::Unresolved(format!("missing {}.{}.{field}", row.0, row.1)))
    }

    fn read(&mut self, start: Row, arrows: &[J], field: &str, fixed: bool) -> Result<Sc, Stop> {
        let mut at = start;
        for a in arrows {
            let J::Str(a) = a else {
                return unresolved("arrow names are strings");
            };
            let rel = self
                .schema
                .relations
                .get(&at.0)
                .ok_or_else(|| Stop::Unresolved(format!("unknown relation {}", at.0)))?;
            let target = rel
                .arrows
                .get(a)
                .ok_or_else(|| Stop::Unresolved("undeclared arrow".into()))?
                .clone();
            let key = self.lookup(&at, a)?;
            at = (target, key);
        }
        let rel = self
            .schema
            .relations
            .get(&at.0)
            .ok_or_else(|| Stop::Unresolved(format!("unknown relation {}", at.0)))?;
        if field == rel.key_field {
            if fixed {
                if !self.work.charge(1) {
                    return Err(Stop::Work);
                }
                if !self.rows.contains_key(&at) {
                    return unresolved(format!("row {}.{} is absent", at.0, at.1));
                }
            }
            return Ok(Sc::Str(at.1));
        }
        let ty = rel.attributes.get(field).copied().unwrap_or(Ty::Str);
        let text = self.lookup(&at, field)?;
        Ok(match ty {
            Ty::Str => Sc::Str(text),
            Ty::Int => Sc::Int(canonical_i64(&text).map_err(|e| Stop::Unresolved(e.to_owned()))?),
            Ty::Bool => match text.as_str() {
                "true" => Sc::Bool(true),
                "false" => Sc::Bool(false),
                _ => return unresolved("malformed boolean"),
            },
            Ty::Date => {
                if !valid_date(&text) {
                    return unresolved("malformed date");
                }
                Sc::Date(text)
            }
        })
    }

    fn term(&mut self, t: &J, path: &str) -> Result<Sc, Stop> {
        match t.get("kind") {
            Some(J::Str(k)) if k == "lit" => {
                let v = t
                    .get("value")
                    .ok_or_else(|| Stop::Unresolved(format!("{path}: missing literal")))?;
                match (v.get("kind"), v.get("value")) {
                    (Some(J::Str(k)), Some(J::Int(n))) if k == "int" => i64::try_from(*n)
                        .map(Sc::Int)
                        .map_err(|_| Stop::Unresolved("integer literal out of range".into())),
                    (Some(J::Str(k)), Some(J::Str(s))) if k == "str" => Ok(Sc::Str(s.clone())),
                    (Some(J::Str(k)), Some(J::Bool(b))) if k == "bool" => Ok(Sc::Bool(*b)),
                    (Some(J::Str(k)), Some(J::Str(s))) if k == "date" && valid_date(s) => {
                        Ok(Sc::Date(s.clone()))
                    }
                    _ => unresolved(format!("{path}: malformed literal")),
                }
            }
            Some(J::Str(k)) if k == "fixed" => {
                let (Some(row), Some(J::Str(field))) = (t.get("row"), t.get("field")) else {
                    return unresolved(format!("{path}: malformed fixed term"));
                };
                let (Some(J::Str(rel)), Some(J::Str(key))) = (row.get("relation"), row.get("key"))
                else {
                    return unresolved(format!("{path}: malformed fixed row"));
                };
                self.read((rel.clone(), key.clone()), &[], field, true)
            }
            Some(J::Str(k)) if k == "field" => {
                let (Some(var), Some(J::Arr(arrows)), Some(J::Str(field))) =
                    (t.get("var"), t.get("arrows"), t.get("field"))
                else {
                    return unresolved(format!("{path}: malformed field term"));
                };
                let start = self.var(var, path)?;
                self.read(start, arrows, field, false)
            }
            _ => unresolved(format!("{path}: unknown term")),
        }
    }

    fn extent(&mut self, scope: &J, path: &str) -> Result<Vec<Row>, Stop> {
        let relation = str_of(scope.get("relation"), path)
            .map_err(|error| Stop::Unresolved(error.to_string()))?;
        let incoming = match scope.get("kind") {
            Some(J::Str(k)) if k == "all" => None,
            Some(J::Str(k)) if k == "incoming" => {
                let (Some(J::Str(arrow)), Some(target)) = (scope.get("arrow"), scope.get("target"))
                else {
                    return unresolved(format!("{path}: malformed incoming scope"));
                };
                Some((arrow, self.var(target, path)?.1))
            }
            _ => return unresolved(format!("{path}: unknown scope")),
        };
        if !self.work.charge(1) {
            return Err(Stop::Work);
        }
        let mut items = Vec::new();
        for (row, fields) in self.rows.range((relation.to_owned(), String::new())..) {
            if row.0 != relation {
                break;
            }
            if !self.work.charge(1) {
                return Err(Stop::Work);
            }
            if incoming
                .as_ref()
                .is_none_or(|(arrow, key)| fields.get(*arrow) == Some(key))
            {
                if self.extent_seen >= self.extent_cap {
                    return Err(Stop::Extent);
                }
                self.extent_seen += 1;
                items.push(row.clone());
            }
        }
        Ok(items)
    }

    fn eval(&mut self, f: &J, depth: u64, path: &str) -> Result<(bool, J), Stop> {
        if depth > self.depth_cap {
            return Err(Stop::Depth);
        }
        if !self.work.charge(1) {
            return Err(Stop::Work);
        }
        let Some(J::Str(kind)) = f.get("kind") else {
            return unresolved(format!("{path}: formula without a kind"));
        };
        match kind.as_str() {
            "true" => Ok((true, J::kind("true", vec![]))),
            "false" => Ok((false, J::kind("false", vec![]))),
            "cmp" => {
                let (Some(J::Str(op)), Some(l), Some(r)) =
                    (f.get("op"), f.get("lhs"), f.get("rhs"))
                else {
                    return unresolved(format!("{path}: malformed comparison"));
                };
                let l = self.term(l, &format!("{path}.lhs"))?;
                let r = self.term(r, &format!("{path}.rhs"))?;
                let ord = match (&l, &r) {
                    (Sc::Int(a), Sc::Int(b)) => a.cmp(b),
                    (Sc::Str(a), Sc::Str(b)) => a.as_bytes().cmp(b.as_bytes()),
                    (Sc::Date(a), Sc::Date(b)) => a.cmp(b),
                    (Sc::Bool(a), Sc::Bool(b)) => {
                        if !matches!(op.as_str(), "eq" | "ne") {
                            return unresolved("Bool has no ordering");
                        }
                        a.cmp(b)
                    }
                    _ => return unresolved("operand sorts differ"),
                };
                let holds = match op.as_str() {
                    "lt" => ord == Ordering::Less,
                    "le" => ord != Ordering::Greater,
                    "gt" => ord == Ordering::Greater,
                    "ge" => ord != Ordering::Less,
                    "eq" => ord == Ordering::Equal,
                    "ne" => ord != Ordering::Equal,
                    _ => return unresolved(format!("{path}: unknown operator")),
                };
                let show = |s: &Sc| match s {
                    Sc::Int(n) => J::obj(vec![("int", J::Int(i128::from(*n)))]),
                    Sc::Str(s) => J::obj(vec![("str", J::s(s))]),
                    Sc::Bool(b) => J::obj(vec![("bool", J::Bool(*b))]),
                    Sc::Date(d) => J::obj(vec![("date", J::s(d))]),
                };
                Ok((
                    holds,
                    J::kind(
                        "cmp",
                        vec![("op", J::s(op)), ("lhs", show(&l)), ("rhs", show(&r))],
                    ),
                ))
            }
            "and" | "or" => {
                let (Some(a), Some(b)) = (f.get("a"), f.get("b")) else {
                    return unresolved(format!("{path}: malformed connective"));
                };
                let (ta, wa) = self.eval(a, depth + 1, &format!("{path}.a"))?;
                let (tb, wb) = self.eval(b, depth + 1, &format!("{path}.b"))?;
                let and = kind == "and";
                let holds = if and { ta && tb } else { ta || tb };
                // The deciding side: a false conjunct, a true disjunct.
                let decider = match (and, ta, tb) {
                    (true, true, true) | (false, false, false) => {
                        J::Arr(vec![wa.clone(), wb.clone()])
                    }
                    (true, false, _) | (false, true, _) => wa.clone(),
                    _ => wb.clone(),
                };
                Ok((holds, J::kind(kind, vec![("decided_by", decider)])))
            }
            "for_all" | "exists" => {
                let (Some(J::Str(var)), Some(scope), Some(body)) =
                    (f.get("var"), f.get("scope"), f.get("body"))
                else {
                    return unresolved(format!("{path}: malformed quantifier"));
                };
                let items = self.extent(scope, &format!("{path}.scope"))?;
                let universal = kind == "for_all";
                let mut deciding: Option<(Row, J)> = None;
                for it in &items {
                    self.env.push((var.clone(), it.clone()));
                    let r = self.eval(body, depth + 1, &format!("{path}.body"));
                    self.env.pop();
                    let (t, w) = r?;
                    // A counterexample (for_all) or a witness (exists), first in key order.
                    if t != universal && deciding.is_none() {
                        deciding = Some((it.clone(), w));
                    }
                }
                let holds = if universal {
                    deciding.is_none()
                } else {
                    deciding.is_some()
                };
                let witness = match deciding {
                    Some(((rel, key), w)) => J::kind(
                        kind,
                        vec![
                            ("extent", J::Int(items.len() as i128)),
                            (
                                "row",
                                J::obj(vec![("relation", J::s(&rel)), ("key", J::s(&key))]),
                            ),
                            ("body", w),
                        ],
                    ),
                    None => J::kind(kind, vec![("extent", J::Int(items.len() as i128))]),
                };
                Ok((holds, witness))
            }
            _ => unresolved(format!("{path}: unknown formula kind")),
        }
    }
}

/// The outcome of evaluating a gate.
pub enum GateOutcome {
    Judged { holds: bool, witness: J },
    Unresolved(String),
    Stopped(&'static str),
}

/// Evaluate `formula` over `rows` at the optional `subject`, charging `work`.
pub fn evaluate(
    schema: &GSchema,
    rows: &GRows,
    subject: Option<Row>,
    formula: &J,
    work: &mut Work,
    extent_cap: u64,
    depth_cap: u64,
) -> GateOutcome {
    let mut ev = Ev {
        schema,
        rows,
        subject,
        env: Vec::new(),
        work,
        extent_cap,
        extent_seen: 0,
        depth_cap,
    };
    match ev.eval(formula, 0, "$.formula") {
        Ok((holds, witness)) => GateOutcome::Judged { holds, witness },
        Err(Stop::Unresolved(why)) => GateOutcome::Unresolved(why),
        Err(Stop::Work) => GateOutcome::Stopped("work"),
        Err(Stop::Extent) => GateOutcome::Stopped("rows"),
        Err(Stop::Depth) => GateOutcome::Stopped("depth"),
    }
}
