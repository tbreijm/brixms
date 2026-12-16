//! The oracle's executable contract (F8): `OracleFixture -> OracleAnswer`.
//!
//! Independent of the production crates: it reads canonical F0 documents with
//! the oracle's own codec, resolves every named input through a digest-bound
//! object table (a missing, mismatched or non-canonical object is refused),
//! and runs the oracle's own algorithms.
//!
//! Fixture body: `{"operation":str,"inputs":{name:Ref},"roots":[Pin],
//! "objects":[{"reference":Ref,"bytes_hex":str}],"limits":{...}}`, in a Doc
//! tagged `brix.oracle.fixture@1`. Answer body: `{"status":str,"result":Ref|null,
//! "bytes_hex":str|null,"witness":Ref|null,"stop":obj|null}`, in a Doc tagged
//! `brix.oracle.answer@1`.
//!
//! Object formats (bodies; each is a Doc carried as canonical bytes):
//! * production F1 documents: `brix.world.pattern@1`, `brix.world.rule@2`;
//! * `brix.oracle.query@1`: a Query; `brix.oracle.instance@1`:
//!   `{"pin":Pin|null,"rows":[SymRow]}` (a non-null pin must be one of `roots`);
//! * `brix.oracle.schema@1`: the production-shaped schema JSON (dpo);
//!   `brix.oracle.rows@1`: `{"rows":[{"id":{"relation","key"},"fields":{f:text}}]}`;
//! * `brix.oracle.rules@1`: `{"rules":[{"body":Pattern,"head":Pattern,"exists":{name:Sort}}]}`;
//! * mapping operations: `brix.oracle.map-schema@1`, `brix.oracle.map-morphism@1`,
//!   `brix.oracle.map-instance@1` (see MAPPING-FORMAT.md).
//!
//! Operations: `match`, `dpo`, `chase`, `morphism`, `delta`, `sigma`, `pi`.
//! Every other contract operation answers status `unsupported`, never a fake
//! result.

use std::collections::BTreeMap;

use crate::chase::{chase, Rule, Run};
use crate::dpo::{apply, GRows, OSchema};
use crate::json::{canon, parse, Limits, OErr, J};
use crate::matcher::{find_checked, FindOutcome, Inst};
use crate::model::{
    cmp_rowkey, dec_pattern, dec_pin, dec_query, dec_ref, dec_rule2, dec_sort, dec_symrow,
    doc_bytes, doc_digest, enc_matches, enc_symrow, hex, Digest32, Pin, Ref, SymRow, F_PATTERN,
    F_RULE2,
};

pub const FIXTURE_FORMAT: &str = "brix.oracle.fixture@1";
pub const ANSWER_FORMAT: &str = "brix.oracle.answer@1";
pub const RESULT_FORMAT: &str = "brix.oracle.result@1";

/// Operations the contract names but this build does not implement.
const KNOWN_UNIMPLEMENTED: &[&str] = &[
    "swap",
    "plot",
    "verify_log",
    "verify_plan",
    "goal",
    "gate",
    "impact",
    "record",
];

struct Fixture {
    operation: String,
    inputs: Vec<(String, Ref)>,
    roots: Vec<Pin>,
    objects: BTreeMap<(String, Digest32), J>,
    firings: usize,
}

fn keys_exact<'a>(j: &'a J, path: &str, keys: &[&str]) -> Result<Vec<&'a J>, OErr> {
    let J::Obj(m) = j else {
        return Err(OErr::new(path, "expected an object"));
    };
    for (k, _) in m {
        if !keys.contains(&k.as_str()) {
            return Err(OErr::new(format!("{path}.{k}"), "unknown field"));
        }
    }
    keys.iter()
        .map(|k| {
            j.get(k)
                .ok_or_else(|| OErr::new(format!("{path}.{k}"), "missing field"))
        })
        .collect()
}

fn text<'a>(j: &'a J, path: &str) -> Result<&'a str, OErr> {
    match j {
        J::Str(s) => Ok(s),
        _ => Err(OErr::new(path, "expected a string")),
    }
}

fn unhex(s: &str, path: &str) -> Result<Vec<u8>, OErr> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(OErr::new(path, "expected lowercase hex"));
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|_| OErr::new(path, "bad hex"))
}

