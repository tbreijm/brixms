//! Independent finite decision evaluation for schedule feasibility. This
//! accepts a closed subset: declared scalar inputs, prioritized proposals
//! with conjunctive guards and Boolean results, and one complete commit pool.
//! It does not validate audit bundles or authorize publication.

use super::{Ev, GSchema, GateOutcome, Row, Sc, Stop};
use crate::dpo::GRows;
use crate::json::{OErr, J};
use crate::matcher::Work;
use crate::model::{canonical_i64, Map};
use crate::policy::{AttrTy, Input, InputRead, Requirement};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct Decision {
    inputs: Map<Input>,
    rules: Vec<Proposal>,
}

#[derive(Clone, Debug)]
struct Proposal {
    name: String,
    priority: u64,
    tests: Vec<Test>,
    allow: bool,
}

#[derive(Clone, Debug)]
enum Test {
    Literal(bool),
    Equals(String, Sc, bool),
}

fn invalid() -> OErr {
    OErr::new(
        "$.gates.decision",
        "invalid or unsupported finite decision program",
    )
}

// The lexer consumes every byte. Reject escapes, comments and other language
// extensions until their semantics are represented here.
fn tokens(mut s: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    while !s.is_empty() {
        s = s.trim_start_matches([' ', '\n', '\r', '\t']);
        if s.is_empty() {
            break;
        }
        let n = if let Some(tail) = s.strip_prefix('"') {
            let end = tail.find('"')?;
            if tail[..end].chars().any(|c| c == '\\' || c.is_control()) {
                return None;
            }
            end + 2
        } else if ["==", "!=", "&&"].iter().any(|op| s.starts_with(op)) {
            2
        } else if s.starts_with(['(', ')', ':', ',', '=']) {
            1
        } else {
            s.bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count()
        };
        if n == 0 || out.len() >= 2048 {
            return None;
        }
        out.push(&s[..n]);
        s = &s[n..];
    }
    Some(out)
}

struct Parser<'s>(std::iter::Peekable<std::vec::IntoIter<&'s str>>);
impl<'s> Parser<'s> {
    fn take(&mut self, token: &str) -> bool {
        self.0.next_if_eq(&token).is_some()
    }
    fn expect(&mut self, token: &str) -> Option<()> {
        self.take(token).then_some(())
    }
    fn name(&mut self) -> Option<&'s str> {
        let word = self.0.next()?;
        let keywords = "config regime gen rule fn let show witness true false use match prove why audit then and propose priority when commit from input for in where not exists yield otherwise decide rel key select group by export per";
        (word.as_bytes().first()?.is_ascii_alphabetic()
            && !keywords.split_ascii_whitespace().any(|k| k == word))
        .then_some(word)
    }
    fn test(&mut self, inputs: &Map<Input>) -> Option<Test> {
        if self.take("true") {
            return Some(Test::Literal(true));
        }
        if self.take("false") {
            return Some(Test::Literal(false));
        }
        let alias = self.name()?;
        let ty = inputs.get(alias)?.ty;
        let equal = if self.take("==") {
            true
        } else if self.take("!=") {
            false
        } else if ty == AttrTy::Bool {
            return Some(Test::Equals(alias.into(), Sc::Bool(true), true));
        } else {
            return None;
        };
        let raw = self.0.next()?;
        let value = match ty {
            AttrTy::Str => Sc::Str(raw.strip_prefix('"')?.strip_suffix('"')?.into()),
            AttrTy::Int => Sc::Int(canonical_i64(raw).ok()?),
            AttrTy::Bool => Sc::Bool(raw.parse().ok()?),
            AttrTy::Date => return None,
        };
        Some(Test::Equals(alias.into(), value, equal))
    }

    fn program(mut self, inputs: &Map<Input>) -> Option<Vec<Proposal>> {
        let mut names = BTreeSet::new();
        while self.take("input") {
            let name = self.name()?;
            if !names.insert(name) {
                return None;
            }
            self.expect(":")?;
            self.expect(match inputs.get(name)?.ty {
                AttrTy::Bool => "Bool",
                AttrTy::Str => "Str",
                AttrTy::Int => "Int",
                AttrTy::Date => return None,
            })?;
        }
        if names.len() != inputs.len() {
            return None;
        }
        let mut proposals = Vec::new();
        let mut pool = BTreeSet::new();
        let mut priorities = BTreeSet::new();
        while self.take("propose") {
            let name = self.name()?;
            if !names.insert(name) || proposals.len() >= 64 {
                return None;
            }
            pool.insert(name);
            self.expect("(")?;
            self.expect(")")?;
            self.expect("priority")?;
            let priority = self.0.next()?.parse::<u64>().ok()?;
            if !priorities.insert(priority) {
                return None;
            }
            self.expect("when")?;
            let mut tests = vec![self.test(inputs)?];
            while self.take("&&") {
                if tests.len() >= 32 {
                    return None;
                }
                tests.push(self.test(inputs)?);
            }
            self.expect("=")?;
            let allow = self.0.next()?.parse::<bool>().ok()?;
            proposals.push(Proposal {
                name: name.into(),
                priority,
                tests,
                allow,
            });
        }
        self.expect("commit")?;
        if !names.insert(self.name()?) {
            return None;
        }
        self.expect("from")?;
        self.expect("(")?;
        loop {
            if !pool.remove(self.name()?) {
                return None;
            }
            if !self.take(",") {
                break;
            }
        }
        self.expect(")")?;
        if !pool.is_empty() || self.0.next().is_some() {
            return None;
        }
        proposals.sort_by_key(|r| r.priority);
        Some(proposals)
    }
}

