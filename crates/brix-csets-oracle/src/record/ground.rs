//! Independent grounding of an admitted gate formula over one row map: its
//! truth, the closed proposition it denotes, the positive proof term, and the
//! exact footprint of what was read. Written from the wire contract; it shares
//! no code with production's grounder or kernel.
use super::Id;
use crate::dpo::GRows;
use crate::json::J;
use crate::matcher::Work;
use crate::model::hex;
use crate::policy::{
    AttrTy, Formula, GTerm, Op, ProofLimits, RowId, Scalar, Schema2, Scope, VarRef,
};
use brix_canon::{CanonWriter, Digest, Domain};
use std::cmp::Ordering;

/// The gate kernel refuses deeper propositions whatever the policy allows.
const KERNEL_DEPTH: u32 = 128;
const MAX_STRING: usize = 4096;

pub(super) enum Stop {
    /// The record claims a judgment that these rows and limits do not support.
    Refused(&'static str),
    /// This verification's own budget ran out: no verdict.
    Work,
}

pub(crate) struct Grounded {
    pub(super) proposition: Vec<u8>,
    pub(super) term: Vec<u8>,
    pub(super) reads: J,
}

/// What a formula's proof limits allow to be said about it.
pub(crate) enum Verdict {
    Holds(Grounded),
    Fails,
    /// Neither it nor its negation is proved within the limits, or it reads
    /// something that is not there.
    Undecided(&'static str),
}

/// One grounded subformula. `term` proves `prop` when it holds, and otherwise
/// its dual: conjunction and disjunction swapped, every comparison negated. The
/// dual has as many nodes and levels as `prop`, so one count serves both.
struct Node {
    holds: bool,
    prop: Vec<u8>,
    term: Vec<u8>,
    props: u64,
    terms: u64,
    depth: u32,
}

/// `ordinal` followed by the already canonical `parts`.
fn tagged(ordinal: u64, parts: &[&[u8]]) -> Vec<u8> {
    let mut w = CanonWriter::new();
    w.write_uint(ordinal);
    let mut out = w.finish();
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

fn constant(id: Digest) -> Vec<u8> {
    let mut w = CanonWriter::new();
    w.write_enum(0, |w| w.write_bytes(id.as_bytes()));
    w.finish()
}

fn leaf(holds: bool, prop: Vec<u8>, term: Vec<u8>) -> Node {
    Node {
        holds,
        prop,
        term,
        props: 1,
        terms: 1,
        depth: 1,
    }
}

fn truth(holds: bool) -> Node {
    // Falsehood is refuted by proving its dual, which is truth.
    let top = constant(Digest::of(Domain::Value, b"brix.kernel.gate.top@1"));
    let prop = if holds {
        tagged(4, &[&top, &top])
    } else {
        constant(Digest::of(Domain::Value, b"brix.kernel.gate.bot@1"))
    };
    leaf(holds, prop, tagged(10, &[&top]))
}

/// A true conjunction and a false disjunction need both sides. The other two
/// outcomes follow from the first side that has the same outcome.
fn join(conjunction: bool, a: Node, b: Node) -> Node {
    let holds = if conjunction {
        a.holds && b.holds
    } else {
        a.holds || b.holds
    };
    let (term, terms) = if holds == conjunction {
        (tagged(3, &[&a.term, &b.term]), a.terms + b.terms + 1)
    } else if a.holds == holds {
        (tagged(6, &[&a.term]), a.terms + 1)
    } else {
        (tagged(7, &[&b.term]), b.terms + 1)
    };
    Node {
        holds,
        prop: tagged(if conjunction { 2 } else { 3 }, &[&a.prop, &b.prop]),
        term,
        props: a.props + b.props + 1,
        terms,
        depth: a.depth.max(b.depth) + 1,
    }
}

fn sort(s: &Scalar) -> u64 {
    match s {
        Scalar::Int(_) => 0,
        Scalar::Str(_) => 1,
        Scalar::Bool(_) => 2,
        Scalar::Date(_) => 3,
    }
}

fn write_scalar(w: &mut CanonWriter, s: &Scalar) {
    w.write_uint(sort(s));
    match s {
        Scalar::Int(v) => w.write_int(*v),
        Scalar::Str(v) | Scalar::Date(v) => w.write_str(v),
        Scalar::Bool(v) => w.write_bool(*v),
    }
}

fn scalar_constant(s: &Scalar) -> Vec<u8> {
    let mut w = CanonWriter::new();
    w.write_tag("brix.kernel.scalar@1");
    write_scalar(&mut w, s);
    constant(w.digest(Domain::Value))
}

fn compare(op: Op, a: &Scalar, b: &Scalar) -> Result<Node, Stop> {
    let ordering = match (a, b) {
        (Scalar::Int(a), Scalar::Int(b)) => a.cmp(b),
        // Both operands passed Gregorian YYYY-MM-DD validation.
        (Scalar::Date(a), Scalar::Date(b)) => a.cmp(b),
        (Scalar::Str(a), Scalar::Str(b)) if a.len() <= MAX_STRING && b.len() <= MAX_STRING => {
            a.cmp(b)
        }
        (Scalar::Bool(a), Scalar::Bool(b)) if matches!(op, Op::Eq | Op::Ne) => a.cmp(b),
        _ => return Err(Stop::Refused("gate_comparison_is_not_defined")),
    };
    // Each operator with its number and the number of its complement.
    let (holds, ordinal, complement) = match op {
        Op::Lt => (ordering == Ordering::Less, 0, 3),
        Op::Le => (ordering != Ordering::Greater, 1, 2),
        Op::Gt => (ordering == Ordering::Greater, 2, 1),
        Op::Ge => (ordering != Ordering::Less, 3, 0),
        Op::Eq => (ordering == Ordering::Equal, 4, 5),
        Op::Ne => (ordering != Ordering::Equal, 5, 4),
    };
    let (left, right) = (scalar_constant(a), scalar_constant(b));
    let shown = if holds { ordinal } else { complement };
    // Equality is reflexivity; any other comparison is a computed primitive.
    let term = if shown == 4 {
        tagged(10, &[&left])
    } else {
        let mut term = CanonWriter::new();
        term.write_enum(19, |w| {
            w.write_uint(shown);
            write_scalar(w, a);
            write_scalar(w, b);
        });
        term.finish()
    };
    if matches!(op, Op::Eq) {
        return Ok(leaf(holds, tagged(4, &[&left, &right]), term));
    }
    let mut predicate = CanonWriter::new();
    predicate.write_tag("brix.kernel.scalar-cmp@1");
    predicate.write_uint(ordinal);
    predicate.write_uint(sort(a));
    let predicate = predicate.digest(Domain::Value);
    let mut prop = CanonWriter::new();
    prop.write_enum(6, |w| {
        w.write_bytes(predicate.as_bytes());
        w.write_list([left, right]);
    });
    Ok(leaf(holds, prop.finish(), term))
}

struct Grounder<'a> {
    schema: &'a Schema2,
    rows: &'a GRows,
    subject: Option<&'a Id>,
    limits: &'a ProofLimits,
    work: &'a mut Work,
    env: Vec<(&'a str, Id)>,
    nodes: u32,
    extent_rows: u32,
    lookups: u64,
    extents: u64,
    reads: CanonWriter,
}

impl<'a> Grounder<'a> {
    fn charge(&mut self, n: u64) -> Result<(), Stop> {
        if self.work.charge(n) {
            Ok(())
        } else {
            Err(Stop::Work)
        }
    }

    fn var(&self, var: &VarRef) -> Result<Id, Stop> {
        match var {
            VarRef::Subject => self.subject.cloned(),
            VarRef::Bound { name } => self
                .env
                .iter()
                .rev()
                .find(|(bound, _)| bound == name)
                .map(|(_, id)| id.clone()),
        }
        .ok_or(Stop::Refused("gate_variable_is_unbound"))
    }

    fn lookup(&mut self, id: &Id, field: &str) -> Result<String, Stop> {
        self.charge(1)?;
        self.lookups += 1;
        let relation = self
            .schema
            .catalogue
            .relations
            .get(&id.0)
            .ok_or(Stop::Refused("gate_reads_an_unknown_relation"))?;
        let value = self
            .rows
            .get(id)
            .and_then(|fields| {
                if field == relation.key_field {
                    Some(&id.1)
                } else {
                    fields.get(field)
                }
            })
            .ok_or(Stop::Refused("gate_reads_a_missing_value"))?
            .clone();
        self.reads.write_tag("lookup");
        for part in [&id.0, &id.1, field, &value] {
            self.reads.write_str(part);
        }
        Ok(value)
    }

    fn term(&mut self, term: &GTerm) -> Result<Scalar, Stop> {
        let (mut at, arrows, field, fixed) = match term {
            GTerm::Lit(value) => return Ok(value.clone()),
            GTerm::Field { var, arrows, field } => {
                (self.var(var)?, arrows.as_slice(), field, false)
            }
            GTerm::Fixed {
                row: RowId { relation, key },
                field,
            } => ((relation.clone(), key.clone()), &[][..], field, true),
        };
        let catalogue = &self.schema.catalogue;
        for arrow in arrows {
            let target = catalogue
                .relations
                .get(&at.0)
                .and_then(|r| r.arrows.get(arrow))
                .ok_or(Stop::Refused("gate_follows_an_undeclared_arrow"))?;
            let key = self.lookup(&at, arrow)?;
            at = (target.clone(), key);
        }
        let relation = catalogue
            .relations
            .get(&at.0)
            .ok_or(Stop::Refused("gate_reads_an_unknown_relation"))?;
        // A reached row's own key is known without reading it. A fixed row's
        // key is a claim that the row exists, so it is looked up.
        if *field == relation.key_field && !fixed {
            return Ok(Scalar::Str(at.1));
        }
        let ty = relation.attributes.get(field).copied();
        let value = self.lookup(&at, field)?;
        let malformed = Stop::Refused("gate_reads_a_malformed_value");
        match ty.unwrap_or(AttrTy::Str) {
            AttrTy::Str => Ok(Scalar::Str(value)),
            AttrTy::Int => crate::model::canonical_i64(&value)
                .map(Scalar::Int)
                .map_err(|_| malformed),
            AttrTy::Bool => match value.as_str() {
                "true" => Ok(Scalar::Bool(true)),
                "false" => Ok(Scalar::Bool(false)),
                _ => Err(malformed),
            },
            AttrTy::Date if crate::model::valid_date(&value) => Ok(Scalar::Date(value)),
            AttrTy::Date => Err(malformed),
        }
    }

    /// Members of a scope in key order. An empty extent is recorded like any
    /// other: "nothing was there" is a read too.
    fn extent(&mut self, scope: &Scope) -> Result<Vec<Id>, Stop> {
        let (relation, incoming) = match scope {
            Scope::All { relation } => (relation, None),
            Scope::Incoming {
                relation,
                arrow,
                target,
            } => (relation, Some((arrow, self.var(target)?))),
        };
        self.charge(1)?;
        self.extents += 1;
        let mut members = Vec::new();
        let rows = self.rows;
        for (id, fields) in rows
            .range((relation.clone(), String::new())..)
            .take_while(|(id, _)| id.0 == *relation)
        {
            self.charge(1)?;
            if incoming
                .as_ref()
                .is_none_or(|(arrow, target)| fields.get(*arrow) == Some(&target.1))
            {
                if self.extent_rows >= self.limits.extent_rows {
                    return Err(Stop::Refused("gate_proof_exceeds_its_limits"));
                }
                self.extent_rows += 1;
                members.push(id.clone());
            }
        }
        self.reads.write_tag("extent");
        match &incoming {
            None => {
                self.reads.write_tag("all");
                self.reads.write_str(relation);
            }
            Some((arrow, target)) => {
                self.reads.write_tag("incoming");
                for part in [relation, *arrow, &target.0, &target.1] {
                    self.reads.write_str(part);
                }
            }
        }
        self.reads.write_uint(members.len() as u64);
        for id in &members {
            self.reads.write_str(&id.1);
        }
        Ok(members)
    }

    fn deep(&self, depth: u32) -> Result<(), Stop> {
        if depth > self.limits.depth {
            return Err(Stop::Refused("gate_proof_exceeds_its_limits"));
        }
        Ok(())
    }

    fn ground(&mut self, formula: &'a Formula, depth: u32) -> Result<Node, Stop> {
        self.deep(depth)?;
        if self.nodes >= self.limits.nodes {
            return Err(Stop::Refused("gate_proof_exceeds_its_limits"));
        }
        self.nodes += 1;
        self.charge(1)?;
        match formula {
            Formula::True => Ok(truth(true)),
            Formula::False => Ok(truth(false)),
            Formula::Cmp { op, lhs, rhs } => {
                let a = self.term(lhs)?;
                let b = self.term(rhs)?;
                compare(*op, &a, &b)
            }
            // Both sides are always judged: a proposition names each of them.
            Formula::And(a, b) | Formula::Or(a, b) => {
                let left = self.ground(a, depth + 1)?;
                let right = self.ground(b, depth + 1)?;
                Ok(join(matches!(formula, Formula::And(..)), left, right))
            }
            Formula::ForAll { var, scope, body } | Formula::Exists { var, scope, body } => {
                let members = self.extent(scope)?;
                let universal = matches!(formula, Formula::ForAll { .. });
                self.fold(universal, &members, var, body, depth + 1)
            }
        }
    }

    /// A quantifier is the balanced conjunction or disjunction of its members;
    /// the larger half is on the left. An empty one is its unit.
    fn fold(
        &mut self,
        universal: bool,
        members: &[Id],
        var: &'a str,
        body: &'a Formula,
        depth: u32,
    ) -> Result<Node, Stop> {
        self.deep(depth)?;
        match members {
            [] => Ok(truth(universal)),
            [one] => {
                self.env.push((var, one.clone()));
                let node = self.ground(body, depth + 1);
                self.env.pop();
                node
            }
            _ => {
                let (a, b) = members.split_at(members.len().div_ceil(2));
                let left = self.fold(universal, a, var, body, depth + 1)?;
                let right = self.fold(universal, b, var, body, depth + 1)?;
                Ok(join(universal, left, right))
            }
        }
    }
}

/// Ground `formula` and require that the kernel would accept a proof of it, or
/// of its negation, within `limits`: one step for every proposition node and
/// one for every proof node, and one level of depth for every nesting. `None`
/// means this verification's own work ran out.
pub(crate) fn judge(
    formula: &Formula,
    limits: &ProofLimits,
    schema: &Schema2,
    rows: &GRows,
    subject: Option<&Id>,
    work: &mut Work,
) -> Option<Verdict> {
    let mut reads = CanonWriter::new();
    reads.write_tag("brix.world.gate-reads@1");
    let mut g = Grounder {
        schema,
        rows,
        subject,
        limits,
        work,
        env: Vec::new(),
        nodes: 0,
        extent_rows: 0,
        lookups: 0,
        extents: 0,
        reads,
    };
    let node = match g.ground(formula, 0) {
        Ok(node) => node,
        Err(Stop::Refused(why)) => return Some(Verdict::Undecided(why)),
        Err(Stop::Work) => return None,
    };
    // A proof is stored behind the digest of the context it was checked in.
    let mut context = CanonWriter::new();
    context.write_bytes(&[0; 32]);
    let bytes = context.finish().len() + node.term.len();
    if node.props + node.terms > limits.steps
        || node.depth > limits.depth.min(KERNEL_DEPTH)
        || bytes > limits.bytes as usize
    {
        return Some(Verdict::Undecided("gate_proof_exceeds_its_limits"));
    }
    Some(if node.holds {
        Verdict::Holds(Grounded {
            proposition: node.prop,
            term: node.term,
            reads: reads_doc(g.reads, g.extents, g.lookups),
        })
    } else {
        Verdict::Fails
    })
}

/// [`judge`] for a record, which must carry the proof of a formula that holds.
pub(super) fn ground(
    formula: &Formula,
    limits: &ProofLimits,
    schema: &Schema2,
    rows: &GRows,
    subject: Option<&Id>,
    work: &mut Work,
) -> Result<Grounded, Stop> {
    match judge(formula, limits, schema, rows, subject, work) {
        Some(Verdict::Holds(grounded)) => Ok(grounded),
        Some(Verdict::Fails) => Err(Stop::Refused("gate_does_not_hold")),
        Some(Verdict::Undecided(why)) => Err(Stop::Refused(why)),
        None => Err(Stop::Work),
    }
}

pub(super) fn reads_doc(reads: CanonWriter, extents: u64, lookups: u64) -> J {
    let footprint = hex(reads.digest(Domain::Value).as_bytes());
    J::obj(vec![
        ("footprint", J::s(&footprint)),
        ("extents", J::Int(i128::from(extents))),
        ("lookups", J::Int(i128::from(lookups))),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{parse, Limits};
    use crate::policy::dec_schema;

    const LIMITS: ProofLimits = ProofLimits {
        nodes: 6,
        extent_rows: 5,
        bytes: 65_536,
        steps: 18,
        depth: 5,
    };

    fn world(closed: Option<usize>) -> (Schema2, GRows, Formula) {
        let doc = parse(
            br#"{"catalogue":{"relations":{"B":{"key_field":"id","attributes":{"open":"bool"},"arrows":{}}},"equations":[]},"policy":{"actions":[],"immutable_fields":[],"gates":{},"denials":[]},"profile":{"format":"brix.world.replay-profile@1","digest":"0000000000000000000000000000000000000000000000000000000000000000"}}"#,
            &Limits::BETA1,
        )
        .unwrap();
        let rows = (0..5)
            .map(|i| {
                let open = (closed != Some(i)).to_string();
                let fields = [("open".to_owned(), open)].into_iter().collect();
                (("B".to_owned(), format!("b{i}")), fields)
            })
            .collect();
        let formula = Formula::ForAll {
            var: "b".into(),
            scope: Scope::All {
                relation: "B".into(),
            },
            body: Box::new(Formula::Cmp {
                op: Op::Eq,
                lhs: GTerm::Field {
                    var: VarRef::Bound { name: "b".into() },
                    arrows: vec![],
                    field: "open".into(),
                },
                rhs: GTerm::Lit(Scalar::Bool(true)),
            }),
        };
        (dec_schema(&doc, "$").unwrap(), rows, formula)
    }

    fn judge(limits: &ProofLimits, closed: Option<usize>) -> Result<(), &'static str> {
        let (schema, rows, formula) = world(closed);
        match ground(
            &formula,
            limits,
            &schema,
            &rows,
            None,
            &mut Work::unbounded(),
        ) {
            Ok(_) => Ok(()),
            Err(Stop::Refused(why)) => Err(why),
            Err(Stop::Work) => Err("work"),
        }
    }

    /// The least limits production accepts for this shape are measured in
    /// `brix-kb/tests/oracle_formula_gates.rs`; one less of any is refused.
    #[test]
    fn each_limit_is_exact() {
        assert_eq!(judge(&LIMITS, None), Ok(()));
        let over = Err("gate_proof_exceeds_its_limits");
        let less = [
            ProofLimits { nodes: 5, ..LIMITS },
            ProofLimits {
                extent_rows: 4,
                ..LIMITS
            },
            ProofLimits {
                steps: 17,
                ..LIMITS
            },
            ProofLimits { depth: 4, ..LIMITS },
        ];
        for limits in less {
            assert_eq!(judge(&limits, None), over, "{limits:?}");
        }
    }

    #[test]
    fn one_false_member_refutes_a_universal() {
        for i in 0..5 {
            assert_eq!(judge(&LIMITS, Some(i)), Err("gate_does_not_hold"));
        }
    }

    #[test]
    fn a_missing_value_or_unbound_variable_is_refused() {
        let (schema, mut rows, formula) = world(None);
        let run = |rows: &GRows, formula: &Formula| {
            let work = &mut Work::unbounded();
            match ground(formula, &LIMITS, &schema, rows, None, work) {
                Err(Stop::Refused(why)) => why,
                _ => panic!("accepted"),
            }
        };
        let Formula::ForAll { body, .. } = &formula else {
            unreachable!()
        };
        assert_eq!(run(&rows, body), "gate_variable_is_unbound");
        rows.values_mut().next_back().unwrap().clear();
        assert_eq!(run(&rows, &formula), "gate_reads_a_missing_value");
    }
}
