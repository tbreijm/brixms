//! Grounding of an admitted GatePropV1 formula over one pinned row map, its
//! deterministic proof elaboration, and the fresh kernel check.
//!
//! `judge` and `verify` share one derivation: a retained report is accepted only
//! when the independently rebuilt evidence equals it byte for byte, so a proof
//! cannot be transplanted to other rows, another parent or another program.
use super::kernel::ProofGatePolarity;
use super::prop::{Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef};
use super::{GateKernelEvidence, ProofGateRole};
use crate::world::transition_preview::{
    publication::{digest_json, document_digest},
    AttrType, Base, PreviewError, RowId, Rows, Schema,
};
use crate::world::WorldKey;
use brix_canon::{CanonWriter, Canonical, Date, Digest, Domain};
use brix_kernel::{
    check_gate_term, cmp_pred, scalar_id, Budget, ExplicitTerm, ObjectTerm, Prop, Scalar, ScalarOp,
    TermKind, Verdict, GATE_PROFILE_V1, NO_AXIOMS_PROFILE_V1, PROOF_REGIME_PROFILE_V1,
};
use brix_semantic::{
    encode_context_model_v2, ArtifactRefV2, ContextDimensionsV2, ContextId, ContextModelV2,
    ContextResolverV2, PropositionId, ScenarioModeV2,
};
use serde::{Deserialize, Serialize};

const PROGRAM_KIND: &str = "brix.world.gate-program-summary@1";
const BINDING_KIND: &str = "brix.world.gate-binding@1";
const FORMULA_TAG: &str = "brix.world.gate-formula@1";
const PROFILE: &str = "brix.world.proof-gate.gate-prop@1";
pub const GRADE: &str = "proven";
pub const TRUSTED: [&str; 2] = ["brix-kernel", "inst"];

/// Which world a judgment read. Authorization reads the exact unit parent;
/// integrity reads the site result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Parent,
    Result,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgedAt {
    pub side: Side,
    pub parent: Base,
    #[serde(with = "digest_json")]
    pub rows: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormulaEvidence {
    pub kernel: GateKernelEvidence,
    /// `Some("proven")` only for a positive proof; a dual carries no grade.
    pub grade: Option<String>,
    pub trusted_components: Vec<String>,
    #[serde(with = "digest_json")]
    pub gate_program: Digest,
    #[serde(with = "digest_json")]
    pub reads: Digest,
    pub judged_at: JudgedAt,
}

/// Everything the judgment is a function of. Built by the caller from verified
/// rows and the authenticated policy; never from a retained report.
pub struct FormulaInput<'a> {
    pub schema: &'a Schema,
    pub schema_digest: Digest,
    /// Digest of the authenticated gate declaration.
    pub policy: Digest,
    pub program: Digest,
    pub gate: &'a str,
    pub role: ProofGateRole,
    pub formula: &'a Formula,
    pub limits: ProofLimits,
    pub parent: Base,
    pub request: Digest,
    /// Canonical identity of the site (step index, net or finish).
    pub site: &'a str,
    pub subject: Option<&'a RowId>,
    pub rows: &'a Rows,
    pub side: Side,
    pub rows_digest: Digest,
}

pub struct Judged {
    pub evidence: FormulaEvidence,
}

impl Judged {
    pub fn holds(&self) -> bool {
        self.evidence.kernel.polarity == ProofGatePolarity::Holds
    }
}

pub fn formula_digest(formula: &Formula) -> Result<Digest, PreviewError> {
    document_digest(FORMULA_TAG, formula)
}

fn inconclusive(gate: &str, reason: impl Into<String>) -> PreviewError {
    PreviewError::GateInconclusive {
        gate: gate.into(),
        reason: reason.into(),
    }
}

struct Node {
    holds: bool,
    pos: Prop,
    dual: Prop,
    term: TermKind,
}

fn top_id() -> PropositionId {
    PropositionId::from_canon(b"brix.kernel.gate.top@1")
}
fn top() -> Prop {
    Prop::Eq(ObjectTerm::Const(top_id()), ObjectTerm::Const(top_id()))
}
fn bot() -> Prop {
    Prop::Atom(PropositionId::from_canon(b"brix.kernel.gate.bot@1"))
}
fn refl_top() -> TermKind {
    TermKind::Refl(ObjectTerm::Const(top_id()))
}