impl Decision {
    pub(crate) fn compile(req: &Requirement) -> Result<Self, OErr> {
        let Requirement::DecisionAllows { source, inputs, .. } = req else {
            return Err(invalid());
        };
        let rules = tokens(source)
            .and_then(|ts| Parser(ts.into_iter().peekable()).program(inputs))
            .ok_or_else(invalid)?;
        Ok(Self {
            inputs: inputs.clone(),
            rules,
        })
    }

    pub(crate) fn evaluate(
        &self,
        schema: &GSchema,
        rows: &GRows,
        subject: Option<Row>,
        work: &mut Work,
    ) -> GateOutcome {
        let mut ev = Ev {
            schema,
            rows,
            subject,
            env: Vec::new(),
            work,
            extent_cap: u64::MAX,
            extent_seen: 0,
            depth_cap: 64,
        };
        match self.run(&mut ev) {
            Ok(Some(p)) => GateOutcome::Judged {
                holds: p.allow,
                witness: J::s(&p.name),
            },
            Ok(None) => GateOutcome::Unresolved("no proposal selected".into()),
            Err(Stop::Unresolved(why)) => GateOutcome::Unresolved(why),
            Err(Stop::Work) => GateOutcome::Stopped("work"),
            Err(Stop::Depth) => GateOutcome::Stopped("depth"),
            Err(Stop::Extent) => GateOutcome::Stopped("rows"),
        }
    }

    fn run(&self, ev: &mut Ev<'_>) -> Result<Option<&Proposal>, Stop> {
        // Resolve even unused inputs before settlement. An unavailable fixed
        // read must not silently authorize a fallback.
        let mut values = Map::new();
        for (alias, input) in &self.inputs {
            let subject = || {
                ev.subject
                    .clone()
                    .ok_or_else(|| Stop::Unresolved("missing subject".into()))
            };
            let value = match &input.read {
                InputRead::Fixed { row, field } => {
                    ev.read((row.relation.clone(), row.key.clone()), &[], field, true)?
                }
                InputRead::Subject { field } => ev.read(subject()?, &[], field, true)?,
                InputRead::Path { arrows, field } => {
                    let path: Vec<_> = arrows.iter().map(|a| J::s(a)).collect();
                    ev.read(subject()?, &path, field, true)?
                }
                InputRead::IncomingCount { relation, arrow } => {
                    let target = subject()?;
                    if !ev.work.charge(1 + ev.rows.len() as u64) {
                        return Err(Stop::Work);
                    }
                    Sc::Int(
                        ev.rows
                            .iter()
                            .filter(|((r, _), f)| r == relation && f.get(arrow) == Some(&target.1))
                            .count() as i64,
                    )
                }
            };
            values.insert(alias.clone(), value);
        }
        for proposal in &self.rules {
            if !ev.work.charge(1 + proposal.tests.len() as u64) {
                return Err(Stop::Work);
            }
            if proposal.tests.iter().all(|t| match t {
                Test::Literal(v) => *v,
                Test::Equals(k, v, eq) => (values.get(k) == Some(v)) == *eq,
            }) {
                return Ok(Some(proposal));
            }
        }
        Ok(None)
    }
}

