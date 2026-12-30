//! Normalize the read-only spec before hashing it. Recheck its truth on
//! the final rows using the independent goal matcher, including empty bodies.

use crate::dpo::GRows;
use crate::gate::GSchema;
use crate::goal::{check, GoalOutcome};
use crate::json::{canon, OErr, J};
use crate::matcher::Work;
use crate::model::{
    cmp_const, dec_pattern, dec_sort, dec_term, doc_digest, enc_pattern, enc_term, exact, hex,
    map_of, string, Atom, Attr, Const, Map, Pattern, Sort, Term, Test,
};
use crate::policy::{enc_schema, term_sort, validate_pattern, Schema2};

const AT: &str = "$.record.request.purpose.spec";

fn invalid(reason: &str) -> OErr {
    OErr::new(AT, reason)
}

fn pattern(j: &J, policy: &Schema2, schema: &GSchema) -> Result<Pattern, OErr> {
    let mut p = dec_pattern(j, AT)?;
    validate_pattern(&policy.catalogue, schema, &p)?;
    for test in &mut p.tests {
        let Test::Eq(a, b) = test else {
            return Err(invalid("expected a positive equality"));
        };
        let swap = match (&*a, &*b) {
            (Term::Var(x), Term::Var(y)) => x > y,
            (Term::Const(x), Term::Const(y)) => cmp_const(x, y).is_gt(),
            (Term::Const(_), Term::Var(_)) => true,
            _ => false,
        };
        if swap {
            std::mem::swap(a, b);
        }
    }
    Ok(p)
}

pub(super) fn verified_digest(
    spec: &J,
    policy: &Schema2,
    rows: &GRows,
    work: &mut Work,
) -> Result<Option<String>, OErr> {
    let parts = exact(spec, AT, &["target", "denials", "equalities"])?;
    let [J::Arr(target), J::Arr(denials), J::Arr(equalities)] = parts.as_slice() else {
        return Err(invalid("expected arrays of constraints"));
    };
    if !work.charge((target.len() + denials.len() + equalities.len()) as u64) {
        return Err(invalid("work"));
    }
    let schema_json = enc_schema(policy)
        .get("catalogue")
        .expect("encoded catalogue")
        .clone();
    let schema = GSchema::decode(&schema_json)?;
    let mut normalized = Vec::new();
    let mut goal = vec![("schema", schema_json)];
    for (field, kind, items) in [
        ("target", "tgds", target),
        ("denials", "denials", denials),
        ("equalities", "egds", equalities),
    ] {
        let mut declarations = Vec::new();
        let mut checks = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let name = J::Str(index.to_string());
            let mut obligation = vec![("name", name)];
            match field {
                "denials" => {
                    let body = enc_pattern(&pattern(item, policy, &schema)?);
                    declarations.push(body.clone());
                    obligation.push(("body", body));
                }
                "equalities" => {
                    let p = exact(item, AT, &["body", "a", "b"])?;
                    let body = pattern(p[0], policy, &schema)?;
                    let (a, b) = (dec_term(p[1], AT)?, dec_term(p[2], AT)?);
                    if term_sort(&body.vars, &a)? != term_sort(&body.vars, &b)? {
                        return Err(invalid("equality sort mismatch"));
                    }
                    let mut typed = body.clone();
                    let test = Test::Eq(a, b);
                    if !typed.tests.contains(&test) {
                        typed.tests.push(test);
                    }
                    validate_pattern(&policy.catalogue, &schema, &typed)?;
                    let fields = vec![
                        ("body", enc_pattern(&body)),
                        ("a", p[1].clone()),
                        ("b", p[2].clone()),
                    ];
                    declarations.push(J::obj(fields.clone()));
                    obligation.extend(fields);
                }
                _ => {
                    let p = exact(item, AT, &["body", "head", "exists"])?;
                    let body = pattern(p[0], policy, &schema)?;
                    let head = pattern(p[1], policy, &schema)?;
                    let exists = map_of(p[2], AT, dec_sort)?;
                    if !body.tests.is_empty()
                        || !head.tests.is_empty()
                        || head.rows.is_empty()
                        || head.rows.values().any(|atom| {
                            let rel = &policy.catalogue.relations[&atom.relation];
                            atom.fields.len() != rel.attributes.len() + rel.arrows.len()
                        })
                        || exists
                            .keys()
                            .any(|key| body.vars.contains_key(key) || !head.vars.contains_key(key))
                        || head.vars.iter().any(|(key, sort)| {
                            exists.get(key).or_else(|| body.vars.get(key)) != Some(sort)
                        })
                    {
                        return Err(invalid("invalid target constraint"));
                    }
                    declarations.push(item.clone());
                    obligation.extend([("body", p[0].clone()), ("head", p[1].clone())]);
                }
            }
            checks.push(J::obj(obligation));
        }
        declarations.sort_by_cached_key(canon);
        normalized.push((field, J::Arr(declarations)));
        goal.push((kind, J::Arr(checks)));
    }
    match check(&J::obj(goal), rows, work)? {
        GoalOutcome::Stopped(limit) => Err(invalid(limit)),
        GoalOutcome::Checked(items) if items.iter().all(|i| i.satisfied) => Ok(Some(hex(
            &doc_digest("brix.world.read-only-constraints@2", &J::obj(normalized)),
        ))),
        GoalOutcome::Checked(_) => Ok(None),
    }
}

