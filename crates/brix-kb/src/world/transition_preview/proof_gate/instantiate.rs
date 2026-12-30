//! Grounding of an admitted GatePropV1 formula over one pinned row map, its
//! deterministic proof elaboration, and the fresh kernel check.
//!
//! `judge` and `verify` share one derivation: a retained report is accepted only
//! when the independently rebuilt evidence equals it byte for byte, so a proof
//! cannot be transplanted to other rows, another parent or another program.
use super::prop::{Formula, ProofLimits, PropOp, PropScalar, PropTerm, Scope, VarRef};
use super::wire::{GateBinding, KernelProof, Locus, Polarity, Reads, Side};
use super::ProofGateRole;
use crate::world::transition_contract::{canonical_json, doc_digest_of_bytes, Doc, Ref};
use crate::world::transition_preview::{
    result_digest, AttrType, PreviewError, RowId, Rows, Schema,
};
use crate::world::WorldKey;
use brix_canon::{CanonWriter, Canonical, Date, Digest, Domain};
use brix_kernel::{
    check_gate_term, cmp_pred, scalar_id, Budget, ExplicitTerm, ObjectTerm, Prop,
    ResourceBudgetReason, Scalar, ScalarOp, TermKind, Verdict, GATE_PROFILE_V1,
    NO_AXIOMS_PROFILE_V1, PROOF_REGIME_PROFILE_V1,
};
use brix_semantic::{
    encode_context_model_v2, ArtifactRefV2, ContextDimensionsV2, ContextId, ContextModelV2,
    ContextResolverV2, PropositionId, ScenarioModeV2, TypedAssumptionV2,
};

pub const PROGRAM_KIND: &str = "brix.world.gate-program-summary@1";
pub const BINDING_KIND: &str = "brix.world.gate-binding@1";
const FORMULA_TAG: &str = "brix.world.gate-formula@1";
pub const CONTEXT_FORMAT: &str = "brix.context.model@2";
pub const GRADE: &str = "proven";
pub const TRUSTED: [&str; 2] = ["brix-kernel", "inst"];

/// Everything a kernel judgment is a function of. Built by the caller from
/// verified rows and the authenticated policy; never from a retained report.
/// The role of the binding selects the world: Authorization reads the unit
/// parent, Integrity reads the site result. `rows` is that world.
pub struct FormulaInput<'a> {
    pub schema: &'a Schema,
    pub binding: &'a GateBinding,
    pub formula: &'a Formula,
    pub limits: ProofLimits,
    pub rows: &'a Rows,
}

pub struct Judged {
    pub proof: KernelProof,
    pub locus: Locus,
    pub reads: Reads,
}

impl Judged {
    pub fn holds(&self) -> bool {
        self.proof.polarity == Polarity::Holds
    }
}

pub fn formula_digest(formula: &Formula) -> Result<Digest, PreviewError> {
    let bytes = canonical_json(&Doc {
        format: FORMULA_TAG.into(),
        body: formula,
    })
    .map_err(|error| PreviewError::Document(error.to_string()))?;
    Ok(doc_digest_of_bytes(FORMULA_TAG, &bytes))
}

pub fn side_of(role: ProofGateRole) -> Side {
    match role {
        ProofGateRole::Authorization => Side::Parent,
        ProofGateRole::Integrity => Side::Result,
    }
}

pub fn program_bytes(b: &GateBinding) -> Vec<u8> {
    canonical_json(&Doc {
        format: PROGRAM_KIND.into(),
        body: serde_json::json!({
            "schema": b.ids.schema.to_hex(),
            "policy": b.ids.policy.to_hex(),
            "managed_program": b.ids.program.to_hex(),
            "gate_program": b.gate_program.to_hex(),
        }),
    })
    .expect("gate program summaries contain only canonical digest strings")
}

pub fn binding_bytes(b: &GateBinding) -> Vec<u8> {
    canonical_json(&Doc {
        format: BINDING_KIND.into(),
        body: b,
    })
    .expect("gate bindings have a canonical JSON representation")
}