/// Preflight even gates on untouched relations. Keep the parsed program for
/// every trial in the exhaustive schedule search.
pub(crate) fn programs(
    schema: &GSchema,
    gates: &[crate::plan::Gate],
    work: &mut Work,
) -> Result<Map<Decision>, crate::plan::Stop> {
    use crate::plan::{Change, On, Stop as PlanStop};
    use crate::policy::{self as p, Role};
    let mut names = BTreeSet::new();
    let mut programs = Map::new();

    for gate in gates {
        if gate.name.is_empty() || !names.insert(&gate.name) {
            return Err(PlanStop::Invalid("empty or duplicate gate name".into()));
        }
        if gate.formula.get("kind") != Some(&J::s("decision_allows")) {
            continue;
        }
        if !work.charge(crate::json::canon(&gate.formula).len() as u64) {
            return Err(PlanStop::Limit("work"));
        }
        let on = match &gate.on {
            On::Row(relation, change) if schema.relations.contains_key(relation) => p::On::Row {
                relation: relation.clone(),
                change: match change {
                    Change::Add => p::Change::Add,
                    Change::Remove => p::Change::Remove,
                    Change::Update => p::Change::Update,
                },
            },
            On::EveryUnit => p::On::EveryUnit,
            On::Finish if !gate.authorization => p::On::FinishIntegrity,
            _ => return Err(PlanStop::Invalid("invalid decision trigger".into())),
        };
        let invalid = |e: OErr| PlanStop::Invalid(e.reason);
        let checked = p::Gate {
            on,
            role: if gate.authorization {
                Role::Authorization
            } else {
                Role::Integrity
            },
            requirement: p::dec_requirement(&gate.formula, "$.gates.decision").map_err(invalid)?,
        };
        p::validate_gate(&schema.relations, &checked).map_err(invalid)?;
        programs.insert(
            gate.name.clone(),
            Decision::compile(&checked.requirement).map_err(invalid)?,
        );
    }
    Ok(programs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::RowId;

    #[test]
    fn one_commit_pool_must_bind_all_candidates_and_consume_all_tokens() {
        let inputs = Map::new();
        let parses = |source: &str| {
            tokens(source)
                .and_then(|ts| Parser(ts.into_iter().peekable()).program(&inputs))
                .is_some()
        };
        let proposals = "propose yes() priority 1 when true = true\npropose no() priority 2 when true = false\n";
        let valid = format!("{proposals}commit c from (no, yes)");
        assert!(parses(&valid));
        for bad in [
            valid.replace("no, yes", "no"),
            valid.replace("no, yes", "no, no"),
            valid.replace("no, yes", "other, yes"),
            valid.replace("priority 2", "priority 1"),
            valid.replace("when true", "when missing"),
            valid.replace("yes", "when"),
            format!("{valid} garbage"),
            format!("{valid} #"),
            format!("{valid} commit d from (no)"),
        ] {
            assert!(!parses(&bad), "{bad}");
        }
    }

    #[test]
    fn resolves_paths_and_all_fixed_reads_and_stops_before_unmetered_settlement() {
        let schema = GSchema::decode(
            &crate::json::parse(
                br#"{"relations":{
            "item":{"key_field":"id","attributes":{},"arrows":{"owner":"person"}},
            "person":{"key_field":"id","attributes":{"enabled":"bool"},"arrows":{}}
        }}"#,
                &crate::json::Limits::BETA1,
            )
            .unwrap(),
        )
        .unwrap();
        let inputs = Map::from([
            (
                "enabled".into(),
                Input {
                    ty: AttrTy::Bool,
                    read: InputRead::Path {
                        arrows: vec!["owner".into()],
                        field: "enabled".into(),
                    },
                },
            ),
            (
                "fixed".into(),
                Input {
                    ty: AttrTy::Str,
                    read: InputRead::Fixed {
                        row: RowId {
                            relation: "person".into(),
                            key: "p".into(),
                        },
                        field: "id".into(),
                    },
                },
            ),
        ]);
        let source="input enabled: Bool\ninput fixed: Str\npropose no() priority 7 when true = false\npropose yes() priority 2 when enabled && fixed != \"blocked\" = true\ncommit c from (no,yes)";
        let rules = Parser(tokens(source).unwrap().into_iter().peekable())
            .program(&inputs)
            .unwrap();
        let program = Decision { inputs, rules };
        let item = ("item".into(), "i".into());
        let person = ("person".into(), "p".into());
        let mut rows = GRows::from([
            (item.clone(), Map::from([("owner".into(), "p".into())])),
            (
                person.clone(),
                Map::from([("enabled".into(), "true".into())]),
            ),
        ]);
        let run = |rows: &GRows, budget: u64| {
            program.evaluate(&schema, rows, Some(item.clone()), &mut Work::new(budget))
        };
        assert!(matches!(
            run(&rows, 100),
            GateOutcome::Judged { holds: true, .. }
        ));
        assert!(matches!(run(&rows, 3), GateOutcome::Stopped("work")));
        rows.get_mut(&person)
            .unwrap()
            .insert("enabled".into(), "false".into());
        assert!(matches!(
            run(&rows, 100),
            GateOutcome::Judged { holds: false, .. }
        ));
        rows.remove(&person);
        assert!(matches!(run(&rows, 100), GateOutcome::Unresolved(_)));
    }
}