fn decode_fixture(bytes: &[u8]) -> Result<Fixture, OErr> {
    let j = parse(bytes, &Limits::BETA1)?;
    let v = keys_exact(&j, "$", &["format", "body"])?;
    if text(v[0], "$.format")? != FIXTURE_FORMAT {
        return Err(OErr::new("$.format", "expected brix.oracle.fixture@1"));
    }
    let b = keys_exact(
        v[1],
        "$.body",
        &["operation", "inputs", "roots", "objects", "limits"],
    )?;
    let operation = text(b[0], "$.body.operation")?.to_owned();
    let J::Obj(inputs) = b[1] else {
        return Err(OErr::new("$.body.inputs", "expected an object"));
    };
    let inputs = inputs
        .iter()
        .map(|(k, r)| Ok((k.clone(), dec_ref(r, &format!("$.body.inputs.{k}"))?)))
        .collect::<Result<Vec<_>, OErr>>()?;
    let J::Arr(roots) = b[2] else {
        return Err(OErr::new("$.body.roots", "expected an array"));
    };
    let roots = roots
        .iter()
        .enumerate()
        .map(|(i, p)| dec_pin(p, &format!("$.body.roots[{i}]")))
        .collect::<Result<Vec<_>, _>>()?;
    let J::Arr(objs) = b[3] else {
        return Err(OErr::new("$.body.objects", "expected an array"));
    };
    let mut objects = BTreeMap::new();
    for (i, o) in objs.iter().enumerate() {
        let path = format!("$.body.objects[{i}]");
        let f = keys_exact(o, &path, &["reference", "bytes_hex"])?;
        let reference = dec_ref(f[0], &format!("{path}.reference"))?;
        let raw = unhex(
            text(f[1], &format!("{path}.bytes_hex"))?,
            &format!("{path}.bytes_hex"),
        )?;
        let parsed = parse(&raw, &Limits::BETA1)?;
        if canon(&parsed) != raw {
            return Err(OErr::new(path, "object bytes are not canonical"));
        }
        let d = keys_exact(&parsed, &path, &["format", "body"])?;
        let format = text(d[0], &format!("{path}.format"))?;
        if format != reference.format || doc_digest(format, d[1]) != reference.digest {
            return Err(OErr::new(path, "object does not match its reference"));
        }
        objects.insert((reference.format, reference.digest), d[1].clone());
    }
    let l = b[4];
    let firings = match l.get("firings") {
        Some(J::Int(n)) if *n >= 0 => usize::try_from(*n).unwrap_or(usize::MAX),
        Some(_) => return Err(OErr::new("$.body.limits.firings", "expected a count")),
        None => 100_000,
    };
    Ok(Fixture {
        operation,
        inputs,
        roots,
        objects,
        firings,
    })
}

impl Fixture {
    /// The body of the named input; a missing name or object is refused.
    fn input(&self, name: &str, format: &str) -> Result<&J, OErr> {
        let (_, r) = self
            .inputs
            .iter()
            .find(|(k, _)| k == name)
            .ok_or_else(|| OErr::new(format!("$.body.inputs.{name}"), "missing input"))?;
        if r.format != format {
            return Err(OErr::new(
                format!("$.body.inputs.{name}"),
                format!("expected a `{format}` reference"),
            ));
        }
        self.objects
            .get(&(r.format.clone(), r.digest))
            .ok_or_else(|| OErr::new(format!("$.body.inputs.{name}"), "missing object"))
    }

    fn instance(&self, name: &str) -> Result<Inst, OErr> {
        let body = self.input(name, "brix.oracle.instance@1")?;
        let f = keys_exact(body, "$.instance", &["pin", "rows"])?;
        if !matches!(f[0], J::Null) {
            let pin = dec_pin(f[0], "$.instance.pin")?;
            if !self.roots.contains(&pin) {
                return Err(OErr::new("$.instance.pin", "pin is not a provided root"));
            }
        }
        let J::Arr(rows) = f[1] else {
            return Err(OErr::new("$.instance.rows", "expected an array"));
        };
        let rows: Vec<SymRow> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| dec_symrow(r, &format!("$.instance.rows[{i}]")))
            .collect::<Result<_, _>>()?;
        Ok(Inst { rows })
    }
}

enum Answer {
    Done(J),
    Unfinished(String),
    Refused(J),
    Invalid(OErr),
    Unsupported(String),
}

fn run(fx: &Fixture) -> Answer {
    match run_inner(fx) {
        Ok(a) => a,
        Err(e) => Answer::Invalid(e),
    }
}

