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

/// The oracle's work meter: one unit per Cartesian tuple examined (and one
/// per scan started). Exhaustion is a scoped stop, never a partial answer.
#[derive(Clone, Debug)]
pub struct Work {
    pub limit: u64,
    pub used: u64,
}

impl Work {
    pub fn new(limit: u64) -> Self {
        Self { limit, used: 0 }
    }

    pub fn unbounded() -> Self {
        Self::new(u64::MAX)
    }

    /// Charge `n` units; false means the allowance is exhausted.
    pub fn charge(&mut self, n: u64) -> bool {
        match self.used.checked_add(n) {
            Some(total) if total <= self.limit => {
                self.used = total;
                true
            }
            _ => {
                self.used = self.limit;
                false
            }
        }
    }
}

fn resolve(t: &Term, env: &Map<Value>) -> Option<Value> {
    match t {
        Term::Var(v) => env.get(v).cloned(),
        Term::Const(c) => Some(Value::Const(c.clone())),
    }
}

/// Three-valued test outcome under symbolic values (`Unknown` means some
/// ground replacement of a labelled null makes the test true and another
/// makes it false, so neither a match nor its absence may be certified).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    fn of(b: bool) -> Truth {
        if b {
            Truth::True
        } else {
            Truth::False
        }
    }
}

/// Outcome of an oracle search under three-valued symbolic test semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindOutcome {
    Certified(Matches),
    Undecided(Vec<Match>),
}

/// Three-valued test evaluation when every variable is bound, `None` otherwise.
pub fn eval_truth(t: &Test, env: &Map<Value>) -> Option<Truth> {
    let both = |a: &Term, b: &Term| Some((resolve(a, env)?, resolve(b, env)?));
    Some(match t {
        Test::Eq(a, b) => {
            let (x, y) = both(a, b)?;
            Truth::of(x == y)
        }
        Test::Ne(a, b) => {
            let (x, y) = both(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => Truth::of(cmp_const(p, q) != Ordering::Equal),
                _ if x == y => Truth::False,
                _ => Truth::Unknown,
            }
        }
        Test::Lt(a, b) => {
            let (x, y) = both(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => Truth::of(cmp_const(p, q) == Ordering::Less),
                _ if x == y => Truth::False,
                _ => Truth::Unknown,
            }
        }
        Test::Le(a, b) => {
            let (x, y) = both(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => {
                    Truth::of(cmp_const(p, q) != Ordering::Greater)
                }
                _ if x == y => Truth::True,
                _ => Truth::Unknown,
            }
        }
        Test::In(a, choices) => match resolve(a, env)? {
            Value::Const(c) => Truth::of(choices.contains(&c)),
            Value::Null(_) if choices.is_empty() => Truth::False,
            Value::Null(_) => Truth::Unknown,
        },
    })
}

/// `Some(true)` only when every variable is bound and the test is certainly true.
pub fn eval_test(t: &Test, env: &Map<Value>) -> Option<bool> {
    eval_truth(t, env).map(|v| v == Truth::True)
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
    let (matches, undecided) = all_matches_checked(inst, pat, q)?;
    if undecided {
        return Err(OErr::new("$", "symbolic match outcome is undecided"));
    }
    Ok(matches)
}

fn all_matches_checked(inst: &Inst, pat: &Pattern, q: &Query) -> Result<(Vec<Match>, bool), OErr> {
    Ok(all_matches_work(inst, pat, q, &mut Work::unbounded())?
        .expect("an unbounded meter cannot be exhausted"))
}

/// Metered enumeration: `None` when the work allowance ran out.
pub fn all_matches_work(
    inst: &Inst,
    pat: &Pattern,
    q: &Query,
    work: &mut Work,
) -> Result<Option<(Vec<Match>, bool)>, OErr> {
    check_seed(pat, q)?;
    if !work.charge(1) {
        return Ok(None);
    }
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
    let mut undecided = false;
    // Odometer over the product; an empty label list gives exactly one tuple.
    if cands.iter().all(|c| !c.is_empty()) {
        let mut idx = vec![0usize; labels.len()];
        'tuples: loop {
            if !work.charge(1) {
                return Ok(None);
            }
            match try_tuple(&labels, &cands, &idx, pat, q) {
                TupleOutcome::Match(m) => found.push(m),
                TupleOutcome::Undecided => undecided = true,
                TupleOutcome::NoMatch => {}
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
    Ok(Some((found, undecided)))
}

enum TupleOutcome {
    Match(Match),
    Undecided,
    NoMatch,
}

fn try_tuple(
    labels: &[(&String, &crate::model::Atom)],
    cands: &[Vec<&SymRow>],
    idx: &[usize],
    pat: &Pattern,
    q: &Query,
) -> TupleOutcome {
    let chosen: Vec<&SymRow> = idx.iter().enumerate().map(|(i, &k)| cands[i][k]).collect();
    if q.mode == Mode::Monic {
        for i in 0..chosen.len() {
            for j in (i + 1)..chosen.len() {
                if cmp_rowkey(&chosen[i].id, &chosen[j].id) == Ordering::Equal {
                    return TupleOutcome::NoMatch;
                }
            }
        }
    }
    let mut env: Map<Value> = q.seed.clone();
    let mut rows: Map<RowKey> = Map::new();
    for ((label, atom), row) in labels.iter().zip(&chosen) {
        if !unify(&atom.key, &row.id.key, &mut env) {
            return TupleOutcome::NoMatch;
        }
        for (f, t) in &atom.fields {
            let Some(v) = row.fields.get(f) else {
                return TupleOutcome::NoMatch;
            };
            if !unify(t, v, &mut env) {
                return TupleOutcome::NoMatch;
            }
        }
        rows.insert((*label).clone(), row.id.clone());
    }
    let mut any_unknown = false;
    for t in &pat.tests {
        match eval_truth(t, &env) {
            Some(Truth::True) => {}
            Some(Truth::False) => return TupleOutcome::NoMatch,
            Some(Truth::Unknown) | None => any_unknown = true,
        }
    }
    if any_unknown {
        return TupleOutcome::Undecided;
    }
    TupleOutcome::Match(Match {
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
    match find_checked(inst, pat, q)? {
        FindOutcome::Certified(result) => Ok(result),
        FindOutcome::Undecided(_) => Err(OErr::new("$", "symbolic match outcome is undecided")),
    }
}

/// Oracle `match` operation reporting symbolic uncertainty separately from
/// certified absence/uniqueness/exhaustiveness.
pub fn find_checked(inst: &Inst, pat: &Pattern, q: &Query) -> Result<FindOutcome, OErr> {
    Ok(find_work(inst, pat, q, &mut Work::unbounded())?
        .expect("an unbounded meter cannot be exhausted"))
}

/// [`find_checked`] under a work meter; `None` when the allowance ran out.
pub fn find_work(
    inst: &Inst,
    pat: &Pattern,
    q: &Query,
    work: &mut Work,
) -> Result<Option<FindOutcome>, OErr> {
    let Some((all, undecided)) = all_matches_work(inst, pat, q, work)? else {
        return Ok(None);
    };
    let certified = match q.require {
        Require::Exists | Require::Absent => !all.is_empty(),
        Require::Unique => all.len() >= 2,
        Require::All => false,
    };
    if undecided && !certified {
        return Ok(Some(FindOutcome::Undecided(all)));
    }
    Ok(Some(FindOutcome::Certified(classify(q.require, all))))
}
