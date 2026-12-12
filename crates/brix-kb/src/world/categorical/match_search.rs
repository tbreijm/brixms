//! Typed symbolic instances and the deterministic homomorphism matcher.
//!
//! One matcher, four outcomes (F1): `Witness`/`Exhaustive`, `NoMatch`,
//! `Ambiguous`, and `Unfinished` (budget). Budget exhaustion is never
//! reported as `NoMatch`.
//!
//! Search order. All matches of one pattern carry the same label set, so the
//! F1 match order (full `(label, RowKey)` sequence, then bindings) is exactly
//! lexicographic order of the candidate row chosen for each label in label
//! order. The default [`JoinOrder::Semantic`] assigns atoms in label order and
//! tries candidates in ascending `RowKey` order, so matches are produced in F1
//! order and `Exists`/`Absent`/`Unique` stop early. Any other join order
//! enumerates exhaustively and sorts, which must give identical results.
//!
//! Meter charging (all before the work they pay for): `Work` 1 + seeds on
//! entry (validation), `Work` 1 per atom level entered and per candidate row
//! examined, `Attempts` 1 per candidate row examined, `Matches` 1 per
//! complete match produced, `Depth` one level per atom assigned.

use std::collections::BTreeMap;

use super::super::transition_contract::{
    Const, Deps, Engine, InputError, Limit, Match, MatchResult, Matches, Meter, Mode, Pin, Query,
    Require, RowKey, Run, Sort, SymRow, Term, Test, Value, WorldIds, D,
};
use super::super::transition_preview::{pinned_snapshot, scan, RowId, Rows};
use super::super::WorldSession;
use super::pattern::{stop, Catalogue, CheckedPattern};

/// Tagged document for a complete [`Match`] (`brix.world.match@1`); its `Doc`
/// digest is the `Selection::Explicit` member ID.
type FieldMap = BTreeMap<String, Value>;
type IndexKey = (String, Option<String>);

/// Typed symbolic instance with one row per canonical key.
#[derive(Clone, Debug)]
pub struct Instance {
    catalogue: D,
    rows: BTreeMap<RowKey, FieldMap>,
    by_relation: BTreeMap<String, Vec<RowKey>>,
    index: BTreeMap<IndexKey, BTreeMap<Value, Vec<RowKey>>>,
}

fn value_sort(v: &Value) -> &Sort {
    match v {
        Value::Const(c) => &c.sort,
        Value::Null(n) => &n.sort,
    }
}

fn check_value(path: &str, v: &Value, want: &Sort) -> Result<(), InputError> {
    if let Value::Const(c) = v {
        Const::new(c.sort.clone(), c.text.clone())
            .map_err(|e| InputError::new(path, format!("invalid constant: {e}")))?;
    }
    if value_sort(v) != want {
        return Err(InputError::new(path, "value has the wrong sort"));
    }
    Ok(())
}