fn and(a: Node, b: Node) -> Node {
    let holds = a.holds && b.holds;
    let term = if holds {
        TermKind::Pair {
            fst: Box::new(a.term),
            snd: Box::new(b.term),
        }
    } else if !a.holds {
        TermKind::Inl(Box::new(a.term))
    } else {
        TermKind::Inr(Box::new(b.term))
    };
    Node {
        holds,
        pos: Prop::Prod(Box::new(a.pos), Box::new(b.pos)),
        dual: Prop::Sum(Box::new(a.dual), Box::new(b.dual)),
        term,
    }
}

fn or(a: Node, b: Node) -> Node {
    let holds = a.holds || b.holds;
    let term = if a.holds {
        TermKind::Inl(Box::new(a.term))
    } else if b.holds {
        TermKind::Inr(Box::new(b.term))
    } else {
        TermKind::Pair {
            fst: Box::new(a.term),
            snd: Box::new(b.term),
        }
    };
    Node {
        holds,
        pos: Prop::Sum(Box::new(a.pos), Box::new(b.pos)),
        dual: Prop::Prod(Box::new(a.dual), Box::new(b.dual)),
        term,
    }
}

enum Fail {
    Unresolved(String),
    Limit(&'static str),
    Interrupted,
}

struct Eval<'a> {
    input: &'a FormulaInput<'a>,
    env: Vec<(String, RowId)>,
    nodes: u64,
    extent_rows: u64,
    lookups: u64,
    reads: CanonWriter,
    /// Run-meter allowance for evaluation work.
    allowance: u64,
}