fn run_inner(fx: &Fixture) -> Result<Answer, OErr> {
    match fx.operation.as_str() {
        "match" => {
            let pattern = dec_pattern(fx.input("pattern", F_PATTERN)?, "$.pattern")?;
            let query = dec_query(fx.input("query", "brix.oracle.query@1")?, "$.query")?;
            let inst = fx.instance("instance")?;
            Ok(match find_checked(&inst, &pattern, &query)? {
                FindOutcome::Certified(m) => Answer::Done(enc_matches(&m)),
                FindOutcome::Undecided(_) => Answer::Unfinished("undecided".into()),
            })
        }
        "dpo" => {
            let schema = fx.input("schema", "brix.oracle.schema@1")?;
            let schema = OSchema::from_json(&canon(schema))?;
            let rows = ground(fx.input("rows", "brix.oracle.rows@1")?)?;
            let rule = dec_rule2(fx.input("rule", F_RULE2)?, "$.rule")?;
            Ok(match apply(&schema, &rows, &rule) {
                Ok(out) => Answer::Done(enc_ground(&out)),
                Err(r) => Answer::Refused(J::obj(vec![("refusal", J::s(&format!("{r:?}")))])),
            })
        }
        "chase" => {
            let rules = fx.input("rules", "brix.oracle.rules@1")?;
            let f = keys_exact(rules, "$.rules", &["rules"])?;
            let J::Arr(items) = f[0] else {
                return Err(OErr::new("$.rules.rules", "expected an array"));
            };
            let mut rs = Vec::new();
            for (i, it) in items.iter().enumerate() {
                let p = format!("$.rules.rules[{i}]");
                let g = keys_exact(it, &p, &["body", "head", "exists"])?;
                let J::Obj(ex) = g[2] else {
                    return Err(OErr::new(format!("{p}.exists"), "expected an object"));
                };
                let ex = ex
                    .iter()
                    .map(|(k, s)| Ok((k.clone(), dec_sort(s, &format!("{p}.exists.{k}"))?)))
                    .collect::<Result<_, OErr>>()?;
                rs.push(Rule::new(
                    dec_pattern(g[0], &format!("{p}.body"))?,
                    dec_pattern(g[1], &format!("{p}.head"))?,
                    ex,
                ));
            }
            let inst = fx.instance("instance")?;
            Ok(match chase(&inst, &rs, fx.firings) {
                Run::Saturated(t) => Answer::Done(J::obj(vec![
                    ("finish", J::s("saturated")),
                    ("firings", J::Int(t.events.len() as i128)),
                    ("rows", enc_rows(&t.target)),
                ])),
                Run::Unfinished { .. } => Answer::Unfinished("firings".into()),
            })
        }
        op @ ("morphism" | "delta" | "sigma" | "pi") => {
            let req = J::obj(vec![
                ("op", J::s(if op == "morphism" { "check" } else { op })),
                (
                    "source_schema",
                    fx.input("source_schema", "brix.oracle.map-schema@1")?
                        .clone(),
                ),
                (
                    "target_schema",
                    fx.input("target_schema", "brix.oracle.map-schema@1")?
                        .clone(),
                ),
                (
                    "morphism",
                    fx.input("morphism", "brix.oracle.map-morphism@1")?.clone(),
                ),
            ]);
            let mut pairs = match req {
                J::Obj(p) => p,
                _ => unreachable!(),
            };
            if op != "morphism" {
                pairs.push((
                    "instance".into(),
                    fx.input("instance", "brix.oracle.map-instance@1")?.clone(),
                ));
            }
            let response = crate::morphism::run_request_json(&canon(&J::Obj(pairs)));
            let status = response.get("status").and_then(|s| match s {
                J::Str(s) => Some(s.as_str()),
                _ => None,
            });
            Ok(match status {
                Some("Invalid") => Answer::Invalid(OErr::new(
                    "$.request",
                    format!("{}", String::from_utf8_lossy(&canon(&response))),
                )),
                Some("Unfinished") => Answer::Unfinished("budget".into()),
                _ => Answer::Done(response),
            })
        }
        other if KNOWN_UNIMPLEMENTED.contains(&other) => Ok(Answer::Unsupported(other.into())),
        other => Err(OErr::new(
            "$.body.operation",
            format!("unknown operation `{other}`"),
        )),
    }
}

