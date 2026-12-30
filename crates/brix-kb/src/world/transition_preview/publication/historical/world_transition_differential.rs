//! Differential battle test of checked DPO transitions: production `preview`,
//! `apply`, `verify` against a naive reference written from the definition.
//!
//! The reference (module `reference`) shares no code with the production
//! planner. Given a parent G and a rule (L, K, R) it computes:
//!   well-formedness  L, K, R typed, shaped, closed (every arrow resolves) and
//!                    satisfying the path equations; K <= L and K <= R, equal
//!   match            L <= G with equal fields (identity inclusion)
//!   freshness        keys of R \ K are absent from G
//!   complement       D = G \ (L \ K); blocked when a row of D points into L \ K
//!   result           H = D u (R \ K), re-checked for totality and equations
//! and the delta (removed = L \ K, added = R \ K).

use super::{apply, init, preview, verify};
use crate::world::transition_preview::{
    current_base, AttrType, Base, DecisionGate, GateInput, GateScalar, GateSnapshot, GateSource,
    GateTrigger, PathEquation, Preview, PreviewError, Relation, RowId, Rows, Rule, Schema,
    Violation,
};
use crate::world::{TupleRecord, WorldBatchOp, WorldKey};
use brix_canon::Digest;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

// ---------------------------------------------------------------- scaffolding

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "brix-transition-diff-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn root(&self) -> PathBuf {
        self.0.join("world")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rid(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}

fn zero_digest() -> Digest {
    Digest::from_bytes([0; 32])
}

/// Init a world and seed it with `rows` through a pure-addition rule.
fn seeded(schema: &Schema, rows: &Rows) -> (TestDir, Base) {
    let dir = TestDir::new();
    let empty = init(&dir.root(), "diff", schema).expect("init");
    if rows.is_empty() {
        return (dir, empty);
    }
    let rule = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: rows.clone(),
    };
    let digest = match preview(&dir.root(), empty, schema, &rule).expect("seed preview") {
        Preview::Ready { result_digest, .. } => result_digest,
        other => panic!("seed not ready: {other:?}"),
    };
    apply(&dir.root(), empty, schema, &rule, "seed", digest).expect("seed apply");
    let base = current_base(&dir.root()).unwrap();
    (dir, base)
}

// ------------------------------------------------------------------ reference

mod reference {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub enum Cat {
        Fragment,
        Interface,
        Match,
        Occupied,
        Dangling,
        Equation,
        Gate,
    }

    /// Offenders are `(row, tag)` pairs (tag: arrow, equation index or "").
    pub type Offenders = BTreeSet<(RowId, String)>;

    #[derive(Debug, PartialEq, Eq)]
    pub enum Outcome {
        Ready {
            h: Rows,
            removed: BTreeSet<RowId>,
            added: BTreeSet<RowId>,
        },
        Blocked(Cat, Offenders),
        Rejected(Cat, Offenders),
    }

    /// Optional fixed remove-gate: removing a row of `relation` is allowed iff
    /// its Int attribute `field` is exactly "0".
    pub struct Gate {
        pub relation: &'static str,
        pub field: &'static str,
    }

    /// Canonical i64 text: optional '-', no leading zeros, no "-0", in range.
    pub fn int_ok(v: &str) -> bool {
        let digits = v.strip_prefix('-').unwrap_or(v);
        if digits.is_empty()
            || !digits.chars().all(|c| c.is_ascii_digit())
            || (digits.len() > 1 && digits.starts_with('0'))
            || (v.starts_with('-') && digits == "0")
        {
            return false;
        }
        let magnitude: u128 = digits.parse().unwrap_or(u128::MAX);
        if v.starts_with('-') {
            magnitude <= 1u128 << 63
        } else {
            magnitude < 1u128 << 63
        }
    }

