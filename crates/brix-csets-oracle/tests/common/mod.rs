#![allow(dead_code)]
//! Small builders shared by the oracle's own tests.

use brix_csets_oracle::matcher::Inst;
use brix_csets_oracle::model::*;

pub fn s(x: &str) -> String {
    x.to_owned()
}
pub fn ksort(r: &str) -> Sort {
    Sort::Key(s(r))
}
pub fn isort() -> Sort {
    Sort::Attr(Attr::Int)
}
pub fn strsort() -> Sort {
    Sort::Attr(Attr::Str)
}
pub fn kc(r: &str, k: &str) -> Const {
    Const {
        sort: ksort(r),
        text: s(k),
    }
}
pub fn ic(n: i64) -> Const {
    Const {
        sort: isort(),
        text: n.to_string(),
    }
}
pub fn sc(t: &str) -> Const {
    Const {
        sort: strsort(),
        text: s(t),
    }
}
pub fn kv(r: &str, k: &str) -> Value {
    Value::Const(kc(r, k))
}
pub fn iv(n: i64) -> Value {
    Value::Const(ic(n))
}
pub fn sv(t: &str) -> Value {
    Value::Const(sc(t))
}
pub fn nullv(sort: Sort, b: u8) -> Value {
    Value::Null(Null {
        sort,
        birth: [b; 32],
    })
}
pub fn var(n: &str) -> Term {
    Term::Var(s(n))
}
pub fn rk(r: &str, k: &str) -> RowKey {
    RowKey {
        relation: s(r),
        key: kv(r, k),
    }
}
pub fn atom(r: &str, key: Term, fields: &[(&str, Term)]) -> Atom {
    Atom {
        relation: s(r),
        key,
        fields: fields.iter().map(|(a, t)| (s(a), t.clone())).collect(),
    }
}
pub fn row(r: &str, k: &str, fields: &[(&str, Value)]) -> SymRow {
    SymRow {
        id: rk(r, k),
        fields: fields.iter().map(|(a, v)| (s(a), v.clone())).collect(),
    }
}
pub fn inst(rows: Vec<SymRow>) -> Inst {
    Inst { rows }
}
pub fn pat(vars: &[(&str, Sort)], rows: &[(&str, Atom)], tests: Vec<Test>) -> Pattern {
    Pattern {
        vars: vars.iter().map(|(a, b)| (s(a), b.clone())).collect(),
        rows: rows.iter().map(|(a, b)| (s(a), b.clone())).collect(),
        tests,
    }
}
pub fn query(mode: Mode, require: Require) -> Query {
    Query {
        mode,
        require,
        seed: Map::new(),
    }
}
pub fn d32(b: u8) -> Digest32 {
    [b; 32]
}

/// xorshift64*: deterministic, dependency-free.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn chance(&mut self, num: u64, den: u64) -> bool {
        self.next() % den < num
    }
}
