//! Independent F2 admission and per-unit policy checks. Gate evaluation is
//! site-specific and performed by the plan or record verifier.
use super::*;
use crate::dpo::GRows;
use crate::gate::GSchema;
use crate::goal::typed_instance;
use crate::matcher::{all_matches_work, Inst, Work};
use crate::model::{hex, valid_const, Attr, Match, Mode, Require, Sort, Test, Value};
use crate::plan::Id;
use std::collections::{BTreeMap, BTreeSet};

#[path = "selection.rs"]
mod selection;
pub(crate) use selection::UnitParent;

pub struct Admitted {
    pub(crate) schema: Schema2,
    catalogue: GSchema,
    pub(crate) dpo: crate::dpo::OSchema,
    permits: BTreeMap<Digest32, Vec<Permit>>,
    credentials: BTreeSet<String>,
    templates: BTreeMap<Digest32, crate::model::Template>,
}

fn invalid(reason: &str) -> OErr {
    OErr::new("$.policy", reason)
}

fn require(condition: bool, why: &str) -> Result<(), OErr> {
    condition.then_some(()).ok_or_else(|| invalid(why))
}

fn beta_profile() -> Ref {
    let format = "brix.world.replay-profile@1";
    let body = J::obj(vec![
        ("relations", J::Int(64)),
        ("fields", J::Int(32)),
        ("path", J::Int(16)),
        ("rows", J::Int(10_000)),
        ("scan_bytes", J::Int(8_388_608)),
        ("record_bytes", J::Int(1_048_576)),
        ("document_bytes", J::Int(8_388_608)),
        ("json_depth", J::Int(64)),
        ("json_nodes", J::Int(262_144)),
        ("json_fan_out", J::Int(65_536)),
        ("pattern_rows", J::Int(32)),
        ("pattern_vars", J::Int(128)),
        ("tests", J::Int(64)),
        ("path_classes", J::Int(4096)),
    ]);
    Ref {
        format: format.into(),
        digest: doc_digest(format, &body),
    }
}

impl Admitted {
    pub fn schema(&self) -> &Schema2 {
        &self.schema
    }