    pub fn date_ok(v: &str) -> bool {
        let parts: Vec<&str> = v.split('-').collect();
        if parts.len() != 3
            || [4, 2, 2]
                .iter()
                .zip(&parts)
                .any(|(n, p)| p.len() != *n || !p.chars().all(|c| c.is_ascii_digit()))
        {
            return false;
        }
        let (y, m, d): (u32, u32, u32) = (
            parts[0].parse().unwrap(),
            parts[1].parse().unwrap(),
            parts[2].parse().unwrap(),
        );
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let len = match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => 28 + u32::from(leap),
            _ => return false,
        };
        y >= 1 && d >= 1 && d <= len
    }

    pub fn typed(ty: AttrType, v: &str) -> bool {
        match ty {
            AttrType::Str => true,
            AttrType::Int => int_ok(v),
            AttrType::Bool => v == "true" || v == "false",
            AttrType::Date => date_ok(v),
        }
    }

    /// Well-formedness violations of a row set: shape, type, totality of
    /// arrows, then path equations. Empty means well-formed.
    #[derive(Debug, PartialEq, Eq)]
    pub enum Bad {
        Shape(RowId),
        Type(RowId),
        Dangling(RowId, String),
        Equation(RowId, usize),
    }

    pub fn check(schema: &Schema, rows: &Rows) -> Vec<Bad> {
        let mut bad = Vec::new();
        for (id, fields) in rows {
            let Some(rel) = schema.relations.get(&id.relation) else {
                bad.push(Bad::Shape(id.clone()));
                continue;
            };
            let declared: BTreeSet<&String> =
                rel.attributes.keys().chain(rel.arrows.keys()).collect();
            if fields.keys().collect::<BTreeSet<_>>() != declared {
                bad.push(Bad::Shape(id.clone()));
                continue;
            }
            for (a, ty) in &rel.attributes {
                if !typed(*ty, &fields[a]) {
                    bad.push(Bad::Type(id.clone()));
                }
            }
            for (a, target) in &rel.arrows {
                if !rows.contains_key(&rid(target, &fields[a])) {
                    bad.push(Bad::Dangling(id.clone(), a.clone()));
                }
            }
        }
        if !bad.is_empty() {
            return bad;
        }
        let walk = |start: &RowId, path: &[String]| {
            let mut cur = start.clone();
            for arrow in path {
                let target = &schema.relations[&cur.relation].arrows[arrow];
                cur = rid(target, &rows[&cur][arrow]);
            }
            cur
        };
        for id in rows.keys() {
            for (i, eq) in schema.equations.iter().enumerate() {
                if eq.source == id.relation && walk(id, &eq.left) != walk(id, &eq.right) {
                    bad.push(Bad::Equation(id.clone(), i));
                }
            }
        }
        bad
    }

    pub fn evaluate(schema: &Schema, g: &Rows, rule: &Rule, gate: Option<&Gate>) -> Outcome {
        let (l, k, r) = (&rule.left, &rule.interface, &rule.right);
        let none = Offenders::new();
        // Well-formed fragments.
        if [l, k, r].iter().any(|f| !check(schema, f).is_empty()) {
            return Outcome::Rejected(Cat::Fragment, none);
        }
        // K is a common subobject of L and R.
        let broken: Offenders = k
            .iter()
            .filter(|(id, f)| l.get(*id) != Some(*f) || r.get(*id) != Some(*f))
            .map(|(id, _)| (id.clone(), String::new()))
            .collect();
        if !broken.is_empty() {
            return Outcome::Rejected(Cat::Interface, broken);
        }
        // Match: L is included in G with equal fields.
        let mismatched: Offenders = l
            .iter()
            .filter(|(id, f)| g.get(*id) != Some(*f))
            .map(|(id, _)| (id.clone(), String::new()))
            .collect();
        if !mismatched.is_empty() {
            return Outcome::Rejected(Cat::Match, mismatched);
        }
        // Fresh keys for R \ K.
        let added: BTreeSet<RowId> = r
            .keys()
            .filter(|id| !k.contains_key(*id))
            .cloned()
            .collect();
        let occupied: Offenders = added
            .iter()
            .filter(|id| g.contains_key(*id))
            .map(|id| (id.clone(), String::new()))
            .collect();
        if !occupied.is_empty() {
            return Outcome::Rejected(Cat::Occupied, occupied);
        }
        // Complement D = G \ (L \ K); a row of D pointing into L \ K dangles.
        let removed: BTreeSet<RowId> = l
            .keys()
            .filter(|id| !k.contains_key(*id))
            .cloned()
            .collect();
        let d: Rows = g
            .iter()
            .filter(|(id, _)| !removed.contains(*id))
            .map(|(id, f)| (id.clone(), f.clone()))
            .collect();
        let mut dangling = Offenders::new();
        for (id, fields) in &d {
            for (a, target) in &schema.relations[&id.relation].arrows {
                if removed.contains(&rid(target, &fields[a])) {
                    dangling.insert((id.clone(), a.clone()));
                }
            }
        }
        if !dangling.is_empty() {
            return Outcome::Blocked(Cat::Dangling, dangling);
        }
        // Result H = D u (R \ K).
        let mut h = d;
        for id in &added {
            h.insert(id.clone(), r[id].clone());
        }
        let bad = check(schema, &h);
        let at = |pick: fn(&Bad) -> Option<(RowId, String)>| -> Offenders {
            bad.iter().filter_map(pick).collect()
        };
        let dangling = at(|b| match b {
            Bad::Dangling(id, a) => Some((id.clone(), a.clone())),
            _ => None,
        });
        if !dangling.is_empty() {
            return Outcome::Blocked(Cat::Dangling, dangling);
        }
        let equations = at(|b| match b {
            Bad::Equation(id, i) => Some((id.clone(), i.to_string())),
            _ => None,
        });
        if !equations.is_empty() {
            return Outcome::Blocked(Cat::Equation, equations);
        }
        assert!(bad.is_empty(), "shape/type violations in H: {bad:?}");
        if let Some(gate) = gate {
            let denied: Offenders = removed
                .iter()
                .filter(|id| id.relation == gate.relation && g[*id][gate.field] != "0")
                .map(|id| (id.clone(), String::new()))
                .collect();
            if !denied.is_empty() {
                return Outcome::Blocked(Cat::Gate, denied);
            }
        }
        Outcome::Ready { h, removed, added }
    }
}

use reference::{Cat, Gate, Offenders, Outcome};