impl Eval<'_> {
    fn spend(&mut self, n: u64) -> Result<(), Fail> {
        self.allowance = self.allowance.checked_sub(n).ok_or(Fail::Interrupted)?;
        Ok(())
    }

    fn node(&mut self) -> Result<(), Fail> {
        self.nodes += 1;
        if self.nodes > u64::from(self.input.limits.nodes) {
            return Err(Fail::Limit("nodes"));
        }
        self.spend(1)
    }

    fn var(&self, v: &VarRef) -> Result<&RowId, Fail> {
        match v {
            VarRef::Subject => self.input.subject.ok_or_else(|| {
                Fail::Unresolved("subject variable in a gate without a subject".into())
            }),
            VarRef::Bound { name } => self
                .env
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, r)| r)
                .ok_or_else(|| Fail::Unresolved(format!("unbound variable {name}"))),
        }
    }

    fn lookup(&mut self, row: &RowId, field: &str) -> Result<String, Fail> {
        self.lookups += 1;
        self.spend(1)?;
        let value = self
            .input
            .rows
            .get(row)
            .and_then(|fields| fields.get(field))
            .ok_or_else(|| {
                Fail::Unresolved(format!(
                    "missing {}.{}.{} at the judged world",
                    row.relation, row.key, field
                ))
            })?;
        self.reads.write_tag("lookup");
        self.reads.write_str(&row.relation);
        self.reads.write_str(&row.key);
        self.reads.write_str(field);
        self.reads.write_str(value);
        Ok(value.clone())
    }

    fn term(&mut self, t: &PropTerm) -> Result<Scalar, Fail> {
        match t {
            PropTerm::Lit { value } => Ok(match value {
                PropScalar::Int { value } => Scalar::Int(*value),
                PropScalar::Str { value } => Scalar::Str(value.clone()),
                PropScalar::Bool { value } => Scalar::Bool(*value),
                PropScalar::Date { value } => Scalar::Date(
                    Date::parse_iso(value)
                        .map_err(|_| Fail::Unresolved("malformed date literal".into()))?,
                ),
            }),
            PropTerm::Fixed { row, field } => self.read(row.clone(), &[], field),
            PropTerm::Field { var, arrows, field } => {
                let start = self.var(var)?.clone();
                self.read(start, arrows, field)
            }
        }
    }

    fn read(&mut self, start: RowId, arrows: &[String], field: &str) -> Result<Scalar, Fail> {
        let schema = self.input.schema;
        let mut at = start;
        for arrow in arrows {
            let target = schema.relations[&at.relation]
                .arrows
                .get(arrow)
                .ok_or_else(|| Fail::Unresolved("undeclared arrow".into()))?
                .clone();
            let key = self.lookup(&at, arrow)?;
            at = RowId {
                relation: target,
                key,
            };
        }
        let decl = &schema.relations[&at.relation];
        if field == decl.key_field {
            return Ok(Scalar::Str(at.key));
        }
        let text = self.lookup(&at, field)?;
        let ty = decl.attributes.get(field).copied().unwrap_or(AttrType::Str);
        if !ty.accepts(&text) {
            return Err(Fail::Unresolved("malformed scalar".into()));
        }
        Ok(match ty {
            AttrType::Str => Scalar::Str(text),
            AttrType::Int => Scalar::Int(
                text.parse()
                    .map_err(|_| Fail::Unresolved("malformed integer".into()))?,
            ),
            AttrType::Bool => Scalar::Bool(text == "true"),
            AttrType::Date => Scalar::Date(
                Date::parse_iso(&text).map_err(|_| Fail::Unresolved("malformed date".into()))?,
            ),
        })
    }

    fn extent(&mut self, scope: &Scope) -> Result<Vec<RowId>, Fail> {
        let items: Vec<RowId> = match scope {
            Scope::All { relation } => self
                .input
                .rows
                .keys()
                .filter(|id| id.relation == *relation)
                .cloned()
                .collect(),
            Scope::Incoming {
                relation,
                arrow,
                target,
            } => {
                let key = self.var(target)?.key.clone();
                self.input
                    .rows
                    .iter()
                    .filter(|(id, f)| id.relation == *relation && f.get(arrow) == Some(&key))
                    .map(|(id, _)| id.clone())
                    .collect()
            }
        };
        self.extent_rows += items.len() as u64;
        if self.extent_rows > u64::from(self.input.limits.extent_rows) {
            return Err(Fail::Limit("extent_rows"));
        }
        self.spend(items.len() as u64 + 1)?;
        // Empty extents are recorded exactly like populated ones.
        self.reads.write_tag("extent");
        match scope {
            Scope::All { relation } => {
                self.reads.write_tag("all");
                self.reads.write_str(relation);
            }
            Scope::Incoming {
                relation,
                arrow,
                target,
            } => {
                self.reads.write_tag("incoming");
                self.reads.write_str(relation);
                self.reads.write_str(arrow);
                let t = self.var(target)?.clone();
                self.reads.write_str(&t.relation);
                self.reads.write_str(&t.key);
            }
        }
        self.reads.write_uint(items.len() as u64);
        for id in &items {
            self.reads.write_str(&id.key);
        }
        Ok(items)
    }

    fn ground(&mut self, f: &Formula, depth: u32) -> Result<Node, Fail> {
        if depth > self.input.limits.depth {
            return Err(Fail::Limit("depth"));
        }
        self.node()?;
        match f {
            Formula::True => Ok(Node {
                holds: true,
                pos: top(),
                dual: bot(),
                term: refl_top(),
            }),
            Formula::False => Ok(Node {
                holds: false,
                pos: bot(),
                dual: top(),
                term: refl_top(),
            }),
            Formula::Cmp { op, lhs, rhs } => {
                let l = self.term(lhs)?;
                let r = self.term(rhs)?;
                cmp_node(*op, l, r)
            }
            Formula::And { a, b } => {
                let a = self.ground(a, depth + 1)?;
                let b = self.ground(b, depth + 1)?;
                Ok(and(a, b))
            }
            Formula::Or { a, b } => {
                let a = self.ground(a, depth + 1)?;
                let b = self.ground(b, depth + 1)?;
                Ok(or(a, b))
            }
            Formula::ForAll { var, scope, body } => {
                let items = self.extent(scope)?;
                self.fold(true, &items, var, body, depth + 1)
            }
            Formula::Exists { var, scope, body } => {
                let items = self.extent(scope)?;
                self.fold(false, &items, var, body, depth + 1)
            }
        }
    }

    fn fold(
        &mut self,
        universal: bool,
        items: &[RowId],
        var: &str,
        body: &Formula,
        depth: u32,
    ) -> Result<Node, Fail> {
        if depth > self.input.limits.depth {
            return Err(Fail::Limit("depth"));
        }
        match items {
            [] => Ok(if universal {
                Node {
                    holds: true,
                    pos: top(),
                    dual: bot(),
                    term: refl_top(),
                }
            } else {
                Node {
                    holds: false,
                    pos: bot(),
                    dual: top(),
                    term: refl_top(),
                }
            }),
            [one] => {
                self.env.push((var.to_owned(), one.clone()));
                let out = self.ground(body, depth + 1);
                self.env.pop();
                out
            }
            _ => {
                let mid = items.len().div_ceil(2);
                let left = self.fold(universal, &items[..mid], var, body, depth + 1)?;
                let right = self.fold(universal, &items[mid..], var, body, depth + 1)?;
                Ok(if universal {
                    and(left, right)
                } else {
                    or(left, right)
                })
            }
        }
    }
}

