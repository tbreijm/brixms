//! Schema morphisms (contract F7 / C-14 / AR-13), written from the spec only.
//!
//! This module holds the oracle's own mapping model (finite acyclic schemas,
//! keyed instances, morphisms), its strict JSON codec, the path-class
//! machinery and the morphism admission check, plus the JSON request runner
//! ([`run_request`]) that front-ends Δ, Σ and Π. See `MAPPING-FORMAT.md`.
//!
//! Method (deliberately not production's): the target's path congruence is the
//! explicit equivalence closure, by union-find over the fully enumerated path
//! set, of every instance `p·l·q ~ p·r·q` of every target equation over all
//! composable prefixes `p` and suffixes `q`. Attribute equations form a second
//! union-find over `(path class, attribute)` items. A source equation is
//! preserved iff both image sides land in one class. Incomplete enumeration is
//! `Unfinished`, never a negative.
//!
//! References followed: Spivak, *Functorial Data Migration* (schema
//! morphism = functor of presented finite categories); CQL
//! `Mapping.java` (equation translation then target decision); Catlab
//! `FunctorialDataMigrations.jl` (Δ = precomposition).

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::{CanonWriter, Domain};

use crate::json::{canon, parse, Limits, OErr, J};

// ---------------------------------------------------------------------------
// Doc identity (own copy of the F0 rule so this module is self-contained)
// ---------------------------------------------------------------------------

pub const F_PATH_CLASS: &str = "brix.world.path-class@1";
/// Digest of all path classes (morphism-level `path_classes`). The contract names no tag; this
/// is production's tag, adopted so the physical bytes compare (DISAGREEMENT 2).
pub const F_PATH_CLASS_TABLE: &str = "brix.world.path-class-table@1";
pub const F_SIGMA_CLASS_KEY: &str = "brix.world.sigma-class-key@1";
pub const F_SIGMA_GENERATOR: &str = "brix.world.sigma-generator@1";
pub const F_PI_FAMILY_KEY: &str = "brix.world.pi-family-key@1";
pub const F_SCHEMA_MORPHISM: &str = "brix.world.schema-morphism@1";

fn hex32(d: &[u8; 32]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in d {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

/// Lowercase hex of the F0 Doc digest: `write_tag(format)`, then
/// `write_bytes(canonical_json({format, body}))`, `Domain::Value`.
pub fn doc_hex(format: &str, body: &J) -> String {
    let bytes = canon(&J::obj(vec![
        ("format", J::s(format)),
        ("body", body.clone()),
    ]));
    let mut w = CanonWriter::new();
    w.write_tag(format);
    w.write_bytes(&bytes);
    hex32(w.digest(Domain::Value).as_bytes())
}

// ---------------------------------------------------------------------------
// Budget and outcomes
// ---------------------------------------------------------------------------

/// Work bounds. Exhausting any of them is `Unfinished`, never a result.
#[derive(Clone, Debug)]
pub struct Meter {
    pub max_paths: u64,
    pub max_work: u64,
    pub max_families: u64,
    pub max_rows: u64,
    pub work: u64,
}

impl Default for Meter {
    fn default() -> Meter {
        Meter {
            max_paths: 4096,
            max_work: 5_000_000,
            max_families: 100_000,
            max_rows: 100_000,
            work: 0,
        }
    }
}

impl Meter {
    pub fn charge(&mut self, n: u64) -> Result<(), Stop> {
        self.work = self.work.saturating_add(n);
        if self.work > self.max_work {
            Err(Stop::Unfinished("work budget exhausted".into()))
        } else {
            Ok(())
        }
    }
}

/// Early exit: malformed input, or an exhausted budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Invalid(OErr),
    Unfinished(String),
}

impl From<OErr> for Stop {
    fn from(e: OErr) -> Stop {
        Stop::Invalid(e)
    }
}

pub fn bad(path: &str, reason: impl Into<String>) -> Stop {
    Stop::Invalid(OErr::new(path, reason))
}

/// Result of Δ, Σ or Π (`MapResult<T>` of F7 plus the budget case).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapOutcome<T> {
    Computed(T),
    Unsupported { reason: String, object: String },
    Contradicted { kind: String, detail: String },
    Unfinished { reason: String },
}

/// Result of morphism admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapCheck {
    Preserved {
        path_classes: String,
    },
    NotPreserved {
        equation: usize,
        source: String,
        left: Vec<String>,
        right: Vec<String>,
    },
    Unfinished {
        reason: String,
    },
}