/// Compare one production result against the reference outcome.
fn agree(
    schema: &Schema,
    base: Base,
    prod: &Result<Preview, PreviewError>,
    want: &Outcome,
) -> Result<(), String> {
    let mismatch = |what: &str| Err(format!("{what}: production {prod:?}, reference {want:?}"));
    let contains = |offenders: &Offenders, id: &RowId, tag: &str| {
        offenders.contains(&(id.clone(), tag.to_owned()))
    };
    match (want, prod) {
        (
            Outcome::Ready { h, removed, added },
            Ok(Preview::Ready {
                base: b,
                operations,
                ..
            }),
        ) => {
            if *b != base {
                return mismatch("base");
            }
            let mut expected: BTreeMap<RowId, WorldBatchOp> = BTreeMap::new();
            for id in removed {
                expected.insert(
                    id.clone(),
                    WorldBatchOp::Remove {
                        relation: id.relation.clone(),
                        key: WorldKey::from_str(&id.key),
                    },
                );
            }
            for id in added {
                let rel = &schema.relations[&id.relation];
                let mut record = TupleRecord::new();
                record.set_str(&rel.key_field, &id.key);
                for (f, v) in &h[id] {
                    record.set_str(f, v);
                }
                expected.insert(
                    id.clone(),
                    WorldBatchOp::Upsert {
                        relation: id.relation.clone(),
                        key: WorldKey::from_str(&id.key),
                        tuple: record.to_tuple(),
                    },
                );
            }
            let expected: Vec<WorldBatchOp> = expected.into_values().collect();
            if *operations != expected {
                return mismatch("operations");
            }
            Ok(())
        }
        (Outcome::Blocked(cat, offenders), Ok(Preview::Blocked(v))) => {
            let ok = match (cat, v) {
                (Cat::Dangling, Violation::Dangling { source, arrow, .. }) => {
                    contains(offenders, source, arrow)
                }
                (
                    Cat::Equation,
                    Violation::Equation {
                        source, equation, ..
                    },
                ) => contains(offenders, source, &equation.to_string()),
                (Cat::Gate, Violation::GateDenied { row: Some(row), .. }) => {
                    contains(offenders, row, "")
                }
                _ => false,
            };
            if ok {
                Ok(())
            } else {
                mismatch("blocked")
            }
        }
        (Outcome::Rejected(cat, offenders), Err(error)) => {
            let ok = match (cat, error) {
                (Cat::Fragment, PreviewError::InvalidFragment(_)) => true,
                (Cat::Interface, PreviewError::InvalidInterface(id)) => contains(offenders, id, ""),
                (Cat::Match, PreviewError::MatchMismatch(id)) => contains(offenders, id, ""),
                (Cat::Occupied, PreviewError::KeyOccupied(id)) => contains(offenders, id, ""),
                _ => false,
            };
            if ok {
                Ok(())
            } else {
                mismatch("rejected")
            }
        }
        _ => mismatch("category"),
    }
}

fn label(want: &Outcome) -> String {
    match want {
        Outcome::Ready { removed, added, .. } => {
            format!(
                "ready ({})",
                if removed.is_empty() && added.is_empty() {
                    "noop"
                } else {
                    "delta"
                }
            )
        }
        Outcome::Blocked(cat, _) => format!("blocked/{cat:?}"),
        Outcome::Rejected(cat, _) => format!("rejected/{cat:?}"),
    }
}

// ----------------------------------------------------------------- generators

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n.max(1)
    }
    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const TYPES: [AttrType; 4] = [AttrType::Str, AttrType::Int, AttrType::Bool, AttrType::Date];

fn good_value(rng: &mut Rng, ty: AttrType) -> String {
    let pool: &[&str] = match ty {
        AttrType::Str => &["", "x", "h\u{e9}llo", "a b"],
        AttrType::Int => &["0", "0", "1", "-5", "9223372036854775807"],
        AttrType::Bool => &["true", "false"],
        AttrType::Date => &["2024-02-29", "2023-12-31", "0001-01-01"],
    };
    (*rng.pick(pool)).to_owned()
}

fn bad_value(rng: &mut Rng, ty: AttrType) -> Option<String> {
    let pool: &[&str] = match ty {
        AttrType::Str => return None,
        AttrType::Int => &["01", "+1", "-0", "9223372036854775808", "", " 1", "1.0"],
        AttrType::Bool => &["True", "1", "", "yes"],
        AttrType::Date => &[
            "2023-02-29",
            "2023-13-01",
            "2023-1-01",
            "0000-01-01",
            "2100-02-29",
        ],
    };
    Some((*rng.pick(pool)).to_owned())
}

