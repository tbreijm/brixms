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
    doc_digest, Const, Cursor, Deps, Engine, InputError, Lease, Limit, Match, MatchResult, Matches,
    Meter, Mode, Phase, Pin, Query, ReadMode, Ref, ReplayProfile, Require, RowKey, Run, Sort,
    SymRow, Term, Test, Value, WorkScope, WorldIds, D, FORMAT_PATTERN,
};
use super::super::transition_preview::{
    pinned_snapshot, pinned_snapshot_with_program, proof_publication, scan, PreviewError, RowId,
    Rows,
};
use super::super::WorldSession;
use super::pattern::{stop_with, Catalogue, CheckedPattern};
use std::{path::Path, sync::Arc};

/// Tagged document for a complete [`Match`] (`brix.world.match@1`); its `Doc`
/// digest is the `Selection::Explicit` member ID.
type FieldMap = BTreeMap<String, Value>;
type IndexKey = (String, Option<String>);

/// Typed symbolic instance with one row per canonical key.
#[derive(Clone, Debug)]
pub struct Instance {
    // Only scan_at can bind a published read to this exact instance.
    pin: Option<Pin>,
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
            pin: None,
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

/// Three-valued outcome of a test under symbolic values. `Unknown` means
/// some ground replacement of the labelled nulls makes it true and another
/// makes it false, so neither a match nor its absence may be certified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Truth {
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

/// `None` while an operand is unbound.
pub(crate) fn eval_truth(t: &Test, bind: &BTreeMap<String, Value>) -> Option<Truth> {
    let two = |a: &Term, b: &Term| Some((eval_term(a, bind)?, eval_term(b, bind)?));
    Some(match t {
        // Identity of values, as pinned by the seeded-null semantics.
        Test::Eq { a, b } => {
            let (x, y) = two(a, b)?;
            Truth::of(x == y)
        }
        Test::Ne { a, b } => {
            let (x, y) = two(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => Truth::of(p != q),
                _ if x == y => Truth::False,
                _ => Truth::Unknown,
            }
        }
        Test::Lt { a, b } => {
            let (x, y) = two(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => Truth::of(p < q),
                _ if x == y => Truth::False,
                _ => Truth::Unknown,
            }
        }
        Test::Le { a, b } => {
            let (x, y) = two(a, b)?;
            match (&x, &y) {
                (Value::Const(p), Value::Const(q)) => Truth::of(p <= q),
                _ if x == y => Truth::True,
                _ => Truth::Unknown,
            }
        }
        Test::In { a, choices } => match eval_term(a, bind)? {
            Value::Const(c) => Truth::of(choices.contains(&c)),
            Value::Null(_) if choices.is_empty() => Truth::False,
            Value::Null(_) => Truth::Unknown,
        },
    })
}

/// `Some(true)` only for a test that is certainly true.
pub(crate) fn eval_test(t: &Test, bind: &BTreeMap<String, Value>) -> Option<bool> {
    eval_truth(t, bind).map(|v| v == Truth::True)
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
    /// Per test: already decided on the current partial assignment.
    done: Vec<bool>,
    /// Decided tests that are `Unknown` on the current assignment.
    unknown: usize,
    /// Some candidate was neither accepted nor rejected.
    undecided: bool,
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

    /// Decide every test whose operands are now bound, charging one `Work`
    /// per decision before it is read. `Ok(false)` rejects the assignment;
    /// `undo` records what to roll back on backtracking.
    fn decide_tests(
        &mut self,
        m: &mut Meter,
        undo: &mut Vec<(usize, bool)>,
    ) -> Result<bool, Limit> {
        for i in 0..self.tests.len() {
            if self.done[i] {
                continue;
            }
            let Some(v) = eval_truth(&self.tests[i], &self.bind) else {
                continue;
            };
            m.charge(Limit::Work, 1)?;
            self.done[i] = true;
            let unknown = v == Truth::Unknown;
            if unknown {
                self.unknown += 1;
            }
            undo.push((i, unknown));
            if v == Truth::False {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn undo_tests(&mut self, undo: Vec<(usize, bool)>) {
        for (i, unknown) in undo {
            self.done[i] = false;
            if unknown {
                self.unknown -= 1;
            }
        }
    }

    fn rec(&mut self, m: &mut Meter, level: usize) -> Result<bool, Limit> {
        self.rec_inner(m, level)
    }

    fn rec_inner(&mut self, m: &mut Meter, level: usize) -> Result<bool, Limit> {
        if level == self.order.len() {
            if self.unknown > 0 || self.done.iter().any(|d| !d) {
                self.undecided = true;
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
            let mut undo = Vec::new();
            let ok = self.unify(atom, rk, &mut newly) && self.decide_tests(m, &mut undo)?;
            let mut done = false;
            if ok {
                self.chosen[ai] = Some(rk.clone());
                // One assignment level per atom assigned.
                m.enter()?;
                let r = self.rec(m, level + 1);
                m.leave();
                self.chosen[ai] = None;
                done = r?;
            }
            self.undo_tests(undo);
            for n in &newly {
                self.bind.remove(n);
            }
            if done {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(crate) fn validate_seed(
    p: &CheckedPattern,
    q: &Query,
) -> Result<BTreeMap<String, Value>, InputError> {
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
    // Named unexamined scope of an interrupted search: the whole pattern
    // against this instance.
    let unsearched = || {
        vec![Cursor {
            phase: Phase::Scan,
            scope: WorkScope::Whole {
                input: Ref {
                    format: FORMAT_PATTERN.to_owned(),
                    digest: p.digest(),
                },
            },
        }]
    };
    let relations: Vec<String> = p
        .pattern()
        .rows
        .values()
        .map(|a| a.relation.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let request = (p.digest().to_hex(), q);
    let interrupted = |limit: Limit, found: Vec<Match>| {
        let mut gaps: Vec<_> = relations
            .iter()
            .map(|r| format!("interrupted before the extent of `{r}` was fully read"))
            .collect();
        if gaps.is_empty() {
            gaps.push("interrupted_match".into());
        }
        Ok(MatchResult {
            result: Run::Unfinished(stop_with(limit, found, unsearched())),
            deps: Deps::for_relations("match", &request, i.pin, i.catalogue, [], gaps)?,
        })
    };
    // Admission: charged first, validated second. Seed errors are input
    // errors raised before any enumeration work.
    if let Err(limit) = m.charge(Limit::Work, 1 + q.seed.len() as u64) {
        return interrupted(limit, Vec::new());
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
        done: vec![false; tests.len()],
        unknown: 0,
        undecided: false,
    };
    // Seeded or constant-only tests that already fail end the search.
    let mut seeded = Vec::new();
    let res = match s.decide_tests(m, &mut seeded) {
        Ok(true) => s.rec(m, 0),
        other => other,
    };
    if let Err(limit) = res {
        return interrupted(limit, s.out);
    }
    let undecided = s.undecided;
    let mut found = s.out;
    found.sort();
    found.dedup();
    // A candidate whose test depends on a labelled null was neither accepted
    // nor rejected: absence, uniqueness and exhaustiveness are not certified.
    let certified = match q.require {
        Require::Exists | Require::Absent => !found.is_empty(),
        Require::Unique => found.len() >= 2,
        Require::All => false,
    };
    if undecided && !certified {
        return interrupted(Limit::Profile, found);
    }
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
    let mode = if matches!(outcome, Matches::NoMatch) {
        ReadMode::Negative
    } else {
        ReadMode::Positive
    };
    Ok(MatchResult {
        result: Run::Finished(outcome),
        deps: Deps::for_relations(
            "match",
            &request,
            i.pin,
            i.catalogue,
            relations.into_iter().map(|relation| (relation, mode)),
            Vec::new(),
        )?,
    })
}

/// Check a complete [`Match`] against an instance, pattern and query. Used by
/// `instantiate` to verify proposal matches independently of the search.
pub fn verify_match(i: &Instance, p: &CheckedPattern, q: &Query, mt: &Match) -> Result<(), String> {
    if i.catalogue != p.catalogue_id() {
        return Err("pattern and instance were checked against different catalogues".into());
    }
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
    ProofWorld(Box<WorldSession>),
}

/// Verified scans and retained object resolution. Backed either by a real
/// world session or by in-memory pinned row sets (tests, replay).
pub struct PinnedStore {
    catalogue: Catalogue,
    source: Source,
    /// The policy identity a world-backed store can attest. A world carries
    /// none, so a world store without one refuses every scan.
    policy: Option<D>,
    /// Explicit caller-attested coordinates for controlled in-memory snapshots.
    trusted_memory_ids: Option<WorldIds>,
    /// Directory of the managed world behind a proof-world store (lane P:
    /// gate rechecks replay the retained records under it).
    root: Option<std::path::PathBuf>,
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
            policy: None,
            trusted_memory_ids: None,
            root: None,
        }
    }

    /// Construct a caller-trusted memory fixture with fixed world identities.
    /// This attests only what the caller supplies; it is not durable provenance.
    pub fn trusted_memory(
        catalogue: Catalogue,
        pins: Vec<(Pin, Rows)>,
        ids: WorldIds,
    ) -> Result<PinnedStore, InputError> {
        if catalogue.digest() != ids.schema {
            return Err(InputError::new(
                "$.ids.schema",
                "schema differs from catalogue",
            ));
        }
        Ok(PinnedStore {
            catalogue,
            source: Source::Memory(pins),
            policy: None,
            trusted_memory_ids: Some(ids),
            root: None,
        })
    }

    /// Stricter than matcher scans: chase requires every coordinate be attested.
    pub(crate) fn verify_chase_scope(&self, ids: &WorldIds) -> bool {
        match &self.source {
            Source::Memory(_) => {
                self.trusted_memory_ids.as_ref() == Some(ids) && self.verify_ids(ids)
            }
            Source::World(_) | Source::ProofWorld(_) => self.verify_ids(ids),
        }
    }

    pub fn from_world(catalogue: Catalogue, world: WorldSession) -> PinnedStore {
        PinnedStore {
            catalogue,
            source: Source::World(Box::new(world)),
            policy: None,
            trusted_memory_ids: None,
            root: None,
        }
    }

    /// The authenticated proof world behind this store, if it is one.
    pub(in crate::world) fn proof_world(&self) -> Option<&WorldSession> {
        match &self.source {
            Source::ProofWorld(world) => Some(world),
            _ => None,
        }
    }

    /// Open a managed world through its authenticated proof policy and obtain
    /// the world identities from the retained manifest and admitted catalogue.
    pub fn open_proof_world(root: &Path) -> Result<(Self, WorldIds), PreviewError> {
        let world = WorldSession::open_transition_for_views(root)?;
        let policy = proof_publication::load_any(&world)?;
        let policy_id = policy.policy_identity()?;
        let catalogue = match &policy {
            proof_publication::AnyPolicy::V2(p) => p.catalogue()?,
            proof_publication::AnyPolicy::V1(_) => Catalogue::new(policy.schema().clone())
                .map_err(|error| PreviewError::Document(error.to_string()))?,
        };
        let program = world.manifest().program_digest;
        let profile = doc_digest(&ReplayProfile::BETA1)
            .map_err(|error| PreviewError::Document(error.to_string()))?;
        let ids = WorldIds {
            schema: catalogue.digest(),
            policy: policy_id,
            program,
            profile,
        };
        Ok((
            Self {
                catalogue,
                source: Source::ProofWorld(Box::new(world)),
                policy: Some(policy_id),
                trusted_memory_ids: None,
                root: Some(root.to_path_buf()),
            },
            ids,
        ))
    }

    /// Check both pins in the history named by the HEAD captured when this
    /// reader opened. Historical plans remain verifiable for exact retries.
    pub(crate) fn verify_proof_history(
        &self,
        origin: Pin,
        target: Pin,
        m: &mut Meter,
    ) -> Result<Run<()>, InputError> {
        let Source::ProofWorld(world) = &self.source else {
            return Err(InputError::new("$.origin", "expected a proof-policy world"));
        };
        let manifest = world.manifest().digest();
        if origin.manifest_digest != manifest
            || target.manifest_digest != manifest
            || origin.revision_seq > target.revision_seq
            || target.revision_seq > world.current_revision()
        {
            return Err(InputError::new(
                "$.target",
                "pins are outside the admitted history",
            ));
        }
        let mut next = world.current_revision_digest();
        for seq in (origin.revision_seq..=world.current_revision()).rev() {
            if let Err(limit) = m.charge(Limit::Work, 1) {
                return Ok(Run::Unfinished(stop_with(limit, Vec::new(), Vec::new())));
            }
            let revision = world
                .pin_revision(seq)
                .map_err(|error| InputError::new("$.target", error.to_string()))?
                .revision;
            let digest = revision.revision_digest;
            if next != Some(digest)
                || (seq == target.revision_seq && target.revision_digest != digest)
                || (seq == origin.revision_seq && origin.revision_digest != digest)
            {
                return Err(InputError::new(
                    "$.target",
                    "pin is not on the authenticated journal",
                ));
            }
            next = revision.previous_revision_digest;
        }
        Ok(Run::Finished(()))
    }

    /// Directory of the managed world behind this store, when it has one.
    pub(crate) fn world_root(&self) -> Option<&std::path::Path> {
        self.root.as_deref()
    }

    /// Whether this store reads an authenticated proof-policy world.
    pub(crate) fn is_proof_world(&self) -> bool {
        matches!(&self.source, Source::ProofWorld(_))
    }

    /// Bind the policy identity this store attests for world-backed scans.
    pub fn with_policy(mut self, policy: D) -> PinnedStore {
        // An external hint must never replace a proof world's retained identity.
        if !self.is_proof_world() {
            self.policy = Some(policy);
        }
        self
    }

    /// Check the coordinates a store can verify against the caller's
    /// expectations. Memory stores (tests, replay) vouch only for the schema.
    fn verify_ids(&self, expected: &WorldIds) -> bool {
        if expected.schema != self.catalogue.digest() {
            return false;
        }
        match &self.source {
            Source::Memory(_) => true,
            Source::World(world) => {
                expected.program == world.manifest().program_digest
                    && doc_digest(&ReplayProfile::BETA1).is_ok_and(|d| d == expected.profile)
                    && self.policy == Some(expected.policy)
            }
            Source::ProofWorld(world) => {
                expected.program == world.manifest().program_digest
                    && self.policy == Some(expected.policy)
                    && doc_digest(&ReplayProfile::BETA1).is_ok_and(|d| d == expected.profile)
            }
        }
    }

    /// World identities this store can attest on its own (lane I: impact
    /// identity coordinates). `None` when the store attests none.
    pub(crate) fn attested_ids(&self) -> Option<WorldIds> {
        match &self.source {
            Source::Memory(_) => self.trusted_memory_ids,
            Source::World(world) => Some(WorldIds {
                schema: self.catalogue.digest(),
                policy: self.policy?,
                program: world.manifest().program_digest,
                profile: doc_digest(&ReplayProfile::BETA1).ok()?,
            }),
            Source::ProofWorld(world) => {
                let program = world.manifest().program_digest;
                Some(WorldIds {
                    schema: self.catalogue.digest(),
                    policy: self.policy?,
                    program,
                    profile: doc_digest(&ReplayProfile::BETA1).ok()?,
                })
            }
        }
    }

    pub fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }

    /// Ground rows at `pin`, charging `Rows` and `Work` before the scan.
    /// `Err(String)` is a refusal reason; `Ok(Err(limit))` an exhausted meter.
    pub(crate) fn rows_at(
        &self,
        pin: &Pin,
        m: &mut Meter,
    ) -> Result<Result<(Rows, Lease), Limit>, String> {
        match &self.source {
            Source::Memory(pins) => {
                let rows = pins
                    .iter()
                    .find(|(p, _)| p == pin)
                    .map(|(_, r)| r)
                    .ok_or_else(|| "pin is not retained by the store".to_string())?;
                let lease = match m.reserve(Limit::Rows, rows.len() as u64) {
                    Ok(l) => l,
                    Err(l) => return Ok(Err(l)),
                };
                if let Err(l) = m.charge(Limit::Work, 1 + rows.len() as u64) {
                    return Ok(Err(l));
                }
                Ok(Ok((rows.clone(), lease)))
            }
            Source::World(world) | Source::ProofWorld(world) => {
                let schema = self.catalogue.schema();
                let snapshot = if matches!(&self.source, Source::ProofWorld(_)) {
                    pinned_snapshot_with_program(
                        world,
                        *pin,
                        schema,
                        world.manifest().program_digest,
                    )
                } else {
                    pinned_snapshot(world, *pin, schema)
                }
                .map_err(|e| e.to_string())?;
                let total: u64 = snapshot
                    .revision
                    .relation_cardinalities
                    .values()
                    .map(|c| *c as u64)
                    .sum();
                let lease = match m.reserve(Limit::Rows, total) {
                    Ok(l) => l,
                    Err(l) => return Ok(Err(l)),
                };
                if let Err(l) = m.charge(Limit::Work, 1 + total) {
                    return Ok(Err(l));
                }
                let rows = scan(&snapshot, self.catalogue.schema()).map_err(|e| e.to_string())?;
                Ok(Ok((rows, lease)))
            }
        }
    }
}

/// Result of a verified [`scan_at`]. Its pin, rows and typed instance cannot
/// be replaced independently after verification.
///
/// ```compile_fail
/// use brix_kb::world::categorical::VerifiedInstance;
/// fn forge(v: &mut VerifiedInstance, rows: brix_kb::world::transition_preview::Rows) {
///     v.rows = rows;
/// }
/// ```
#[derive(Clone, Debug)]
pub struct VerifiedInstance {
    pin: Pin,
    rows: Rows,
    instance: Instance,
    /// Live-row allowance held while this instance exists; released when the
    /// last clone is dropped.
    _rows_lease: Arc<Lease>,
}

impl VerifiedInstance {
    /// Revision whose rows were checked.
    pub fn pin(&self) -> Pin {
        self.pin
    }

    /// The exact ground rows validated at the pinned revision.
    pub fn rows(&self) -> &Rows {
        &self.rows
    }

    /// The typed instance derived from the validated rows.
    pub fn instance(&self) -> &Instance {
        &self.instance
    }
}

/// F1 `scan_at`: scan the pinned revision, verify the catalogue against
/// `expected.schema`, validate every row (shape, types, closed arrows, path
/// equations) and build the typed instance.
pub fn scan_at(
    store: &PinnedStore,
    pin: Pin,
    expected: &WorldIds,
    m: &mut Meter,
) -> Result<Run<VerifiedInstance>, Box<super::super::transition_contract::Refusal>> {
    use super::super::transition_contract::{FailureKind, Refusal};
    if !store.verify_ids(expected) {
        return Err(Refusal::before_apply(
            FailureKind::Invalid,
            "unexpected world identities",
        ));
    }
    let (rows, lease) = match store.rows_at(&pin, m) {
        Err(why) => return Err(Refusal::before_apply(FailureKind::StoreError, why)),
        Ok(Err(limit)) => return Ok(Run::Unfinished(stop_with(limit, Vec::new(), Vec::new()))),
        Ok(Ok(r)) => r,
    };
    store
        .catalogue
        .schema()
        .validate_rows(&rows)
        .map_err(|error| Refusal::before_apply(FailureKind::Structural, format!("{error:?}")))?;
    let mut instance = Instance::from_rows(&store.catalogue, &rows)
        .map_err(|error| Refusal::before_apply(FailureKind::Invalid, error.to_string()))?;
    instance.pin = Some(pin);
    Ok(Run::Finished(VerifiedInstance {
        pin,
        rows,
        instance,
        _rows_lease: Arc::new(lease),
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