impl Instance {
    /// Admit symbolic rows. Duplicate canonical keys are refused (one
    /// FD-normalized row per key); input order is irrelevant.
    pub fn new(cat: &Catalogue, rows: Vec<SymRow>) -> Result<Instance, InputError> {
        let mut map: BTreeMap<RowKey, FieldMap> = BTreeMap::new();
        for (i, r) in rows.into_iter().enumerate() {
            let path = format!("$.rows[{i}]");
            let sig = cat.value_fields(&r.id.relation).ok_or_else(|| {
                InputError::new(
                    format!("{path}.id.relation"),
                    format!("unknown relation `{}`", r.id.relation),
                )
            })?;
            check_value(
                &format!("{path}.id.key"),
                &r.id.key,
                &cat.key_sort(&r.id.relation),
            )?;
            if r.fields.keys().ne(sig.keys()) {
                return Err(InputError::new(
                    format!("{path}.fields"),
                    "fields differ from the relation's value fields",
                ));
            }
            for (f, v) in &r.fields {
                check_value(&format!("{path}.fields.{f}"), v, &sig[f])?;
            }
            if map.insert(r.id, r.fields).is_some() {
                return Err(InputError::new(path, "duplicate canonical row key"));
            }
        }
        let mut by_relation: BTreeMap<String, Vec<RowKey>> = BTreeMap::new();
        let mut index: BTreeMap<IndexKey, BTreeMap<Value, Vec<RowKey>>> = BTreeMap::new();
        for (rk, fields) in &map {
            by_relation
                .entry(rk.relation.clone())
                .or_default()
                .push(rk.clone());
            index
                .entry((rk.relation.clone(), None))
                .or_default()
                .entry(rk.key.clone())
                .or_default()
                .push(rk.clone());
            for (f, v) in fields {
                index
                    .entry((rk.relation.clone(), Some(f.clone())))
                    .or_default()
                    .entry(v.clone())
                    .or_default()
                    .push(rk.clone());
            }
        }
        Ok(Instance {
            catalogue: cat.digest(),
            rows: map,
            by_relation,
            index,
        })
    }