fn complement(op: PropOp) -> ScalarOp {
    match op {
        PropOp::Lt => ScalarOp::Ge,
        PropOp::Le => ScalarOp::Gt,
        PropOp::Gt => ScalarOp::Le,
        PropOp::Ge => ScalarOp::Lt,
        PropOp::Eq => ScalarOp::Ne,
        PropOp::Ne => ScalarOp::Eq,
    }
}
fn kernel_op(op: PropOp) -> ScalarOp {
    match op {
        PropOp::Lt => ScalarOp::Lt,
        PropOp::Le => ScalarOp::Le,
        PropOp::Gt => ScalarOp::Gt,
        PropOp::Ge => ScalarOp::Ge,
        PropOp::Eq => ScalarOp::Eq,
        PropOp::Ne => ScalarOp::Ne,
    }
}

fn cmp_node(op: PropOp, l: Scalar, r: Scalar) -> Result<Node, Fail> {
    let sort = l.sort();
    if r.sort() != sort {
        return Err(Fail::Unresolved("operand sorts differ".into()));
    }
    if sort == brix_kernel::ScalarSort::Bool && !matches!(op, PropOp::Eq | PropOp::Ne) {
        return Err(Fail::Unresolved("Bool has no ordering".into()));
    }
    let lc =
        ObjectTerm::Const(scalar_id(&l).map_err(|_| Fail::Unresolved("scalar too long".into()))?);
    let rc =
        ObjectTerm::Const(scalar_id(&r).map_err(|_| Fail::Unresolved("scalar too long".into()))?);
    let equal = l == r;
    let holds = match op {
        PropOp::Lt => l < r,
        PropOp::Le => l <= r,
        PropOp::Gt => l > r,
        PropOp::Ge => l >= r,
        PropOp::Eq => equal,
        PropOp::Ne => !equal,
    };
    let applied = |o: ScalarOp| Prop::Applied(cmp_pred(o, sort), vec![lc.clone(), rc.clone()]);
    let eq_prop = Prop::Eq(lc.clone(), rc.clone());
    let (pos, dual) = match op {
        PropOp::Eq => (eq_prop, applied(ScalarOp::Ne)),
        PropOp::Ne => (applied(ScalarOp::Ne), eq_prop),
        other => (applied(kernel_op(other)), applied(complement(other))),
    };
    // Equality of ground constants is proved by Refl; every other true leaf by
    // the scalar primitive in the operator that actually holds.
    let term = match op {
        PropOp::Eq | PropOp::Ne if equal => TermKind::Refl(lc.clone()),
        PropOp::Eq | PropOp::Ne => TermKind::PrimScalarCmp {
            op: ScalarOp::Ne,
            lhs: l,
            rhs: r,
        },
        other => TermKind::PrimScalarCmp {
            op: if holds {
                kernel_op(other)
            } else {
                complement(other)
            },
            lhs: l,
            rhs: r,
        },
    };
    Ok(Node {
        holds,
        pos,
        dual,
        term,
    })
}