// ---------------------------------------------------------------------------
// Schema and instance model
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Equation {
    pub source: String,
    pub left: Vec<String>,
    pub right: Vec<String>,
    /// `Some(a)`: scalar equation `left;a == right;a`; `None`: path equation.
    pub attr: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Schema {
    pub objects: BTreeSet<String>,
    /// (source object, arrow name) -> target object.
    pub arrows: BTreeMap<(String, String), String>,
    /// (object, attribute name) -> scalar sort name.
    pub attrs: BTreeMap<(String, String), String>,
    pub equations: Vec<Equation>,
}

impl Schema {
    pub fn arrows_from<'a>(
        &'a self,
        obj: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a String)> {
        self.arrows
            .iter()
            .filter(move |((s, _), _)| s == obj)
            .map(|((_, n), t)| (n, t))
    }

    pub fn attrs_of<'a>(&'a self, obj: &'a str) -> impl Iterator<Item = (&'a String, &'a String)> {
        self.attrs
            .iter()
            .filter(move |((s, _), _)| s == obj)
            .map(|((_, n), sort)| (n, sort))
    }

    /// Target of a composable path from `src`, if it type-checks.
    pub fn path_target(&self, src: &str, path: &[String]) -> Option<String> {
        let mut cur = src.to_owned();
        for a in path {
            cur = self.arrows.get(&(cur, a.clone()))?.clone();
        }
        Some(cur)
    }

    /// Well-formedness: references resolve, equations type-check, the arrow
    /// graph (including self-loops) is acyclic.
    pub fn validate(&self, path: &str) -> Result<(), OErr> {
        for ((s, n), t) in &self.arrows {
            if !self.objects.contains(s) || !self.objects.contains(t) {
                return Err(OErr::new(
                    path,
                    format!("arrow {s}.{n} has an unknown endpoint"),
                ));
            }
        }
        for (o, n) in self.attrs.keys() {
            if !self.objects.contains(o) {
                return Err(OErr::new(
                    path,
                    format!("attribute {o}.{n} on an unknown object"),
                ));
            }
        }
        for (i, e) in self.equations.iter().enumerate() {
            let ep = format!("{path}.equations[{i}]");
            let (Some(lt), Some(rt)) = (
                self.path_target(&e.source, &e.left),
                self.path_target(&e.source, &e.right),
            ) else {
                return Err(OErr::new(ep, "equation side is not a composable path"));
            };
            if lt != rt {
                return Err(OErr::new(ep, "equation sides end at different objects"));
            }
            if let Some(a) = &e.attr {
                if !self.attrs.contains_key(&(lt, a.clone())) {
                    return Err(OErr::new(ep, "scalar equation names an unknown attribute"));
                }
            }
        }
        // Acyclicity by Kahn elimination.
        let mut indeg: BTreeMap<&String, usize> = self.objects.iter().map(|o| (o, 0)).collect();
        for t in self.arrows.values() {
            *indeg.entry(t).or_insert(0) += 1;
        }
        let mut stack: Vec<&String> = indeg
            .iter()
            .filter(|(_, d)| **d == 0)
            .map(|(o, _)| *o)
            .collect();
        let mut seen = 0usize;
        while let Some(o) = stack.pop() {
            seen += 1;
            for (_, t) in self.arrows_from(o) {
                if let Some(d) = indeg.get_mut(t) {
                    *d -= 1;
                    if *d == 0 {
                        stack.push(t);
                    }
                }
            }
        }
        if seen != self.objects.len() {
            return Err(OErr::new(path, "the arrow graph is not acyclic"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Row {
    pub arrows: BTreeMap<String, String>,
    pub attrs: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Instance {
    /// object -> key -> row.
    pub rows: BTreeMap<String, BTreeMap<String, Row>>,
}

impl Instance {
    pub fn keys(&self, obj: &str) -> Vec<String> {
        self.rows
            .get(obj)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn row(&self, obj: &str, key: &str) -> Option<&Row> {
        self.rows.get(obj).and_then(|m| m.get(key))
    }

    pub fn total_rows(&self) -> usize {
        self.rows.values().map(BTreeMap::len).sum()
    }

    /// Walk `path` from `(obj,key)`; returns the visited rows after each step.
    pub fn walk(
        &self,
        obj: &str,
        key: &str,
        schema: &Schema,
        path: &[String],
    ) -> Option<Vec<(String, String)>> {
        let mut cur_o = obj.to_owned();
        let mut cur_k = key.to_owned();
        let mut visited = Vec::new();
        for a in path {
            let next_o = schema.arrows.get(&(cur_o.clone(), a.clone()))?.clone();
            let next_k = self.row(&cur_o, &cur_k)?.arrows.get(a)?.clone();
            visited.push((next_o.clone(), next_k.clone()));
            cur_o = next_o;
            cur_k = next_k;
        }
        Some(visited)
    }
}

fn valid_value(sort: &str, v: &str) -> bool {
    match sort {
        "Bool" => v == "true" || v == "false",
        "Int" => v
            .parse::<i64>()
            .map(|n| n.to_string() == v)
            .unwrap_or(false),
        "Nat" => v
            .parse::<u64>()
            .map(|n| n.to_string() == v)
            .unwrap_or(false),
        _ => true,
    }
}

/// An instance is valid when it is total, endpoint-closed, scalar-typed and
/// satisfies the schema's equations.
pub fn validate_instance(s: &Schema, i: &Instance, path: &str) -> Result<(), OErr> {
    for (o, rows) in &i.rows {
        if !s.objects.contains(o) {
            return Err(OErr::new(path, format!("rows for unknown object {o}")));
        }
        for (k, r) in rows {
            let rp = format!("{path}.{o}.{k}");
            let want_a: BTreeSet<&String> = s.arrows_from(o).map(|(n, _)| n).collect();
            let have_a: BTreeSet<&String> = r.arrows.keys().collect();
            if want_a != have_a {
                return Err(OErr::new(rp, "arrow fields are not exactly the schema's"));
            }
            for (n, tk) in &r.arrows {
                let t = &s.arrows[&(o.clone(), n.clone())];
                if i.row(t, tk).is_none() {
                    return Err(OErr::new(rp, format!("arrow {n} targets a missing row")));
                }
            }
            let want_t: BTreeSet<&String> = s.attrs_of(o).map(|(n, _)| n).collect();
            let have_t: BTreeSet<&String> = r.attrs.keys().collect();
            if want_t != have_t {
                return Err(OErr::new(
                    rp,
                    "attribute fields are not exactly the schema's",
                ));
            }
            for (n, v) in &r.attrs {
                let sort = &s.attrs[&(o.clone(), n.clone())];
                if !valid_value(sort, v) {
                    return Err(OErr::new(
                        rp,
                        format!("attribute {n} is not a valid {sort}"),
                    ));
                }
            }
        }
    }
    for (ei, e) in s.equations.iter().enumerate() {
        for k in i.keys(&e.source) {
            let end = |p: &[String]| -> Option<(String, String)> {
                let v = i.walk(&e.source, &k, s, p)?;
                Some(v.last().cloned().unwrap_or((e.source.clone(), k.clone())))
            };
            let (Some(l), Some(r)) = (end(&e.left), end(&e.right)) else {
                return Err(OErr::new(path, "equation walk failed"));
            };
            let ok = match &e.attr {
                None => l == r,
                Some(a) => {
                    i.row(&l.0, &l.1).and_then(|x| x.attrs.get(a))
                        == i.row(&r.0, &r.1).and_then(|x| x.attrs.get(a))
                }
            };
            if !ok {
                return Err(OErr::new(
                    path,
                    format!("equation {ei} fails at {}.{k}", e.source),
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Morphism model
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttrMap {
    pub path: Vec<String>,
    pub terminal_attr: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Morphism {
    pub objects: BTreeMap<String, String>,
    pub arrows: BTreeMap<(String, String), Vec<String>>,
    pub attributes: BTreeMap<(String, String), AttrMap>,
}

// ---------------------------------------------------------------------------
// Paths and their congruence
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct PathEntry {
    pub src: String,
    pub names: Vec<String>,
    pub tgt: String,
}

/// All paths of an acyclic schema with the congruence closure of its
/// equations. Path indices are ordered by `(source, length, names)`, so the
/// least member of a class is its smallest index.
#[derive(Clone, Debug)]
pub struct Paths {
    pub list: Vec<PathEntry>,
    idx: BTreeMap<(String, Vec<String>), usize>,
    parent: Vec<usize>,
    items: BTreeMap<(usize, String), usize>,
    item_parent: Vec<usize>,
}

fn find(p: &mut [usize], mut x: usize) -> usize {
    while p[x] != x {
        p[x] = p[p[x]];
        x = p[x];
    }
    x
}

fn union_min(p: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(p, a), find(p, b));
    if ra != rb {
        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
        p[hi] = lo;
    }
}

impl Paths {
    /// Enumerate every path and close the schema's equations under all
    /// composable prefixes and suffixes.
    pub fn build(s: &Schema, m: &mut Meter) -> Result<Paths, Stop> {
        let mut list: Vec<PathEntry> = Vec::new();
        let mut idx = BTreeMap::new();
        for o in &s.objects {
            let mut frontier: Vec<(Vec<String>, String)> = vec![(Vec::new(), o.clone())];
            while !frontier.is_empty() {
                let mut next = Vec::new();
                for (names, tgt) in frontier {
                    if list.len() as u64 >= m.max_paths {
                        return Err(Stop::Unfinished(format!(
                            "path enumeration exceeds {} paths",
                            m.max_paths
                        )));
                    }
                    m.charge(1)?;
                    idx.insert((o.clone(), names.clone()), list.len());
                    list.push(PathEntry {
                        src: o.clone(),
                        names: names.clone(),
                        tgt: tgt.clone(),
                    });
                    for (a, t) in s.arrows_from(&tgt) {
                        let mut n2 = names.clone();
                        n2.push(a.clone());
                        next.push((n2, t.clone()));
                    }
                }
                frontier = next;
            }
        }
        let n = list.len();
        let mut ps = Paths {
            list,
            idx,
            parent: (0..n).collect(),
            items: BTreeMap::new(),
            item_parent: Vec::new(),
        };
        // Path-equation closure: p·l·q ~ p·r·q for every composable p, q.
        let eqs: Vec<&Equation> = s.equations.iter().filter(|e| e.attr.is_none()).collect();
        for e in eqs {
            let t_mid = s.path_target(&e.source, &e.left).unwrap_or_default();
            let prefixes: Vec<usize> = (0..n).filter(|&i| ps.list[i].tgt == e.source).collect();
            let suffixes: Vec<usize> = (0..n).filter(|&i| ps.list[i].src == t_mid).collect();
            for &p in &prefixes {
                for &q in &suffixes {
                    m.charge(1)?;
                    let a = ps.compose(&[p], &e.left, &[q]);
                    let b = ps.compose(&[p], &e.right, &[q]);
                    let (Some(a), Some(b)) = (a, b) else {
                        return Err(bad("$", "internal: composed path missing from enumeration"));
                    };
                    union_min(&mut ps.parent, a, b);
                }
            }
        }
        // Scalar-equation closure over (path class, attribute) items; only
        // prefix closure applies, plus path congruence by normalisation.
        for e in s.equations.iter().filter(|e| e.attr.is_some()) {
            let attr = e.attr.clone().unwrap_or_default();
            let prefixes: Vec<usize> = (0..n).filter(|&i| ps.list[i].tgt == e.source).collect();
            for &p in &prefixes {
                m.charge(1)?;
                let (Some(a), Some(b)) = (
                    ps.compose(&[p], &e.left, &[]),
                    ps.compose(&[p], &e.right, &[]),
                ) else {
                    return Err(bad("$", "internal: composed path missing from enumeration"));
                };
                let ia = ps.item(a, &attr);
                let ib = ps.item(b, &attr);
                union_min(&mut ps.item_parent, ia, ib);
            }
        }
        Ok(ps)
    }

    /// Index of `p` ++ `mid` ++ `q` (each of `p`/`q` optional single index).
    fn compose(&self, p: &[usize], mid: &[String], q: &[usize]) -> Option<usize> {
        let (src, mut names) = match p.first() {
            Some(&i) => (self.list[i].src.clone(), self.list[i].names.clone()),
            None => return None,
        };
        names.extend(mid.iter().cloned());
        if let Some(&j) = q.first() {
            names.extend(self.list[j].names.iter().cloned());
        }
        self.idx.get(&(src, names)).copied()
    }

    pub fn lookup(&self, src: &str, names: &[String]) -> Option<usize> {
        self.idx.get(&(src.to_owned(), names.to_vec())).copied()
    }

    /// Class representative of path `i` (its least member).
    pub fn rep(&self, i: usize) -> usize {
        let mut x = i;
        while self.parent[x] != x {
            x = self.parent[x];
        }
        x
    }

    pub fn class_of(&self, src: &str, names: &[String]) -> Option<usize> {
        self.lookup(src, names).map(|i| self.rep(i))
    }

    /// All class representatives.
    pub fn reps(&self) -> Vec<usize> {
        (0..self.list.len()).filter(|&i| self.rep(i) == i).collect()
    }

    /// Item node for `(path class, attribute)`, creating it on demand.
    fn item(&mut self, path: usize, attr: &str) -> usize {
        let key = (self.rep(path), attr.to_owned());
        if let Some(&i) = self.items.get(&key) {
            return i;
        }
        let i = self.item_parent.len();
        self.item_parent.push(i);
        self.items.insert(key, i);
        i
    }

    /// Canonical id of the scalar item `(path, attr)` under both congruences.
    /// Looks through, never mutates the closure (items not mentioned by an
    /// equation are their own class and receive a stable id by key order).
    pub fn item_class(&self, path: usize, attr: &str) -> (usize, String) {
        let key = (self.rep(path), attr.to_owned());
        match self.items.get(&key) {
            None => key,
            Some(&i) => {
                let mut r = i;
                while self.item_parent[r] != r {
                    r = self.item_parent[r];
                }
                // Find the least item key in that class for a stable name.
                let mut best: Option<&(usize, String)> = None;
                for (k, &v) in &self.items {
                    let mut x = v;
                    while self.item_parent[x] != x {
                        x = self.item_parent[x];
                    }
                    if x == r && best.map(|b| k < b).unwrap_or(true) {
                        best = Some(k);
                    }
                }
                best.cloned().unwrap_or(key)
            }
        }
    }

    /// Doc digest of a single path class: `{from, to, arrows}` of the
    /// least representative.
    pub fn class_digest(&self, i: usize) -> String {
        let r = &self.list[self.rep(i)];
        doc_hex(
            F_PATH_CLASS,
            &J::obj(vec![
                ("from", J::s(&r.src)),
                ("to", J::s(&r.tgt)),
                ("arrows", J::Arr(r.names.iter().map(|n| J::s(n)).collect())),
            ]),
        )
    }

    /// Digest of the whole congruence: the sorted list of class reps.
    pub fn congruence_digest(&self) -> String {
        let mut reps: Vec<(String, String, Vec<String>)> = self
            .reps()
            .into_iter()
            .map(|i| {
                let e = &self.list[i];
                (e.src.clone(), e.tgt.clone(), e.names.clone())
            })
            .collect();
        reps.sort();
        let arr = reps
            .into_iter()
            .map(|(s, t, n)| {
                J::obj(vec![
                    ("from", J::s(&s)),
                    ("to", J::s(&t)),
                    ("arrows", J::Arr(n.iter().map(|x| J::s(x)).collect())),
                ])
            })
            .collect();
        doc_hex(F_PATH_CLASS_TABLE, &J::obj(vec![("classes", J::Arr(arr))]))
    }
}

// ---------------------------------------------------------------------------
// Checked morphism
// ---------------------------------------------------------------------------

/// A morphism that passed admission. Private-ish: built only by [`check_morphism`].
#[derive(Clone, Debug)]
pub struct CheckedMorphism {
    pub source: Schema,
    pub target: Schema,
    pub morphism: Morphism,
    pub paths: Paths,
    pub path_classes: String,
}

impl CheckedMorphism {
    /// D-path image of a C-path starting at `c`: concatenated arrow images.
    pub fn image_path(&self, c: &str, path: &[String]) -> Option<(String, Vec<String>)> {
        let mut cur = c.to_owned();
        let mut out = Vec::new();
        for a in path {
            out.extend(
                self.morphism
                    .arrows
                    .get(&(cur.clone(), a.clone()))?
                    .iter()
                    .cloned(),
            );
            cur = self.source.arrows.get(&(cur, a.clone()))?.clone();
        }
        Some((self.morphism.objects.get(c)?.clone(), out))
    }

    pub fn obj(&self, c: &str) -> &str {
        self.morphism
            .objects
            .get(c)
            .map(String::as_str)
            .unwrap_or("")
    }
}

fn check_totality(c: &Schema, d: &Schema, f: &Morphism) -> Result<(), Stop> {
    for o in &c.objects {
        match f.objects.get(o) {
            Some(t) if d.objects.contains(t) => {}
            Some(_) => {
                return Err(bad(
                    "$.morphism.objects",
                    format!("{o} maps to an unknown object"),
                ))
            }
            None => return Err(bad("$.morphism.objects", format!("object {o} is unmapped"))),
        }
    }
    for k in f.objects.keys() {
        if !c.objects.contains(k) {
            return Err(bad(
                "$.morphism.objects",
                format!("{k} is not a source object"),
            ));
        }
    }
    for ((s, a), t) in &c.arrows {
        let Some(p) = f.arrows.get(&(s.clone(), a.clone())) else {
            return Err(bad(
                "$.morphism.arrows",
                format!("arrow {s}.{a} is unmapped"),
            ));
        };
        let from = &f.objects[s];
        let want = &f.objects[t];
        if d.path_target(from, p).as_ref() != Some(want) {
            return Err(bad(
                "$.morphism.arrows",
                format!("image of {s}.{a} is not a path {from} -> {want}"),
            ));
        }
    }
    for k in f.arrows.keys() {
        if !c.arrows.contains_key(k) {
            return Err(bad(
                "$.morphism.arrows",
                format!("{}.{} is not a source arrow", k.0, k.1),
            ));
        }
    }
    for ((s, a), sort) in &c.attrs {
        let Some(am) = f.attributes.get(&(s.clone(), a.clone())) else {
            return Err(bad(
                "$.morphism.attributes",
                format!("attribute {s}.{a} is unmapped"),
            ));
        };
        let from = &f.objects[s];
        let Some(end) = d.path_target(from, &am.path) else {
            return Err(bad(
                "$.morphism.attributes",
                format!("path of {s}.{a} does not type-check"),
            ));
        };
        match d.attrs.get(&(end, am.terminal_attr.clone())) {
            Some(ds) if ds == sort => {}
            _ => {
                return Err(bad(
                    "$.morphism.attributes",
                    format!("terminal attribute of {s}.{a} is missing or has a different sort"),
                ))
            }
        }
    }
    for k in f.attributes.keys() {
        if !c.attrs.contains_key(k) {
            return Err(bad(
                "$.morphism.attributes",
                format!("{}.{} is not a source attribute", k.0, k.1),
            ));
        }
    }
    Ok(())
}

/// Admission: totality, endpoint typing, exact scalar sorts, and source
/// equation preservation modulo the target congruence.
pub fn check_morphism(
    c: &Schema,
    d: &Schema,
    f: &Morphism,
    m: &mut Meter,
) -> Result<Result<CheckedMorphism, MapCheck>, Stop> {
    c.validate("$.source_schema")?;
    d.validate("$.target_schema")?;
    check_totality(c, d, f)?;
    let paths = match Paths::build(d, m) {
        Ok(p) => p,
        Err(Stop::Unfinished(reason)) => return Ok(Err(MapCheck::Unfinished { reason })),
        Err(e) => return Err(e),
    };
    let cm = CheckedMorphism {
        source: c.clone(),
        target: d.clone(),
        morphism: f.clone(),
        path_classes: paths.congruence_digest(),
        paths,
    };
    for (i, e) in c.equations.iter().enumerate() {
        if let Err(Stop::Unfinished(reason)) = m.charge(1) {
            return Ok(Err(MapCheck::Unfinished { reason }));
        }
        let (Some((o, lp)), Some((_, rp))) = (
            cm.image_path(&e.source, &e.left),
            cm.image_path(&e.source, &e.right),
        ) else {
            return Err(bad("$.source_schema", "equation image is not a path"));
        };
        let (mut lp, mut rp) = (lp, rp);
        let ok = match &e.attr {
            None => {
                let (Some(a), Some(b)) = (cm.paths.class_of(&o, &lp), cm.paths.class_of(&o, &rp))
                else {
                    return Err(bad(
                        "$.source_schema",
                        "equation image missing from enumeration",
                    ));
                };
                a == b
            }
            Some(attr) => {
                let Some(am) = f.attributes.get(&(
                    c.path_target(&e.source, &e.left).unwrap_or_default(),
                    attr.clone(),
                )) else {
                    return Err(bad(
                        "$.source_schema",
                        "scalar equation attribute is unmapped",
                    ));
                };
                lp.extend(am.path.iter().cloned());
                rp.extend(am.path.iter().cloned());
                let (Some(a), Some(b)) = (cm.paths.lookup(&o, &lp), cm.paths.lookup(&o, &rp))
                else {
                    return Err(bad(
                        "$.source_schema",
                        "equation image missing from enumeration",
                    ));
                };
                cm.paths.item_class(a, &am.terminal_attr)
                    == cm.paths.item_class(b, &am.terminal_attr)
            }
        };
        if !ok {
            let (l, r) = (
                cm.image_path(&e.source, &e.left)
                    .map(|x| x.1)
                    .unwrap_or_default(),
                cm.image_path(&e.source, &e.right)
                    .map(|x| x.1)
                    .unwrap_or_default(),
            );
            return Ok(Err(MapCheck::NotPreserved {
                equation: i,
                source: e.source.clone(),
                left: l,
                right: r,
            }));
        }
    }
    Ok(Ok(cm))
}

// ---------------------------------------------------------------------------
// Strict JSON codec
// ---------------------------------------------------------------------------

fn obj_fields<'a>(j: &'a J, path: &str, allowed: &[&str]) -> Result<&'a [(String, J)], OErr> {
    let J::Obj(m) = j else {
        return Err(OErr::new(path, "expected an object"));
    };
    for (k, _) in m {
        if !allowed.contains(&k.as_str()) {
            return Err(OErr::new(path, format!("unknown field `{k}`")));
        }
    }
    Ok(m)
}

fn req<'a>(j: &'a J, key: &str, path: &str) -> Result<&'a J, OErr> {
    j.get(key)
        .ok_or_else(|| OErr::new(path, format!("missing field `{key}`")))
}

fn dstr(j: &J, path: &str) -> Result<String, OErr> {
    match j {
        J::Str(s) => Ok(s.clone()),
        _ => Err(OErr::new(path, "expected a string")),
    }
}

fn darr<'a>(j: &'a J, path: &str) -> Result<&'a [J], OErr> {
    match j {
        J::Arr(a) => Ok(a),
        _ => Err(OErr::new(path, "expected an array")),
    }
}

fn dnames(j: &J, path: &str) -> Result<Vec<String>, OErr> {
    darr(j, path)?
        .iter()
        .enumerate()
        .map(|(i, x)| dstr(x, &format!("{path}[{i}]")))
        .collect()
}

fn enames(v: &[String]) -> J {
    J::Arr(v.iter().map(|x| J::s(x)).collect())
}

pub fn dec_schema(j: &J, path: &str) -> Result<Schema, OErr> {
    obj_fields(j, path, &["objects", "arrows", "attributes", "equations"])?;
    let mut s = Schema::default();
    for (i, o) in darr(req(j, "objects", path)?, path)?.iter().enumerate() {
        if !s.objects.insert(dstr(o, &format!("{path}.objects[{i}]"))?) {
            return Err(OErr::new(path, "duplicate object"));
        }
    }
    for (i, a) in darr(req(j, "arrows", path)?, path)?.iter().enumerate() {
        let p = format!("{path}.arrows[{i}]");
        obj_fields(a, &p, &["name", "source", "target"])?;
        let (n, sr, t) = (
            dstr(req(a, "name", &p)?, &p)?,
            dstr(req(a, "source", &p)?, &p)?,
            dstr(req(a, "target", &p)?, &p)?,
        );
        if s.arrows.insert((sr, n), t).is_some() {
            return Err(OErr::new(p, "duplicate arrow"));
        }
    }
    for (i, a) in darr(req(j, "attributes", path)?, path)?.iter().enumerate() {
        let p = format!("{path}.attributes[{i}]");
        obj_fields(a, &p, &["name", "object", "sort"])?;
        let (n, o, so) = (
            dstr(req(a, "name", &p)?, &p)?,
            dstr(req(a, "object", &p)?, &p)?,
            dstr(req(a, "sort", &p)?, &p)?,
        );
        if s.attrs.insert((o, n), so).is_some() {
            return Err(OErr::new(p, "duplicate attribute"));
        }
    }
    for (i, e) in darr(req(j, "equations", path)?, path)?.iter().enumerate() {
        let p = format!("{path}.equations[{i}]");
        obj_fields(e, &p, &["source", "left", "right", "attr"])?;
        let attr = match e.get("attr") {
            None | Some(J::Null) => None,
            Some(x) => Some(dstr(x, &p)?),
        };
        s.equations.push(Equation {
            source: dstr(req(e, "source", &p)?, &p)?,
            left: dnames(req(e, "left", &p)?, &p)?,
            right: dnames(req(e, "right", &p)?, &p)?,
            attr,
        });
    }
    s.validate(path)?;
    Ok(s)
}

pub fn enc_schema(s: &Schema) -> J {
    J::obj(vec![
        (
            "objects",
            J::Arr(s.objects.iter().map(|o| J::s(o)).collect()),
        ),
        (
            "arrows",
            J::Arr(
                s.arrows
                    .iter()
                    .map(|((sr, n), t)| {
                        J::obj(vec![
                            ("name", J::s(n)),
                            ("source", J::s(sr)),
                            ("target", J::s(t)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "attributes",
            J::Arr(
                s.attrs
                    .iter()
                    .map(|((o, n), so)| {
                        J::obj(vec![
                            ("name", J::s(n)),
                            ("object", J::s(o)),
                            ("sort", J::s(so)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "equations",
            J::Arr(
                s.equations
                    .iter()
                    .map(|e| {
                        let mut v = vec![
                            ("left", enames(&e.left)),
                            ("right", enames(&e.right)),
                            ("source", J::s(&e.source)),
                        ];
                        if let Some(a) = &e.attr {
                            v.push(("attr", J::s(a)));
                        }
                        J::obj(v)
                    })
                    .collect(),
            ),
        ),
    ])
}

pub fn dec_morphism(j: &J, path: &str) -> Result<Morphism, OErr> {
    obj_fields(j, path, &["objects", "arrows", "attributes"])?;
    let mut m = Morphism::default();
    let J::Obj(os) = req(j, "objects", path)? else {
        return Err(OErr::new(path, "objects must be an object map"));
    };
    for (k, v) in os {
        m.objects.insert(k.clone(), dstr(v, path)?);
    }
    for (i, a) in darr(req(j, "arrows", path)?, path)?.iter().enumerate() {
        let p = format!("{path}.arrows[{i}]");
        obj_fields(a, &p, &["source", "arrow", "path"])?;
        let k = (
            dstr(req(a, "source", &p)?, &p)?,
            dstr(req(a, "arrow", &p)?, &p)?,
        );
        if m.arrows
            .insert(k, dnames(req(a, "path", &p)?, &p)?)
            .is_some()
        {
            return Err(OErr::new(p, "duplicate arrow map"));
        }
    }
    for (i, a) in darr(req(j, "attributes", path)?, path)?.iter().enumerate() {
        let p = format!("{path}.attributes[{i}]");
        obj_fields(a, &p, &["source", "attr", "path", "terminal_attr"])?;
        let k = (
            dstr(req(a, "source", &p)?, &p)?,
            dstr(req(a, "attr", &p)?, &p)?,
        );
        let v = AttrMap {
            path: dnames(req(a, "path", &p)?, &p)?,
            terminal_attr: dstr(req(a, "terminal_attr", &p)?, &p)?,
        };
        if m.attributes.insert(k, v).is_some() {
            return Err(OErr::new(p, "duplicate attribute map"));
        }
    }
    Ok(m)
}

pub fn enc_morphism(m: &Morphism) -> J {
    J::obj(vec![
        (
            "objects",
            J::Obj(
                m.objects
                    .iter()
                    .map(|(k, v)| (k.clone(), J::s(v)))
                    .collect(),
            ),
        ),
        (
            "arrows",
            J::Arr(
                m.arrows
                    .iter()
                    .map(|((s, a), p)| {
                        J::obj(vec![
                            ("arrow", J::s(a)),
                            ("path", enames(p)),
                            ("source", J::s(s)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "attributes",
            J::Arr(
                m.attributes
                    .iter()
                    .map(|((s, a), am)| {
                        J::obj(vec![
                            ("attr", J::s(a)),
                            ("path", enames(&am.path)),
                            ("source", J::s(s)),
                            ("terminal_attr", J::s(&am.terminal_attr)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

pub fn dec_instance(j: &J, path: &str) -> Result<Instance, OErr> {
    obj_fields(j, path, &["rows"])?;
    let mut inst = Instance::default();
    for (i, r) in darr(req(j, "rows", path)?, path)?.iter().enumerate() {
        let p = format!("{path}.rows[{i}]");
        obj_fields(r, &p, &["object", "key", "arrows", "attrs"])?;
        let o = dstr(req(r, "object", &p)?, &p)?;
        let k = dstr(req(r, "key", &p)?, &p)?;
        let mut row = Row::default();
        let J::Obj(ar) = req(r, "arrows", &p)? else {
            return Err(OErr::new(p, "arrows must be an object"));
        };
        for (n, v) in ar {
            row.arrows.insert(n.clone(), dstr(v, &p)?);
        }
        let J::Obj(at) = req(r, "attrs", &p)? else {
            return Err(OErr::new(p, "attrs must be an object"));
        };
        for (n, v) in at {
            row.attrs.insert(n.clone(), dstr(v, &p)?);
        }
        if inst.rows.entry(o).or_default().insert(k, row).is_some() {
            return Err(OErr::new(p, "duplicate row key"));
        }
    }
    Ok(inst)
}

pub fn enc_instance(i: &Instance) -> J {
    let mut rows = Vec::new();
    for (o, m) in &i.rows {
        for (k, r) in m {
            rows.push(J::obj(vec![
                ("object", J::s(o)),
                ("key", J::s(k)),
                (
                    "arrows",
                    J::Obj(r.arrows.iter().map(|(n, v)| (n.clone(), J::s(v))).collect()),
                ),
                (
                    "attrs",
                    J::Obj(r.attrs.iter().map(|(n, v)| (n.clone(), J::s(v))).collect()),
                ),
            ]));
        }
    }
    J::obj(vec![("rows", J::Arr(rows))])
}

fn id_json(rel: &str, key: &str) -> J {
    J::obj(vec![("relation", J::s(rel)), ("key", J::s(key))])
}

pub fn enc_id(rel: &str, key: &str) -> J {
    id_json(rel, key)
}

fn dec_meter(j: Option<&J>) -> Result<Meter, OErr> {
    let mut m = Meter::default();
    let Some(j) = j else { return Ok(m) };
    let fields = obj_fields(
        j,
        "$.budget",
        &["max_paths", "max_work", "max_families", "max_rows"],
    )?;
    for (k, v) in fields {
        let J::Int(n) = v else {
            return Err(OErr::new("$.budget", "budget values are integers"));
        };
        let n = u64::try_from(*n).map_err(|_| OErr::new("$.budget", "negative budget"))?;
        match k.as_str() {
            "max_paths" => m.max_paths = n,
            "max_work" => m.max_work = n,
            "max_families" => m.max_families = n,
            _ => m.max_rows = n,
        }
    }
    Ok(m)
}

// ---------------------------------------------------------------------------
// Request runner
// ---------------------------------------------------------------------------

/// Context values folded verbatim into Σ's physical keys. Opaque JSON to the oracle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub origin: J,
    pub morphism: J,
}

fn invalid(e: &OErr) -> J {
    J::obj(vec![
        ("status", J::s("Invalid")),
        ("path", J::s(&e.path)),
        ("reason", J::s(&e.reason)),
    ])
}

fn unfinished(reason: &str) -> J {
    J::obj(vec![
        ("status", J::s("Unfinished")),
        ("reason", J::s(reason)),
    ])
}

/// Execute one JSON request (`check`, `delta`, `sigma`, `pi`) and return the
/// canonical response bytes. Never panics on malformed input.
pub fn run_request(bytes: &[u8]) -> Vec<u8> {
    canon(&run_request_json(bytes))
}

pub fn run_request_json(bytes: &[u8]) -> J {
    match run_inner(bytes) {
        Ok(j) => j,
        Err(Stop::Invalid(e)) => invalid(&e),
        Err(Stop::Unfinished(r)) => unfinished(&r),
    }
}

fn run_inner(bytes: &[u8]) -> Result<J, Stop> {
    let j = parse(bytes, &Limits::BETA1)?;
    obj_fields(
        &j,
        "$",
        &[
            "op",
            "source_schema",
            "target_schema",
            "morphism",
            "instance",
            "context",
            "budget",
        ],
    )?;
    let op = dstr(req(&j, "op", "$")?, "$.op")?;
    let c = dec_schema(req(&j, "source_schema", "$")?, "$.source_schema")?;
    let d = dec_schema(req(&j, "target_schema", "$")?, "$.target_schema")?;
    let f = dec_morphism(req(&j, "morphism", "$")?, "$.morphism")?;
    let mut meter = dec_meter(j.get("budget"))?;
    let checked = match check_morphism(&c, &d, &f, &mut meter)? {
        Ok(cm) => cm,
        Err(MapCheck::NotPreserved {
            equation,
            source,
            left,
            right,
        }) => {
            return Ok(J::obj(vec![
                ("op", J::s(&op)),
                ("status", J::s("NotPreserved")),
                ("equation", J::Int(equation as i128)),
                ("source", J::s(&source)),
                ("left", enames(&left)),
                ("right", enames(&right)),
            ]))
        }
        Err(MapCheck::Unfinished { reason }) => return Err(Stop::Unfinished(reason)),
        Err(MapCheck::Preserved { .. }) => return Err(bad("$", "internal")),
    };
    if op == "check" {
        return Ok(J::obj(vec![
            ("op", J::s("check")),
            ("status", J::s("Preserved")),
            ("path_classes", J::s(&checked.path_classes)),
        ]));
    }
    let inst_j = req(&j, "instance", "$")?;
    let inst = dec_instance(inst_j, "$.instance")?;
    let ctx = match j.get("context") {
        None => Context {
            origin: J::s(""),
            morphism: J::s(""),
        },
        Some(x) => {
            obj_fields(x, "$.context", &["origin", "morphism"])?;
            Context {
                origin: req(x, "origin", "$.context")?.clone(),
                morphism: req(x, "morphism", "$.context")?.clone(),
            }
        }
    };
    let body = match op.as_str() {
        "delta" => crate::delta::delta_json(&checked, &inst, &mut meter)?,
        "sigma" => crate::sigma::sigma_json(&checked, &inst, &ctx, &mut meter)?,
        "pi" => crate::pi::pi_json(&checked, &inst, &mut meter)?,
        _ => return Err(bad("$.op", "op must be check, delta, sigma or pi")),
    };
    let J::Obj(mut pairs) = body else {
        return Err(bad("$", "internal"));
    };
    pairs.push(("op".into(), J::s(&op)));
    Ok(J::Obj(pairs))
}

/// Encode an [`MapOutcome`] with a body encoder for the computed case.
pub fn enc_outcome<T>(o: &MapOutcome<T>, enc: impl Fn(&T) -> Vec<(&'static str, J)>) -> J {
    match o {
        MapOutcome::Computed(t) => {
            let mut v = vec![("status", J::s("Computed"))];
            v.extend(enc(t));
            J::obj(v)
        }
        MapOutcome::Unsupported { reason, object } => J::obj(vec![
            ("status", J::s("Unsupported")),
            ("reason", J::s(reason)),
            ("object", J::s(object)),
        ]),
        MapOutcome::Contradicted { kind, detail } => J::obj(vec![
            ("status", J::s("Contradicted")),
            ("kind", J::s(kind)),
            ("detail", J::s(detail)),
        ]),
        MapOutcome::Unfinished { reason } => unfinished(reason),
    }
}

/// Convenience for tests and cross-checks: decode, check, and return the
/// checked morphism or the failing [`MapCheck`].
pub fn admit(
    c: &Schema,
    d: &Schema,
    f: &Morphism,
) -> Result<Result<CheckedMorphism, MapCheck>, Stop> {
    check_morphism(c, d, f, &mut Meter::default())
}

/// Encode a row identity list helper shared by the other modules.
pub fn enc_ids(ids: &[(String, String)]) -> J {
    J::Arr(ids.iter().map(|(r, k)| id_json(r, k)).collect())
}

pub fn path_json(v: &[String]) -> J {
    enames(v)
}
