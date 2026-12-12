//! Naive Cartesian homomorphism enumeration with its own test semantics.
//!
//! No index, no join order, no early termination: the candidates of every
//! label are *all* rows of the atom's relation, the product of those lists is
//! walked in full, and a tuple is a match iff the atoms unify consistently,
//! the monic condition (when asked for) holds and every test is true.
//!
//! Test semantics (F1 gives none for nulls; conservative reading): `Eq` is
//! value identity; `Ne`, `Lt`, `Le` and `In` are true only when every operand
//! is a constant (a labelled null may later denote anything). The product of
//! zero lists has exactly one element, so an empty pattern has the one empty
//! match.

use std::cmp::Ordering;

use crate::json::OErr;
use crate::model::{
    cmp_const, cmp_match, cmp_rowkey, valid_const, Map, Match, Matches, Mode, Pattern, Query,
    Require, RowKey, SymRow, Term, Test, Value,
};

/// A symbolic instance: a plain list of rows (no index, no map).
#[derive(Clone, Debug, Default)]
pub struct Inst {
    pub rows: Vec<SymRow>,
}

fn resolve(t: &Term, env: &Map<Value>) -> Option<Value> {
    match t {
        Term::Var(v) => env.get(v).cloned(),
        Term::Const(c) => Some(Value::Const(c.clone())),
    }
}

/// `Some(true/false)` when every variable is bound, `None` otherwise.
pub fn eval_test(t: &Test, env: &Map<Value>) -> Option<bool> {
    let both = |a: &Term, b: &Term| Some((resolve(a, env)?, resolve(b, env)?));
    Some(match t {
        Test::Eq(a, b) => {
            let (x, y) = both(a, b)?;
            x == y
        }
        Test::Ne(a, b) => {
            let (x, y) = both(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => cmp_const(p, q) != Ordering::Equal,
                _ => false,
            }
        }
        Test::Lt(a, b) => {
            let (x, y) = both(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => cmp_const(p, q) == Ordering::Less,
                _ => false,
            }
        }
        Test::Le(a, b) => {
            let (x, y) = both(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => cmp_const(p, q) != Ordering::Greater,
                _ => false,
            }
        }
        Test::In(a, choices) => match resolve(a, env)? {
            Value::Const(c) => choices.contains(&c),
            Value::Null(_) => false,
        },
    })
}

fn unify(t: &Term, v: &Value, env: &mut Map<Value>) -> bool {
    match t {
        Term::Const(c) => matches!(v, Value::Const(x) if x == c),
        Term::Var(n) => match env.get(n) {
            Some(b) => b == v,
            None => {
                env.insert(n.clone(), v.clone());
                true
            }
        },
    }
}

fn check_seed(pat: &Pattern, q: &Query) -> Result<(), OErr> {
    for (name, v) in &q.seed {
        let path = format!("$.query.seed.{name}");
        let Some(want) = pat.vars.get(name) else {
            return Err(OErr::new(path, "seed names no variable of the pattern"));
        };
        if v.sort() != want {
            return Err(OErr::new(path, "seed value has the wrong sort"));
        }
        if let Value::Const(c) = v {
            valid_const(c).map_err(|r| OErr::new(path, r))?;
        }
    }
    Ok(())
}

/// Every match, sorted in F1 order, by walking the full Cartesian product.
pub fn all_matches(inst: &Inst, pat: &Pattern, q: &Query) -> Result<Vec<Match>, OErr> {
    check_seed(pat, q)?;
    let labels: Vec<(&String, &crate::model::Atom)> = pat.rows.iter().collect();
    // Candidate list of each label: every row of that relation.
    let cands: Vec<Vec<&SymRow>> = labels
        .iter()
        .map(|(_, a)| {
            inst.rows
                .iter()
                .filter(|r| r.id.relation == a.relation)
                .collect()
        })
        .collect();
    let mut found: Vec<Match> = Vec::new();
    // Odometer over the product; an empty label list gives exactly one tuple.
    if cands.iter().all(|c| !c.is_empty()) {
        let mut idx = vec![0usize; labels.len()];
        'tuples: loop {
            if let Some(m) = try_tuple(&labels, &cands, &idx, pat, q) {
                found.push(m);
            }
            let mut pos = labels.len();
            loop {
                if pos == 0 {
                    break 'tuples;
                }
                pos -= 1;
                idx[pos] += 1;
                if idx[pos] < cands[pos].len() {
                    break;
                }
                idx[pos] = 0;
            }
        }
    }
    found.sort_by(cmp_match);
    found.dedup_by(|a, b| cmp_match(a, b) == Ordering::Equal);
    Ok(found)
}

fn try_tuple(
    labels: &[(&String, &crate::model::Atom)],
    cands: &[Vec<&SymRow>],
    idx: &[usize],
    pat: &Pattern,
    q: &Query,
) -> Option<Match> {
    let chosen: Vec<&SymRow> = idx.iter().enumerate().map(|(i, &k)| cands[i][k]).collect();
    if q.mode == Mode::Monic {
        for i in 0..chosen.len() {
            for j in (i + 1)..chosen.len() {
                if cmp_rowkey(&chosen[i].id, &chosen[j].id) == Ordering::Equal {
                    return None;
                }
            }
        }
    }
    let mut env: Map<Value> = q.seed.clone();
    let mut rows: Map<RowKey> = Map::new();
    for ((label, atom), row) in labels.iter().zip(&chosen) {
        if !unify(&atom.key, &row.id.key, &mut env) {
            return None;
        }
        for (f, t) in &atom.fields {
            let v = row.fields.get(f)?;
            if !unify(t, v, &mut env) {
                return None;
            }
        }
        rows.insert((*label).clone(), row.id.clone());
    }
    if !pat.tests.iter().all(|t| eval_test(t, &env) == Some(true)) {
        return None;
    }
    Some(Match {
        rows,
        bindings: env,
    })
}

/// Map the full match list to the F1 outcome for `require`.
pub fn classify(require: Require, mut all: Vec<Match>) -> Matches {
    if all.is_empty() {
        return Matches::NoMatch;
    }
    match require {
        Require::Exists | Require::Absent => Matches::Witness(all.swap_remove(0)),
        Require::Unique => {
            if all.len() == 1 {
                Matches::Exhaustive(all)
            } else {
                Matches::Ambiguous {
                    first: all[0].clone(),
                    second: all[1].clone(),
                }
            }
        }
        Require::All => Matches::Exhaustive(all),
    }
}

/// Oracle `match` operation.
pub fn find(inst: &Inst, pat: &Pattern, q: &Query) -> Result<Matches, OErr> {
    Ok(classify(q.require, all_matches(inst, pat, q)?))
}