// FinalGoal uses untyped migration terms. Infer their sorts from each
// position in the catalogue before handing them to the typed matcher.
fn migration_term(j: &J, sort: Sort, vars: &mut Map<Sort>, path: &str) -> Result<Term, OErr> {
    match j.get("kind") {
        Some(J::Str(kind)) if kind == "var" => {
            let v = exact(j, path, &["kind", "name"])?;
            let name = string(v[1], path)?;
            if vars
                .insert(name.clone(), sort.clone())
                .is_some_and(|s| s != sort)
            {
                return Err(OErr::new(path, "inconsistent variable sorts"));
            }
            Ok(Term::Var(name))
        }
        Some(J::Str(kind)) if kind == "const" => {
            let v = exact(j, path, &["kind", "value"])?;
            let c = Const {
                sort,
                text: string(v[1], path)?,
            };
            crate::model::valid_const(&c).map_err(|why| OErr::new(path, why))?;
            Ok(Term::Const(c))
        }
        _ => Err(OErr::new(path, "unknown migration term")),
    }
}

fn migration_pattern(
    j: &J,
    policy: &Schema2,
    schema: &GSchema,
    path: &str,
    work: &mut Work,
) -> Result<Pattern, OErr> {
    let J::Arr(atoms) = j else {
        return Err(OErr::new(path, "expected atoms"));
    };
    if atoms.is_empty() || atoms.len() > 32 {
        return Err(OErr::new(path, "expected 1 to 32 atoms"));
    }
    if !work.charge(atoms.len() as u64) {
        return Err(OErr::new(path, "work"));
    }
    let mut vars = Map::new();
    let mut rows = Map::new();
    for (index, atom) in atoms.iter().enumerate() {
        let at = format!("{path}[{index}]");
        let v = exact(atom, &at, &["relation", "key", "fields"])?;
        let relation = string(v[0], &at)?;
        let key = migration_term(v[1], Sort::Key(relation.clone()), &mut vars, &at)?;
        let J::Obj(fields) = v[2] else {
            return Err(OErr::new(&at, "expected fields"));
        };
        if !work.charge(fields.len() as u64) {
            return Err(OErr::new(&at, "work"));
        }
        let fields = fields
            .iter()
            .map(|(f, t)| {
                let term = migration_term(t, schema.field_sort(&relation, f), &mut vars, &at)?;
                Ok((f.clone(), term))
            })
            .collect::<Result<_, OErr>>()?;
        rows.insert(
            format!("r{index}"),
            Atom {
                relation,
                key,
                fields,
            },
        );
    }
    let p = Pattern {
        vars,
        rows,
        tests: vec![],
    };
    validate_pattern(&policy.catalogue, schema, &p)?;
    Ok(p)
}

