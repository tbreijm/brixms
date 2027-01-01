//! Independent strict JSON reader and canonical writer, written from the F0
//! contract text.
//!
//! Reader: strict UTF-8, RFC 8259 grammar, duplicate object keys rejected,
//! no floats (no fraction/exponent), no leading zeros, no `-0`, integers
//! bounded to the `i64`/`u64` range. Versioned limits are applied while
//! parsing: nodes (one per value including root and scalars, keys excluded),
//! nesting depth (root container = 1) and fan-out (each array member /
//! object pair once), all inclusive, checked before descending.
//!
//! Writer: object keys sorted by their UTF-8 bytes, compact, no whitespace,
//! string escaping compatible with the contract's "serde_json-compatible"
//! rule (`\"`, `\\`, `\b`, `\f`, `\n`, `\r`, `\t`, other controls below
//! U+0020 as lowercase `\u00xx`; everything else literal).

use std::fmt;

/// A parsed JSON value. Objects keep input order until written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i128),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl From<&str> for J {
    fn from(text: &str) -> J {
        J::Str(text.to_owned())
    }
}

impl J {
    pub fn s(text: &str) -> J {
        J::Str(text.to_owned())
    }

    pub fn obj(pairs: Vec<(&str, J)>) -> J {
        J::Obj(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
    }

    /// `{"kind":kind}` plus extra named fields.
    pub fn kind(kind: &str, mut rest: Vec<(&str, J)>) -> J {
        let mut pairs = vec![("kind", J::s(kind))];
        pairs.append(&mut rest);
        J::obj(pairs)
    }

    pub fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Parse or codec error with a rooted field path (`$`, `$.body.x[2]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OErr {
    pub path: String,
    pub reason: String,
}

impl OErr {
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> OErr {
        OErr {
            path: path.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for OErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.reason)
    }
}

/// Parse limits (inclusive).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bytes: usize,
    pub depth: u32,
    pub nodes: u64,
    pub fan_out: u64,
}

impl Limits {
    /// The Beta 1 replay profile: 1 MiB document, depth 64, 262,144 nodes,
    /// fan-out 65,536.
    pub const BETA1: Limits = Limits {
        bytes: 8_388_608,
        depth: 64,
        nodes: 262_144,
        fan_out: 65_536,
    };
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
    nodes: u64,
    lim: Limits,
}

pub fn parse(bytes: &[u8], lim: &Limits) -> Result<J, OErr> {
    if bytes.len() > lim.bytes {
        return Err(OErr::new("$", "document exceeds the byte limit"));
    }
    if std::str::from_utf8(bytes).is_err() {
        return Err(OErr::new("$", "document is not valid UTF-8"));
    }
    let mut p = P {
        b: bytes,
        i: 0,
        nodes: 0,
        lim: *lim,
    };
    p.ws();
    let v = p.value(0, "$")?;
    p.ws();
    if p.i != p.b.len() {
        return Err(OErr::new("$", "trailing bytes after the document"));
    }
    Ok(v)
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn node(&mut self, path: &str) -> Result<(), OErr> {
        if self.nodes >= self.lim.nodes {
            return Err(OErr::new(path, "node limit exceeded"));
        }
        self.nodes += 1;
        Ok(())
    }

    fn lit(&mut self, word: &[u8], v: J, path: &str) -> Result<J, OErr> {
        if self.b[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(OErr::new(path, "invalid literal"))
        }
    }

    fn value(&mut self, depth: u32, path: &str) -> Result<J, OErr> {
        self.node(path)?;
        match self.peek() {
            None => Err(OErr::new(path, "unexpected end of input")),
            Some(b'n') => self.lit(b"null", J::Null, path),
            Some(b't') => self.lit(b"true", J::Bool(true), path),
            Some(b'f') => self.lit(b"false", J::Bool(false), path),
            Some(b'"') => Ok(J::Str(self.string(path)?)),
            Some(b'[') => {
                if depth + 1 > self.lim.depth {
                    return Err(OErr::new(path, "nesting depth limit exceeded"));
                }
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(J::Arr(items));
                }
                loop {
                    if items.len() as u64 >= self.lim.fan_out {
                        return Err(OErr::new(path, "fan-out limit exceeded"));
                    }
                    self.ws();
                    let child = format!("{path}[{}]", items.len());
                    items.push(self.value(depth + 1, &child)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(J::Arr(items));
                        }
                        _ => return Err(OErr::new(path, "expected `,` or `]`")),
                    }
                }
            }
            Some(b'{') => {
                if depth + 1 > self.lim.depth {
                    return Err(OErr::new(path, "nesting depth limit exceeded"));
                }
                self.i += 1;
                let mut pairs: Vec<(String, J)> = Vec::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(J::Obj(pairs));
                }
                loop {
                    if pairs.len() as u64 >= self.lim.fan_out {
                        return Err(OErr::new(path, "fan-out limit exceeded"));
                    }
                    self.ws();
                    if self.peek() != Some(b'"') {
                        return Err(OErr::new(path, "expected an object key"));
                    }
                    let key = self.string(path)?;
                    let child = format!("{path}.{key}");
                    if pairs.iter().any(|(k, _)| *k == key) {
                        return Err(OErr::new(child, "duplicate object key"));
                    }
                    self.ws();
                    if self.peek() != Some(b':') {
                        return Err(OErr::new(child, "expected `:`"));
                    }
                    self.i += 1;
                    self.ws();
                    let v = self.value(depth + 1, &child)?;
                    pairs.push((key, v));
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(J::Obj(pairs));
                        }
                        _ => return Err(OErr::new(path, "expected `,` or `}`")),
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => self.number(path),
            Some(_) => Err(OErr::new(path, "unexpected character")),
        }
    }

    fn number(&mut self, path: &str) -> Result<J, OErr> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let ds = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        let digits = &self.b[ds..self.i];
        if digits.is_empty() {
            return Err(OErr::new(path, "malformed number"));
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(OErr::new(path, "floating-point numbers are not allowed"));
        }
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(OErr::new(path, "leading zero in an integer"));
        }
        let neg = self.b[start] == b'-';
        if neg && digits == b"0" {
            return Err(OErr::new(path, "negative zero"));
        }
        let text = std::str::from_utf8(&self.b[start..self.i]).unwrap_or("0");
        let n: i128 = text
            .parse()
            .map_err(|_| OErr::new(path, "integer out of range"))?;
        if n < i128::from(i64::MIN) || n > i128::from(u64::MAX) {
            return Err(OErr::new(path, "integer out of range"));
        }
        Ok(J::Int(n))
    }

    fn hex4(&mut self, path: &str) -> Result<u32, OErr> {
        if self.i + 4 > self.b.len() {
            return Err(OErr::new(path, "truncated \\u escape"));
        }
        let mut v = 0u32;
        for k in 0..4 {
            let c = self.b[self.i + k];
            let d = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => return Err(OErr::new(path, "bad hex digit in \\u escape")),
            };
            v = v * 16 + u32::from(d);
        }
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self, path: &str) -> Result<String, OErr> {
        self.i += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(OErr::new(path, "unterminated string"));
            };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let Some(e) = self.peek() else {
                        return Err(OErr::new(path, "unterminated escape"));
                    };
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hi = self.hex4(path)?;
                            if (0xD800..0xDC00).contains(&hi) {
                                if self.b[self.i..].starts_with(b"\\u") {
                                    self.i += 2;
                                    let lo = self.hex4(path)?;
                                    if !(0xDC00..0xE000).contains(&lo) {
                                        return Err(OErr::new(path, "bad surrogate pair"));
                                    }
                                    char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00))
                                        .ok_or_else(|| OErr::new(path, "bad surrogate pair"))?
                                } else {
                                    return Err(OErr::new(path, "lone surrogate"));
                                }
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(OErr::new(path, "lone surrogate"));
                            } else {
                                char::from_u32(hi).ok_or_else(|| OErr::new(path, "bad escape"))?
                            }
                        }
                        _ => return Err(OErr::new(path, "invalid escape")),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1f => return Err(OErr::new(path, "raw control character in a string")),
                _ => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| OErr::new(path, "invalid UTF-8 in a string"))
    }
}

/// Write one string literal with the contract's escaping.
pub fn write_str(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// Canonical bytes of a value: keys byte-sorted at every level, compact.
pub fn canon(v: &J) -> Vec<u8> {
    let mut out = Vec::new();
    write(&mut out, v);
    out
}

fn write(out: &mut Vec<u8>, v: &J) {
    match v {
        J::Null => out.extend_from_slice(b"null"),
        J::Bool(true) => out.extend_from_slice(b"true"),
        J::Bool(false) => out.extend_from_slice(b"false"),
        J::Int(n) => out.extend_from_slice(n.to_string().as_bytes()),
        J::Str(s) => write_str(out, s),
        J::Arr(items) => {
            out.push(b'[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(out, x);
            }
            out.push(b']');
        }
        J::Obj(pairs) => {
            let mut sorted: Vec<&(String, J)> = pairs.iter().collect();
            sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            out.push(b'{');
            for (i, (k, x)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_str(out, k);
                out.push(b':');
                write(out, x);
            }
            out.push(b'}');
        }
    }
}

/// Sort a set's members by the byte order of each member's canonical JSON,
/// dropping members whose canonical bytes are identical.
pub fn sort_set_by_canon(items: Vec<J>) -> Vec<J> {
    let mut keyed: Vec<(Vec<u8>, J)> = items.into_iter().map(|j| (canon(&j), j)).collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.dedup_by(|a, b| a.0 == b.0);
    keyed.into_iter().map(|(_, j)| j).collect()
}
