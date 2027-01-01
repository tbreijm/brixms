//! F2 public transition documents (`Schema2`, `Policy`, `Permits`): DTOs,
//! normalization, strict decoder and `Doc` digest. Written from the contract
//! text; shares nothing with `brix-kb`.

use crate::json::{canon, sort_set_by_canon, OErr, J};
use crate::model::{
    child, dec_pattern, dec_query, dec_ref, dec_selection, dec_term, decode_admit_doc,
    decode_canonical_doc, doc_bytes, doc_digest, enc_pattern, enc_query, enc_ref, enc_selection,
    enc_term, exact, map_of, string, valid_date, Digest32, Map, Pattern, Query, Ref, Selection,
    Term,
};

pub const SCHEMA_FORMAT: &str = "brix.world.transition-schema@2";
pub const POLICY_FORMAT: &str = "brix.world.transition-policy@1";
pub const PERMITS_FORMAT: &str = "brix.world.permits@1";

/// The finite profile commits to a built-in identifier, not a JSON Doc.
pub(crate) fn decision_profile(format: &str, digest: &Digest32) -> bool {
    use brix_canon::{Digest, Domain};
    format == "brix.world.finite-decision-profile@1"
        && digest == Digest::of(Domain::Value, b"brix.l3.finite-decision@1").as_bytes()
}

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Declares a unit-only enum with its wire strings, in declaration order.
macro_rules! words {
    ($name:ident { $($v:ident => $w:literal),+ }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum $name {
            $($v),+
        }
        impl $name {
            fn enc(self) -> J {
                J::s(match self {
                    $(Self::$v => $w),+
                })
            }
            fn dec(j: &J, path: &str) -> Result<Self, OErr> {
                match string(j, path)?.as_str() {
                    $($w => Ok(Self::$v),)+
                    _ => Err(OErr::new(path, "unknown value")),
                }
            }
        }
    };
}

