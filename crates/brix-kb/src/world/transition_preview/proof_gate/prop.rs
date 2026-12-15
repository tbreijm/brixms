//! GatePropV1: the closed, negation-free proof language of managed-world gates.
//!
//! Atoms are typed scalar comparisons. Quantifiers range over finite relation
//! extents of one pinned row map. A formula is policy, never evidence: it is
//! admitted against the catalogue, and the verifier rebuilds it from the
//! authenticated policy rather than from any retained report.
use super::ProofGateRole;
use crate::world::transition_preview::{AttrType, PreviewError, RowId, Schema};
use brix_canon::Date;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Wire scalar. A `Date` is validated canonical ISO text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PropScalar {
    Int { value: i64 },
    Str { value: String },
    Bool { value: bool },
    Date { value: String },
}

impl PropScalar {
    pub(super) fn sort(&self) -> AttrType {
        match self {
            Self::Int { .. } => AttrType::Int,
            Self::Str { .. } => AttrType::Str,
            Self::Bool { .. } => AttrType::Bool,
            Self::Date { .. } => AttrType::Date,
        }
    }
    fn validate(&self) -> Result<(), PreviewError> {
        match self {
            Self::Str { value } if value.len() > 4096 => Err(PreviewError::InvalidSchema),
            Self::Date { value } if Date::parse_iso(value).is_err() => {
                Err(PreviewError::InvalidSchema)
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VarRef {
    Subject,
    Bound { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PropTerm {
    Lit {
        value: PropScalar,
    },
    Field {
        var: VarRef,
        arrows: Vec<String>,
        field: String,
    },
    Fixed {
        row: RowId,
        field: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scope {
    All {
        relation: String,
    },
    Incoming {
        relation: String,
        arrow: String,
        target: VarRef,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Formula {
    True,
    False,
    Cmp {
        op: PropOp,
        lhs: PropTerm,
        rhs: PropTerm,
    },
    And {
        a: Box<Formula>,
        b: Box<Formula>,
    },
    Or {
        a: Box<Formula>,
        b: Box<Formula>,
    },
    ForAll {
        var: String,
        scope: Scope,
        body: Box<Formula>,
    },
    Exists {
        var: String,
        scope: Scope,
        body: Box<Formula>,
    },
}

/// Semantic policy bounds. Remaining job budget can only interrupt, never
/// change the verdict; a bound reached here is an inconclusive gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofLimits {
    pub nodes: u32,
    pub extent_rows: u32,
    pub bytes: u32,
    pub steps: u64,
    pub depth: u32,
}

const MAX_FORMULA_NODES: usize = 4096;
const MAX_FORMULA_DEPTH: usize = 64;

/// What admission needs to know about the gate's trigger.
#[derive(Clone, Copy, Debug)]
pub struct AdmitCtx<'a> {
    pub schema: &'a Schema,
    /// Relation of the changed subject; `None` for EveryUnit/FinishIntegrity.
    pub subject: Option<&'a str>,
    pub role: ProofGateRole,
    /// An add trigger: the subject does not exist at the parent.
    pub add: bool,
}

impl ProofLimits {
    pub fn validate(&self) -> Result<(), PreviewError> {
        if self.nodes == 0
            || self.extent_rows == 0
            || self.bytes == 0
            || self.steps == 0
            || self.depth == 0
        {
            return Err(PreviewError::InvalidSchema);
        }
        Ok(())
    }
}

impl Formula {
    /// Typecheck: sorts, paths, scopes, hygienic binders, and the role rules.
    pub fn admit(&self, ctx: &AdmitCtx<'_>, limits: &ProofLimits) -> Result<(), PreviewError> {
        limits.validate()?;
        let mut seen = BTreeSet::new();
        let mut nodes = 0usize;
        self.check(ctx, &mut Vec::new(), &mut seen, &mut nodes, 0)?;
        if nodes > limits.nodes as usize || nodes > MAX_FORMULA_NODES {
            return Err(PreviewError::InvalidSchema);
        }
        Ok(())
    }

    fn check(
        &self,
        ctx: &AdmitCtx<'_>,
        env: &mut Vec<(String, String)>,
        seen: &mut BTreeSet<String>,
        nodes: &mut usize,
        depth: usize,
    ) -> Result<(), PreviewError> {
        *nodes += 1;
        if depth > MAX_FORMULA_DEPTH || *nodes > MAX_FORMULA_NODES {
            return Err(PreviewError::InvalidSchema);
        }
        match self {
            Self::True | Self::False => Ok(()),
            Self::Cmp { op, lhs, rhs } => {
                let l = lhs.sort(ctx, env)?;
                let r = rhs.sort(ctx, env)?;
                if l != r || (l == AttrType::Bool && !matches!(op, PropOp::Eq | PropOp::Ne)) {
                    return Err(PreviewError::InvalidSchema);
                }
                Ok(())
            }
            Self::And { a, b } | Self::Or { a, b } => {
                a.check(ctx, env, seen, nodes, depth + 1)?;
                b.check(ctx, env, seen, nodes, depth + 1)
            }
            Self::ForAll { var, scope, body } | Self::Exists { var, scope, body } => {
                if var.is_empty() || !seen.insert(var.clone()) {
                    return Err(PreviewError::InvalidSchema);
                }
                let relation = scope.check(ctx, env)?;
                env.push((var.clone(), relation));
                let out = body.check(ctx, env, seen, nodes, depth + 1);
                env.pop();
                out
            }
        }
    }
}

fn var_relation(
    var: &VarRef,
    ctx: &AdmitCtx<'_>,
    env: &[(String, String)],
) -> Result<String, PreviewError> {
    match var {
        VarRef::Subject => ctx
            .subject
            .map(str::to_owned)
            .ok_or(PreviewError::InvalidSchema),
        VarRef::Bound { name } => env
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, r)| r.clone())
            .ok_or(PreviewError::InvalidSchema),
    }
}

impl Scope {
    /// Returns the relation the bound variable ranges over.
    fn check(&self, ctx: &AdmitCtx<'_>, env: &[(String, String)]) -> Result<String, PreviewError> {
        match self {
            Self::All { relation } => {
                if !ctx.schema.relations.contains_key(relation) {
                    return Err(PreviewError::InvalidSchema);
                }
                Ok(relation.clone())
            }
            Self::Incoming {
                relation,
                arrow,
                target,
            } => {
                let target_relation = var_relation(target, ctx, env)?;
                let decl = ctx
                    .schema
                    .relations
                    .get(relation)
                    .ok_or(PreviewError::InvalidSchema)?;
                if decl.arrows.get(arrow) != Some(&target_relation) {
                    return Err(PreviewError::InvalidSchema);
                }
                Ok(relation.clone())
            }
        }
    }
}

impl PropTerm {
    fn sort(&self, ctx: &AdmitCtx<'_>, env: &[(String, String)]) -> Result<AttrType, PreviewError> {
        match self {
            Self::Lit { value } => {
                value.validate()?;
                Ok(value.sort())
            }
            Self::Fixed { row, field } => terminal(ctx.schema, &row.relation, &[], field),
            Self::Field { var, arrows, field } => {
                let start = var_relation(var, ctx, env)?;
                // A proposed field of a newly created row belongs to integrity.
                if ctx.role == ProofGateRole::Authorization
                    && ctx.add
                    && matches!(var, VarRef::Subject)
                {
                    let decl = &ctx.schema.relations[&start];
                    if !arrows.is_empty() || *field != decl.key_field {
                        return Err(PreviewError::InvalidSchema);
                    }
                }
                terminal(ctx.schema, &start, arrows, field)
            }
        }
    }
}

/// Follow `arrows` from `start`; a terminal key or arrow field is `Str`.
fn terminal(
    schema: &Schema,
    start: &str,
    arrows: &[String],
    field: &str,
) -> Result<AttrType, PreviewError> {
    let mut at = schema
        .relations
        .get(start)
        .ok_or(PreviewError::InvalidSchema)?;
    for arrow in arrows {
        let next = at.arrows.get(arrow).ok_or(PreviewError::InvalidSchema)?;
        at = &schema.relations[next];
    }
    if field == at.key_field || at.arrows.contains_key(field) {
        return Ok(AttrType::Str);
    }
    at.attributes
        .get(field)
        .copied()
        .ok_or(PreviewError::InvalidSchema)
}