fn site_bytes(i: &FormulaInput<'_>, reads: &Digest) -> (Vec<u8>, Vec<u8>) {
    let mut program = CanonWriter::new();
    program.write_tag(PROGRAM_KIND);
    program.write_bytes(i.schema_digest.as_bytes());
    program.write_bytes(i.policy.as_bytes());
    program.write_bytes(i.program.as_bytes());
    let gate_program = formula_digest(i.formula).unwrap_or(Digest::from_bytes([0; 32]));
    program.write_bytes(gate_program.as_bytes());

    let mut b = CanonWriter::new();
    b.write_tag(BINDING_KIND);
    b.write_tag(PROFILE);
    b.write_bytes(i.parent.manifest_digest.as_bytes());
    b.write_uint(i.parent.revision_seq);
    b.write_bytes(i.parent.revision_digest.as_bytes());
    b.write_bytes(i.request.as_bytes());
    b.write_str(i.site);
    b.write_str(i.gate);
    b.write_tag(match i.role {
        ProofGateRole::Authorization => "authorization",
        ProofGateRole::Integrity => "integrity",
    });
    match i.subject {
        Some(s) => {
            b.write_tag("subject");
            b.write_str(&s.relation);
            b.write_str(&s.key);
        }
        None => b.write_tag("no-subject"),
    }
    b.write_tag(match i.side {
        Side::Parent => "parent",
        Side::Result => "result",
    });
    b.write_bytes(i.rows_digest.as_bytes());
    b.write_bytes(reads.as_bytes());
    (program.finish(), b.finish())
}

struct Artifacts {
    program: (ArtifactRefV2, Vec<u8>),
    binding: (ArtifactRefV2, Vec<u8>),
}

fn artifact(kind: &str, bytes: Vec<u8>) -> (ArtifactRefV2, Vec<u8>) {
    (
        ArtifactRefV2 {
            kind: kind.into(),
            digest: Digest::of(Domain::Value, &bytes),
        },
        bytes,
    )
}

impl ContextResolverV2 for Artifacts {
    fn context_bytes(&self, _: &ContextId) -> Option<Vec<u8>> {
        None
    }
    fn artifact_bytes(&self, r: &ArtifactRefV2) -> Option<Vec<u8>> {
        [&self.program, &self.binding]
            .into_iter()
            .find(|(a, _)| a == r)
            .map(|(_, b)| b.clone())
    }
}

fn context(a: &Artifacts, limits: &ProofLimits) -> Result<ContextModelV2, PreviewError> {
    let d = "brix.world.transition";
    ContextModelV2::new(
        ContextDimensionsV2 {
            parent: None,
            program: Some(a.program.0.clone()),
            world: Some(a.binding.0.clone()),
            namespace: d.into(),
            tenant: d.into(),
            principal: d.into(),
            capability_view: d.into(),
            scenario_mode: ScenarioModeV2::Production,
            branch: None,
            valid_time_start: 0,
            valid_time_end: u64::MAX,
            transaction_time: None,
            correction_time: None,
            simulation_time: None,
            observation_profile: d.into(),
            redaction_profile: d.into(),
            kernel_profile: GATE_PROFILE_V1.into(),
            regime_profile: PROOF_REGIME_PROFILE_V1.into(),
            axiom_profile: NO_AXIOMS_PROFILE_V1.into(),
            validity_start: 0,
            validity_end: u64::MAX,
            step_budget: limits.steps,
            depth_budget: u64::from(limits.depth),
        },
        vec![],
    )
    .map_err(|_| PreviewError::InvalidRecord)
}

fn term_nodes(t: &TermKind) -> u64 {
    match t {
        TermKind::Pair { fst, snd } => 1 + term_nodes(fst) + term_nodes(snd),
        TermKind::Inl(x) | TermKind::Inr(x) => 1 + term_nodes(x),
        _ => 1,
    }
}