pub fn binding_digest(b: &GateBinding) -> Digest {
    Digest::of(Domain::Value, &binding_bytes(b))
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

/// One read an evaluation made: a row looked up (found or not) or an extent
/// enumerated (empty or not), in evaluation order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateRead {
    Lookup {
        row: RowId,
        field: String,
    },
    All {
        relation: String,
    },
    Incoming {
        relation: String,
        arrow: String,
        key: String,
    },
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
    extents: u64,
    reads: CanonWriter,
    trace: Vec<GateRead>,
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
            VarRef::Subject => self.input.binding.subject.as_ref().ok_or_else(|| {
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
        self.trace.push(GateRead::Lookup {
            row: row.clone(),
            field: field.to_owned(),
        });
        let value = self
            .input
            .rows
            .get(row)
            .and_then(|fields| {
                if field == self.input.schema.relations[&row.relation].key_field {
                    Some(&row.key)
                } else {
                    fields.get(field)
                }
            })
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
            PropTerm::Fixed { row, field } => self.read(row.clone(), &[], field, true),
            PropTerm::Field { var, arrows, field } => {
                let start = self.var(var)?.clone();
                self.read(start, arrows, field, false)
            }
        }
    }

    fn read(
        &mut self,
        start: RowId,
        arrows: &[String],
        field: &str,
        fixed: bool,
    ) -> Result<Scalar, Fail> {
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
        if field == decl.key_field && !fixed {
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
        let (relation, incoming) = match scope {
            Scope::All { relation } => (relation, None),
            Scope::Incoming {
                relation,
                arrow,
                target,
            } => (relation, Some((arrow, self.var(target)?.key.clone()))),
        };
        self.trace.push(match (scope, &incoming) {
            (Scope::Incoming { arrow, .. }, Some((_, key))) => GateRead::Incoming {
                relation: relation.clone(),
                arrow: arrow.clone(),
                key: key.clone(),
            },
            _ => GateRead::All {
                relation: relation.clone(),
            },
        });
        let mut items = Vec::new();
        let lower = RowId {
            relation: relation.clone(),
            key: String::new(),
        };
        self.extents += 1;
        self.spend(1)?;
        for (row, fields) in self
            .input
            .rows
            .range(lower..)
            .take_while(|(id, _)| id.relation == *relation)
        {
            self.spend(1)?;
            if incoming
                .as_ref()
                .is_none_or(|(arrow, key)| fields.get(*arrow) == Some(key))
            {
                if self.extent_rows >= u64::from(self.input.limits.extent_rows) {
                    return Err(Fail::Limit("extent_rows"));
                }
                self.extent_rows += 1;
                items.push(row.clone());
            }
        }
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

/// Deliberate deviations from the correct context/proof, used by tests to show
/// that kernel acceptance of a wrapped artifact is not positive evidence.
#[derive(Default)]
pub struct Tweak {
    pub assumptions: Vec<TypedAssumptionV2>,
    pub step_budget: Option<u64>,
    pub depth_budget: Option<u64>,
    pub term: Option<TermKind>,
    pub kernel_steps: Option<usize>,
    /// Binding used to build the context (not the one verified against).
    pub binding: Option<GateBinding>,
}

fn context(
    a: &Artifacts,
    limits: &ProofLimits,
    tweak: &Tweak,
) -> Result<ContextModelV2, PreviewError> {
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
            step_budget: tweak.step_budget.unwrap_or(limits.steps),
            depth_budget: tweak.depth_budget.unwrap_or(u64::from(limits.depth)),
        },
        tweak.assumptions.clone(),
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
    judge_with(input, meter, &Tweak::default())
}

pub fn judge_with(
    input: &FormulaInput<'_>,
    meter: &mut Budget,
    tweak: &Tweak,
) -> Result<Judged, PreviewError> {
    judge_traced(input, meter, tweak, &mut Vec::new())
}

/// [`judge_with`] that also appends every read to `trace`, including the reads
/// made before an evaluation that fails.
pub fn judge_traced(
    input: &FormulaInput<'_>,
    meter: &mut Budget,
    tweak: &Tweak,
    trace: &mut Vec<GateRead>,
) -> Result<Judged, PreviewError> {
    judge_traced_capped(input, meter, u64::MAX, tweak, trace).map(|(j, _)| j)
}

/// [`judge_traced`] with an explicit F0 grounding-work cap (`max_ground_work`).
/// Returns `(judged, ground_work_used)` so standing-claim evaluation can bound
/// and charge per-node / per-row formula evaluation against the shared `Meter`.
pub fn judge_traced_capped(
    input: &FormulaInput<'_>,
    meter: &mut Budget,
    max_ground_work: u64,
    tweak: &Tweak,
    trace: &mut Vec<GateRead>,
) -> Result<(Judged, u64), PreviewError> {
    let binding = input.binding;
    if formula_digest(input.formula)? != binding.gate_program {
        return Err(PreviewError::InvalidRecord);
    }
    let initial_allowance = (meter.max_steps as u64).min(max_ground_work);
    let mut eval = Eval {
        input,
        env: Vec::new(),
        nodes: 0,
        extent_rows: 0,
        lookups: 0,
        extents: 0,
        reads: CanonWriter::new(),
        trace: Vec::new(),
        allowance: initial_allowance,
    };
    eval.reads.write_tag("brix.world.gate-reads@1");
    let grounded = eval.ground(input.formula, 0);
    trace.append(&mut eval.trace);
    let node = match grounded {
        Ok(n) => n,
        Err(Fail::Unresolved(why)) => return Err(inconclusive(&binding.gate, why)),
        Err(Fail::Limit(which)) => {
            return Err(inconclusive(
                &binding.gate,
                format!("proof limit exceeded: {which}"),
            ))
        }
        Err(Fail::Interrupted) => return Err(PreviewError::BudgetExceeded),
    };
    let used = initial_allowance - eval.allowance;
    let footprint = eval.reads.digest(Domain::Value);
    let prop = if node.holds { &node.pos } else { &node.dual };
    let steps = (term_nodes(&node.term) * 4).saturating_add(used);
    meter.max_steps = meter
        .max_steps
        .checked_sub(usize::try_from(steps).unwrap_or(usize::MAX))
        .ok_or(PreviewError::BudgetExceeded)?;

    let context_binding = tweak.binding.as_ref().unwrap_or(binding);
    let artifacts = Artifacts {
        program: artifact(PROGRAM_KIND, program_bytes(context_binding)),
        binding: artifact(BINDING_KIND, binding_bytes(context_binding)),
    };
    let model = context(&artifacts, &input.limits, tweak)?;
    let kind = tweak.term.clone().unwrap_or_else(|| node.term.clone());
    let term = ExplicitTerm::new(model.id(), kind);
    let term_bytes = term.canon_bytes();
    if term_bytes.len() > input.limits.bytes as usize {
        return Err(inconclusive(&binding.gate, "proof limit exceeded: bytes"));
    }
    let policy_steps = usize::try_from(input.limits.steps).unwrap_or(usize::MAX);
    let kernel_budget = Budget::new(
        tweak
            .kernel_steps
            .unwrap_or(policy_steps.min(meter.max_steps)),
        (input.limits.depth as usize).min(meter.max_depth),
    );
    // `check_gate_term` returning Ok only means it ran: the inner verdict decides.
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
        Verdict::ResourceExhausted(reason) => {
            let policy_limited = match reason {
                ResourceBudgetReason::StepLimitExceeded if policy_steps <= meter.max_steps => {
                    Some("steps")
                }
                ResourceBudgetReason::DepthLimitExceeded
                    if input.limits.depth as usize <= meter.max_depth =>
                {
                    Some("depth")
                }
                _ => None,
            };
            return Err(match policy_limited {
                Some(which) => {
                    inconclusive(&binding.gate, format!("proof limit exceeded: {which}"))
                }
                None => PreviewError::BudgetExceeded,
            });
        }
        _ => return Err(PreviewError::InvalidRecord),
    };
    let holds = node.holds;
    let context_id = model.id().digest();
    Ok((
        Judged {
            proof: KernelProof {
                binding: binding_digest(context_binding),
                context: Ref {
                    format: CONTEXT_FORMAT.into(),
                    digest: context_id,
                },
                context_id,
                proposition_id: prop.proposition_id().digest(),
                polarity: if holds {
                    Polarity::Holds
                } else {
                    Polarity::DualHolds
                },
                grade: holds.then(|| GRADE.to_owned()),
                trusted_components: TRUSTED.iter().map(|s| (*s).to_owned()).collect(),
                term_hex: WorldKey::new(term.canon_bytes()).to_hex(),
                verifier: certificate.verifier.digest(),
                certificate: certificate.certificate_id.digest(),
            },
            locus: Locus {
                side: side_of(binding.role),
                parent: binding.parent,
                rows: result_digest(input.rows, input.schema),
            },
            reads: Reads {
                footprint,
                extents: eval.extents,
                lookups: eval.lookups,
            },
        },
        used,
    ))
}

/// Re-derive the judgment and require the retained evidence to equal it.
pub fn verify(
    input: &FormulaInput<'_>,
    proof: &KernelProof,
    locus: &Locus,
    reads: &Reads,
    meter: &mut Budget,
) -> Result<(), PreviewError> {
    let expected = judge(input, meter)?;
    if expected.proof != *proof || expected.locus != *locus || expected.reads != *reads {
        return Err(PreviewError::InvalidRecord);
    }
    Ok(())
}