fn ground(j: &J) -> Result<GRows, OErr> {
    let f = keys_exact(j, "$.rows", &["rows"])?;
    let J::Arr(rows) = f[0] else {
        return Err(OErr::new("$.rows.rows", "expected an array"));
    };
    let mut out = GRows::new();
    for (i, r) in rows.iter().enumerate() {
        let p = format!("$.rows.rows[{i}]");
        let g = keys_exact(r, &p, &["id", "fields"])?;
        let id = keys_exact(g[0], &format!("{p}.id"), &["relation", "key"])?;
        let id = (
            text(id[0], &format!("{p}.id.relation"))?.to_owned(),
            text(id[1], &format!("{p}.id.key"))?.to_owned(),
        );
        let J::Obj(fields) = g[1] else {
            return Err(OErr::new(format!("{p}.fields"), "expected an object"));
        };
        let mut m = BTreeMap::new();
        for (k, v) in fields {
            m.insert(k.clone(), text(v, &format!("{p}.fields.{k}"))?.to_owned());
        }
        if out.insert(id, m).is_some() {
            return Err(OErr::new(p, "duplicate row id"));
        }
    }
    Ok(out)
}

fn enc_ground(rows: &GRows) -> J {
    J::obj(vec![(
        "rows",
        J::Arr(
            rows.iter()
                .map(|((rel, key), fields)| {
                    J::obj(vec![
                        (
                            "id",
                            J::obj(vec![("relation", J::s(rel)), ("key", J::s(key))]),
                        ),
                        (
                            "fields",
                            J::Obj(fields.iter().map(|(k, v)| (k.clone(), J::s(v))).collect()),
                        ),
                    ])
                })
                .collect(),
        ),
    )])
}

fn enc_rows(inst: &Inst) -> J {
    let mut rows = inst.rows.clone();
    rows.sort_by(|a, b| cmp_rowkey(&a.id, &b.id));
    J::Arr(rows.iter().map(enc_symrow).collect())
}

fn answer_doc(
    status: &str,
    result: Option<(&str, &J)>,
    witness: Option<(&str, &J)>,
    stop: Option<J>,
) -> J {
    let reference = |format: &str, body: &J| {
        J::obj(vec![
            ("format", J::s(format)),
            ("digest", J::Str(hex(&doc_digest(format, body)))),
        ])
    };
    J::obj(vec![
        ("format", J::s(ANSWER_FORMAT)),
        (
            "body",
            J::obj(vec![
                ("status", J::s(status)),
                ("result", result.map_or(J::Null, |(f, b)| reference(f, b))),
                (
                    "bytes_hex",
                    result.map_or(J::Null, |(f, b)| {
                        J::Str(doc_bytes(f, b).iter().map(|x| format!("{x:02x}")).collect())
                    }),
                ),
                ("witness", witness.map_or(J::Null, |(f, b)| reference(f, b))),
                ("stop", stop.unwrap_or(J::Null)),
            ]),
        ),
    ])
}

/// Answer one fixture. Returns the canonical answer bytes and the exit code
/// (0 answered, 2 malformed fixture).
pub fn answer_bytes(input: &[u8]) -> (Vec<u8>, i32) {
    let fx = match decode_fixture(input) {
        Ok(fx) => fx,
        Err(e) => return invalid(&e),
    };
    match run(&fx) {
        Answer::Done(body) => (
            canon(&answer_doc(
                "completed",
                Some((RESULT_FORMAT, &body)),
                None,
                None,
            )),
            0,
        ),
        Answer::Refused(body) => (
            canon(&answer_doc(
                "refused",
                None,
                Some(("brix.oracle.refusal@1", &body)),
                None,
            )),
            0,
        ),
        Answer::Unfinished(limit) => (
            canon(&answer_doc(
                "unfinished",
                None,
                None,
                Some(J::obj(vec![("limit", J::s(&limit))])),
            )),
            0,
        ),
        Answer::Unsupported(op) => (
            canon(&answer_doc(
                "unsupported",
                None,
                None,
                Some(J::obj(vec![("limit", J::s(&format!("operation:{op}")))])),
            )),
            0,
        ),
        Answer::Invalid(e) => invalid(&e),
    }
}

fn invalid(e: &OErr) -> (Vec<u8>, i32) {
    let witness = J::obj(vec![("path", J::s(&e.path)), ("reason", J::s(&e.reason))]);
    (
        canon(&answer_doc(
            "invalid",
            None,
            Some(("brix.oracle.invalid@1", &witness)),
            None,
        )),
        2,
    )
}