fn gen_schema(rng: &mut Rng) -> Schema {
    let n = 2 + rng.below(3);
    let mut relations = BTreeMap::new();
    for i in 0..n {
        let attributes = (0..rng.below(3))
            .map(|a| (format!("a{a}"), *rng.pick(&TYPES)))
            .collect();
        let mut arrows = BTreeMap::new();
        if i > 0 {
            for w in 0..rng.below(3) {
                arrows.insert(format!("w{w}"), format!("r{}", rng.below(i)));
            }
        }
        relations.insert(
            format!("r{i}"),
            Relation {
                key_field: "id".into(),
                attributes,
                arrows,
            },
        );
    }
    // Candidate equations: two distinct paths (length <= 2) with one target.
    let mut candidates = Vec::new();
    for (source, rel) in &relations {
        let mut paths: Vec<(Vec<String>, String)> = Vec::new();
        for (a, t) in &rel.arrows {
            paths.push((vec![a.clone()], t.clone()));
            for (a2, t2) in &relations[t].arrows {
                paths.push((vec![a.clone(), a2.clone()], t2.clone()));
            }
        }
        for (i, (p, pt)) in paths.iter().enumerate() {
            for (q, qt) in &paths[i + 1..] {
                if pt == qt {
                    candidates.push(PathEquation {
                        source: source.clone(),
                        left: p.clone(),
                        right: q.clone(),
                    });
                }
            }
        }
    }
    let mut equations = Vec::new();
    if !candidates.is_empty() && rng.chance(3, 5) {
        equations.push(candidates.swap_remove(rng.below(candidates.len())));
    }
    Schema {
        relations,
        equations,
        gates: BTreeMap::new(),
    }
}

/// The fixed gated schema: removing an `r1` row requires its Int `a0` == 0.
fn gated_schema() -> Schema {
    let relations = BTreeMap::from([
        (
            "r0".to_owned(),
            Relation {
                key_field: "id".into(),
                attributes: BTreeMap::new(),
                arrows: BTreeMap::new(),
            },
        ),
        (
            "r1".to_owned(),
            Relation {
                key_field: "id".into(),
                attributes: BTreeMap::from([("a0".to_owned(), AttrType::Int)]),
                arrows: BTreeMap::from([("w0".to_owned(), "r0".to_owned())]),
            },
        ),
    ]);
    let gate = DecisionGate {
        on: GateTrigger::Remove("r1".into()),
        source: "input open: Int\n\
                 propose allow() priority 1 when open == 0 = true\n\
                 propose deny() priority 2 when true = false\n\
                 commit c from (allow, deny)\n"
            .into(),
        inputs: BTreeMap::from([(
            "open".to_owned(),
            GateInput {
                snapshot: GateSnapshot::Parent,
                source: GateSource::Subject { field: "a0".into() },
                ty: GateScalar::Int,
            },
        )]),
    };
    Schema {
        relations,
        equations: Vec::new(),
        gates: BTreeMap::from([("zero_to_retire".to_owned(), gate)]),
    }
}

const GATE: Gate = Gate {
    relation: "r1",
    field: "a0",
};

fn target_ids(schema: &Schema, id: &RowId, fields: &BTreeMap<String, String>) -> Vec<RowId> {
    schema.relations[&id.relation]
        .arrows
        .iter()
        .map(|(a, t)| rid(t, &fields[a]))
        .collect()
}