/// Ground the formula at the judged rows and have the kernel accept the true
/// branch (positive or dual) in a fresh, assumption-free context.
/// `meter` is the caller's remaining step allowance; only it can interrupt.
pub fn judge(input: &FormulaInput<'_>, meter: &mut Budget) -> Result<Judged, PreviewError> {
    let mut eval = Eval {
        input,
        env: Vec::new(),
        nodes: 0,
        extent_rows: 0,
        lookups: 0,
        reads: CanonWriter::new(),
        allowance: meter.max_steps as u64,
    };
    eval.reads.write_tag("brix.world.gate-reads@1");
    let node = match eval.ground(input.formula, 0) {
        Ok(n) => n,
        Err(Fail::Unresolved(why)) => return Err(inconclusive(input.gate, why)),
        Err(Fail::Limit(which)) => {
            return Err(inconclusive(
                input.gate,
                format!("proof limit exceeded: {which}"),
            ))
        }
        Err(Fail::Interrupted) => return Err(PreviewError::BudgetExceeded),
    };
    let used = meter.max_steps as u64 - eval.allowance;
    let reads = eval.reads.digest(Domain::Value);
    let prop = if node.holds { &node.pos } else { &node.dual };
    let steps = (term_nodes(&node.term) * 4).saturating_add(used);
    meter.max_steps = meter
        .max_steps
        .checked_sub(usize::try_from(steps).unwrap_or(usize::MAX))
        .ok_or(PreviewError::BudgetExceeded)?;

    let (program_bytes, binding_bytes) = site_bytes(input, &reads);
    let artifacts = Artifacts {
        program: artifact(PROGRAM_KIND, program_bytes),
        binding: artifact(BINDING_KIND, binding_bytes),
    };
    let model = context(&artifacts, &input.limits)?;
    let term = ExplicitTerm::new(model.id(), node.term.clone());
    let term_bytes = term.canon_bytes();
    if term_bytes.len() > input.limits.bytes as usize {
        return Err(inconclusive(input.gate, "proof limit exceeded: bytes"));
    }
    let policy_steps = usize::try_from(input.limits.steps).unwrap_or(usize::MAX);
    let kernel_budget = Budget::new(
        policy_steps.min(meter.max_steps),
        (input.limits.depth as usize).min(meter.max_depth.max(1)),
    );
    let verdict = check_gate_term(
        &encode_context_model_v2(&model),
        model.id(),
        model.dimensions(),
        prop,
        &term,
        &artifacts,
        kernel_budget,
    )
    .map_err(|_| PreviewError::InvalidRecord)?
    .into_verdict();
    let certificate = match verdict {
        Verdict::Accepted(c) => c,
        Verdict::ResourceExhausted(_) => {
            return Err(if policy_steps <= meter.max_steps {
                inconclusive(input.gate, "proof limit exceeded: steps")
            } else {
                PreviewError::BudgetExceeded
            })
        }
        _ => return Err(PreviewError::InvalidRecord),
    };
    let holds = node.holds;
    Ok(Judged {
        evidence: FormulaEvidence {
            kernel: GateKernelEvidence {
                polarity: if holds {
                    ProofGatePolarity::Holds
                } else {
                    ProofGatePolarity::DualHolds
                },
                context_id: model.id().digest(),
                proposition_id: prop.proposition_id().digest(),
                verifier: certificate.verifier.digest(),
                certificate_id: certificate.certificate_id.digest(),
                term_hex: WorldKey::new(term.canon_bytes()).to_hex(),
            },
            grade: holds.then(|| GRADE.to_owned()),
            trusted_components: TRUSTED.iter().map(|s| (*s).to_owned()).collect(),
            gate_program: formula_digest(input.formula)?,
            reads,
            judged_at: JudgedAt {
                side: input.side,
                parent: input.parent,
                rows: input.rows_digest,
            },
        },
    })
}

/// Re-derive the judgment and require the retained evidence to equal it.
pub fn verify(
    input: &FormulaInput<'_>,
    proposed: &FormulaEvidence,
    meter: &mut Budget,
) -> Result<(), PreviewError> {
    let expected = judge(input, meter)?;
    if expected.evidence != *proposed {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(())
}
