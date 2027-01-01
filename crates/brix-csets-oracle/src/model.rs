//! Oracle DTOs for F0/F1, their semantic orders and their codec. Written from
//! the contract text; shares nothing with `brix-kb`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use brix_canon::{CanonWriter, Domain};

use crate::json::{canon, parse, sort_set_by_canon, Limits, OErr, J};

pub type Map<T> = BTreeMap<String, T>;
pub type Digest32 = [u8; 32];

// ---------------------------------------------------------------------------
// Sorts, constants, values
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attr {
    Str,
    Int,
    Bool,
    Date,
}

impl Attr {
    fn rank(self) -> u8 {
        match self {
            Attr::Str => 0,
            Attr::Int => 1,
            Attr::Bool => 2,
            Attr::Date => 3,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Attr::Str => "str",
            Attr::Int => "int",
            Attr::Bool => "bool",
            Attr::Date => "date",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sort {
    Key(String),
    Attr(Attr),
}

impl Ord for Sort {
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_sort(self, other)
    }
}

impl PartialOrd for Sort {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// F1: `Key(relation)` before `Attr`; relation names by raw UTF-8; within
/// `Attr`, `Str < Int < Bool < Date`.
pub fn cmp_sort(a: &Sort, b: &Sort) -> Ordering {
    match (a, b) {
        (Sort::Key(x), Sort::Key(y)) => x.as_bytes().cmp(y.as_bytes()),
        (Sort::Key(_), Sort::Attr(_)) => Ordering::Less,
        (Sort::Attr(_), Sort::Key(_)) => Ordering::Greater,
        (Sort::Attr(x), Sort::Attr(y)) => x.rank().cmp(&y.rank()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Const {
    pub sort: Sort,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Null {
    pub sort: Sort,
    pub birth: Digest32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Const(Const),
    Null(Null),
}

impl Value {
    pub fn sort(&self) -> &Sort {
        match self {
            Value::Const(c) => &c.sort,
            Value::Null(n) => &n.sort,
        }
    }
}

/// Independent validation of a constant against its sort. `Err` is the
/// reason text.
pub fn valid_const(c: &Const) -> Result<(), &'static str> {
    match &c.sort {
        Sort::Key(_) | Sort::Attr(Attr::Str) => Ok(()),
        Sort::Attr(Attr::Int) => canonical_i64(&c.text).map(|_| ()),
        Sort::Attr(Attr::Bool) => {
            if c.text == "true" || c.text == "false" {
                Ok(())
            } else {
                Err("bool constant must be `true` or `false`")
            }
        }
        Sort::Attr(Attr::Date) => {
            if valid_date(&c.text) {
                Ok(())
            } else {
                Err("date constant must be a canonical calendar date")
            }
        }
    }
}

/// Canonical decimal i64: optional `-`, no `+`, no leading zeros, no `-0`.
pub fn canonical_i64(t: &str) -> Result<i64, &'static str> {
    let body = t.strip_prefix('-').unwrap_or(t);
    if body.is_empty() || !body.bytes().all(|c| c.is_ascii_digit()) {
        return Err("integer constant must be decimal digits");
    }
    if body.len() > 1 && body.starts_with('0') {
        return Err("integer constant has a leading zero");
    }
    if t.starts_with('-') && body == "0" {
        return Err("integer constant `-0` is not canonical");
    }
    t.parse::<i64>()
        .map_err(|_| "integer constant out of i64 range")
}

/// `YYYY-MM-DD`, ASCII digits, real calendar date, year 0001..=9999.
pub fn valid_date(t: &str) -> bool {
    let b = t.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !(digits(0..4) && digits(5..7) && digits(8..10)) {
        return false;
    }
    let n = |r: std::ops::Range<usize>| t[r].parse::<u32>().unwrap_or(0);
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    y >= 1 && d >= 1 && d <= dim
}

/// Payload order of two constants of one sort: Key and Str by raw UTF-8 bytes,
/// Int by signed numeric value, Bool `false < true`, Date by ISO bytes.
pub fn cmp_const(a: &Const, b: &Const) -> Ordering {
    cmp_sort(&a.sort, &b.sort).then_with(|| match &a.sort {
        Sort::Attr(Attr::Int) => {
            let (x, y) = (a.text.parse::<i64>(), b.text.parse::<i64>());
            match (x, y) {
                (Ok(x), Ok(y)) => x.cmp(&y),
                _ => a.text.as_bytes().cmp(b.text.as_bytes()),
            }
        }
        Sort::Attr(Attr::Bool) => (a.text == "true").cmp(&(b.text == "true")),
        _ => a.text.as_bytes().cmp(b.text.as_bytes()),
    })
}

/// F1 semantic Value order: sort, then constant before null, then payload
/// (constant order, or full 32-byte birth ID).
pub fn cmp_value(a: &Value, b: &Value) -> Ordering {
    cmp_sort(a.sort(), b.sort()).then_with(|| match (a, b) {
        (Value::Const(x), Value::Const(y)) => cmp_const(x, y),
        (Value::Const(_), Value::Null(_)) => Ordering::Less,
        (Value::Null(_), Value::Const(_)) => Ordering::Greater,
        (Value::Null(x), Value::Null(y)) => x.birth.cmp(&y.birth),
    })
}

// ---------------------------------------------------------------------------
// Terms, atoms, tests, patterns
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Term {
    Var(String),
    Const(Const),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Atom {
    pub relation: String,
    pub key: Term,
    pub fields: Map<Term>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Test {
    Eq(Term, Term),
    Ne(Term, Term),
    Lt(Term, Term),
    Le(Term, Term),
    In(Term, Vec<Const>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    pub vars: Map<Sort>,
    pub rows: Map<Atom>,
    pub tests: Vec<Test>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowKey {
    pub relation: String,
    pub key: Value,
}

/// `(relation, key)`: relation by UTF-8, then the key by Value order.
pub fn cmp_rowkey(a: &RowKey, b: &RowKey) -> Ordering {
    a.relation
        .as_bytes()
        .cmp(b.relation.as_bytes())
        .then_with(|| cmp_value(&a.key, &b.key))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymRow {
    pub id: RowKey,
    pub fields: Map<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub rows: Map<RowKey>,
    pub bindings: Map<Value>,
}

/// A Match compares the full `(label, RowKey)` sequence (labels in UTF-8
/// order), then the full `(variable, Value)` sequence.
pub fn cmp_match(a: &Match, b: &Match) -> Ordering {
    let rows = |x: &Match, y: &Match| {
        let (mut i, mut j) = (x.rows.iter(), y.rows.iter());
        loop {
            match (i.next(), j.next()) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some((la, ra)), Some((lb, rb))) => {
                    let o = la
                        .as_bytes()
                        .cmp(lb.as_bytes())
                        .then_with(|| cmp_rowkey(ra, rb));
                    if o != Ordering::Equal {
                        return o;
                    }
                }
            }
        }
    };
    let binds = |x: &Match, y: &Match| {
        let (mut i, mut j) = (x.bindings.iter(), y.bindings.iter());
        loop {
            match (i.next(), j.next()) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some((la, va)), Some((lb, vb))) => {
                    let o = la
                        .as_bytes()
                        .cmp(lb.as_bytes())
                        .then_with(|| cmp_value(va, vb));
                    if o != Ordering::Equal {
                        return o;
                    }
                }
            }
        }
    };
    rows(a, b).then_with(|| binds(a, b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Arbitrary,
    Monic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Require {
    Exists,
    Absent,
    Unique,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub mode: Mode,
    pub require: Require,
    pub seed: Map<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Matches {
    Witness(Match),
    Exhaustive(Vec<Match>),
    NoMatch,
    Ambiguous { first: Match, second: Match },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    Unique,
    Explicit(Digest32),
    ForEach,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub manifest_digest: Digest32,
    pub revision_seq: u64,
    pub revision_digest: Digest32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct At {
    pub pin: Pin,
    pub logical: Digest32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ref {
    pub format: String,
    pub digest: Digest32,
}

/// Opaque-but-validated `Deps` (F6): kept as parsed JSON, validated by
/// [`validate_deps`] against the F6 shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchCert {
    pub view: At,
    pub pattern: Ref,
    pub query: Query,
    pub selection: Selection,
    pub selected: Vec<Match>,
    pub outcome: Matches,
    pub deps: J,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyExpr {
    Term(Term),
    Fresh(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRow {
    pub relation: String,
    pub key: KeyExpr,
    pub fields: Map<Term>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub left: Pattern,
    pub keep: Vec<String>,
    pub set_attrs: Map<Map<Term>>,
    pub add: Map<NewRow>,
    pub preserved_alias_groups: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub relation: String,
    pub key: String,
    pub fields: Map<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule2 {
    pub left: Vec<Row>,
    pub interface: Vec<Row>,
    pub right: Vec<Row>,
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

pub fn hex(d: &Digest32) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn mapj<T>(m: &Map<T>, f: impl Fn(&T) -> J) -> J {
    J::Obj(m.iter().map(|(k, v)| (k.clone(), f(v))).collect())
}

pub fn enc_sort(s: &Sort) -> J {
    match s {
        Sort::Key(r) => J::kind("key", vec![("relation", J::s(r))]),
        Sort::Attr(a) => J::kind("attr", vec![("ty", J::s(a.name()))]),
    }
}

pub fn enc_const(c: &Const) -> J {
    J::obj(vec![("sort", enc_sort(&c.sort)), ("text", J::s(&c.text))])
}

pub fn enc_value(v: &Value) -> J {
    match v {
        Value::Const(c) => J::kind("const", vec![("value", enc_const(c))]),
        Value::Null(n) => J::kind(
            "null",
            vec![(
                "value",
                J::obj(vec![
                    ("sort", enc_sort(&n.sort)),
                    ("birth", J::Str(hex(&n.birth))),
                ]),
            )],
        ),
    }
}

pub fn enc_term(t: &Term) -> J {
    match t {
        Term::Var(v) => J::kind("var", vec![("value", J::s(v))]),
        Term::Const(c) => J::kind("const", vec![("value", enc_const(c))]),
    }
}

pub fn enc_atom(a: &Atom) -> J {
    J::obj(vec![
        ("relation", J::s(&a.relation)),
        ("key", enc_term(&a.key)),
        ("fields", mapj(&a.fields, enc_term)),
    ])
}

pub fn enc_test(t: &Test) -> J {
    let two =
        |k: &str, a: &Term, b: &Term| J::kind(k, vec![("a", enc_term(a)), ("b", enc_term(b))]);
    match t {
        Test::Eq(a, b) => two("eq", a, b),
        Test::Ne(a, b) => two("ne", a, b),
        Test::Lt(a, b) => two("lt", a, b),
        Test::Le(a, b) => two("le", a, b),
        Test::In(a, cs) => J::kind(
            "in",
            vec![
                ("a", enc_term(a)),
                (
                    "choices",
                    J::Arr(sort_set_by_canon(cs.iter().map(enc_const).collect())),
                ),
            ],
        ),
    }
}

pub fn enc_pattern(p: &Pattern) -> J {
    J::obj(vec![
        ("vars", mapj(&p.vars, enc_sort)),
        ("rows", mapj(&p.rows, enc_atom)),
        (
            "tests",
            J::Arr(sort_set_by_canon(p.tests.iter().map(enc_test).collect())),
        ),
    ])
}

pub fn enc_rowkey(r: &RowKey) -> J {
    J::obj(vec![
        ("relation", J::s(&r.relation)),
        ("key", enc_value(&r.key)),
    ])
}

pub fn enc_symrow(r: &SymRow) -> J {
    J::obj(vec![
        ("id", enc_rowkey(&r.id)),
        ("fields", mapj(&r.fields, enc_value)),
    ])
}

pub fn enc_match(m: &Match) -> J {
    J::obj(vec![
        ("rows", mapj(&m.rows, enc_rowkey)),
        ("bindings", mapj(&m.bindings, enc_value)),
    ])
}

pub fn enc_query(q: &Query) -> J {
    J::obj(vec![
        (
            "mode",
            J::s(match q.mode {
                Mode::Arbitrary => "arbitrary",
                Mode::Monic => "monic",
            }),
        ),
        (
            "require",
            J::s(match q.require {
                Require::Exists => "exists",
                Require::Absent => "absent",
                Require::Unique => "unique",
                Require::All => "all",
            }),
        ),
        ("seed", mapj(&q.seed, enc_value)),
    ])
}

pub fn enc_matches(m: &Matches) -> J {
    match m {
        Matches::Witness(x) => J::kind("witness", vec![("value", enc_match(x))]),
        Matches::Exhaustive(v) => J::kind(
            "exhaustive",
            vec![("value", J::Arr(v.iter().map(enc_match).collect()))],
        ),
        Matches::NoMatch => J::kind("no_match", vec![]),
        Matches::Ambiguous { first, second } => J::kind(
            "ambiguous",
            vec![("first", enc_match(first)), ("second", enc_match(second))],
        ),
    }
}

/// `Run::Finished(outcome)` wrapper.
pub fn enc_finished(v: J) -> J {
    J::kind("finished", vec![("value", v)])
}

pub fn enc_selection(s: &Selection) -> J {
    match s {
        Selection::Unique => J::kind("unique", vec![]),
        Selection::Explicit(d) => J::kind("explicit", vec![("value", J::Str(hex(d)))]),
        Selection::ForEach => J::kind("for_each", vec![]),
    }
}

pub fn enc_pin(p: &Pin) -> J {
    J::obj(vec![
        ("manifest_digest", J::Str(hex(&p.manifest_digest))),
        ("revision_seq", J::Int(i128::from(p.revision_seq))),
        ("revision_digest", J::Str(hex(&p.revision_digest))),
    ])
}

pub fn enc_at(a: &At) -> J {
    J::obj(vec![
        ("pin", enc_pin(&a.pin)),
        ("logical", J::Str(hex(&a.logical))),
    ])
}

pub fn enc_ref(r: &Ref) -> J {
    J::obj(vec![
        ("format", J::s(&r.format)),
        ("digest", J::Str(hex(&r.digest))),
    ])
}

pub fn enc_match_cert(c: &MatchCert) -> J {
    J::obj(vec![
        ("view", enc_at(&c.view)),
        ("pattern", enc_ref(&c.pattern)),
        ("query", enc_query(&c.query)),
        ("selection", enc_selection(&c.selection)),
        (
            "selected",
            J::Arr(c.selected.iter().map(enc_match).collect()),
        ),
        ("outcome", enc_matches(&c.outcome)),
        ("deps", c.deps.clone()),
    ])
}

fn enc_keyexpr(k: &KeyExpr) -> J {
    match k {
        KeyExpr::Term(t) => J::kind("term", vec![("value", enc_term(t))]),
        KeyExpr::Fresh(slot) => J::kind("fresh", vec![("slot", J::s(slot))]),
    }
}

fn enc_newrow(n: &NewRow) -> J {
    J::obj(vec![
        ("relation", J::s(&n.relation)),
        ("key", enc_keyexpr(&n.key)),
        ("fields", mapj(&n.fields, enc_term)),
    ])
}

fn enc_string_set(v: &[String]) -> J {
    J::Arr(sort_set_by_canon(v.iter().map(|s| J::s(s)).collect()))
}

pub fn enc_template(t: &Template) -> J {
    let groups: Vec<J> = t
        .preserved_alias_groups
        .iter()
        .map(|g| enc_string_set(g))
        .collect();
    J::obj(vec![
        ("left", enc_pattern(&t.left)),
        ("keep", enc_string_set(&t.keep)),
        ("set_attrs", mapj(&t.set_attrs, |m| mapj(m, enc_term))),
        ("add", mapj(&t.add, enc_newrow)),
        // The outer list is itself a set of groups, in canonical byte order
        // (duplicates are an admission error, so they are kept here).
        ("preserved_alias_groups", {
            let mut keyed: Vec<(Vec<u8>, J)> = groups.into_iter().map(|j| (canon(&j), j)).collect();
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            J::Arr(keyed.into_iter().map(|(_, j)| j).collect())
        }),
    ])
}

fn enc_row(r: &Row) -> J {
    J::obj(vec![
        (
            "id",
            J::obj(vec![("relation", J::s(&r.relation)), ("key", J::s(&r.key))]),
        ),
        ("fields", mapj(&r.fields, |s| J::s(s))),
    ])
}

fn sorted_rows(rows: &[Row]) -> Vec<&Row> {
    let mut v: Vec<&Row> = rows.iter().collect();
    v.sort_by(|a, b| {
        a.relation
            .as_bytes()
            .cmp(b.relation.as_bytes())
            .then_with(|| a.key.as_bytes().cmp(b.key.as_bytes()))
    });
    v
}

pub fn enc_rule2(r: &Rule2) -> J {
    let side = |rows: &[Row]| J::Arr(sorted_rows(rows).into_iter().map(enc_row).collect());
    J::obj(vec![
        ("left", side(&r.left)),
        ("interface", side(&r.interface)),
        ("right", side(&r.right)),
    ])
}

// ---------------------------------------------------------------------------
// Doc identity
// ---------------------------------------------------------------------------

/// Canonical bytes of `Doc{format, body}`.
pub fn doc_bytes(format: &str, body: &J) -> Vec<u8> {
    canon(&J::obj(vec![
        ("format", J::s(format)),
        ("body", body.clone()),
    ]))
}

/// `write_tag(format)`, then `write_bytes(canonical_json(Doc))`, digested in
/// `Domain::Value`.
pub fn doc_digest(format: &str, body: &J) -> Digest32 {
    let bytes = doc_bytes(format, body);
    let mut w = CanonWriter::new();
    w.write_tag(format);
    w.write_bytes(&bytes);
    *w.digest(Domain::Value).as_bytes()
}

pub const F_PATTERN: &str = "brix.world.pattern@1";
pub const F_TEMPLATE: &str = "brix.world.template@1";
pub const F_MATCH_CERT: &str = "brix.world.match-cert@1";
pub const F_MATCH: &str = "brix.world.match@1";
pub const F_RULE2: &str = "brix.world.rule@2";
pub const F_FRESH: &str = "brix.world.template-fresh-key@1";

/// Fresh key: lowercase hex Doc digest of
/// `{"base":Pin,"binding":Match,"relation":String,"slot":String,"template":D}`.
pub fn fresh_key(
    base: &Pin,
    binding: &Match,
    relation: &str,
    slot: &str,
    template: &Digest32,
) -> String {
    let body = J::obj(vec![
        ("base", enc_pin(base)),
        ("binding", enc_match(binding)),
        ("relation", J::s(relation)),
        ("slot", J::s(slot)),
        ("template", J::Str(hex(template))),
    ]);
    hex(&doc_digest(F_FRESH, &body))
}

// ---------------------------------------------------------------------------
// Decoding (strict)
// ---------------------------------------------------------------------------

pub(crate) fn child(path: &str, k: &str) -> String {
    format!("{path}.{k}")
}

/// Require an object with exactly `keys`; return values in `keys` order.
pub(crate) fn exact<'a>(j: &'a J, path: &str, keys: &[&str]) -> Result<Vec<&'a J>, OErr> {
    let J::Obj(m) = j else {
        return Err(OErr::new(path, "expected an object"));
    };
    for (k, _) in m {
        if !keys.contains(&k.as_str()) {
            return Err(OErr::new(child(path, k), "unknown field"));
        }
    }
    keys.iter()
        .map(|k| {
            j.get(k)
                .ok_or_else(|| OErr::new(child(path, k), "missing field"))
        })
        .collect()
}

pub(crate) fn string(j: &J, path: &str) -> Result<String, OErr> {
    match j {
        J::Str(s) => Ok(s.clone()),
        _ => Err(OErr::new(path, "expected a string")),
    }
}

fn array<'a>(j: &'a J, path: &str) -> Result<&'a [J], OErr> {
    match j {
        J::Arr(a) => Ok(a),
        _ => Err(OErr::new(path, "expected an array")),
    }
}

pub(crate) fn digest(j: &J, path: &str) -> Result<Digest32, OErr> {
    let s = string(j, path)?;
    let b = s.as_bytes();
    if b.len() != 64 {
        return Err(OErr::new(
            path,
            "digest must be 64 lowercase hex characters",
        ));
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        let nib = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        match (nib(b[2 * i]), nib(b[2 * i + 1])) {
            (Some(h), Some(l)) => *o = h * 16 + l,
            _ => {
                return Err(OErr::new(
                    path,
                    "digest must be 64 lowercase hex characters",
                ))
            }
        }
    }
    Ok(out)
}

pub(crate) fn map_of<T>(
    j: &J,
    path: &str,
    f: impl Fn(&J, &str) -> Result<T, OErr>,
) -> Result<Map<T>, OErr> {
    let J::Obj(m) = j else {
        return Err(OErr::new(path, "expected an object"));
    };
    let mut out = Map::new();
    for (k, v) in m {
        out.insert(k.clone(), f(v, &child(path, k))?);
    }
    Ok(out)
}

/// `{"kind":k, ...}` split into the kind and the object itself.
fn kind_of<'a>(j: &'a J, path: &str) -> Result<&'a str, OErr> {
    match j.get("kind") {
        Some(J::Str(s)) => Ok(s.as_str()),
        Some(_) => Err(OErr::new(child(path, "kind"), "kind must be a string")),
        None => Err(OErr::new(child(path, "kind"), "missing tag")),
    }
}

/// Variant body with exactly `kind` plus `extra`.
fn variant<'a>(j: &'a J, path: &str, extra: &[&str]) -> Result<Vec<&'a J>, OErr> {
    let mut keys = vec!["kind"];
    keys.extend_from_slice(extra);
    let all = exact(j, path, &keys)?;
    Ok(all[1..].to_vec())
}

pub fn dec_sort(j: &J, path: &str) -> Result<Sort, OErr> {
    match kind_of(j, path)? {
        "key" => Ok(Sort::Key(string(
            variant(j, path, &["relation"])?[0],
            &child(path, "relation"),
        )?)),
        "attr" => {
            let p = child(path, "ty");
            match string(variant(j, path, &["ty"])?[0], &p)?.as_str() {
                "str" => Ok(Sort::Attr(Attr::Str)),
                "int" => Ok(Sort::Attr(Attr::Int)),
                "bool" => Ok(Sort::Attr(Attr::Bool)),
                "date" => Ok(Sort::Attr(Attr::Date)),
                _ => Err(OErr::new(p, "unknown attribute type")),
            }
        }
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

pub fn dec_const(j: &J, path: &str) -> Result<Const, OErr> {
    let v = exact(j, path, &["sort", "text"])?;
    let c = Const {
        sort: dec_sort(v[0], &child(path, "sort"))?,
        text: string(v[1], &child(path, "text"))?,
    };
    valid_const(&c).map_err(|r| OErr::new(child(path, "text"), r))?;
    Ok(c)
}

pub fn dec_value(j: &J, path: &str) -> Result<Value, OErr> {
    match kind_of(j, path)? {
        "const" => Ok(Value::Const(dec_const(
            variant(j, path, &["value"])?[0],
            &child(path, "value"),
        )?)),
        "null" => {
            let vp = child(path, "value");
            let inner = variant(j, path, &["value"])?[0];
            let v = exact(inner, &vp, &["sort", "birth"])?;
            Ok(Value::Null(Null {
                sort: dec_sort(v[0], &child(&vp, "sort"))?,
                birth: digest(v[1], &child(&vp, "birth"))?,
            }))
        }
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

pub fn dec_term(j: &J, path: &str) -> Result<Term, OErr> {
    match kind_of(j, path)? {
        "var" => Ok(Term::Var(string(
            variant(j, path, &["value"])?[0],
            &child(path, "value"),
        )?)),
        "const" => Ok(Term::Const(dec_const(
            variant(j, path, &["value"])?[0],
            &child(path, "value"),
        )?)),
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

fn dec_atom(j: &J, path: &str) -> Result<Atom, OErr> {
    let v = exact(j, path, &["relation", "key", "fields"])?;
    Ok(Atom {
        relation: string(v[0], &child(path, "relation"))?,
        key: dec_term(v[1], &child(path, "key"))?,
        fields: map_of(v[2], &child(path, "fields"), dec_term)?,
    })
}

fn dec_test(j: &J, path: &str) -> Result<Test, OErr> {
    let k = kind_of(j, path)?;
    match k {
        "eq" | "ne" | "lt" | "le" => {
            let v = variant(j, path, &["a", "b"])?;
            let a = dec_term(v[0], &child(path, "a"))?;
            let b = dec_term(v[1], &child(path, "b"))?;
            Ok(match k {
                "eq" => Test::Eq(a, b),
                "ne" => Test::Ne(a, b),
                "lt" => Test::Lt(a, b),
                _ => Test::Le(a, b),
            })
        }
        "in" => {
            let v = variant(j, path, &["a", "choices"])?;
            let cp = child(path, "choices");
            let mut cs: Vec<Const> = Vec::new();
            for (i, c) in array(v[1], &cp)?.iter().enumerate() {
                let c = dec_const(c, &format!("{cp}[{i}]"))?;
                if cs.contains(&c) {
                    return Err(OErr::new(format!("{cp}[{i}]"), "duplicate set member"));
                }
                cs.push(c);
            }
            Ok(Test::In(dec_term(v[0], &child(path, "a"))?, cs))
        }
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

/// Decode a set array: members decoded, duplicates (by canonical re-encoding)
/// rejected, original order preserved (order normalization is the caller's
/// admission concern; see [`decode_canonical_bytes`]).
fn dec_set<T>(
    j: &J,
    path: &str,
    f: impl Fn(&J, &str) -> Result<T, OErr>,
    enc: impl Fn(&T) -> J,
) -> Result<Vec<T>, OErr> {
    let mut out: Vec<T> = Vec::new();
    let mut seen: Vec<Vec<u8>> = Vec::new();
    for (i, x) in array(j, path)?.iter().enumerate() {
        let p = format!("{path}[{i}]");
        let t = f(x, &p)?;
        let bytes = canon(&enc(&t));
        if seen.contains(&bytes) {
            return Err(OErr::new(p, "duplicate set member"));
        }
        seen.push(bytes);
        out.push(t);
    }
    Ok(out)
}

pub fn dec_pattern(j: &J, path: &str) -> Result<Pattern, OErr> {
    let v = exact(j, path, &["vars", "rows", "tests"])?;
    Ok(Pattern {
        vars: map_of(v[0], &child(path, "vars"), dec_sort)?,
        rows: map_of(v[1], &child(path, "rows"), dec_atom)?,
        tests: dec_set(v[2], &child(path, "tests"), dec_test, enc_test)?,
    })
}

pub fn dec_rowkey(j: &J, path: &str) -> Result<RowKey, OErr> {
    let v = exact(j, path, &["relation", "key"])?;
    Ok(RowKey {
        relation: string(v[0], &child(path, "relation"))?,
        key: dec_value(v[1], &child(path, "key"))?,
    })
}

pub fn dec_symrow(j: &J, path: &str) -> Result<SymRow, OErr> {
    let v = exact(j, path, &["id", "fields"])?;
    Ok(SymRow {
        id: dec_rowkey(v[0], &child(path, "id"))?,
        fields: map_of(v[1], &child(path, "fields"), dec_value)?,
    })
}

pub fn dec_match(j: &J, path: &str) -> Result<Match, OErr> {
    let v = exact(j, path, &["rows", "bindings"])?;
    Ok(Match {
        rows: map_of(v[0], &child(path, "rows"), dec_rowkey)?,
        bindings: map_of(v[1], &child(path, "bindings"), dec_value)?,
    })
}

pub fn dec_query(j: &J, path: &str) -> Result<Query, OErr> {
    let v = exact(j, path, &["mode", "require", "seed"])?;
    let mode = match string(v[0], &child(path, "mode"))?.as_str() {
        "arbitrary" => Mode::Arbitrary,
        "monic" => Mode::Monic,
        _ => return Err(OErr::new(child(path, "mode"), "unknown mode")),
    };
    let require = match string(v[1], &child(path, "require"))?.as_str() {
        "exists" => Require::Exists,
        "absent" => Require::Absent,
        "unique" => Require::Unique,
        "all" => Require::All,
        _ => return Err(OErr::new(child(path, "require"), "unknown requirement")),
    };
    Ok(Query {
        mode,
        require,
        seed: map_of(v[2], &child(path, "seed"), dec_value)?,
    })
}

pub fn dec_matches(j: &J, path: &str) -> Result<Matches, OErr> {
    match kind_of(j, path)? {
        "witness" => Ok(Matches::Witness(dec_match(
            variant(j, path, &["value"])?[0],
            &child(path, "value"),
        )?)),
        "exhaustive" => {
            let vp = child(path, "value");
            let mut out = Vec::new();
            for (i, m) in array(variant(j, path, &["value"])?[0], &vp)?
                .iter()
                .enumerate()
            {
                out.push(dec_match(m, &format!("{vp}[{i}]"))?);
            }
            Ok(Matches::Exhaustive(out))
        }
        "no_match" => {
            variant(j, path, &[])?;
            Ok(Matches::NoMatch)
        }
        "ambiguous" => {
            let v = variant(j, path, &["first", "second"])?;
            Ok(Matches::Ambiguous {
                first: dec_match(v[0], &child(path, "first"))?,
                second: dec_match(v[1], &child(path, "second"))?,
            })
        }
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

pub fn dec_selection(j: &J, path: &str) -> Result<Selection, OErr> {
    match kind_of(j, path)? {
        "unique" => {
            variant(j, path, &[])?;
            Ok(Selection::Unique)
        }
        "for_each" => {
            variant(j, path, &[])?;
            Ok(Selection::ForEach)
        }
        "explicit" => Ok(Selection::Explicit(digest(
            variant(j, path, &["value"])?[0],
            &child(path, "value"),
        )?)),
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

fn u64_of(j: &J, path: &str) -> Result<u64, OErr> {
    match j {
        J::Int(n) if *n >= 0 && *n <= i128::from(u64::MAX) => Ok(*n as u64),
        _ => Err(OErr::new(path, "expected an unsigned integer")),
    }
}

pub fn dec_pin(j: &J, path: &str) -> Result<Pin, OErr> {
    let v = exact(
        j,
        path,
        &["manifest_digest", "revision_seq", "revision_digest"],
    )?;
    Ok(Pin {
        manifest_digest: digest(v[0], &child(path, "manifest_digest"))?,
        revision_seq: u64_of(v[1], &child(path, "revision_seq"))?,
        revision_digest: digest(v[2], &child(path, "revision_digest"))?,
    })
}

pub fn dec_at(j: &J, path: &str) -> Result<At, OErr> {
    let v = exact(j, path, &["pin", "logical"])?;
    Ok(At {
        pin: dec_pin(v[0], &child(path, "pin"))?,
        logical: digest(v[1], &child(path, "logical"))?,
    })
}

pub fn dec_ref(j: &J, path: &str) -> Result<Ref, OErr> {
    let v = exact(j, path, &["format", "digest"])?;
    Ok(Ref {
        format: string(v[0], &child(path, "format"))?,
        digest: digest(v[1], &child(path, "digest"))?,
    })
}

/// Validate the F6 `Deps` shape:
/// `{subject, loci, extractor, rows, scans, idents, gaps, complete}`.
fn decode_deps(j: &J, path: &str) -> Result<J, OErr> {
    let v = exact(
        j,
        path,
        &[
            "subject",
            "loci",
            "extractor",
            "rows",
            "scans",
            "idents",
            "gaps",
            "complete",
        ],
    )?;
    digest(v[0], &child(path, "subject"))?;
    for (i, l) in array(v[1], &child(path, "loci"))?.iter().enumerate() {
        validate_locus(l, &format!("{}[{i}]", child(path, "loci")))?;
    }
    dec_ref(v[2], &child(path, "extractor"))?;
    for (i, r) in array(v[3], &child(path, "rows"))?.iter().enumerate() {
        let p = format!("{}[{i}]", child(path, "rows"));
        let rv = exact(r, &p, &["locus", "row"])?;
        validate_locus(rv[0], &child(&p, "locus"))?;
        let idv = exact(rv[1], &child(&p, "row"), &["relation", "key"])?;
        string(idv[0], &child(&child(&p, "row"), "relation"))?;
        string(idv[1], &child(&child(&p, "row"), "key"))?;
    }
    for (i, s) in array(v[4], &child(path, "scans"))?.iter().enumerate() {
        let p = format!("{}[{i}]", child(path, "scans"));
        let sv = exact(s, &p, &["locus", "extent", "mode"])?;
        validate_locus(sv[0], &child(&p, "locus"))?;
        match kind_of(sv[1], &child(&p, "extent"))? {
            "all" => {
                let fields = variant(sv[1], &child(&p, "extent"), &["relation"])?;
                string(fields[0], &child(&child(&p, "extent"), "relation"))?;
            }
            "incoming" => {
                let fields = variant(sv[1], &child(&p, "extent"), &["relation", "arrow", "key"])?;
                for (value, name) in fields.iter().zip(["relation", "arrow", "key"]) {
                    string(value, &child(&child(&p, "extent"), name))?;
                }
            }
            _ => {
                return Err(OErr::new(
                    child(&child(&p, "extent"), "kind"),
                    "unknown tag",
                ))
            }
        }
        match string(sv[2], &child(&p, "mode"))?.as_str() {
            "positive" | "negative" | "aggregate" => {}
            _ => return Err(OErr::new(child(&p, "mode"), "unknown read mode")),
        }
    }
    for (i, d) in array(v[5], &child(path, "idents"))?.iter().enumerate() {
        let p = format!("{}[{i}]", child(path, "idents"));
        let dv = exact(d, &p, &["dimension", "name", "value"])?;
        string(dv[0], &child(&p, "dimension"))?;
        string(dv[1], &child(&p, "name"))?;
        digest(dv[2], &child(&p, "value"))?;
    }
    for (i, g) in array(v[6], &child(path, "gaps"))?.iter().enumerate() {
        string(g, &format!("{}[{i}]", child(path, "gaps")))?;
    }
    if !matches!(v[7], J::Bool(_)) {
        return Err(OErr::new(child(path, "complete"), "expected a boolean"));
    }
    // Preserve the independently parsed values, normalizing the five F6
    // sets only after their elements have been checked. Admission may
    // permute them, but duplicate members are never a valid encoding.
    let mut normalized = j.clone();
    if let J::Obj(fields) = &mut normalized {
        for (name, value) in fields {
            if let J::Arr(values) = value {
                let n = values.len();
                *values = sort_set_by_canon(std::mem::take(values));
                if values.len() != n {
                    return Err(OErr::new(child(path, name), "duplicate set member"));
                }
            }
        }
    }
    Ok(normalized)
}

pub fn validate_deps(j: &J, path: &str) -> Result<(), OErr> {
    decode_deps(j, path).map(|_| ())
}

fn validate_locus(j: &J, path: &str) -> Result<(), OErr> {
    let v = exact(j, path, &["side", "at"])?;
    match string(v[0], &child(path, "side"))?.as_str() {
        "source" | "parent" | "site_before" | "site_after" | "result" | "world" => {}
        _ => return Err(OErr::new(child(path, "side"), "unknown read side")),
    }
    let ap = child(path, "at");
    match kind_of(v[1], &ap)? {
        "published" => {
            let x = variant(v[1], &ap, &["value"])?;
            dec_pin(x[0], &child(&ap, "value")).map(|_| ())
        }
        "candidate" => {
            let x = variant(v[1], &ap, &["parent", "logical", "step"])?;
            dec_pin(x[0], &child(&ap, "parent"))?;
            digest(x[1], &child(&ap, "logical"))?;
            match x[2] {
                J::Null => Ok(()),
                other => {
                    let n = u64_of(other, &child(&ap, "step"))?;
                    u32::try_from(n)
                        .map(|_| ())
                        .map_err(|_| OErr::new(child(&ap, "step"), "step exceeds u32"))
                }
            }
        }
        "simulated" => {
            let x = variant(v[1], &ap, &["base", "unit", "step", "logical"])?;
            dec_pin(x[0], &child(&ap, "base"))?;
            u32::try_from(u64_of(x[1], &child(&ap, "unit"))?)
                .map_err(|_| OErr::new(child(&ap, "unit"), "unit exceeds u32"))?;
            match x[2] {
                J::Null => {}
                other => {
                    u32::try_from(u64_of(other, &child(&ap, "step"))?)
                        .map_err(|_| OErr::new(child(&ap, "step"), "step exceeds u32"))?;
                }
            }
            digest(x[3], &child(&ap, "logical")).map(|_| ())
        }
        _ => Err(OErr::new(child(&ap, "kind"), "unknown tag")),
    }
}

pub fn dec_match_cert(j: &J, path: &str) -> Result<MatchCert, OErr> {
    let v = exact(
        j,
        path,
        &[
            "view",
            "pattern",
            "query",
            "selection",
            "selected",
            "outcome",
            "deps",
        ],
    )?;
    let deps = decode_deps(v[6], &child(path, "deps"))?;
    let sp = child(path, "selected");
    let mut selected = Vec::new();
    for (i, m) in array(v[4], &sp)?.iter().enumerate() {
        selected.push(dec_match(m, &format!("{sp}[{i}]"))?);
    }
    Ok(MatchCert {
        view: dec_at(v[0], &child(path, "view"))?,
        pattern: dec_ref(v[1], &child(path, "pattern"))?,
        query: dec_query(v[2], &child(path, "query"))?,
        selection: dec_selection(v[3], &child(path, "selection"))?,
        selected,
        outcome: dec_matches(v[5], &child(path, "outcome"))?,
        deps,
    })
}

fn dec_keyexpr(j: &J, path: &str) -> Result<KeyExpr, OErr> {
    match kind_of(j, path)? {
        "term" => Ok(KeyExpr::Term(dec_term(
            variant(j, path, &["value"])?[0],
            &child(path, "value"),
        )?)),
        "fresh" => Ok(KeyExpr::Fresh(string(
            variant(j, path, &["slot"])?[0],
            &child(path, "slot"),
        )?)),
        _ => Err(OErr::new(child(path, "kind"), "unknown tag")),
    }
}

fn dec_newrow(j: &J, path: &str) -> Result<NewRow, OErr> {
    let v = exact(j, path, &["relation", "key", "fields"])?;
    Ok(NewRow {
        relation: string(v[0], &child(path, "relation"))?,
        key: dec_keyexpr(v[1], &child(path, "key"))?,
        fields: map_of(v[2], &child(path, "fields"), dec_term)?,
    })
}

fn dec_string_set(j: &J, path: &str) -> Result<Vec<String>, OErr> {
    dec_set(j, path, string, |s| J::s(s))
}

pub fn dec_template(j: &J, path: &str) -> Result<Template, OErr> {
    let v = exact(
        j,
        path,
        &["left", "keep", "set_attrs", "add", "preserved_alias_groups"],
    )?;
    let gp = child(path, "preserved_alias_groups");
    let groups = dec_set(v[4], &gp, dec_string_set, |group| enc_string_set(group))?;
    Ok(Template {
        left: dec_pattern(v[0], &child(path, "left"))?,
        keep: dec_string_set(v[1], &child(path, "keep"))?,
        set_attrs: map_of(v[2], &child(path, "set_attrs"), |m, p| {
            map_of(m, p, dec_term)
        })?,
        add: map_of(v[3], &child(path, "add"), dec_newrow)?,
        preserved_alias_groups: groups,
    })
}

fn dec_row(j: &J, path: &str) -> Result<Row, OErr> {
    let v = exact(j, path, &["id", "fields"])?;
    let ip = child(path, "id");
    let id = exact(v[0], &ip, &["relation", "key"])?;
    Ok(Row {
        relation: string(id[0], &child(&ip, "relation"))?,
        key: string(id[1], &child(&ip, "key"))?,
        fields: map_of(v[1], &child(path, "fields"), string)?,
    })
}

pub fn dec_rule2(j: &J, path: &str) -> Result<Rule2, OErr> {
    let v = exact(j, path, &["left", "interface", "right"])?;
    let side = |x: &J, p: &str| -> Result<Vec<Row>, OErr> {
        let mut rows: Vec<Row> = Vec::new();
        for (i, r) in array(x, p)?.iter().enumerate() {
            let row = dec_row(r, &format!("{p}[{i}]"))?;
            if rows
                .iter()
                .any(|o| o.relation == row.relation && o.key == row.key)
            {
                return Err(OErr::new(format!("{p}[{i}]"), "duplicate row id"));
            }
            rows.push(row);
        }
        Ok(rows)
    };
    Ok(Rule2 {
        left: side(v[0], &child(path, "left"))?,
        interface: side(v[1], &child(path, "interface"))?,
        right: side(v[2], &child(path, "right"))?,
    })
}

// ---------------------------------------------------------------------------
// F3 obligations and conflicts
// ---------------------------------------------------------------------------

/// A published row identity (`Id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Id {
    pub relation: String,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerId {
    pub constraint: Digest32,
    pub binding: Map<Value>,
    pub source: Option<Pin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    Frame {
        pin: Pin,
        row: Id,
    },
    Trigger(TriggerId),
    KeyFd {
        relation: String,
        field: String,
    },
    Equation {
        schema: Digest32,
        equation: Digest32,
    },
    Prior {
        event: u64,
    },
    SourceObligation {
        obligation: Ref,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bind {
    pub null: Null,
    pub value: Const,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    pub pin: Pin,
    pub id: Id,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictScope {
    OriginalGoal,
    UnderInputs {
        goal: Ref,
        target: Pin,
        bindings: Vec<Bind>,
        adoptions: Vec<Ref>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub cause: Cause,
    pub trigger: Option<TriggerId>,
    pub a: Const,
    pub b: Const,
    pub origins: Vec<Cause>,
    /// A set: any order here, canonical order on the wire.
    pub events: Vec<u64>,
    /// A set, as `events`.
    pub support: Vec<SourceRow>,
    pub scope: ConflictScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub exists: Map<Sort>,
    pub rows: Map<Atom>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Authorization,
    Integrity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obligation {
    Tgd(TriggerId),
    Unify {
        cause: Cause,
        a: Value,
        b: Value,
    },
    Egd(Box<Conflict>),
    Denial(TriggerId),
    Frame(SourceRow),
    Dangling {
        row: RowKey,
        field: String,
        target: RowKey,
    },
    Retire(Id),
    Successor {
        old: SourceRow,
        required: Head,
    },
    Binding {
        null: Null,
        uses: Vec<RowKey>,
    },
    ForeignEdit(Id),
    Gate {
        name: String,
        subject: Option<Id>,
        role: Role,
    },
    Premise {
        name: String,
        scope: String,
    },
    /// `rows` is a set ordered by `(relation, key)` on the wire.
    Unit {
        reason: String,
        rows: Vec<Id>,
    },
    FutureParent {
        template: Ref,
        prerequisite_steps: Vec<Digest32>,
        slot: String,
    },
}

fn opt<T>(o: &Option<T>, f: impl Fn(&T) -> J) -> J {
    o.as_ref().map_or(J::Null, f)
}

fn list<T>(v: &[T], f: impl Fn(&T) -> J) -> J {
    J::Arr(v.iter().map(f).collect())
}

/// `Set<T>` other than `Id`/`RowKey`: canonical member bytes order the set.
fn byte_set<T>(v: &[T], f: impl Fn(&T) -> J) -> J {
    J::Arr(sort_set_by_canon(v.iter().map(f).collect()))
}

fn enc_digest(d: &Digest32) -> J {
    J::Str(hex(d))
}

pub fn enc_id(i: &Id) -> J {
    J::obj(vec![("relation", J::s(&i.relation)), ("key", J::s(&i.key))])
}

fn enc_null(n: &Null) -> J {
    J::obj(vec![
        ("sort", enc_sort(&n.sort)),
        ("birth", enc_digest(&n.birth)),
    ])
}

pub fn enc_trigger_id(t: &TriggerId) -> J {
    J::obj(vec![
        ("constraint", enc_digest(&t.constraint)),
        ("binding", mapj(&t.binding, enc_value)),
        ("source", opt(&t.source, enc_pin)),
    ])
}

pub fn enc_cause(c: &Cause) -> J {
    match c {
        Cause::Frame { pin, row } => {
            J::kind("frame", vec![("pin", enc_pin(pin)), ("row", enc_id(row))])
        }
        Cause::Trigger(t) => J::kind("trigger", vec![("value", enc_trigger_id(t))]),
        Cause::KeyFd { relation, field } => J::kind(
            "key_fd",
            vec![("relation", J::s(relation)), ("field", J::s(field))],
        ),
        Cause::Equation { schema, equation } => J::kind(
            "equation",
            vec![
                ("schema", enc_digest(schema)),
                ("equation", enc_digest(equation)),
            ],
        ),
        Cause::Prior { event } => J::kind("prior", vec![("event", J::Int(i128::from(*event)))]),
        Cause::SourceObligation { obligation } => J::kind(
            "source_obligation",
            vec![("obligation", enc_ref(obligation))],
        ),
    }
}

pub fn enc_bind(b: &Bind) -> J {
    J::obj(vec![
        ("null", enc_null(&b.null)),
        ("value", enc_const(&b.value)),
    ])
}

pub fn enc_source_row(r: &SourceRow) -> J {
    J::obj(vec![("pin", enc_pin(&r.pin)), ("id", enc_id(&r.id))])
}

pub fn enc_conflict_scope(s: &ConflictScope) -> J {
    match s {
        ConflictScope::OriginalGoal => J::kind("original_goal", vec![]),
        ConflictScope::UnderInputs {
            goal,
            target,
            bindings,
            adoptions,
        } => J::kind(
            "under_inputs",
            vec![
                ("goal", enc_ref(goal)),
                ("target", enc_pin(target)),
                ("bindings", list(bindings, enc_bind)),
                ("adoptions", list(adoptions, enc_ref)),
            ],
        ),
    }
}

pub fn enc_conflict(c: &Conflict) -> J {
    J::obj(vec![
        ("cause", enc_cause(&c.cause)),
        ("trigger", opt(&c.trigger, enc_trigger_id)),
        ("a", enc_const(&c.a)),
        ("b", enc_const(&c.b)),
        ("origins", list(&c.origins, enc_cause)),
        ("events", byte_set(&c.events, |e| J::Int(i128::from(*e)))),
        ("support", byte_set(&c.support, enc_source_row)),
        ("scope", enc_conflict_scope(&c.scope)),
    ])
}

pub fn enc_head(h: &Head) -> J {
    J::obj(vec![
        ("exists", mapj(&h.exists, enc_sort)),
        ("rows", mapj(&h.rows, enc_atom)),
    ])
}

fn enc_id_set(rows: &[Id]) -> J {
    let mut sorted: Vec<&Id> = rows.iter().collect();
    sorted.sort_by(|a, b| {
        (a.relation.as_bytes(), a.key.as_bytes()).cmp(&(b.relation.as_bytes(), b.key.as_bytes()))
    });
    sorted.dedup();
    J::Arr(sorted.into_iter().map(enc_id).collect())
}

pub fn enc_obligation(o: &Obligation) -> J {
    let one = |kind: &str, value: J| J::kind(kind, vec![("value", value)]);
    match o {
        Obligation::Tgd(t) => one("tgd", enc_trigger_id(t)),
        Obligation::Unify { cause, a, b } => J::kind(
            "unify",
            vec![
                ("cause", enc_cause(cause)),
                ("a", enc_value(a)),
                ("b", enc_value(b)),
            ],
        ),
        Obligation::Egd(c) => one("egd", enc_conflict(c)),
        Obligation::Denial(t) => one("denial", enc_trigger_id(t)),
        Obligation::Frame(r) => one("frame", enc_source_row(r)),
        Obligation::Dangling { row, field, target } => J::kind(
            "dangling",
            vec![
                ("row", enc_rowkey(row)),
                ("field", J::s(field)),
                ("target", enc_rowkey(target)),
            ],
        ),
        Obligation::Retire(i) => one("retire", enc_id(i)),
        Obligation::Successor { old, required } => J::kind(
            "successor",
            vec![
                ("old", enc_source_row(old)),
                ("required", enc_head(required)),
            ],
        ),
        Obligation::Binding { null, uses } => J::kind(
            "binding",
            vec![("null", enc_null(null)), ("uses", list(uses, enc_rowkey))],
        ),
        Obligation::ForeignEdit(i) => one("foreign_edit", enc_id(i)),
        Obligation::Gate {
            name,
            subject,
            role,
        } => J::kind(
            "gate",
            vec![
                ("name", J::s(name)),
                ("subject", opt(subject, enc_id)),
                (
                    "role",
                    J::s(match role {
                        Role::Authorization => "authorization",
                        Role::Integrity => "integrity",
                    }),
                ),
            ],
        ),
        Obligation::Premise { name, scope } => J::kind(
            "premise",
            vec![("name", J::s(name)), ("scope", J::s(scope))],
        ),
        Obligation::Unit { reason, rows } => J::kind(
            "unit",
            vec![("reason", J::s(reason)), ("rows", enc_id_set(rows))],
        ),
        Obligation::FutureParent {
            template,
            prerequisite_steps,
            slot,
        } => J::kind(
            "future_parent",
            vec![
                ("template", enc_ref(template)),
                ("prerequisite_steps", list(prerequisite_steps, enc_digest)),
                ("slot", J::s(slot)),
            ],
        ),
    }
}

fn dec_list<T>(j: &J, path: &str, f: impl Fn(&J, &str) -> Result<T, OErr>) -> Result<Vec<T>, OErr> {
    array(j, path)?
        .iter()
        .enumerate()
        .map(|(i, x)| f(x, &format!("{path}[{i}]")))
        .collect()
}

fn dec_opt<T>(
    j: &J,
    path: &str,
    f: impl Fn(&J, &str) -> Result<T, OErr>,
) -> Result<Option<T>, OErr> {
    match j {
        J::Null => Ok(None),
        other => f(other, path).map(Some),
    }
}

pub fn dec_id(j: &J, path: &str) -> Result<Id, OErr> {
    let v = exact(j, path, &["relation", "key"])?;
    Ok(Id {
        relation: string(v[0], &child(path, "relation"))?,
        key: string(v[1], &child(path, "key"))?,
    })
}

fn dec_null(j: &J, path: &str) -> Result<Null, OErr> {
    let v = exact(j, path, &["sort", "birth"])?;
    Ok(Null {
        sort: dec_sort(v[0], &child(path, "sort"))?,
        birth: digest(v[1], &child(path, "birth"))?,
    })
}

pub fn dec_trigger_id(j: &J, path: &str) -> Result<TriggerId, OErr> {
    let v = exact(j, path, &["constraint", "binding", "source"])?;
    Ok(TriggerId {
        constraint: digest(v[0], &child(path, "constraint"))?,
        binding: map_of(v[1], &child(path, "binding"), dec_value)?,
        source: dec_opt(v[2], &child(path, "source"), dec_pin)?,
    })
}

pub fn dec_cause(j: &J, path: &str) -> Result<Cause, OErr> {
    let at = |k: &str| child(path, k);
    Ok(match kind_of(j, path)? {
        "frame" => {
            let v = variant(j, path, &["pin", "row"])?;
            Cause::Frame {
                pin: dec_pin(v[0], &at("pin"))?,
                row: dec_id(v[1], &at("row"))?,
            }
        }
        "trigger" => Cause::Trigger(dec_trigger_id(
            variant(j, path, &["value"])?[0],
            &at("value"),
        )?),
        "key_fd" => {
            let v = variant(j, path, &["relation", "field"])?;
            Cause::KeyFd {
                relation: string(v[0], &at("relation"))?,
                field: string(v[1], &at("field"))?,
            }
        }
        "equation" => {
            let v = variant(j, path, &["schema", "equation"])?;
            Cause::Equation {
                schema: digest(v[0], &at("schema"))?,
                equation: digest(v[1], &at("equation"))?,
            }
        }
        "prior" => Cause::Prior {
            event: u64_of(variant(j, path, &["event"])?[0], &at("event"))?,
        },
        "source_obligation" => Cause::SourceObligation {
            obligation: dec_ref(variant(j, path, &["obligation"])?[0], &at("obligation"))?,
        },
        _ => return Err(OErr::new(at("kind"), "unknown tag")),
    })
}

pub fn dec_bind(j: &J, path: &str) -> Result<Bind, OErr> {
    let v = exact(j, path, &["null", "value"])?;
    Ok(Bind {
        null: dec_null(v[0], &child(path, "null"))?,
        value: dec_const(v[1], &child(path, "value"))?,
    })
}

pub fn dec_source_row(j: &J, path: &str) -> Result<SourceRow, OErr> {
    let v = exact(j, path, &["pin", "id"])?;
    Ok(SourceRow {
        pin: dec_pin(v[0], &child(path, "pin"))?,
        id: dec_id(v[1], &child(path, "id"))?,
    })
}

pub fn dec_conflict_scope(j: &J, path: &str) -> Result<ConflictScope, OErr> {
    let at = |k: &str| child(path, k);
    match kind_of(j, path)? {
        "original_goal" => {
            variant(j, path, &[])?;
            Ok(ConflictScope::OriginalGoal)
        }
        "under_inputs" => {
            let v = variant(j, path, &["goal", "target", "bindings", "adoptions"])?;
            Ok(ConflictScope::UnderInputs {
                goal: dec_ref(v[0], &at("goal"))?,
                target: dec_pin(v[1], &at("target"))?,
                bindings: dec_list(v[2], &at("bindings"), dec_bind)?,
                adoptions: dec_list(v[3], &at("adoptions"), dec_ref)?,
            })
        }
        _ => Err(OErr::new(at("kind"), "unknown tag")),
    }
}

pub fn dec_conflict(j: &J, path: &str) -> Result<Conflict, OErr> {
    let v = exact(
        j,
        path,
        &[
            "cause", "trigger", "a", "b", "origins", "events", "support", "scope",
        ],
    )?;
    let at = |k: &str| child(path, k);
    Ok(Conflict {
        cause: dec_cause(v[0], &at("cause"))?,
        trigger: dec_opt(v[1], &at("trigger"), dec_trigger_id)?,
        a: dec_const(v[2], &at("a"))?,
        b: dec_const(v[3], &at("b"))?,
        origins: dec_list(v[4], &at("origins"), dec_cause)?,
        events: dec_set(v[5], &at("events"), u64_of, |e| J::Int(i128::from(*e)))?,
        support: dec_set(v[6], &at("support"), dec_source_row, enc_source_row)?,
        scope: dec_conflict_scope(v[7], &at("scope"))?,
    })
}

pub fn dec_head(j: &J, path: &str) -> Result<Head, OErr> {
    let v = exact(j, path, &["exists", "rows"])?;
    Ok(Head {
        exists: map_of(v[0], &child(path, "exists"), dec_sort)?,
        rows: map_of(v[1], &child(path, "rows"), dec_atom)?,
    })
}

pub fn dec_obligation(j: &J, path: &str) -> Result<Obligation, OErr> {
    let at = |k: &str| child(path, k);
    let one = || -> Result<&J, OErr> { Ok(variant(j, path, &["value"])?[0]) };
    let vp = at("value");
    Ok(match kind_of(j, path)? {
        "tgd" => Obligation::Tgd(dec_trigger_id(one()?, &vp)?),
        "unify" => {
            let v = variant(j, path, &["cause", "a", "b"])?;
            Obligation::Unify {
                cause: dec_cause(v[0], &at("cause"))?,
                a: dec_value(v[1], &at("a"))?,
                b: dec_value(v[2], &at("b"))?,
            }
        }
        "egd" => Obligation::Egd(Box::new(dec_conflict(one()?, &vp)?)),
        "denial" => Obligation::Denial(dec_trigger_id(one()?, &vp)?),
        "frame" => Obligation::Frame(dec_source_row(one()?, &vp)?),
        "dangling" => {
            let v = variant(j, path, &["row", "field", "target"])?;
            Obligation::Dangling {
                row: dec_rowkey(v[0], &at("row"))?,
                field: string(v[1], &at("field"))?,
                target: dec_rowkey(v[2], &at("target"))?,
            }
        }
        "retire" => Obligation::Retire(dec_id(one()?, &vp)?),
        "successor" => {
            let v = variant(j, path, &["old", "required"])?;
            Obligation::Successor {
                old: dec_source_row(v[0], &at("old"))?,
                required: dec_head(v[1], &at("required"))?,
            }
        }
        "binding" => {
            let v = variant(j, path, &["null", "uses"])?;
            Obligation::Binding {
                null: dec_null(v[0], &at("null"))?,
                uses: dec_list(v[1], &at("uses"), dec_rowkey)?,
            }
        }
        "foreign_edit" => Obligation::ForeignEdit(dec_id(one()?, &vp)?),
        "gate" => {
            let v = variant(j, path, &["name", "subject", "role"])?;
            Obligation::Gate {
                name: string(v[0], &at("name"))?,
                subject: dec_opt(v[1], &at("subject"), dec_id)?,
                role: match string(v[2], &at("role"))?.as_str() {
                    "authorization" => Role::Authorization,
                    "integrity" => Role::Integrity,
                    _ => return Err(OErr::new(at("role"), "unknown role")),
                },
            }
        }
        "premise" => {
            let v = variant(j, path, &["name", "scope"])?;
            Obligation::Premise {
                name: string(v[0], &at("name"))?,
                scope: string(v[1], &at("scope"))?,
            }
        }
        "unit" => {
            let v = variant(j, path, &["reason", "rows"])?;
            Obligation::Unit {
                reason: string(v[0], &at("reason"))?,
                rows: dec_set(v[1], &at("rows"), dec_id, enc_id)?,
            }
        }
        "future_parent" => {
            let v = variant(j, path, &["template", "prerequisite_steps", "slot"])?;
            Obligation::FutureParent {
                template: dec_ref(v[0], &at("template"))?,
                prerequisite_steps: dec_list(v[1], &at("prerequisite_steps"), digest)?,
                slot: string(v[2], &at("slot"))?,
            }
        }
        _ => return Err(OErr::new(at("kind"), "unknown tag")),
    })
}

// ---------------------------------------------------------------------------
// Document-level entry points
// ---------------------------------------------------------------------------

/// Parse a tagged document, check the format tag, return the body.
pub fn open_doc(bytes: &[u8], format: &str) -> Result<J, OErr> {
    let j = parse(bytes, &Limits::BETA1)?;
    let v = exact(&j, "$", &["format", "body"])?;
    let got = string(v[0], "$.format")?;
    if got != format {
        return Err(OErr::new(
            "$.format",
            format!("expected `{format}`, found `{got}`"),
        ));
    }
    Ok(v[1].clone())
}

/// Strict canonical decode of a stored document: admission decode with
/// `dec`, then the re-encoding must equal the input bytes.
pub fn decode_canonical_doc<T>(
    bytes: &[u8],
    format: &str,
    dec: impl Fn(&J, &str) -> Result<T, OErr>,
    enc: impl Fn(&T) -> J,
) -> Result<T, OErr> {
    let body = open_doc(bytes, format)?;
    let t = dec(&body, "$.body")?;
    if doc_bytes(format, &enc(&t)) != bytes {
        return Err(OErr::new("$", "document is not in canonical form"));
    }
    Ok(t)
}

/// Admission decode: set arrays may arrive in any order.
pub fn decode_admit_doc<T>(
    bytes: &[u8],
    format: &str,
    dec: impl Fn(&J, &str) -> Result<T, OErr>,
) -> Result<T, OErr> {
    let body = open_doc(bytes, format)?;
    dec(&body, "$.body")
}