words!(AttrTy { Str => "str", Int => "int", Bool => "bool", Date => "date" });
words!(Change { Add => "add", Remove => "remove", Update => "update" });
words!(Role { Authorization => "authorization", Integrity => "integrity" });
words!(Op { Lt => "lt", Le => "le", Gt => "gt", Ge => "ge", Eq => "eq", Ne => "ne" });

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation {
    pub key_field: String,
    pub attributes: Map<AttrTy>,
    pub arrows: Map<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Equation {
    pub source: String,
    pub left: Vec<String>,
    pub right: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalogue {
    pub relations: Map<Relation>,
    pub equations: Vec<Equation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trigger {
    pub relation: String,
    pub change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowId {
    pub relation: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grant {
    Deny,
    SchemaPermit { name: String },
    Protected { permits: Ref },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Permit {
    pub action: Trigger,
    pub subject: Option<RowId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum On {
    Row { relation: String, change: Change },
    EveryUnit,
    FinishIntegrity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputRead {
    Fixed { row: RowId, field: String },
    Subject { field: String },
    Path { arrows: Vec<String>, field: String },
    IncomingCount { relation: String, arrow: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub read: InputRead,
    pub ty: AttrTy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VarRef {
    Subject,
    Bound { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scalar {
    Int(i64),
    Str(String),
    Bool(bool),
    Date(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GTerm {
    Lit(Scalar),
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

#[derive(Clone, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Formula {
    True,
    False,
    Cmp {
        op: Op,
        lhs: GTerm,
        rhs: GTerm,
    },
    And(Box<Formula>, Box<Formula>),
    Or(Box<Formula>, Box<Formula>),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProofLimits {
    pub nodes: u32,
    pub extent_rows: u32,
    pub bytes: u32,
    pub steps: u64,
    pub depth: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Requirement {
    DecisionAllows {
        source: String,
        inputs: Map<Input>,
        profile: Ref,
    },
    KernelHolds {
        prop: Formula,
        limits: ProofLimits,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gate {
    pub on: On,
    pub role: Role,
    pub requirement: Requirement,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    pub fixed: Pattern,
    pub observed: Pattern,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SuccessorKey {
    Same,
    Derived { prefix: String, slot: String },
    Source(Term),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub source: Sources,
    pub victim: String,
    pub into: String,
    pub key: SuccessorKey,
    pub fields: Map<Term>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateGuard {
    pub template: Ref,
    pub query: Query,
    pub selection: Selection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionPolicy {
    pub on: Trigger,
    pub grant: Grant,
    pub authorization: Vec<String>,
    pub integrity: Vec<String>,
    pub successors: Vec<Replacement>,
    pub selection_guard: Option<TemplateGuard>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub actions: Vec<ActionPolicy>,
    pub immutable_fields: Vec<(String, String)>,
    pub gates: Map<Gate>,
    pub denials: Vec<Pattern>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema2 {
    pub catalogue: Catalogue,
    pub policy: Policy,
    pub profile: Ref,
}

// ---------------------------------------------------------------------------
// Encoding (normalizes sets and the action order)
// ---------------------------------------------------------------------------

fn mapj<T>(m: &Map<T>, f: impl Fn(&T) -> J) -> J {
    J::Obj(m.iter().map(|(k, v)| (k.clone(), f(v))).collect())
}

fn set<T>(items: &[T], f: impl Fn(&T) -> J) -> J {
    J::Arr(sort_set_by_canon(items.iter().map(f).collect()))
}

fn strings(v: &[String]) -> J {
    J::Arr(v.iter().map(|s| J::s(s)).collect())
}

fn enc_relation(r: &Relation) -> J {
    J::obj(vec![
        ("key_field", J::s(&r.key_field)),
        ("attributes", mapj(&r.attributes, |a| a.enc())),
        ("arrows", mapj(&r.arrows, |s| J::s(s))),
    ])
}

fn enc_equation(e: &Equation) -> J {
    J::obj(vec![
        ("source", J::s(&e.source)),
        ("left", strings(&e.left)),
        ("right", strings(&e.right)),
    ])
}

fn enc_trigger(t: &Trigger) -> J {
    J::obj(vec![
        ("relation", J::s(&t.relation)),
        ("change", t.change.enc()),
    ])
}

fn enc_row_id(r: &RowId) -> J {
    J::obj(vec![("relation", J::s(&r.relation)), ("key", J::s(&r.key))])
}

fn enc_grant(g: &Grant) -> J {
    match g {
        Grant::Deny => J::kind("deny", vec![]),
        Grant::SchemaPermit { name } => J::kind("schema_permit", vec![("name", J::s(name))]),
        Grant::Protected { permits } => J::kind("protected", vec![("permits", enc_ref(permits))]),
    }
}

fn enc_permit(p: &Permit) -> J {
    J::obj(vec![
        ("action", enc_trigger(&p.action)),
        ("subject", p.subject.as_ref().map_or(J::Null, enc_row_id)),
    ])
}

fn enc_on(on: &On) -> J {
    match on {
        On::Row { relation, change } => J::kind(
            "row",
            vec![("relation", J::s(relation)), ("change", change.enc())],
        ),
        On::EveryUnit => J::kind("every_unit", vec![]),
        On::FinishIntegrity => J::kind("finish_integrity", vec![]),
    }
}

fn enc_read(r: &InputRead) -> J {
    match r {
        InputRead::Fixed { row, field } => J::kind(
            "fixed",
            vec![("row", enc_row_id(row)), ("field", J::s(field))],
        ),
        InputRead::Subject { field } => J::kind("subject", vec![("field", J::s(field))]),
        InputRead::Path { arrows, field } => J::kind(
            "path",
            vec![("arrows", strings(arrows)), ("field", J::s(field))],
        ),
        InputRead::IncomingCount { relation, arrow } => J::kind(
            "incoming_count",
            vec![("relation", J::s(relation)), ("arrow", J::s(arrow))],
        ),
    }
}

fn enc_input(i: &Input) -> J {
    J::obj(vec![("read", enc_read(&i.read)), ("ty", i.ty.enc())])
}

fn enc_var(v: &VarRef) -> J {
    match v {
        VarRef::Subject => J::kind("subject", vec![]),
        VarRef::Bound { name } => J::kind("bound", vec![("name", J::s(name))]),
    }
}

fn enc_scalar(s: &Scalar) -> J {
    match s {
        Scalar::Int(n) => J::kind("int", vec![("value", J::Int(i128::from(*n)))]),
        Scalar::Str(t) => J::kind("str", vec![("value", J::s(t))]),
        Scalar::Bool(b) => J::kind("bool", vec![("value", J::Bool(*b))]),
        Scalar::Date(d) => J::kind("date", vec![("value", J::s(d))]),
    }
}

fn enc_gterm(t: &GTerm) -> J {
    match t {
        GTerm::Lit(s) => J::kind("lit", vec![("value", enc_scalar(s))]),
        GTerm::Field { var, arrows, field } => J::kind(
            "field",
            vec![
                ("var", enc_var(var)),
                ("arrows", strings(arrows)),
                ("field", J::s(field)),
            ],
        ),
        GTerm::Fixed { row, field } => J::kind(
            "fixed",
            vec![("row", enc_row_id(row)), ("field", J::s(field))],
        ),
    }
}

fn enc_scope(s: &Scope) -> J {
    match s {
        Scope::All { relation } => J::kind("all", vec![("relation", J::s(relation))]),
        Scope::Incoming {
            relation,
            arrow,
            target,
        } => J::kind(
            "incoming",
            vec![
                ("relation", J::s(relation)),
                ("arrow", J::s(arrow)),
                ("target", enc_var(target)),
            ],
        ),
    }
}

pub fn enc_formula(f: &Formula) -> J {
    let pair = |k: &str, a: &Formula, b: &Formula| {
        J::kind(k, vec![("a", enc_formula(a)), ("b", enc_formula(b))])
    };
    let quantified = |k: &str, var: &str, scope: &Scope, body: &Formula| {
        J::kind(
            k,
            vec![
                ("var", J::s(var)),
                ("scope", enc_scope(scope)),
                ("body", enc_formula(body)),
            ],
        )
    };
    match f {
        Formula::True => J::kind("true", vec![]),
        Formula::False => J::kind("false", vec![]),
        Formula::Cmp { op, lhs, rhs } => J::kind(
            "cmp",
            vec![
                ("op", op.enc()),
                ("lhs", enc_gterm(lhs)),
                ("rhs", enc_gterm(rhs)),
            ],
        ),
        Formula::And(a, b) => pair("and", a, b),
        Formula::Or(a, b) => pair("or", a, b),
        Formula::ForAll { var, scope, body } => quantified("for_all", var, scope, body),
        Formula::Exists { var, scope, body } => quantified("exists", var, scope, body),
    }
}

fn enc_limits(l: &ProofLimits) -> J {
    let n = |v: u64| J::Int(i128::from(v));
    J::obj(vec![
        ("nodes", n(l.nodes.into())),
        ("extent_rows", n(l.extent_rows.into())),
        ("bytes", n(l.bytes.into())),
        ("steps", n(l.steps)),
        ("depth", n(l.depth.into())),
    ])
}

pub(crate) fn enc_requirement(r: &Requirement) -> J {
    match r {
        Requirement::DecisionAllows {
            source,
            inputs,
            profile,
        } => J::kind(
            "decision_allows",
            vec![
                ("source", J::s(source)),
                ("inputs", mapj(inputs, enc_input)),
                ("profile", enc_ref(profile)),
            ],
        ),
        Requirement::KernelHolds { prop, limits } => J::kind(
            "kernel_holds",
            vec![("prop", enc_formula(prop)), ("limits", enc_limits(limits))],
        ),
    }
}

fn enc_gate(g: &Gate) -> J {
    J::obj(vec![
        ("on", enc_on(&g.on)),
        ("role", g.role.enc()),
        ("requirement", enc_requirement(&g.requirement)),
    ])
}

fn enc_replacement(r: &Replacement) -> J {
    let key = match &r.key {
        SuccessorKey::Same => J::kind("same", vec![]),
        SuccessorKey::Derived { prefix, slot } => J::kind(
            "derived",
            vec![("prefix", J::s(prefix)), ("slot", J::s(slot))],
        ),
        SuccessorKey::Source(t) => J::kind("source", vec![("value", enc_term(t))]),
    };
    J::obj(vec![
        (
            "source",
            J::obj(vec![
                ("fixed", enc_pattern(&r.source.fixed)),
                ("observed", enc_pattern(&r.source.observed)),
            ]),
        ),
        ("victim", J::s(&r.victim)),
        ("into", J::s(&r.into)),
        ("key", key),
        ("fields", mapj(&r.fields, enc_term)),
    ])
}

fn enc_guard(g: &TemplateGuard) -> J {
    J::obj(vec![
        ("template", enc_ref(&g.template)),
        ("query", enc_query(&g.query)),
        ("selection", enc_selection(&g.selection)),
    ])
}

fn enc_action(a: &ActionPolicy) -> J {
    J::obj(vec![
        ("on", enc_trigger(&a.on)),
        ("grant", enc_grant(&a.grant)),
        ("authorization", set(&a.authorization, |s| J::s(s))),
        ("integrity", set(&a.integrity, |s| J::s(s))),
        ("successors", set(&a.successors, enc_replacement)),
        (
            "selection_guard",
            a.selection_guard.as_ref().map_or(J::Null, enc_guard),
        ),
    ])
}

/// Actions are ordered by relation (UTF-8), then add, remove, update.
fn action_order(a: &ActionPolicy) -> (&[u8], Change) {
    (a.on.relation.as_bytes(), a.on.change)
}

pub fn enc_policy(p: &Policy) -> J {
    let mut actions: Vec<&ActionPolicy> = p.actions.iter().collect();
    actions.sort_by(|a, b| action_order(a).cmp(&action_order(b)));
    J::obj(vec![
        (
            "actions",
            J::Arr(actions.into_iter().map(enc_action).collect()),
        ),
        (
            "immutable_fields",
            set(&p.immutable_fields, |(relation, field)| {
                J::obj(vec![("relation", J::s(relation)), ("field", J::s(field))])
            }),
        ),
        ("gates", mapj(&p.gates, enc_gate)),
        ("denials", set(&p.denials, enc_pattern)),
    ])
}

pub fn enc_schema(s: &Schema2) -> J {
    J::obj(vec![
        (
            "catalogue",
            J::obj(vec![
                ("relations", mapj(&s.catalogue.relations, enc_relation)),
                ("equations", set(&s.catalogue.equations, enc_equation)),
            ]),
        ),
        ("policy", enc_policy(&s.policy)),
        ("profile", enc_ref(&s.profile)),
    ])
}

pub fn enc_permits(p: &[Permit]) -> J {
    set(p, enc_permit)
}

// ---------------------------------------------------------------------------
// Strict decoding
// ---------------------------------------------------------------------------

fn items<T>(j: &J, path: &str, f: impl Fn(&J, &str) -> Result<T, OErr>) -> Result<Vec<T>, OErr> {
    let J::Arr(a) = j else {
        return Err(OErr::new(path, "expected an array"));
    };
    a.iter()
        .enumerate()
        .map(|(i, x)| f(x, &format!("{path}[{i}]")))
        .collect()
}

fn unique<T>(
    j: &J,
    path: &str,
    f: impl Fn(&J, &str) -> Result<T, OErr>,
    enc: impl Fn(&T) -> J,
) -> Result<Vec<T>, OErr> {
    let out = items(j, path, f)?;
    let mut seen = std::collections::BTreeSet::new();
    for (i, x) in out.iter().enumerate() {
        if !seen.insert(canon(&enc(x))) {
            return Err(OErr::new(format!("{path}[{i}]"), "duplicate set member"));
        }
    }
    Ok(out)
}

/// The fields of a `{"kind":...}` object that has exactly `kind` plus `keys`.
fn payload<'a>(j: &'a J, path: &str, keys: &[&str]) -> Result<Vec<&'a J>, OErr> {
    let mut all = vec!["kind"];
    all.extend_from_slice(keys);
    let mut values = exact(j, path, &all)?;
    values.remove(0);
    Ok(values)
}

fn kind<'a>(j: &'a J, path: &str) -> Result<&'a str, OErr> {
    let J::Obj(_) = j else {
        return Err(OErr::new(path, "expected an object"));
    };
    match j.get("kind") {
        Some(J::Str(s)) => Ok(s),
        _ => Err(OErr::new(child(path, "kind"), "missing tag")),
    }
}

fn unknown_kind<T>(path: &str) -> Result<T, OErr> {
    Err(OErr::new(child(path, "kind"), "unknown tag"))
}

fn uint(j: &J, path: &str, max: u64) -> Result<u64, OErr> {
    match j {
        J::Int(n) if *n >= 0 && *n <= i128::from(max) => Ok(*n as u64),
        _ => Err(OErr::new(path, "expected an unsigned integer in range")),
    }
}

fn text(v: &J, path: &str, key: &str) -> Result<String, OErr> {
    string(v, &child(path, key))
}

fn names(v: &J, path: &str, key: &str) -> Result<Vec<String>, OErr> {
    items(v, &child(path, key), string)
}

fn dec_relation(j: &J, path: &str) -> Result<Relation, OErr> {
    let v = exact(j, path, &["key_field", "attributes", "arrows"])?;
    Ok(Relation {
        key_field: text(v[0], path, "key_field")?,
        attributes: map_of(v[1], &child(path, "attributes"), AttrTy::dec)?,
        arrows: map_of(v[2], &child(path, "arrows"), string)?,
    })
}

fn dec_equation(j: &J, path: &str) -> Result<Equation, OErr> {
    let v = exact(j, path, &["source", "left", "right"])?;
    Ok(Equation {
        source: text(v[0], path, "source")?,
        left: names(v[1], path, "left")?,
        right: names(v[2], path, "right")?,
    })
}

fn dec_trigger(j: &J, path: &str) -> Result<Trigger, OErr> {
    let v = exact(j, path, &["relation", "change"])?;
    Ok(Trigger {
        relation: text(v[0], path, "relation")?,
        change: Change::dec(v[1], &child(path, "change"))?,
    })
}

fn dec_row_id(j: &J, path: &str) -> Result<RowId, OErr> {
    let v = exact(j, path, &["relation", "key"])?;
    Ok(RowId {
        relation: text(v[0], path, "relation")?,
        key: text(v[1], path, "key")?,
    })
}

fn dec_grant(j: &J, path: &str) -> Result<Grant, OErr> {
    match kind(j, path)? {
        "deny" => {
            payload(j, path, &[])?;
            Ok(Grant::Deny)
        }
        "schema_permit" => {
            let v = payload(j, path, &["name"])?;
            Ok(Grant::SchemaPermit {
                name: text(v[0], path, "name")?,
            })
        }
        "protected" => {
            let v = payload(j, path, &["permits"])?;
            Ok(Grant::Protected {
                permits: dec_ref(v[0], &child(path, "permits"))?,
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_permit(j: &J, path: &str) -> Result<Permit, OErr> {
    let v = exact(j, path, &["action", "subject"])?;
    Ok(Permit {
        action: dec_trigger(v[0], &child(path, "action"))?,
        subject: match v[1] {
            J::Null => None,
            other => Some(dec_row_id(other, &child(path, "subject"))?),
        },
    })
}

fn dec_on(j: &J, path: &str) -> Result<On, OErr> {
    match kind(j, path)? {
        "row" => {
            let v = payload(j, path, &["relation", "change"])?;
            Ok(On::Row {
                relation: text(v[0], path, "relation")?,
                change: Change::dec(v[1], &child(path, "change"))?,
            })
        }
        "every_unit" => {
            payload(j, path, &[])?;
            Ok(On::EveryUnit)
        }
        "finish_integrity" => {
            payload(j, path, &[])?;
            Ok(On::FinishIntegrity)
        }
        _ => unknown_kind(path),
    }
}

fn dec_read(j: &J, path: &str) -> Result<InputRead, OErr> {
    match kind(j, path)? {
        "fixed" => {
            let v = payload(j, path, &["row", "field"])?;
            Ok(InputRead::Fixed {
                row: dec_row_id(v[0], &child(path, "row"))?,
                field: text(v[1], path, "field")?,
            })
        }
        "subject" => {
            let v = payload(j, path, &["field"])?;
            Ok(InputRead::Subject {
                field: text(v[0], path, "field")?,
            })
        }
        "path" => {
            let v = payload(j, path, &["arrows", "field"])?;
            Ok(InputRead::Path {
                arrows: names(v[0], path, "arrows")?,
                field: text(v[1], path, "field")?,
            })
        }
        "incoming_count" => {
            let v = payload(j, path, &["relation", "arrow"])?;
            Ok(InputRead::IncomingCount {
                relation: text(v[0], path, "relation")?,
                arrow: text(v[1], path, "arrow")?,
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_input(j: &J, path: &str) -> Result<Input, OErr> {
    let v = exact(j, path, &["read", "ty"])?;
    Ok(Input {
        read: dec_read(v[0], &child(path, "read"))?,
        ty: AttrTy::dec(v[1], &child(path, "ty"))?,
    })
}

fn dec_var(j: &J, path: &str) -> Result<VarRef, OErr> {
    match kind(j, path)? {
        "subject" => {
            payload(j, path, &[])?;
            Ok(VarRef::Subject)
        }
        "bound" => {
            let v = payload(j, path, &["name"])?;
            Ok(VarRef::Bound {
                name: text(v[0], path, "name")?,
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_scalar(j: &J, path: &str) -> Result<Scalar, OErr> {
    let tag = kind(j, path)?;
    let v = payload(j, path, &["value"])?[0];
    let at = child(path, "value");
    match (tag, v) {
        ("int", J::Int(n)) => i64::try_from(*n)
            .map(Scalar::Int)
            .map_err(|_| OErr::new(at, "integer out of range")),
        ("str", J::Str(s)) => Ok(Scalar::Str(s.clone())),
        ("bool", J::Bool(b)) => Ok(Scalar::Bool(*b)),
        ("date", J::Str(s)) if valid_date(s) => Ok(Scalar::Date(s.clone())),
        ("int" | "str" | "bool" | "date", _) => Err(OErr::new(at, "wrong scalar value")),
        _ => unknown_kind(path),
    }
}

fn dec_gterm(j: &J, path: &str) -> Result<GTerm, OErr> {
    match kind(j, path)? {
        "lit" => {
            let v = payload(j, path, &["value"])?;
            Ok(GTerm::Lit(dec_scalar(v[0], &child(path, "value"))?))
        }
        "field" => {
            let v = payload(j, path, &["var", "arrows", "field"])?;
            Ok(GTerm::Field {
                var: dec_var(v[0], &child(path, "var"))?,
                arrows: names(v[1], path, "arrows")?,
                field: text(v[2], path, "field")?,
            })
        }
        "fixed" => {
            let v = payload(j, path, &["row", "field"])?;
            Ok(GTerm::Fixed {
                row: dec_row_id(v[0], &child(path, "row"))?,
                field: text(v[1], path, "field")?,
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_scope(j: &J, path: &str) -> Result<Scope, OErr> {
    match kind(j, path)? {
        "all" => {
            let v = payload(j, path, &["relation"])?;
            Ok(Scope::All {
                relation: text(v[0], path, "relation")?,
            })
        }
        "incoming" => {
            let v = payload(j, path, &["relation", "arrow", "target"])?;
            Ok(Scope::Incoming {
                relation: text(v[0], path, "relation")?,
                arrow: text(v[1], path, "arrow")?,
                target: dec_var(v[2], &child(path, "target"))?,
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_formula(j: &J, path: &str) -> Result<Formula, OErr> {
    let tag = kind(j, path)?;
    let sub = |x: &J, key: &str| dec_formula(x, &child(path, key)).map(Box::new);
    match tag {
        "true" => {
            payload(j, path, &[])?;
            Ok(Formula::True)
        }
        "false" => {
            payload(j, path, &[])?;
            Ok(Formula::False)
        }
        "cmp" => {
            let v = payload(j, path, &["op", "lhs", "rhs"])?;
            Ok(Formula::Cmp {
                op: Op::dec(v[0], &child(path, "op"))?,
                lhs: dec_gterm(v[1], &child(path, "lhs"))?,
                rhs: dec_gterm(v[2], &child(path, "rhs"))?,
            })
        }
        "and" | "or" => {
            let v = payload(j, path, &["a", "b"])?;
            let (a, b) = (sub(v[0], "a")?, sub(v[1], "b")?);
            Ok(if tag == "and" {
                Formula::And(a, b)
            } else {
                Formula::Or(a, b)
            })
        }
        "for_all" | "exists" => {
            let v = payload(j, path, &["var", "scope", "body"])?;
            let var = text(v[0], path, "var")?;
            let scope = dec_scope(v[1], &child(path, "scope"))?;
            let body = sub(v[2], "body")?;
            Ok(if tag == "for_all" {
                Formula::ForAll { var, scope, body }
            } else {
                Formula::Exists { var, scope, body }
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_limits(j: &J, path: &str) -> Result<ProofLimits, OErr> {
    let v = exact(
        j,
        path,
        &["nodes", "extent_rows", "bytes", "steps", "depth"],
    )?;
    let small =
        |x: &J, key: &str| uint(x, &child(path, key), u64::from(u32::MAX)).map(|n| n as u32);
    Ok(ProofLimits {
        nodes: small(v[0], "nodes")?,
        extent_rows: small(v[1], "extent_rows")?,
        bytes: small(v[2], "bytes")?,
        steps: uint(v[3], &child(path, "steps"), u64::MAX)?,
        depth: small(v[4], "depth")?,
    })
}

pub(crate) fn dec_requirement(j: &J, path: &str) -> Result<Requirement, OErr> {
    match kind(j, path)? {
        "decision_allows" => {
            let v = payload(j, path, &["source", "inputs", "profile"])?;
            Ok(Requirement::DecisionAllows {
                source: text(v[0], path, "source")?,
                inputs: map_of(v[1], &child(path, "inputs"), dec_input)?,
                profile: dec_ref(v[2], &child(path, "profile"))?,
            })
        }
        "kernel_holds" => {
            let v = payload(j, path, &["prop", "limits"])?;
            Ok(Requirement::KernelHolds {
                prop: dec_formula(v[0], &child(path, "prop"))?,
                limits: dec_limits(v[1], &child(path, "limits"))?,
            })
        }
        _ => unknown_kind(path),
    }
}

fn dec_gate(j: &J, path: &str) -> Result<Gate, OErr> {
    let v = exact(j, path, &["on", "role", "requirement"])?;
    Ok(Gate {
        on: dec_on(v[0], &child(path, "on"))?,
        role: Role::dec(v[1], &child(path, "role"))?,
        requirement: dec_requirement(v[2], &child(path, "requirement"))?,
    })
}

fn dec_replacement(j: &J, path: &str) -> Result<Replacement, OErr> {
    let v = exact(j, path, &["source", "victim", "into", "key", "fields"])?;
    let source_path = child(path, "source");
    let s = exact(v[0], &source_path, &["fixed", "observed"])?;
    let key_path = child(path, "key");
    let key = match kind(v[3], &key_path)? {
        "same" => {
            payload(v[3], &key_path, &[])?;
            SuccessorKey::Same
        }
        "derived" => {
            let k = payload(v[3], &key_path, &["prefix", "slot"])?;
            SuccessorKey::Derived {
                prefix: text(k[0], &key_path, "prefix")?,
                slot: text(k[1], &key_path, "slot")?,
            }
        }
        "source" => {
            let k = payload(v[3], &key_path, &["value"])?;
            SuccessorKey::Source(dec_term(k[0], &child(&key_path, "value"))?)
        }
        _ => return unknown_kind(&key_path),
    };
    Ok(Replacement {
        source: Sources {
            fixed: dec_pattern(s[0], &child(&source_path, "fixed"))?,
            observed: dec_pattern(s[1], &child(&source_path, "observed"))?,
        },
        victim: text(v[1], path, "victim")?,
        into: text(v[2], path, "into")?,
        key,
        fields: map_of(v[4], &child(path, "fields"), dec_term)?,
    })
}

fn dec_guard(j: &J, path: &str) -> Result<TemplateGuard, OErr> {
    let v = exact(j, path, &["template", "query", "selection"])?;
    Ok(TemplateGuard {
        template: dec_ref(v[0], &child(path, "template"))?,
        query: dec_query(v[1], &child(path, "query"))?,
        selection: dec_selection(v[2], &child(path, "selection"))?,
    })
}

fn dec_action(j: &J, path: &str) -> Result<ActionPolicy, OErr> {
    let v = exact(
        j,
        path,
        &[
            "on",
            "grant",
            "authorization",
            "integrity",
            "successors",
            "selection_guard",
        ],
    )?;
    let gate_set = |x: &J, key: &str| unique(x, &child(path, key), string, |s| J::s(s));
    Ok(ActionPolicy {
        on: dec_trigger(v[0], &child(path, "on"))?,
        grant: dec_grant(v[1], &child(path, "grant"))?,
        authorization: gate_set(v[2], "authorization")?,
        integrity: gate_set(v[3], "integrity")?,
        successors: unique(
            v[4],
            &child(path, "successors"),
            dec_replacement,
            enc_replacement,
        )?,
        selection_guard: match v[5] {
            J::Null => None,
            other => Some(dec_guard(other, &child(path, "selection_guard"))?),
        },
    })
}

pub fn dec_policy(j: &J, path: &str) -> Result<Policy, OErr> {
    let v = exact(
        j,
        path,
        &["actions", "immutable_fields", "gates", "denials"],
    )?;
    let actions_path = child(path, "actions");
    let mut actions = items(v[0], &actions_path, dec_action)?;
    actions.sort_by(|a, b| action_order(a).cmp(&action_order(b)));
    if actions.windows(2).any(|w| w[0].on == w[1].on) {
        return Err(OErr::new(actions_path, "duplicate trigger key"));
    }
    Ok(Policy {
        actions,
        immutable_fields: unique(
            v[1],
            &child(path, "immutable_fields"),
            |x, p| {
                let f = exact(x, p, &["relation", "field"])?;
                Ok((text(f[0], p, "relation")?, text(f[1], p, "field")?))
            },
            |(relation, field)| J::obj(vec![("relation", J::s(relation)), ("field", J::s(field))]),
        )?,
        gates: map_of(v[2], &child(path, "gates"), dec_gate)?,
        denials: unique(v[3], &child(path, "denials"), dec_pattern, enc_pattern)?,
    })
}

pub fn dec_schema(j: &J, path: &str) -> Result<Schema2, OErr> {
    let v = exact(j, path, &["catalogue", "policy", "profile"])?;
    let cp = child(path, "catalogue");
    let c = exact(v[0], &cp, &["relations", "equations"])?;
    Ok(Schema2 {
        catalogue: Catalogue {
            relations: map_of(c[0], &child(&cp, "relations"), dec_relation)?,
            equations: unique(c[1], &child(&cp, "equations"), dec_equation, enc_equation)?,
        },
        policy: dec_policy(v[1], &child(path, "policy"))?,
        profile: dec_ref(v[2], &child(path, "profile"))?,
    })
}

pub fn dec_permits(j: &J, path: &str) -> Result<Vec<Permit>, OErr> {
    unique(j, path, dec_permit, enc_permit)
}

// ---------------------------------------------------------------------------
// Documents
// ---------------------------------------------------------------------------

pub fn schema_bytes(s: &Schema2) -> Vec<u8> {
    doc_bytes(SCHEMA_FORMAT, &enc_schema(s))
}

pub fn schema_digest(s: &Schema2) -> Digest32 {
    doc_digest(SCHEMA_FORMAT, &enc_schema(s))
}

pub fn policy_bytes(p: &Policy) -> Vec<u8> {
    doc_bytes(POLICY_FORMAT, &enc_policy(p))
}

pub fn policy_digest(p: &Policy) -> Digest32 {
    doc_digest(POLICY_FORMAT, &enc_policy(p))
}

pub fn permits_bytes(p: &[Permit]) -> Vec<u8> {
    doc_bytes(PERMITS_FORMAT, &enc_permits(p))
}

pub fn permits_digest(p: &[Permit]) -> Digest32 {
    doc_digest(PERMITS_FORMAT, &enc_permits(p))
}

/// Admission decode: sets and actions may arrive in any order.
pub fn admit_schema(bytes: &[u8]) -> Result<Schema2, OErr> {
    decode_admit_doc(bytes, SCHEMA_FORMAT, dec_schema)
}

pub fn admit_policy(bytes: &[u8]) -> Result<Policy, OErr> {
    decode_admit_doc(bytes, POLICY_FORMAT, dec_policy)
}

/// Stored bytes: the document must already be normalized.
pub fn read_schema(bytes: &[u8]) -> Result<Schema2, OErr> {
    decode_canonical_doc(bytes, SCHEMA_FORMAT, dec_schema, enc_schema)
}

pub fn read_policy(bytes: &[u8]) -> Result<Policy, OErr> {
    decode_canonical_doc(bytes, POLICY_FORMAT, dec_policy, enc_policy)
}

pub fn read_permits(bytes: &[u8]) -> Result<Vec<Permit>, OErr> {
    decode_canonical_doc(bytes, PERMITS_FORMAT, dec_permits, |p| enc_permits(p))
}

mod admission;
pub use admission::Admitted;
pub(crate) use admission::UnitParent;
pub(crate) use admission::{term_sort, validate_gate, validate_pattern};