    /// Ground rows become constant-only symbolic rows.
    pub fn from_rows(cat: &Catalogue, rows: &Rows) -> Result<Instance, InputError> {
        let mut out = Vec::with_capacity(rows.len());
        for (id, fields) in rows {
            let sig = cat.value_fields(&id.relation).ok_or_else(|| {
                InputError::new("$.rows", format!("unknown relation `{}`", id.relation))
            })?;
            let mut fs = BTreeMap::new();
            for (f, text) in fields {
                let sort = sig.get(f).ok_or_else(|| {
                    InputError::new(format!("$.rows.{}.{f}", id.key), "unknown field")
                })?;
                let c = Const::new(sort.clone(), text.clone()).map_err(|e| {
                    InputError::new(format!("$.rows.{}.{f}", id.key), format!("{e}"))
                })?;
                fs.insert(f.clone(), Value::Const(c));
            }
            out.push(SymRow {
                id: RowKey {
                    relation: id.relation.clone(),
                    key: Value::Const(Const::key(&id.relation, &id.key)),
                },
                fields: fs,
            });
        }
        Instance::new(cat, out)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn get(&self, id: &RowKey) -> Option<&BTreeMap<String, Value>> {
        self.rows.get(id)
    }

    pub fn catalogue_id(&self) -> D {
        self.catalogue
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

// CONTRACT-QUESTION: F1 gives semantic Value order but no predicate
// semantics for labelled nulls. Literal conservative reading: `Eq` is value
// identity; `Ne` holds only for two distinct *constants* (a null may later
// equal anything); `Lt`/`Le` hold only for two constants of one sort in
// `Const` order; `In` holds only for a constant member. A test touching a
// null is therefore false unless it is `Eq` on identical values.
fn eval_term(t: &Term, bind: &BTreeMap<String, Value>) -> Option<Value> {
    match t {
        Term::Var(v) => bind.get(v).cloned(),
        Term::Const(c) => Some(Value::Const(c.clone())),
    }
}

pub(crate) fn eval_test(t: &Test, bind: &BTreeMap<String, Value>) -> Option<bool> {
    let two = |a: &Term, b: &Term| Some((eval_term(a, bind)?, eval_term(b, bind)?));
    Some(match t {
        Test::Eq { a, b } => {
            let (x, y) = two(a, b)?;
            x == y
        }
        Test::Ne { a, b } => {
            let (x, y) = two(a, b)?;
            matches!((&x, &y), (Value::Const(p), Value::Const(q)) if p != q)
        }
        Test::Lt { a, b } => {
            let (x, y) = two(a, b)?;
            matches!((&x, &y), (Value::Const(p), Value::Const(q)) if p < q)
        }
        Test::Le { a, b } => {
            let (x, y) = two(a, b)?;
            matches!((&x, &y), (Value::Const(p), Value::Const(q)) if p <= q)
        }
        Test::In { a, choices } => {
            let x = eval_term(a, bind)?;
            matches!(&x, Value::Const(c) if choices.contains(c))
        }
    })
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

/// Order in which atoms are assigned. Results must not depend on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinOrder {
    /// Label order with ascending candidates (early termination).
    Semantic,
    /// An explicit permutation of the pattern's labels (exhaustive + sort).
    Custom(Vec<String>),
}

struct Search<'a> {
    inst: &'a Instance,
    atoms: Vec<(&'a str, &'a super::super::transition_contract::Atom)>,
    order: Vec<usize>,
    tests: &'a [Test],
    engine: Engine,
    monic: bool,
    need: Option<usize>,
    bind: BTreeMap<String, Value>,
    chosen: Vec<Option<RowKey>>,
    out: Vec<Match>,
}

impl<'a> Search<'a> {
    fn resolve(&self, t: &Term) -> Option<Value> {
        eval_term(t, &self.bind)
    }

    fn candidates(&self, atom: &super::super::transition_contract::Atom) -> &'a [RowKey] {
        let inst = self.inst;
        let all: &'a [RowKey] = inst
            .by_relation
            .get(&atom.relation)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if self.engine == Engine::Scan {
            return all;
        }
        let mut best = all;
        if let Some(k) = self.resolve(&atom.key) {
            let probe = RowKey {
                relation: atom.relation.clone(),
                key: k,
            };
            return match inst.rows.get_key_value(&probe) {
                Some((k, _)) => std::slice::from_ref(k),
                None => &[],
            };
        }
        for (f, t) in &atom.fields {
            if let Some(v) = self.resolve(t) {
                let list: &'a [RowKey] = inst
                    .index
                    .get(&(atom.relation.clone(), Some(f.clone())))
                    .and_then(|m| m.get(&v))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if list.len() < best.len() {
                    best = list;
                }
            }
        }
        best
    }

    fn unify_term(&mut self, t: &Term, v: &Value, newly: &mut Vec<String>) -> bool {
        match t {
            Term::Const(c) => matches!(v, Value::Const(x) if x == c),
            Term::Var(n) => match self.bind.get(n) {
                Some(b) => b == v,
                None => {
                    self.bind.insert(n.clone(), v.clone());
                    newly.push(n.clone());
                    true
                }
            },
        }
    }

    fn unify(
        &mut self,
        atom: &super::super::transition_contract::Atom,
        rk: &RowKey,
        newly: &mut Vec<String>,
    ) -> bool {
        let inst = self.inst;
        if !self.unify_term(&atom.key, &rk.key, newly) {
            return false;
        }
        let Some(row) = inst.rows.get(rk) else {
            return false;
        };
        for (f, t) in &atom.fields {
            let Some(v) = row.get(f) else {
                return false;
            };
            if !self.unify_term(t, v, newly) {
                return false;
            }
        }
        true
    }

    fn tests_ok(&self) -> bool {
        self.tests
            .iter()
            .all(|t| eval_test(t, &self.bind) != Some(false))
    }

    fn rec(&mut self, m: &mut Meter, level: usize) -> Result<bool, Limit> {
        m.enter()?;
        let r = self.rec_inner(m, level);
        m.leave();
        r
    }

    fn rec_inner(&mut self, m: &mut Meter, level: usize) -> Result<bool, Limit> {
        if level == self.order.len() {
            if !self
                .tests
                .iter()
                .all(|t| eval_test(t, &self.bind) == Some(true))
            {
                return Ok(false);
            }
            m.charge(Limit::Matches, 1)?;
            let mut rows = BTreeMap::new();
            for (i, (label, _)) in self.atoms.iter().enumerate() {
                if let Some(rk) = &self.chosen[i] {
                    rows.insert((*label).to_string(), rk.clone());
                }
            }
            self.out.push(Match {
                rows,
                bindings: self.bind.clone(),
            });
            return Ok(self.need.is_some_and(|n| self.out.len() >= n));
        }
        m.charge(Limit::Work, 1)?;
        let ai = self.order[level];
        let atom = self.atoms[ai].1;
        let cands = self.candidates(atom);
        for rk in cands {
            m.charge(Limit::Work, 1)?;
            m.charge(Limit::Attempts, 1)?;
            if self.monic && self.chosen.iter().flatten().any(|c| c == rk) {
                continue;
            }
            let mut newly = Vec::new();
            let ok = self.unify(atom, rk, &mut newly) && self.tests_ok();
            if ok {
                self.chosen[ai] = Some(rk.clone());
                let done = self.rec(m, level + 1);
                self.chosen[ai] = None;
                let done = done?;
                for n in &newly {
                    self.bind.remove(n);
                }
                if done {
                    return Ok(true);
                }
            } else {
                for n in &newly {
                    self.bind.remove(n);
                }
            }
        }
        Ok(false)
    }
}

fn validate_seed(p: &CheckedPattern, q: &Query) -> Result<BTreeMap<String, Value>, InputError> {
    let mut out = BTreeMap::new();
    for (name, v) in &q.seed {
        let path = format!("$.query.seed.{name}");
        let want = p.pattern().vars.get(name).ok_or_else(|| {
            InputError::new(&path, format!("`{name}` is not a variable of the pattern"))
        })?;
        check_value(&path, v, want)?;
        out.insert(name.clone(), v.clone());
    }
    Ok(out)
}

/// F1 `find` with the semantic join order.
pub fn find(
    i: &Instance,
    p: &CheckedPattern,
    q: &Query,
    e: Engine,
    m: &mut Meter,
) -> Result<MatchResult, InputError> {
    find_ordered(i, p, q, e, &JoinOrder::Semantic, m)
}

/// `find` with an explicit join order (a test hook for join-order
/// independence; production callers use [`find`]).
pub fn find_ordered(
    i: &Instance,
    p: &CheckedPattern,
    q: &Query,
    e: Engine,
    join: &JoinOrder,
    m: &mut Meter,
) -> Result<MatchResult, InputError> {
    let finished = |r: Run<Matches>| MatchResult {
        result: r,
        deps: Deps::default(),
    };
    // Admission: charged first, validated second. Seed errors are input
    // errors raised before any enumeration work.
    if let Err(limit) = m.charge(Limit::Work, 1 + q.seed.len() as u64) {
        return Ok(finished(Run::Unfinished(stop(limit, Vec::new()))));
    }
    if i.catalogue != p.catalogue_id() {
        return Err(InputError::new(
            "$.pattern",
            "pattern and instance were checked against different catalogues",
        ));
    }
    let seed = validate_seed(p, q)?;
    let pat = p.pattern();
    let atoms: Vec<_> = pat.rows.iter().map(|(l, a)| (l.as_str(), a)).collect();
    let order: Vec<usize> = match join {
        JoinOrder::Semantic => (0..atoms.len()).collect(),
        JoinOrder::Custom(labels) => {
            let mut ord = Vec::with_capacity(labels.len());
            for l in labels {
                let idx = atoms.iter().position(|(x, _)| x == l).ok_or_else(|| {
                    InputError::new("$.join_order", format!("unknown label `{l}`"))
                })?;
                if ord.contains(&idx) {
                    return Err(InputError::new("$.join_order", "duplicate label"));
                }
                ord.push(idx);
            }
            if ord.len() != atoms.len() {
                return Err(InputError::new(
                    "$.join_order",
                    "not a permutation of labels",
                ));
            }
            ord
        }
    };
    let semantic = matches!(join, JoinOrder::Semantic);
    let need = if semantic {
        match q.require {
            Require::Exists | Require::Absent => Some(1),
            Require::Unique => Some(2),
            Require::All => None,
        }
    } else {
        None
    };
    let tests: Vec<Test> = pat.tests.iter().cloned().collect();
    let mut s = Search {
        inst: i,
        chosen: vec![None; atoms.len()],
        atoms,
        order,
        tests: &tests,
        engine: e,
        monic: q.mode == Mode::Monic,
        need,
        bind: seed,
        out: Vec::new(),
    };
    // Seeded or constant-only tests that already fail end the search.
    let alive = s.tests_ok();
    let res = if alive { s.rec(m, 0) } else { Ok(false) };
    if let Err(limit) = res {
        return Ok(finished(Run::Unfinished(stop(limit, s.out))));
    }
    let mut found = s.out;
    found.sort();
    found.dedup();
    let outcome = match (q.require, found.len()) {
        (_, 0) => Matches::NoMatch,
        (Require::Exists | Require::Absent, _) => Matches::Witness(found.swap_remove(0)),
        (Require::Unique, 1) => Matches::Exhaustive(found),
        (Require::Unique, _) => Matches::Ambiguous {
            first: found[0].clone(),
            second: found[1].clone(),
        },
        (Require::All, _) => Matches::Exhaustive(found),
    };
    Ok(finished(Run::Finished(outcome)))
}

/// Check a complete [`Match`] against an instance, pattern and query. Used by
/// `instantiate` to verify proposal matches independently of the search.
pub fn verify_match(i: &Instance, p: &CheckedPattern, q: &Query, mt: &Match) -> Result<(), String> {
    let pat = p.pattern();
    if mt.rows.keys().ne(pat.rows.keys()) {
        return Err("match labels differ from the pattern".into());
    }
    if mt.bindings.keys().ne(pat.vars.keys()) {
        return Err("match bindings differ from the pattern variables".into());
    }
    for (name, v) in &mt.bindings {
        if value_sort(v) != &pat.vars[name] {
            return Err(format!("binding `{name}` has the wrong sort"));
        }
    }
    for (name, v) in &q.seed {
        if mt.bindings.get(name) != Some(v) {
            return Err(format!("binding `{name}` disagrees with the seed"));
        }
    }
    let mut seen: Vec<&RowKey> = Vec::new();
    for (label, atom) in &pat.rows {
        let rk = &mt.rows[label];
        if rk.relation != atom.relation {
            return Err(format!("row `{label}` is in the wrong relation"));
        }
        let row = i
            .rows
            .get(rk)
            .ok_or_else(|| format!("row `{label}` is not in the instance"))?;
        let check = |t: &Term, v: &Value| -> bool {
            match t {
                Term::Const(c) => matches!(v, Value::Const(x) if x == c),
                Term::Var(n) => mt.bindings.get(n) == Some(v),
            }
        };
        if !check(&atom.key, &rk.key) {
            return Err(format!("row `{label}` key disagrees with the binding"));
        }
        for (f, t) in &atom.fields {
            if row.get(f).is_none_or(|v| !check(t, v)) {
                return Err(format!(
                    "row `{label}` field `{f}` disagrees with the binding"
                ));
            }
        }
        if q.mode == Mode::Monic && seen.contains(&rk) {
            return Err("monic query but two labels share a row".into());
        }
        seen.push(rk);
    }
    for t in &pat.tests {
        if eval_test(t, &mt.bindings) != Some(true) {
            return Err("a test fails under the bindings".into());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Pinned stores and verified scans
// ---------------------------------------------------------------------------

enum Source {
    Memory(Vec<(Pin, Rows)>),
    World(Box<WorldSession>),
}

/// Verified scans and retained object resolution. Backed either by a real
/// world session or by in-memory pinned row sets (tests, replay).
pub struct PinnedStore {
    catalogue: Catalogue,
    source: Source,
}

impl std::fmt::Debug for PinnedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PinnedStore")
    }
}

impl PinnedStore {
    pub fn in_memory(catalogue: Catalogue, pins: Vec<(Pin, Rows)>) -> PinnedStore {
        PinnedStore {
            catalogue,
            source: Source::Memory(pins),
        }
    }

    pub fn from_world(catalogue: Catalogue, world: WorldSession) -> PinnedStore {
        PinnedStore {
            catalogue,
            source: Source::World(Box::new(world)),
        }
    }

    pub fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }

    /// Ground rows at `pin`, charging `Rows` and `Work` before the scan.
    /// `Err(String)` is a refusal reason; `Ok(Err(limit))` an exhausted meter.
    pub(crate) fn rows_at(&self, pin: &Pin, m: &mut Meter) -> Result<Result<Rows, Limit>, String> {
        match &self.source {
            Source::Memory(pins) => {
                let rows = pins
                    .iter()
                    .find(|(p, _)| p == pin)
                    .map(|(_, r)| r)
                    .ok_or_else(|| "pin is not retained by the store".to_string())?;
                if let Err(l) = m.charge(Limit::Rows, rows.len() as u64) {
                    return Ok(Err(l));
                }
                if let Err(l) = m.charge(Limit::Work, 1 + rows.len() as u64) {
                    return Ok(Err(l));
                }
                Ok(Ok(rows.clone()))
            }
            Source::World(world) => {
                let base = *pin;
                let snapshot = pinned_snapshot(world, base, self.catalogue.schema())
                    .map_err(|e| e.to_string())?;
                let total: u64 = snapshot
                    .revision
                    .relation_cardinalities
                    .values()
                    .map(|c| *c as u64)
                    .sum();
                if let Err(l) = m.charge(Limit::Rows, total) {
                    return Ok(Err(l));
                }
                if let Err(l) = m.charge(Limit::Work, 1 + total) {
                    return Ok(Err(l));
                }
                let rows = scan(&snapshot, self.catalogue.schema()).map_err(|e| e.to_string())?;
                Ok(Ok(rows))
            }
        }
    }
}

/// Result of a verified [`scan_at`].
#[derive(Clone, Debug)]
pub struct VerifiedInstance {
    pub pin: Pin,
    pub rows: Rows,
    pub instance: Instance,
}

/// F1 `scan_at`: scan the pinned revision, verify the catalogue against
/// `expected.schema`, validate every row (shape, types, closed arrows, path
/// equations) and build the typed instance.
// CONTRACT-QUESTION: `WorldIds` carries schema, policy, program and profile
// digests. Only `schema` is verifiable against a `Catalogue` here; the other
// three are checked by the caller's policy/program/profile layers (lanes P/E).
// `Refusal` is an empty placeholder (F2), so refusals here are lossy.
pub fn scan_at(
    store: &PinnedStore,
    pin: Pin,
    expected: &WorldIds,
    m: &mut Meter,
) -> Result<Run<VerifiedInstance>, super::super::transition_contract::Refusal> {
    use super::super::transition_contract::Refusal;
    if expected.schema != store.catalogue.digest() {
        return Err(Refusal::default());
    }
    let rows = match store.rows_at(&pin, m) {
        Err(_) => return Err(Refusal::default()),
        Ok(Err(limit)) => return Ok(Run::Unfinished(stop(limit, Vec::new()))),
        Ok(Ok(r)) => r,
    };
    store
        .catalogue
        .schema()
        .validate_rows(&rows)
        .map_err(|_| Refusal::default())?;
    let instance = Instance::from_rows(&store.catalogue, &rows).map_err(|_| Refusal::default())?;
    Ok(Run::Finished(VerifiedInstance {
        pin,
        rows,
        instance,
    }))
}

/// Ground row id for a [`RowKey`] with a constant key.
pub(crate) fn ground_id(rk: &RowKey) -> Option<RowId> {
    match &rk.key {
        Value::Const(c) => Some(RowId {
            relation: rk.relation.clone(),
            key: c.text.clone(),
        }),
        Value::Null(_) => None,
    }
}