fn equality_sort(j: &J, vars: &Map<Sort>, path: &str) -> Result<Option<Sort>, OErr> {
    if j.get("kind") == Some(&J::s("const")) {
        return Ok(None);
    }
    let var = exact(j, path, &["kind", "name"])?;
    let name = string(var[1], path)?;
    vars.get(&name)
        .cloned()
        .map(Some)
        .ok_or_else(|| OErr::new(path, "unbound equality variable"))
}

/// FinalGoal dependencies are additional to the read-only spec. Check all
/// three classes on the same staged result, even if the spec is empty.
pub(super) fn check_final_goal(
    goal: &J,
    policy: &Schema2,
    rows: &GRows,
    work: &mut Work,
) -> Result<Result<(), String>, OErr> {
    let kinds = ["tgds", "egds", "denials"];
    if kinds.iter().all(|kind| goal.get(kind).is_none()) {
        return Ok(Ok(()));
    }
    if !work.charge(1 + rows.len() as u64 + policy.catalogue.relations.len() as u64) {
        return Err(OErr::new("$.record.finish.goal", "work"));
    }
    let catalogue = enc_schema(policy)
        .get("catalogue")
        .expect("encoded catalogue")
        .clone();
    let schema = GSchema::decode(&catalogue)?;
    let mut names = std::collections::BTreeSet::new();
    let mut target = vec![("schema", catalogue)];
    for kind in kinds {
        let Some(items) = goal.get(kind) else {
            continue;
        };
        let J::Arr(items) = items else {
            return Err(OErr::new("$.record.finish.goal", "expected constraints"));
        };
        if !work.charge(items.len() as u64) {
            return Err(OErr::new("$.record.finish.goal", "work"));
        }
        let mut checks = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let path = format!("$.record.finish.goal.{kind}[{index}]");
            let fields: &[_] = match kind {
                "tgds" => &["name", "body", "head", "exists"],
                "egds" => &["name", "body", "a", "b"],
                _ => &["name", "body"],
            };
            let v = exact(item, &path, fields)?;
            let name = string(v[0], &path)?;
            if !names.insert(name.clone()) {
                return Err(OErr::new(&path, "duplicate constraint name"));
            }
            let body = migration_pattern(v[1], policy, &schema, &format!("{path}.body"), work)?;
            let mut obligation = vec![("name", J::Str(name)), ("body", enc_pattern(&body))];
            match kind {
                "tgds" => {
                    let head =
                        migration_pattern(v[2], policy, &schema, &format!("{path}.head"), work)?;
                    let exists = map_of(v[3], &path, string)?;
                    if exists
                        .keys()
                        .any(|k| body.vars.contains_key(k) || !head.vars.contains_key(k))
                        || head.vars.iter().any(|(k, sort)| {
                            !exists.contains_key(k) && body.vars.get(k) != Some(sort)
                        })
                    {
                        return Err(OErr::new(
                            &path,
                            "invalid head binding or existential variable",
                        ));
                    }
                    obligation.push(("head", enc_pattern(&head)));
                }
                "egds" => {
                    let a = equality_sort(v[2], &body.vars, &path)?;
                    let b = equality_sort(v[3], &body.vars, &path)?;
                    if a.is_some() && b.is_some() && a != b {
                        return Err(OErr::new(&path, "mixed equality sorts"));
                    }
                    let sort = a.or(b).unwrap_or(Sort::Attr(Attr::Str));
                    for (field, term) in [("a", v[2]), ("b", v[3])] {
                        let t = migration_term(term, sort.clone(), &mut Map::new(), &path)?;
                        obligation.push((field, enc_term(&t)));
                    }
                }
                _ => {}
            }
            checks.push(J::obj(obligation));
        }
        target.push((kind, J::Arr(checks)));
    }
    match check(&J::obj(target), rows, work)? {
        GoalOutcome::Stopped(limit) => Err(OErr::new("$.record.finish.goal", limit)),
        GoalOutcome::Checked(items) if items.iter().all(|i| i.satisfied) => Ok(Ok(())),
        GoalOutcome::Checked(_) => Ok(Err("finish_goal_constraint_violated".into())),
    }
}