/// Close `set` under arrow targets, inside `rows`.
fn down(schema: &Schema, rows: &Rows, set: &BTreeSet<RowId>) -> BTreeSet<RowId> {
    let mut out = set.clone();
    loop {
        let more: Vec<RowId> = out
            .iter()
            .flat_map(|id| target_ids(schema, id, &rows[id]))
            .filter(|t| !out.contains(t))
            .collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

/// Close `set` under "points at a member", inside `rows`.
fn up(schema: &Schema, rows: &Rows, set: &BTreeSet<RowId>) -> BTreeSet<RowId> {
    let mut out = set.clone();
    loop {
        let more: Vec<RowId> = rows
            .iter()
            .filter(|(id, f)| {
                !out.contains(*id) && target_ids(schema, id, f).iter().any(|t| out.contains(t))
            })
            .map(|(id, _)| id.clone())
            .collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

fn pick_rows(
    rng: &mut Rng,
    ids: impl Iterator<Item = RowId>,
    num: usize,
    den: usize,
) -> BTreeSet<RowId> {
    ids.filter(|_| rng.chance(num, den)).collect()
}

fn fresh_row(
    rng: &mut Rng,
    schema: &Schema,
    relation: &str,
    pool: &Rows,
) -> Option<BTreeMap<String, String>> {
    let rel = &schema.relations[relation];
    let mut fields: BTreeMap<String, String> = rel
        .attributes
        .iter()
        .map(|(a, ty)| (a.clone(), good_value(rng, *ty)))
        .collect();
    for (a, target) in &rel.arrows {
        let candidates: Vec<&RowId> = pool.keys().filter(|id| id.relation == *target).collect();
        if candidates.is_empty() {
            return None;
        }
        fields.insert(a.clone(), rng.pick(&candidates).key.clone());
    }
    Some(fields)
}

/// A valid instance: random rows over small key pools, then repaired.
fn gen_instance(rng: &mut Rng, schema: &Schema) -> Rows {
    let mut rows = Rows::new();
    for relation in schema.relations.keys() {
        for slot in 0..3 {
            if rng.chance(2, 3) {
                if let Some(fields) = fresh_row(rng, schema, relation, &rows) {
                    rows.insert(rid(relation, &format!("{relation}k{slot}")), fields);
                }
            }
        }
    }
    loop {
        let offender = match reference::check(schema, &rows).into_iter().next() {
            None => return rows,
            Some(reference::Bad::Shape(id) | reference::Bad::Type(id)) => id,
            Some(reference::Bad::Dangling(id, _) | reference::Bad::Equation(id, _)) => id,
        };
        rows.remove(&offender);
    }
}

fn gen_rule(rng: &mut Rng, schema: &Schema, g: &Rows) -> Rule {
    let (l_ids, k_ids): (BTreeSet<RowId>, BTreeSet<RowId>) = match rng.below(12) {
        0 => (BTreeSet::new(), BTreeSet::new()),
        // Up-closed retirement: nothing in the complement can dangle.
        1..=4 => {
            let s = pick_rows(rng, g.keys().cloned(), 1, 4);
            let u = up(schema, g, &s);
            let kept: BTreeSet<RowId> = down(schema, g, &u).difference(&u).cloned().collect();
            (u.union(&kept).cloned().collect(), kept)
        }
        // Strand: retire a row that some other row points at, keeping
        // everything else of its closure.
        5..=8 => {
            let pointed: Vec<RowId> = g
                .iter()
                .flat_map(|(id, f)| target_ids(schema, id, f))
                .collect();
            if pointed.is_empty() {
                (BTreeSet::new(), BTreeSet::new())
            } else {
                let t = rng.pick(&pointed).clone();
                let l = down(schema, g, &BTreeSet::from([t.clone()]));
                let rest: BTreeSet<RowId> = l.iter().filter(|id| **id != t).cloned().collect();
                (l, down(schema, g, &rest))
            }
        }
        // Arbitrary retirement: dangling whenever something points in.
        _ => {
            let s = pick_rows(rng, g.keys().cloned(), 1, 4);
            let l = down(schema, g, &s);
            let k0 = pick_rows(rng, l.iter().cloned(), 1, 3);
            (l, down(schema, g, &k0))
        }
    };
    let mut left: Rows = l_ids.iter().map(|id| (id.clone(), g[id].clone())).collect();
    let mut interface: Rows = k_ids.iter().map(|id| (id.clone(), g[id].clone())).collect();
    let mut right = interface.clone();

    // Replacements (rewire): fresh-key copies of removed rows, in relation
    // order so replaced targets exist first.
    let mut renamed: BTreeMap<RowId, String> = BTreeMap::new();
    let mut counter = 0;
    for id in l_ids.difference(&k_ids) {
        if !rng.chance(1, 2) {
            continue;
        }
        let mut fields = g[id].clone();
        let mut ok = true;
        for (a, t) in &schema.relations[&id.relation].arrows {
            let old = rid(t, &fields[a]);
            if k_ids.contains(&old) {
                continue;
            }
            match renamed.get(&old) {
                Some(new_key) => {
                    fields.insert(a.clone(), new_key.clone());
                }
                None => match fresh_row(rng, schema, &id.relation, &right) {
                    Some(f) => {
                        fields.insert(a.clone(), f[a].clone());
                    }
                    None => ok = false,
                },
            }
        }
        if ok {
            counter += 1;
            let key = format!("{}n{counter}", id.relation);
            renamed.insert(id.clone(), key.clone());
            right.insert(rid(&id.relation, &key), fields);
        }
    }
    // Extra additions, lowest relation first.
    let mut relations: Vec<&String> = (0..rng.below(3))
        .map(|_| {
            rng.pick(&schema.relations.keys().collect::<Vec<_>>())
                .to_owned()
        })
        .collect();
    relations.sort();
    for relation in relations {
        if let Some(fields) = fresh_row(rng, schema, relation, &right) {
            counter += 1;
            right.insert(rid(relation, &format!("{relation}n{counter}")), fields);
        }
    }

    // Deliberate faults.
    if rng.chance(1, 2) {
        match rng.below(7) {
            0 => {
                // Occupied key: reuse a parent key outside K.
                let ids: Vec<&RowId> = g.keys().filter(|id| !interface.contains_key(*id)).collect();
                if !ids.is_empty() {
                    let id = (*rng.pick(&ids)).clone();
                    let fields = fresh_row(rng, schema, &id.relation, &right)
                        .unwrap_or_else(|| g[&id].clone());
                    right.insert(id, fields);
                }
            }
            1 => {
                // Field mismatch in L (and K/R when the row is interfaced).
                let ids: Vec<RowId> = left.keys().cloned().collect();
                if !ids.is_empty() {
                    let id = rng.pick(&ids).clone();
                    let rel = &schema.relations[&id.relation];
                    let fields: Vec<&String> =
                        rel.attributes.keys().chain(rel.arrows.keys()).collect();
                    if !fields.is_empty() {
                        let f = (*rng.pick(&fields)).clone();
                        let value = match rel.attributes.get(&f) {
                            Some(ty) => good_value(rng, *ty),
                            None => format!("{}k{}", rel.arrows[&f], rng.below(3)),
                        };
                        left.get_mut(&id).unwrap().insert(f.clone(), value.clone());
                        if interface.contains_key(&id) {
                            interface
                                .get_mut(&id)
                                .unwrap()
                                .insert(f.clone(), value.clone());
                            right.get_mut(&id).unwrap().insert(f, value);
                        }
                    }
                }
            }
            2 => {
                // Bad attribute value somewhere in R.
                let ids: Vec<RowId> = right.keys().cloned().collect();
                if !ids.is_empty() {
                    let id = rng.pick(&ids).clone();
                    let attrs: Vec<(&String, &AttrType)> =
                        schema.relations[&id.relation].attributes.iter().collect();
                    if !attrs.is_empty() {
                        let (f, ty) = *rng.pick(&attrs);
                        if let Some(bad) = bad_value(rng, *ty) {
                            right.get_mut(&id).unwrap().insert(f.clone(), bad);
                        }
                    }
                }
            }
            3 => {
                // K not in L: pull a parent row into K and R only.
                let ids: Vec<&RowId> = g.keys().filter(|id| !left.contains_key(*id)).collect();
                if !ids.is_empty() {
                    let id = (*rng.pick(&ids)).clone();
                    interface.insert(id.clone(), g[&id].clone());
                    right.insert(id.clone(), g[&id].clone());
                }
            }
            4 => {
                // Row of the wrong shape or an unknown relation in R.
                let ids: Vec<RowId> = right.keys().cloned().collect();
                if ids.is_empty() || rng.chance(1, 2) {
                    right.insert(rid("nope", "x"), BTreeMap::new());
                } else {
                    let id = rng.pick(&ids).clone();
                    right.get_mut(&id).unwrap().insert("zz".into(), "1".into());
                }
            }
            6 => {
                // L names a parent row that does not exist (a leaf relation).
                let leaves: Vec<&String> = schema
                    .relations
                    .iter()
                    .filter(|(_, r)| r.arrows.is_empty())
                    .map(|(n, _)| n)
                    .collect();
                let relation = (*rng.pick(&leaves)).clone();
                if let Some(fields) = fresh_row(rng, schema, &relation, &Rows::new()) {
                    left.insert(rid(&relation, "phantom"), fields);
                }
            }
            _ => {
                // K disagrees with L: change a field in K only.
                let ids: Vec<RowId> = interface.keys().cloned().collect();
                if !ids.is_empty() {
                    let id = rng.pick(&ids).clone();
                    let attrs: Vec<(&String, &AttrType)> =
                        schema.relations[&id.relation].attributes.iter().collect();
                    if !attrs.is_empty() {
                        let (f, ty) = *rng.pick(&attrs);
                        interface
                            .get_mut(&id)
                            .unwrap()
                            .insert(f.clone(), good_value(rng, *ty) + "!");
                    }
                }
            }
        }
    }
    Rule {
        left,
        interface,
        right,
    }
}

// ------------------------------------------------------------------- property

#[derive(Default)]
struct Stats(BTreeMap<String, usize>);

fn run_case(
    schema: &Schema,
    g: &Rows,
    rule: &Rule,
    gate: Option<&Gate>,
    stats: &mut Stats,
) -> Result<(), String> {
    let want = reference::evaluate(schema, g, rule, gate);
    *stats.0.entry(label(&want)).or_default() += 1;

    let (dir, base) = seeded(schema, g);
    let first = preview(&dir.root(), base, schema, rule);
    let second = preview(&dir.root(), base, schema, rule);
    if format!("{first:?}") != format!("{second:?}") {
        return Err(format!("preview not repeatable: {first:?} vs {second:?}"));
    }
    agree(schema, base, &first, &want)?;

    // Determinism across a second independently built world.
    let (dir_b, base_b) = seeded(schema, g);
    let again = preview(&dir_b.root(), base_b, schema, rule);
    if base_b != base || format!("{first:?}") != format!("{again:?}") {
        return Err(format!(
            "not deterministic across worlds: {first:?} vs {again:?}"
        ));
    }

    let Outcome::Ready { h, .. } = &want else {
        // A refused preview never moves the head.
        if current_base(&dir.root()).map_err(|e| e.to_string())? != base {
            return Err("head moved after refused preview".into());
        }
        return Ok(());
    };
    let Ok(Preview::Ready { result_digest, .. }) = &first else {
        unreachable!("agree accepted Ready")
    };

    let receipt = apply(&dir.root(), base, schema, rule, "step", *result_digest)
        .map_err(|e| format!("apply failed: {e:?}"))?;
    let verified = verify(
        &dir.root(),
        schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .map_err(|e| format!("verify failed: {e:?}"))?;
    if verified != *result_digest {
        return Err("verify digest differs from preview digest".into());
    }
    // Read back through the only public reader: the identity rule on H
    // matches iff every row of H is stored with equal fields, and its result
    // digest covers the whole stored row set (extra or missing rows change it).
    let head = current_base(&dir.root()).map_err(|e| e.to_string())?;
    if head.revision_seq != receipt.revision_seq || head.revision_digest != receipt.revision_digest
    {
        return Err("head is not the receipt revision".into());
    }
    let identity = Rule {
        left: h.clone(),
        interface: h.clone(),
        right: h.clone(),
    };
    match preview(&dir.root(), head, schema, &identity) {
        Ok(Preview::Ready {
            result_digest: d,
            operations,
            ..
        }) if d == *result_digest && operations.is_empty() => {}
        other => return Err(format!("stored rows differ from reference H: {other:?}")),
    }
    // The result digest depends only on H: a world seeded with H directly
    // (no history) must report the same digest for the empty rule.
    let (dir_c, base_c) = seeded(schema, h);
    let noop = Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right: Rows::new(),
    };
    match preview(&dir_c.root(), base_c, schema, &noop) {
        Ok(Preview::Ready {
            result_digest: d,
            operations,
            ..
        }) if d == *result_digest && operations.is_empty() => {}
        other => return Err(format!("history-free digest differs: {other:?}")),
    }
    Ok(())
}

fn run_property(cases: u32, gated: bool, min_ready_pct: usize) {
    let mut runner = TestRunner::new(Config {
        cases,
        failure_persistence: None,
        max_shrink_iters: 0,
        ..Config::default()
    });
    let stats = std::cell::RefCell::new(Stats::default());
    let result = runner.run(&any::<u64>(), |seed| {
        let mut rng = Rng(seed | 1);
        let schema = if gated {
            gated_schema()
        } else {
            gen_schema(&mut rng)
        };
        let g = gen_instance(&mut rng, &schema);
        let rule = gen_rule(&mut rng, &schema, &g);
        run_case(
            &schema,
            &g,
            &rule,
            gated.then_some(&GATE),
            &mut stats.borrow_mut(),
        )
        .map_err(|why| {
            TestCaseError::fail(format!(
                "seed {seed}\nschema {schema:#?}\nG {g:#?}\nrule {rule:#?}\n{why}"
            ))
        })
    });
    let stats = stats.into_inner();
    eprintln!("coverage (gated={gated}, cases={cases}): {:#?}", stats.0);
    if let Err(error) = result {
        panic!("{error}");
    }
    let total: usize = stats.0.values().sum();
    let ready: usize = stats
        .0
        .iter()
        .filter(|(k, _)| k.starts_with("ready"))
        .map(|(_, v)| v)
        .sum();
    assert!(
        ready * 100 >= total * min_ready_pct,
        "too few Ready cases: {ready}/{total}"
    );
    if !gated {
        let blocked: usize = stats
            .0
            .iter()
            .filter(|(k, _)| k.starts_with("blocked"))
            .map(|(_, v)| v)
            .sum();
        let rejected: usize = stats
            .0
            .iter()
            .filter(|(k, _)| k.starts_with("rejected"))
            .map(|(_, v)| v)
            .sum();
        assert!(
            blocked * 20 >= total,
            "too few Blocked cases: {blocked}/{total}"
        );
        assert!(
            rejected * 20 >= total,
            "too few Rejected cases: {rejected}/{total}"
        );
    }
}

#[test]
fn gated_removal_is_denied_deterministically() {
    let schema = gated_schema();
    let parent = rid("r0", "parent");
    let child = rid("r1", "child");
    let rows = Rows::from([
        (parent.clone(), BTreeMap::new()),
        (
            child.clone(),
            BTreeMap::from([("a0".into(), "1".into()), ("w0".into(), "parent".into())]),
        ),
    ]);
    let kept = Rows::from([(parent, BTreeMap::new())]);
    let rule = Rule {
        left: rows.clone(),
        interface: kept.clone(),
        right: kept,
    };
    assert!(matches!(
        reference::evaluate(&schema, &rows, &rule, Some(&GATE)),
        Outcome::Blocked(Cat::Gate, _)
    ));
    run_case(&schema, &rows, &rule, Some(&GATE), &mut Stats::default()).unwrap();
}

#[test]
fn production_agrees_with_reference() {
    run_property(128, false, 20);
}

#[test]
fn production_agrees_with_reference_under_a_remove_gate() {
    run_property(24, true, 10);
}

// ------------------------------------------------------ oracle sanity checks

/// p{} ; c{x->p, y->p} with the equation c: x == y.
fn tiny_schema() -> Schema {
    let p = Relation {
        key_field: "id".into(),
        attributes: BTreeMap::new(),
        arrows: BTreeMap::new(),
    };
    let c = Relation {
        key_field: "id".into(),
        attributes: BTreeMap::new(),
        arrows: BTreeMap::from([
            ("x".to_owned(), "p".to_owned()),
            ("y".to_owned(), "p".to_owned()),
        ]),
    };
    Schema {
        relations: BTreeMap::from([("p".to_owned(), p), ("c".to_owned(), c)]),
        equations: vec![PathEquation {
            source: "c".into(),
            left: vec!["x".into()],
            right: vec!["y".into()],
        }],
        gates: BTreeMap::new(),
    }
}

fn row(relation: &str, key: &str, fields: &[(&str, &str)]) -> (RowId, BTreeMap<String, String>) {
    (
        rid(relation, key),
        fields
            .iter()
            .map(|(f, v)| (f.to_string(), v.to_string()))
            .collect(),
    )
}

fn tiny_parent() -> Rows {
    Rows::from([
        row("p", "p1", &[]),
        row("p", "p2", &[]),
        row("c", "c1", &[("x", "p1"), ("y", "p1")]),
    ])
}

fn rule_of(
    left: &[(RowId, BTreeMap<String, String>)],
    interface: &[(RowId, BTreeMap<String, String>)],
    right: &[(RowId, BTreeMap<String, String>)],
) -> Rule {
    Rule {
        left: left.iter().cloned().collect(),
        interface: interface.iter().cloned().collect(),
        right: right.iter().cloned().collect(),
    }
}

/// A defective "production" that waves everything through as Ready.
fn bogus_ready(base: Base, operations: Vec<WorldBatchOp>) -> Result<Preview, PreviewError> {
    Ok(Preview::Ready {
        base,
        result_digest: zero_digest(),
        operations,
        gate_reports: Vec::new(),
    })
}

fn expect_real_agrees(rule: &Rule) -> (Outcome, Base, Result<Preview, PreviewError>) {
    let schema = tiny_schema();
    let g = tiny_parent();
    let want = reference::evaluate(&schema, &g, rule, None);
    let (dir, base) = seeded(&schema, &g);
    let real = preview(&dir.root(), base, &schema, rule);
    agree(&schema, base, &real, &want).expect("real production agrees");
    (want, base, real)
}

#[test]
fn oracle_catches_dangling_retirement_waved_through() {
    // Removing p1 strands c1.
    let rule = rule_of(&[row("p", "p1", &[])], &[], &[]);
    let (want, base, _) = expect_real_agrees(&rule);
    assert!(matches!(want, Outcome::Blocked(Cat::Dangling, _)));
    let defect = bogus_ready(
        base,
        vec![WorldBatchOp::Remove {
            relation: "p".into(),
            key: WorldKey::from_str("p1"),
        }],
    );
    assert!(agree(&tiny_schema(), base, &defect, &want).is_err());
}

#[test]
fn oracle_catches_fresh_key_collision_waved_through() {
    // Re-adding existing p2 as a new row.
    let rule = rule_of(&[], &[], &[row("p", "p2", &[])]);
    let (want, base, _) = expect_real_agrees(&rule);
    assert!(matches!(want, Outcome::Rejected(Cat::Occupied, _)));
    let defect = bogus_ready(base, Vec::new());
    assert!(agree(&tiny_schema(), base, &defect, &want).is_err());
}

#[test]
fn oracle_catches_equation_violation_waved_through() {
    // New c2 with x != y violates the equation.
    let rule = rule_of(
        &[row("p", "p1", &[]), row("p", "p2", &[])],
        &[row("p", "p1", &[]), row("p", "p2", &[])],
        &[
            row("p", "p1", &[]),
            row("p", "p2", &[]),
            row("c", "c2", &[("x", "p1"), ("y", "p2")]),
        ],
    );
    let (want, base, _) = expect_real_agrees(&rule);
    assert!(matches!(want, Outcome::Rejected(Cat::Fragment, _)));
    let defect = bogus_ready(base, Vec::new());
    assert!(agree(&tiny_schema(), base, &defect, &want).is_err());
}

#[test]
fn oracle_catches_wrong_delta_and_wrong_category() {
    // Valid rewire: retire c1 (keep p1), add c2 pointing at p2 consistently.
    let rule = rule_of(
        &[
            row("c", "c1", &[("x", "p1"), ("y", "p1")]),
            row("p", "p1", &[]),
        ],
        &[row("p", "p1", &[])],
        &[
            row("p", "p1", &[]),
            row("c", "c2", &[("x", "p1"), ("y", "p1")]),
        ],
    );
    let (want, base, real) = expect_real_agrees(&rule);
    let Outcome::Ready { removed, added, .. } = &want else {
        panic!("expected Ready, got {want:?}");
    };
    assert_eq!(removed, &BTreeSet::from([rid("c", "c1")]));
    assert_eq!(added, &BTreeSet::from([rid("c", "c2")]));
    // Dropping the removal from the delta is caught.
    let Ok(Preview::Ready { operations, .. }) = real else {
        panic!("real not ready")
    };
    assert_eq!(operations.len(), 2);
    let defect = bogus_ready(base, operations[1..].to_vec());
    assert!(agree(&tiny_schema(), base, &defect, &want).is_err());
    // Reporting a block where the reference says Ready is caught.
    let blocked: Result<Preview, PreviewError> = Ok(Preview::Blocked(Violation::Dangling {
        source: rid("c", "c1"),
        arrow: "x".into(),
        target: rid("p", "p1"),
    }));
    assert!(agree(&tiny_schema(), base, &blocked, &want).is_err());
}

#[test]
fn reference_type_canonicality_matches_documented_forms() {
    for ok in ["0", "-5", "9223372036854775807", "-9223372036854775808"] {
        assert!(reference::int_ok(ok), "{ok}");
    }
    for bad in [
        "",
        "-",
        "01",
        "+1",
        "-0",
        "1.0",
        " 1",
        "9223372036854775808",
        "-9223372036854775809",
    ] {
        assert!(!reference::int_ok(bad), "{bad:?}");
    }
    for ok in ["2024-02-29", "2000-02-29", "0001-01-01", "9999-12-31"] {
        assert!(reference::date_ok(ok), "{ok}");
    }
    for bad in [
        "2023-02-29",
        "1900-02-29",
        "0000-01-01",
        "2023-1-01",
        "2023-13-01",
        "2023-04-31",
        "20230401",
    ] {
        assert!(!reference::date_ok(bad), "{bad:?}");
    }
}