    pub fn new<'a>(schema: Schema2, resolve: impl Fn(&Ref) -> Option<&'a J>) -> Result<Self, OErr> {
        require(schema.profile == beta_profile(), "wrong replay profile")?;
        let encoded = enc_schema(&schema);
        let body = encoded.get("catalogue").expect("encoded catalogue");
        let catalogue = GSchema::decode(body)?;
        let dpo = crate::dpo::OSchema::decode(body)?;
        let c = &schema.catalogue;
        let p = &schema.policy;
        require(
            !c.relations.is_empty()
                && c.relations.len() <= 64
                && c.equations.len() <= 32
                && p.actions.len() == 3 * c.relations.len(),
            "incomplete action table",
        )?;
        for (name, r) in &c.relations {
            require(
                !name.is_empty()
                    && !r.key_field.is_empty()
                    && r.attributes
                        .keys()
                        .chain(r.arrows.keys())
                        .all(|f| !f.is_empty())
                    && r.attributes.len() + r.arrows.len() <= 32
                    && !r.attributes.contains_key(&r.key_field)
                    && !r.arrows.contains_key(&r.key_field)
                    && r.arrows
                        .iter()
                        .all(|(f, t)| !r.attributes.contains_key(f) && c.relations.contains_key(t)),
                "invalid relation",
            )?;
        }
        let mut pending: BTreeSet<_> = c.relations.keys().collect();
        while !pending.is_empty() {
            let leaf = pending
                .iter()
                .find(|r| {
                    c.relations[**r]
                        .arrows
                        .values()
                        .all(|target| !pending.contains(target))
                })
                .copied()
                .ok_or_else(|| invalid("cyclic catalogue"))?;
            pending.remove(leaf);
        }
        for eq in &c.equations {
            require(
                eq.left.len().max(eq.right.len()) <= 16,
                "equation exceeds profile",
            )?;
            let end = |path: &[String]| -> Option<String> {
                let mut r = &eq.source;
                for arrow in path {
                    r = c.relations.get(r)?.arrows.get(arrow)?;
                }
                Some(r.clone())
            };
            require(
                c.relations.contains_key(&eq.source)
                    && end(&eq.left).is_some()
                    && end(&eq.left) == end(&eq.right),
                "invalid equation",
            )?;
        }
        for (rel, f) in &p.immutable_fields {
            require(
                c.relations.get(rel).is_some_and(|r| {
                    &r.key_field == f || r.attributes.contains_key(f) || r.arrows.contains_key(f)
                }),
                "unknown immutable field",
            )?;
        }
        let mut credentials = BTreeSet::new();
        let mut permits = BTreeMap::new();
        let mut templates = BTreeMap::new();
        let mut triggers = BTreeSet::new();
        let mut listed = BTreeSet::new();
        for a in &p.actions {
            require(
                c.relations.contains_key(&a.on.relation)
                    && triggers.insert((&a.on.relation, a.on.change)),
                "unknown or repeated trigger",
            )?;
            for (names, role) in [
                (&a.authorization, Role::Authorization),
                (&a.integrity, Role::Integrity),
            ] {
                for name in names {
                    let gate = p.gates.get(name).ok_or_else(|| invalid("unknown gate"))?;
                    require(
                        gate.role == role
                            && gate.on
                                == (On::Row {
                                    relation: a.on.relation.clone(),
                                    change: a.on.change,
                                })
                            && listed.insert(name),
                        "incorrect row gate binding",
                    )?;
                }
            }
            if let Grant::Protected { permits: r } = &a.grant {
                require(r.format == PERMITS_FORMAT, "invalid permit reference")?;
                let entries = dec_permits(
                    resolve(r).ok_or_else(|| invalid("missing permits"))?,
                    "$.permits",
                )?;
                require(
                    permits_digest(&entries) == r.digest
                        && entries.iter().all(|e| {
                            c.relations.contains_key(&e.action.relation)
                                && e.subject
                                    .as_ref()
                                    .is_none_or(|s| s.relation == e.action.relation)
                        }),
                    "invalid permits",
                )?;
                permits.insert(r.digest, entries);
            }
            for rep in &a.successors {
                validate_replacement(c, &catalogue, &a.on, rep)?;
            }
            if let Some(g) = &a.selection_guard {
                let body = resolve(&g.template).ok_or_else(|| invalid("missing template"))?;
                require(
                    g.template.format == "brix.world.template@1"
                        && doc_digest(&g.template.format, body) == g.template.digest
                        && matches!(
                            (&g.query.require, &g.selection),
                            (Require::Unique, Selection::Unique)
                                | (Require::All, Selection::ForEach | Selection::Explicit(_))
                        ),
                    "invalid template guard",
                )?;
                let t = crate::model::dec_template(body, "$.template")?;
                require(
                    doc_digest(&g.template.format, &crate::model::enc_template(&t))
                        == g.template.digest,
                    "noncanonical template",
                )?;
                validate_pattern(c, &catalogue, &t.left)?;
                require(
                    selection::valid_template(c, &catalogue, &t),
                    "invalid selection template",
                )?;
                require(
                    g.query
                        .seed
                        .iter()
                        .all(|(v, x)| t.left.vars.get(v) == Some(x.sort())),
                    "invalid seed",
                )?;
                templates.insert(g.template.digest, t);
            }
        }
        for (name, g) in &p.gates {
            require(
                !name.is_empty()
                    && match g.on {
                        On::Row { .. } => listed.contains(name),
                        On::FinishIntegrity => g.role == Role::Integrity,
                        On::EveryUnit => true,
                    },
                "unbound or invalid gate",
            )?;
            validate_gate(&c.relations, g)?;
            match &g.requirement {
                Requirement::KernelHolds { prop, .. } if g.role == Role::Authorization => {
                    infer_credentials(prop, &mut credentials);
                }
                Requirement::DecisionAllows { .. } => {
                    // Inactive gates must also have a well-typed program.
                    crate::gate::decision::Decision::compile(&g.requirement)?;
                }
                _ => {}
            }
        }
        for d in &p.denials {
            validate_pattern(c, &catalogue, d)?;
        }
        Ok(Self {
            schema,
            catalogue,
            dpo,
            permits,
            credentials,
            templates,
        })
    }

    pub(crate) fn has_guards(&self) -> bool {
        !self.templates.is_empty()
    }

    /// Whether the verdict on a unit can depend on the order of its steps and
    /// not only on the rows each step meets.
    pub(crate) fn judges_order(&self) -> bool {
        let actions = &self.schema.policy.actions;
        self.has_guards() || actions.iter().any(|a| !a.successors.is_empty())
    }

    /// The part of `check_unit` that one step settles for every unit it is in:
    /// its changes are granted and no denial holds on the rows it leaves.
    pub(crate) fn check_step(
        &self,
        changes: &[(Id, Change)],
        after: &GRows,
        work: &mut Work,
    ) -> Result<bool, OErr> {
        for (id, change) in changes {
            require(work.charge(1), "work")?;
            if self.granted(id, *change, false).is_none() {
                return Ok(false);
            }
        }
        self.undenied(after, work)
    }

    /// The action that permits `change` to the row, if one does.
    fn granted(&self, id: &Id, change: Change, issuing: bool) -> Option<&ActionPolicy> {
        let action = self
            .schema
            .policy
            .actions
            .iter()
            .find(|a| a.on.relation == id.0 && a.on.change == change)?;
        let allowed = self.credentials.contains(&id.0) == issuing
            && match &action.grant {
                Grant::Deny => false,
                Grant::Protected { permits } => self.permits[&permits.digest].iter().any(|p| {
                    p.action == action.on && p.subject.as_ref().is_none_or(|s| s.key == id.1)
                }),
                _ => true,
            };
        allowed.then_some(action)
    }

    fn undenied(&self, rows: &GRows, work: &mut Work) -> Result<bool, OErr> {
        let denials = &self.schema.policy.denials;
        if denials.is_empty() {
            return Ok(true);
        }
        let inst = typed_instance(&self.catalogue, rows);
        for d in denials {
            if !scan(&inst, d, Map::new(), work)?.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Check every intermediate transition as well as the net transition.
    /// Guarded writes need a separately verified expansion, so the plain
    /// step interface cannot authorize them.
    pub fn check_unit(
        &self,
        parent: &GRows,
        results: &[GRows],
        issuing: bool,
        work: &mut Work,
    ) -> Result<bool, OErr> {
        self.check_unit_impl(parent, results, issuing, work, false)
    }

    fn check_unit_impl(
        &self,
        parent: &GRows,
        results: &[GRows],
        issuing: bool,
        work: &mut Work,
        checked_selection: bool,
    ) -> Result<bool, OErr> {
        let Some(last) = results.last() else {
            return Ok(false);
        };
        let policy = &self.schema.policy;
        let mut seen = BTreeMap::new();
        for rows in std::iter::once(parent).chain(results) {
            require(work.charge(rows.len() as u64), "work")?;
            for (rel, field) in &policy.immutable_fields {
                for (id, fields) in rows.iter().filter(|(id, _)| &id.0 == rel) {
                    if let Some(value) = fields.get(field) {
                        if seen.insert((id, field), value).is_some_and(|v| v != value) {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        for (before, after) in std::iter::once(parent)
            .chain(results)
            .zip(results)
            .chain(std::iter::once((parent, last)))
        {
            for id in before
                .keys()
                .chain(after.keys().filter(|k| !before.contains_key(*k)))
            {
                require(work.charge(1), "work")?;
                let change = match (before.get(id), after.get(id)) {
                    (None, Some(_)) => Change::Add,
                    (Some(_), None) => Change::Remove,
                    (Some(a), Some(b)) if a != b => Change::Update,
                    _ => continue,
                };
                let Some(a) = self.granted(id, change, issuing) else {
                    return Ok(false);
                };
                if !checked_selection && a.selection_guard.is_some() {
                    return Ok(false);
                }
                for rep in &a.successors {
                    if !self.successor(rep, id, change, (before, after), last, work)? {
                        return Ok(false);
                    }
                }
            }
            if !self.undenied(after, work)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn successor(
        &self,
        rep: &Replacement,
        id: &(String, String),
        change: Change,
        site: (&GRows, &GRows),
        last: &GRows,
        work: &mut Work,
    ) -> Result<bool, OErr> {
        // A step can create and then retire a row without leaving a net
        // change. Bind the victim where it existed at that step, and check
        // its required replacement against the final result below.
        let (before, after) = site;
        let mut instance_for = |p: &Pattern| -> Result<Inst, OErr> {
            let at = if change == Change::Add && p.rows.contains_key(&rep.victim) {
                after
            } else {
                before
            };
            require(work.charge(at.len() as u64), "work")?;
            Ok(typed_instance(&self.catalogue, at))
        };
        let fixed = instance_for(&rep.source.fixed)?;
        let observed = instance_for(&rep.source.observed)?;
        let matches_victim = |m: &Match| {
            m.rows.get(&rep.victim).is_none_or(|r| {
                r.relation == id.0 && matches!(&r.key,Value::Const(c) if c.text==id.1)
            })
        };
        for fm in scan(&fixed, &rep.source.fixed, Map::new(), work)?
            .iter()
            .filter(|m| matches_victim(m))
        {
            let seed = fm
                .bindings
                .iter()
                .filter(|(k, _)| rep.source.observed.vars.contains_key(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for om in scan(&observed, &rep.source.observed, seed, work)?
                .iter()
                .filter(|m| matches_victim(m))
            {
                let mut env = fm.bindings.clone();
                env.extend(om.bindings.clone());
                let resolve = |t: &Term| match t {
                    Term::Const(c) => Ok(c.text.clone()),
                    Term::Var(v) => match env.get(v) {
                        Some(Value::Const(c)) => Ok(c.text.clone()),
                        _ => Err(invalid("unresolved successor")),
                    },
                };
                let key = match &rep.key {
                    SuccessorKey::Same => id.1.clone(),
                    SuccessorKey::Source(t) => resolve(t)?,
                    SuccessorKey::Derived { prefix, slot } => {
                        let digest =
                            doc_digest("brix.world.policy-replacement@1", &enc_replacement(rep));
                        format!("{prefix}{}", hex(&crate::chase::birth(digest, slot, &env)))
                    }
                };
                let fields = rep
                    .fields
                    .iter()
                    .map(|(k, t)| Ok((k.clone(), resolve(t)?)))
                    .collect::<Result<Map<_>, OErr>>()?;
                if last.get(&(rep.into.clone(), key)) != Some(&fields) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

fn scan(inst: &Inst, p: &Pattern, seed: Map<Value>, w: &mut Work) -> Result<Vec<Match>, OErr> {
    let q = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed,
    };
    match all_matches_work(inst, p, &q, w)? {
        None => Err(invalid("work")),
        Some((_, true)) => Err(invalid("undecided match")),
        Some((ms, false)) => Ok(ms),
    }
}

pub(crate) fn term_sort(vars: &Map<Sort>, t: &Term) -> Result<Sort, OErr> {
    match t {
        Term::Var(v) => vars
            .get(v)
            .cloned()
            .ok_or_else(|| invalid("unknown variable")),
        Term::Const(c) => {
            valid_const(c).map_err(invalid)?;
            Ok(c.sort.clone())
        }
    }
}

pub(crate) fn validate_pattern(c: &Catalogue, g: &GSchema, p: &Pattern) -> Result<(), OErr> {
    require(
        p.rows.len() <= 32 && p.vars.len() <= 128 && p.tests.len() <= 64,
        "pattern exceeds profile",
    )?;
    require(
        p.rows
            .keys()
            .chain(p.vars.keys())
            .all(|k| !k.is_empty() && !k.starts_with('~')),
        "empty or reserved pattern name",
    )?;
    let mut bound = BTreeSet::new();
    for a in p.rows.values() {
        let r = c
            .relations
            .get(&a.relation)
            .ok_or_else(|| invalid("unknown pattern relation"))?;
        require(
            term_sort(&p.vars, &a.key)? == Sort::Key(a.relation.clone()),
            "bad key sort",
        )?;
        for (f, t) in &a.fields {
            require(
                (r.attributes.contains_key(f) || r.arrows.contains_key(f))
                    && term_sort(&p.vars, t)? == g.field_sort(&a.relation, f),
                "bad pattern field",
            )?;
        }
        for t in a.fields.values().chain([&a.key]) {
            if let Term::Var(v) = t {
                bound.insert(v);
            }
        }
    }
    require(p.vars.keys().all(|v| bound.contains(v)), "unbound variable")?;
    for t in &p.tests {
        match t {
            Test::Eq(x, y) | Test::Ne(x, y) | Test::Lt(x, y) | Test::Le(x, y) => require(
                term_sort(&p.vars, x)? == term_sort(&p.vars, y)?,
                "inconsistent sorts",
            )?,
            Test::In(x, values) => {
                let ty = term_sort(&p.vars, x)?;
                require(
                    values
                        .iter()
                        .all(|v| v.sort == ty && valid_const(v).is_ok()),
                    "invalid membership test",
                )?;
            }
        }
    }
    Ok(())
}

fn validate_replacement(
    c: &Catalogue,
    g: &GSchema,
    on: &Trigger,
    rep: &Replacement,
) -> Result<(), OErr> {
    let mut vars = Map::new();
    let mut victim = false;
    for p in [&rep.source.fixed, &rep.source.observed] {
        validate_pattern(c, g, p)?;
        for (v, s) in &p.vars {
            require(
                vars.insert(v.clone(), s.clone()).is_none_or(|a| a == *s),
                "inconsistent variable sorts",
            )?;
        }
        if let Some(a) = p.rows.get(&rep.victim) {
            require(a.relation == on.relation, "wrong victim relation")?;
            victim = true;
        }
    }
    require(victim, "missing victim")?;
    let r = c
        .relations
        .get(&rep.into)
        .ok_or_else(|| invalid("unknown successor relation"))?;
    require(
        rep.fields.len() == r.attributes.len() + r.arrows.len(),
        "incomplete successor",
    )?;
    for (f, t) in &rep.fields {
        require(
            (r.attributes.contains_key(f) || r.arrows.contains_key(f))
                && term_sort(&vars, t)? == g.field_sort(&rep.into, f),
            "invalid successor field",
        )?;
    }
    match &rep.key {
        SuccessorKey::Same => Ok(()),
        SuccessorKey::Derived { slot, .. } => require(
            !slot.is_empty() && !slot.starts_with('~'),
            "empty or reserved slot",
        ),
        SuccessorKey::Source(t) => require(
            matches!(term_sort(&vars, t)?, Sort::Key(_) | Sort::Attr(Attr::Str)),
            "invalid successor key",
        ),
    }
}

// Infer credential extents from comparisons between the subject and a
// directly bound row, including comparisons nested under another binder.
fn infer_credentials(f: &Formula, names: &mut BTreeSet<String>) {
    fn visit(f: &Formula, env: &mut Map<String>, names: &mut BTreeSet<String>) {
        match f {
            Formula::Cmp { lhs, rhs, .. } => {
                for (subject, other) in [(lhs, rhs), (rhs, lhs)] {
                    if matches!(subject,GTerm::Field{var:VarRef::Subject,arrows,..} if arrows.is_empty())
                    {
                        if let GTerm::Field {
                            var: VarRef::Bound { name },
                            arrows,
                            ..
                        } = other
                        {
                            if let Some(r) = env.get(name).filter(|_| arrows.is_empty()) {
                                names.insert(r.clone());
                            }
                        }
                    }
                }
            }
            Formula::And(a, b) | Formula::Or(a, b) => {
                visit(a, env, names);
                visit(b, env, names);
            }
            Formula::Exists { var, scope, body } | Formula::ForAll { var, scope, body } => {
                let (Scope::All { relation } | Scope::Incoming { relation, .. }) = scope;
                let mut nested = env.clone();
                nested.insert(var.clone(), relation.clone());
                visit(body, &mut nested, names);
            }
            _ => {}
        }
    }
    visit(f, &mut Map::new(), names);
}

/// Check a gate before looking at any rows. An empty extent must not hide an
/// ill-typed term or an attempt to authorize an add from its proposed fields.
pub(crate) fn validate_gate(relations: &Map<Relation>, gate: &Gate) -> Result<(), OErr> {
    let subject = match &gate.on {
        On::Row { relation, .. } => Some(relation.as_str()),
        _ => None,
    };
    let add_auth = matches!(
        gate.on,
        On::Row {
            change: Change::Add,
            ..
        }
    ) && gate.role == Role::Authorization;
    let field_type = |start: &str, arrows: &[String], field: &str, proposed: bool| {
        let mut r = relations
            .get(start)
            .ok_or_else(|| invalid("unknown gate relation"))?;
        if proposed && add_auth {
            require(
                arrows.is_empty() && field == r.key_field,
                "add authorization reads a proposed value",
            )?;
        }
        for f in arrows {
            r = r
                .arrows
                .get(f)
                .and_then(|t| relations.get(t))
                .ok_or_else(|| invalid("unknown gate path"))?;
        }
        if field == r.key_field || r.arrows.contains_key(field) {
            Ok(AttrTy::Str)
        } else {
            r.attributes
                .get(field)
                .copied()
                .ok_or_else(|| invalid("unknown gate field"))
        }
    };
    match &gate.requirement {
        Requirement::DecisionAllows {
            inputs,
            source,
            profile,
        } => {
            require(
                !source.is_empty()
                    && source.len() <= 32768
                    && inputs.len() <= 32
                    && decision_profile(&profile.format, &profile.digest),
                "invalid decision profile",
            )?;
            for i in inputs.values() {
                let subject = || subject.ok_or_else(|| invalid("missing decision subject"));
                let ty = match &i.read {
                    InputRead::Fixed { row, field } => {
                        field_type(&row.relation, &[], field, false)?
                    }
                    InputRead::Subject { field } => field_type(subject()?, &[], field, true)?,
                    InputRead::Path { arrows, field } => {
                        field_type(subject()?, arrows, field, true)?
                    }
                    InputRead::IncomingCount { relation, arrow } => {
                        require(
                            relations
                                .get(relation)
                                .and_then(|r| r.arrows.get(arrow))
                                .map(String::as_str)
                                == Some(subject()?),
                            "invalid incoming count",
                        )?;
                        AttrTy::Int
                    }
                };
                require(ty == i.ty, "decision input type mismatch")?;
            }
        }
        Requirement::KernelHolds { prop, limits } => {
            require(
                limits.extent_rows > 0 && limits.bytes > 0 && limits.steps > 0 && limits.depth > 0,
                "invalid proof limits",
            )?;
            let mut queue = vec![(prop, Map::<String>::new(), 0u32)];
            let mut bound = BTreeSet::new();
            let mut remaining = limits.nodes.min(4096);
            while let Some((f, mut env, depth)) = queue.pop() {
                require(depth <= 64 && remaining > 0, "gate formula exceeds profile")?;
                remaining -= 1;
                let relation = |var: &VarRef| {
                    match var {
                        VarRef::Subject => subject,
                        VarRef::Bound { name } => env.get(name).map(String::as_str),
                    }
                    .ok_or_else(|| invalid("unbound gate variable"))
                };
                let sort = |t: &GTerm| match t {
                    GTerm::Lit(s) => Ok(match s {
                        Scalar::Int(_) => AttrTy::Int,
                        Scalar::Date(_) => AttrTy::Date,
                        Scalar::Str(_) => AttrTy::Str,
                        Scalar::Bool(_) => AttrTy::Bool,
                    }),
                    GTerm::Field { var, arrows, field } => field_type(
                        relation(var)?,
                        arrows,
                        field,
                        matches!(var, VarRef::Subject),
                    ),
                    GTerm::Fixed { row, field } => field_type(&row.relation, &[], field, false),
                };
                match f {
                    Formula::True | Formula::False => {}
                    Formula::Cmp { op, lhs, rhs } => {
                        let ty = sort(lhs)?;
                        require(
                            ty == sort(rhs)?
                                && (ty != AttrTy::Bool || matches!(op, Op::Eq | Op::Ne)),
                            "invalid comparison",
                        )?;
                    }
                    Formula::And(a, b) | Formula::Or(a, b) => {
                        queue.push((a, env.clone(), depth + 1));
                        queue.push((b, env, depth + 1));
                    }
                    Formula::Exists { var, scope, body } | Formula::ForAll { var, scope, body } => {
                        require(
                            !var.is_empty() && bound.insert(var),
                            "duplicate or empty binder",
                        )?;
                        let rel = match scope {
                            Scope::All { relation } => relation,
                            Scope::Incoming {
                                relation: r,
                                arrow,
                                target,
                            } => {
                                require(
                                    relations
                                        .get(r)
                                        .and_then(|r| r.arrows.get(arrow))
                                        .map(String::as_str)
                                        == Some(relation(target)?),
                                    "invalid incoming scope",
                                )?;
                                r
                            }
                        };
                        require(relations.contains_key(rel), "unknown gate extent")?;
                        env.insert(var.clone(), rel.clone());
                        queue.push((body, env, depth + 1));
                    }
                }
            }
        }
    }
    Ok(())
}
