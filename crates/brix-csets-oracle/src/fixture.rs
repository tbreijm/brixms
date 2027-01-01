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
//! * proof records: `brix.oracle.base@1` (the expected pin),
//!   `brix.oracle.world@1` (`world_id` and retained `program_hex`) and,
//!   after genesis, `brix.oracle.revision@1` (the retained base revision);
//! * mapping operations: `brix.oracle.map-schema@1`, `brix.oracle.map-morphism@1`,
//!   `brix.oracle.map-instance@1` (see MAPPING-FORMAT.md).
//!
//! Operations: `match`, `dpo`, `chase`, `morphism`, `delta`, `sigma`, `pi`,
//! `swap` (a rule pair applied in both orders), `verify_log` (an oracle chase
//! log re-derived event by event), `record` (canonical bytes and digest, plus
//! semantic verification for a proof transition record), `gate` (an independent GatePropV1 ground evaluator,
//! `brix.oracle.gate@1` plus `rows`) and `goal` (item-level constraint check
//! of a ground target, `brix.oracle.goal@1` plus `rows`, see [`crate::goal`]).
//! `plot` and `verify_plan` (see [`crate::plan`]: the canonical diff, step
//! identities, edges and fewest-units schedule under formula and finite decision gates) and
//! `impact` (see [`crate::impact`]: the F6 footprint classification) are
//! implemented from the contract's rules.
//!
//! Limits (`limits`): `work`, `bytes`, `firings`, `unions`, `rows`, `nulls`,
//! `depth`, `matches`, `attempts`, all optional non-negative integers (an
//! unknown name is refused). One meter runs through loading and search; an
//! exhausted allowance is `unfinished` with `stop.limit`.
//!
//! Exit codes: 0 answered (completed, refused, contradicted, unfinished),
//! 2 malformed fixture.

mod history;
mod parent;

use std::collections::BTreeMap;

use crate::chase::{
    chase_metered, dec_fire, enc_clash, verify_log_metered, Halt, ReplayError, Rule, Run,
};
use crate::dpo::{apply, GRows, OSchema};
use crate::json::{canon, parse, Limits, OErr, J};
use crate::matcher::{find_work, FindOutcome, Inst, Work};
use crate::migrate::Stop;
use crate::model::{
    cmp_rowkey, dec_pattern, dec_pin, dec_query, dec_ref, dec_rule2, dec_sort, dec_symrow,
    doc_bytes, doc_digest, enc_matches, enc_symrow, hex, Digest32, Matches, Pin, Ref, Rule2,
    SymRow, F_PATTERN, F_RULE2,
};

pub const FIXTURE_FORMAT: &str = "brix.oracle.fixture@1";
pub const ANSWER_FORMAT: &str = "brix.oracle.answer@1";
pub const RESULT_FORMAT: &str = "brix.oracle.result@1";

/// The declared meter limits.
#[derive(Clone, Debug)]
struct Lim {
    work: u64,
    bytes: u64,
    firings: u64,
    unions: u64,
    rows: u64,
    nulls: u64,
    depth: u64,
    matches: u64,
    attempts: u64,
}

impl Lim {
    fn decode(l: &J) -> Result<Lim, OErr> {
        let J::Obj(m) = l else {
            return Err(OErr::new("$.body.limits", "expected an object"));
        };
        let mut lim = Lim {
            work: u64::MAX,
            bytes: u64::MAX,
            firings: 100_000,
            unions: u64::MAX,
            rows: u64::MAX,
            nulls: u64::MAX,
            depth: 64,
            matches: u64::MAX,
            attempts: u64::MAX,
        };
        for (k, v) in m {
            let path = format!("$.body.limits.{k}");
            let J::Int(n) = v else {
                return Err(OErr::new(path, "expected a count"));
            };
            let n = u64::try_from(*n).map_err(|_| OErr::new(&path, "expected a count"))?;
            match k.as_str() {
                "work" => lim.work = n,
                "bytes" => lim.bytes = n,
                "firings" => lim.firings = n,
                "unions" => lim.unions = n,
                "rows" => lim.rows = n,
                "nulls" => lim.nulls = n,
                "depth" => lim.depth = n,
                "matches" => lim.matches = n,
                "attempts" => lim.attempts = n,
                _ => return Err(OErr::new(path, "unknown limit")),
            }
        }
        Ok(lim)
    }
}

struct Fixture {
    operation: String,
    inputs: Vec<(String, Ref)>,
    roots: Vec<Pin>,
    objects: BTreeMap<(String, Digest32), J>,
    lim: Lim,
    /// The loading meter ran out before every object was read.
    stop: Option<&'static str>,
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

type ObjKey = (String, Digest32);

/// A typed reference embedded in a document: exactly `format` and `digest`,
/// a versioned `brix.` format and a 32-byte lowercase hex digest.
fn embedded_ref(j: &J) -> Option<ObjKey> {
    let J::Obj(pairs) = j else { return None };
    if pairs.len() != 2 {
        return None;
    }
    let (Some(J::Str(format)), Some(J::Str(digest))) = (j.get("format"), j.get("digest")) else {
        return None;
    };
    if !format.starts_with("brix.") || !format.contains('@') {
        return None;
    }
    dec_ref(j, "$")
        .ok()
        .map(|r| (r.format, r.digest))
        .filter(|_| digest.len() == 64)
}

fn collect_refs(j: &J, path: &str, out: &mut Vec<(String, ObjKey)>) {
    if let Some(key) = embedded_ref(j) {
        out.push((path.to_owned(), key));
        return;
    }
    match j {
        J::Obj(pairs) => {
            for (k, v) in pairs {
                collect_refs(v, &format!("{path}.{k}"), out);
            }
        }
        J::Arr(items) => {
            for (i, v) in items.iter().enumerate() {
                collect_refs(v, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// Resolve `at` and everything it references, depth first in document order,
/// tracking visited references; the first missing object is refused with its
/// path.
fn close_over(
    objects: &BTreeMap<ObjKey, J>,
    visited: &mut std::collections::BTreeSet<ObjKey>,
    at: &ObjKey,
    path: &str,
) -> Result<(), OErr> {
    if !visited.insert(at.clone()) {
        return Ok(());
    }
    let Some(body) = objects.get(at) else {
        return Err(OErr::new(path, "referenced object is absent"));
    };
    // The artifacts under verification carry references as claims: a log's or
    // plan's goal, adoption, spec, dependency and origin-chase references are
    // compared with the independently supplied expectations (and the plan's
    // are rebuilt), never followed on the artifact's own word. A record's
    // goal, adoptions and historical logs are re-derived from its retained
    // intent, and its site evidence commits to reconstructed contexts.
    if matches!(
        at.0.as_str(),
        "brix.world.chase-log@1"
            | "brix.world.migration-plan@1"
            | "brix.world.proof-transition-record@2"
    ) {
        return Ok(());
    }
    let mut refs = Vec::new();
    collect_refs(body, "", &mut refs);
    for (rel, key) in refs {
        if matches!(
            at.0.as_str(),
            "brix.oracle.plan@1" | crate::policy::SCHEMA_FORMAT
        ) && rel.ends_with(".profile")
            && crate::policy::decision_profile(&key.0, &key.1)
        {
            continue;
        }
        let p = format!("{path}{rel}");
        // A document may carry a dependency inline (a goal's `spec`, a plan's
        // chase and migration logs): it is resolved when some embedded value
        // is exactly the referenced document.
        if !objects.contains_key(&key) && carries_inline(body, &key) {
            continue;
        }
        close_over(objects, visited, &key, &p)?;
    }
    Ok(())
}

fn carries_inline(body: &J, key: &ObjKey) -> bool {
    if doc_digest(&key.0, body) == key.1 {
        return true;
    }
    match body {
        J::Obj(pairs) => pairs.iter().any(|(_, v)| carries_inline(v, key)),
        J::Arr(items) => items.iter().any(|v| carries_inline(v, key)),
        _ => false,
    }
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
    let lim = Lim::decode(b[4])?;
    let plim = Limits {
        depth: u32::try_from(lim.depth.min(64)).unwrap_or(64),
        ..Limits::BETA1
    };
    let mut objects = BTreeMap::new();
    let mut stop = None;
    let mut loaded: u64 = 0;
    for (i, o) in objs.iter().enumerate() {
        let path = format!("$.body.objects[{i}]");
        let f = keys_exact(o, &path, &["reference", "bytes_hex"])?;
        let reference = dec_ref(f[0], &format!("{path}.reference"))?;
        let raw = unhex(
            text(f[1], &format!("{path}.bytes_hex"))?,
            &format!("{path}.bytes_hex"),
        )?;
        loaded = loaded.saturating_add(raw.len() as u64);
        if loaded > lim.bytes {
            stop = Some("bytes");
            break;
        }
        let parsed = parse(&raw, &plim)?;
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
    // Every declared input must resolve before anything is evaluated.
    if stop.is_none() {
        for (name, r) in &inputs {
            if !objects.contains_key(&(r.format.clone(), r.digest)) {
                return Err(OErr::new(
                    format!("$.body.inputs.{name}"),
                    "declared reference has no object",
                ));
            }
        }
    }
    // The whole transitive closure of typed references must be present.
    if stop.is_none() {
        let mut visited = std::collections::BTreeSet::new();
        for (name, r) in &inputs {
            // `verify_plan` resolves every adoption reference from the plan's
            // own retained documents, whose logs are replayed, not supplied.
            if operation == "verify_plan" && r.format == "brix.oracle.intent@1" {
                continue;
            }
            close_over(
                &objects,
                &mut visited,
                &(r.format.clone(), r.digest),
                &format!("$.body.inputs.{name}"),
            )?;
        }
    }
    Ok(Fixture {
        operation,
        inputs,
        roots,
        objects,
        lim,
        stop,
    })
}

impl Fixture {
    fn has(&self, name: &str) -> bool {
        self.inputs.iter().any(|(k, _)| k == name)
    }

    fn admitted_policy(&self) -> Result<Option<crate::policy::Admitted>, OErr> {
        use crate::policy::{dec_schema, Admitted, SCHEMA_FORMAT};
        if !self.inputs.iter().any(|(name, _)| name == "policy") {
            return Ok(None);
        }
        let schema = dec_schema(self.input("policy", SCHEMA_FORMAT)?, "$.policy")?;
        Admitted::new(schema, |r| self.objects.get(&(r.format.clone(), r.digest))).map(Some)
    }

    /// The body of the named input whatever its format.
    fn any_input(&self, name: &str) -> Result<&J, OErr> {
        let (_, r) = self
            .inputs
            .iter()
            .find(|(k, _)| k == name)
            .ok_or_else(|| OErr::new(format!("$.body.inputs.{name}"), "missing input"))?;
        self.objects
            .get(&(r.format.clone(), r.digest))
            .ok_or_else(|| OErr::new(format!("$.body.inputs.{name}"), "missing object"))
    }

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
    /// A witnessed contradiction (e.g. a same-key clash), with both sides.
    Contradicted(J),
    Invalid(OErr),
}

fn run(fx: &Fixture) -> Answer {
    if let Some(limit) = fx.stop {
        return Answer::Unfinished(limit.into());
    }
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
            if inst.rows.len() as u64 > fx.lim.rows {
                return Ok(Answer::Unfinished("rows".into()));
            }
            let mut work = Work::new(fx.lim.work);
            Ok(match find_work(&inst, &pattern, &query, &mut work)? {
                None => Answer::Unfinished("work".into()),
                Some(FindOutcome::Certified(m)) => {
                    if matches!(&m, Matches::Exhaustive(v) if v.len() as u64 > fx.lim.matches) {
                        Answer::Unfinished("matches".into())
                    } else {
                        Answer::Done(enc_matches(&m))
                    }
                }
                Some(FindOutcome::Undecided(_)) => Answer::Unfinished("undecided".into()),
            })
        }
        "dpo" => {
            let schema = fx.input("schema", "brix.oracle.schema@1")?;
            let schema = OSchema::from_json(&canon(schema))?;
            let rows = ground(fx.input("rows", "brix.oracle.rows@1")?)?;
            let rule = dec_rule2(fx.input("rule", F_RULE2)?, "$.rule")?;
            if rows.len() as u64 > fx.lim.rows {
                return Ok(Answer::Unfinished("rows".into()));
            }
            if !Work::new(fx.lim.work).charge(1 + rows.len() as u64) {
                return Ok(Answer::Unfinished("work".into()));
            }
            Ok(match apply(&schema, &rows, &rule) {
                // The result is live storage too: it must obey the same cap.
                Ok(out) if out.len() as u64 > fx.lim.rows => Answer::Unfinished("rows".into()),
                Ok(out) if !Work::new(fx.lim.work).charge(1 + (rows.len() + out.len()) as u64) => {
                    Answer::Unfinished("work".into())
                }
                Ok(out) => Answer::Done(enc_ground(&out)),
                Err(r) => Answer::Refused(J::obj(vec![("refusal", J::s(&format!("{r:?}")))])),
            })
        }
        "chase" => {
            let rs = decode_rules(fx.input("rules", "brix.oracle.rules@1")?)?;
            let inst = fx.instance("instance")?;
            if inst.rows.len() as u64 > fx.lim.rows {
                return Ok(Answer::Unfinished("rows".into()));
            }
            let budget = usize::try_from(fx.lim.firings).unwrap_or(usize::MAX);
            let mut work = Work::new(fx.lim.work);
            Ok(match chase_metered(&inst, &rs, budget, &mut work) {
                Ok(Run::Saturated(t)) => {
                    let nulls: usize = t.events.iter().map(|e| e.births.len()).sum();
                    if nulls as u64 > fx.lim.nulls {
                        Answer::Unfinished("nulls".into())
                    } else if t.target.rows.len() as u64 > fx.lim.rows {
                        Answer::Unfinished("rows".into())
                    } else {
                        Answer::Done(J::obj(vec![
                            ("finish", J::s("saturated")),
                            ("firings", J::Int(t.events.len() as i128)),
                            ("rows", enc_rows(&t.target)),
                        ]))
                    }
                }
                Ok(Run::Unfinished { .. }) => Answer::Unfinished("firings".into()),
                Err(Halt::Clash(c)) => Answer::Contradicted(enc_clash(&c)),
                Err(Halt::Work) => Answer::Unfinished("work".into()),
                Err(Halt::Invalid(e)) => Answer::Invalid(e),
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
            if !Work::new(fx.lim.work).charge(1) {
                return Ok(Answer::Unfinished("work".into()));
            }
            pairs.push((
                "budget".into(),
                J::obj(vec![
                    ("max_work", J::Int(fx.lim.work.min(5_000_000) as i128)),
                    ("max_rows", J::Int(fx.lim.rows.min(100_000) as i128)),
                ]),
            ));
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
        "swap" => swap(fx),
        "gate" => gate_op(fx),
        "goal" => goal_op(fx),
        "verify_log" => verify_chase_log(fx),
        "record" => record(fx),
        "plot" => plan_op(fx, false),
        "verify_plan" => plan_op(fx, true),
        "impact" => impact_op(fx),
        other => Err(OErr::new(
            "$.body.operation",
            format!("unknown operation `{other}`"),
        )),
    }
}

/// `gate`: evaluate a GatePropV1 formula over ground rows at a subject.
fn gate_op(fx: &Fixture) -> Result<Answer, OErr> {
    let g = fx.input("gate", "brix.oracle.gate@1")?;
    let schema = crate::gate::GSchema::decode(
        g.get("schema")
            .ok_or_else(|| OErr::new("$.gate.schema", "missing field"))?,
    )?;
    let formula = g
        .get("formula")
        .ok_or_else(|| OErr::new("$.gate.formula", "missing field"))?;
    let subject = match g.get("subject") {
        None | Some(J::Null) => None,
        Some(s) => match (s.get("relation"), s.get("key")) {
            (Some(J::Str(r)), Some(J::Str(k))) => Some((r.clone(), k.clone())),
            _ => return Err(OErr::new("$.gate.subject", "expected a row id or null")),
        },
    };
    let rows = ground(fx.input("rows", "brix.oracle.rows@1")?)?;
    let mut work = Work::new(fx.lim.work);
    Ok(
        match crate::gate::evaluate(
            &schema,
            &rows,
            subject,
            formula,
            &mut work,
            fx.lim.rows,
            fx.lim.depth,
        ) {
            crate::gate::GateOutcome::Judged { holds, witness } => Answer::Done(J::obj(vec![
                (
                    "verdict",
                    J::s(if holds { "satisfied" } else { "violated" }),
                ),
                ("witness", witness),
            ])),
            crate::gate::GateOutcome::Unresolved(why) => Answer::Refused(J::obj(vec![
                ("refusal", J::s("unresolved")),
                ("reason", J::s(&why)),
            ])),
            crate::gate::GateOutcome::Stopped(limit) => Answer::Unfinished(limit.into()),
        },
    )
}

/// `goal`: item-level constraint check of a ground target.
fn goal_op(fx: &Fixture) -> Result<Answer, OErr> {
    let goal = fx.input("goal", "brix.oracle.goal@1")?;
    let rows = ground(fx.input("rows", "brix.oracle.rows@1")?)?;
    let mut work = Work::new(fx.lim.work);
    Ok(match crate::goal::check(goal, &rows, &mut work)? {
        crate::goal::GoalOutcome::Stopped(l) => Answer::Unfinished(l.into()),
        crate::goal::GoalOutcome::Checked(items) => Answer::Done(J::obj(vec![
            ("satisfied", J::Bool(items.iter().all(|i| i.satisfied))),
            (
                "items",
                J::Arr(
                    items
                        .iter()
                        .map(|i| {
                            J::obj(vec![
                                ("item", J::s(&i.name)),
                                ("satisfied", J::Bool(i.satisfied)),
                                ("witness", i.witness.clone()),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])),
    })
}

/// `swap`: apply `first` then `second`, and `second` then `first`, to the
/// same rows; report both outcomes and whether the orders agree.
fn swap(fx: &Fixture) -> Result<Answer, OErr> {
    let schema = OSchema::from_json(&canon(fx.input("schema", "brix.oracle.schema@1")?))?;
    let rows = ground(fx.input("rows", "brix.oracle.rows@1")?)?;
    let first = dec_rule2(fx.input("first", F_RULE2)?, "$.first")?;
    let second = dec_rule2(fx.input("second", F_RULE2)?, "$.second")?;
    if rows.len() as u64 > fx.lim.rows {
        return Ok(Answer::Unfinished("rows".into()));
    }
    if !Work::new(fx.lim.work).charge(2 * (1 + rows.len() as u64)) {
        return Ok(Answer::Unfinished("work".into()));
    }
    let order = |a: &Rule2, b: &Rule2| -> Result<GRows, String> {
        let mid = apply(&schema, &rows, a).map_err(|r| format!("first step: {r:?}"))?;
        apply(&schema, &mid, b).map_err(|r| format!("second step: {r:?}"))
    };
    let (ab, ba) = (order(&first, &second), order(&second, &first));
    let outcome = |r: &Result<GRows, String>| match r {
        Ok(g) => J::obj(vec![("status", J::s("applied")), ("result", enc_ground(g))]),
        Err(why) => J::obj(vec![("status", J::s("refused")), ("refusal", J::s(why))]),
    };
    let commutes = match (&ab, &ba) {
        (Ok(x), Ok(y)) => x == y,
        (Err(_), Err(_)) => true,
        _ => false,
    };
    Ok(Answer::Done(J::obj(vec![
        ("first_then_second", outcome(&ab)),
        ("second_then_first", outcome(&ba)),
        ("commutes", J::Bool(commutes)),
    ])))
}

/// `verify_log`: re-derive a chase log event by event. A log tagged
/// `brix.world.chase-log@1` is a production migration log, checked against
/// the independently named goal, intent and rows; otherwise an oracle chase
/// log.
fn verify_chase_log(fx: &Fixture) -> Result<Answer, OErr> {
    if fx
        .inputs
        .iter()
        .any(|(k, r)| k == "log" && r.format == "brix.world.chase-log@1")
    {
        return verify_migration_log(fx);
    }
    let rules = decode_rules(fx.input("rules", "brix.oracle.rules@1")?)?;
    let inst = fx.instance("instance")?;
    let log = fx.input("log", "brix.oracle.chase-log@1")?;
    let f = keys_exact(log, "$.log", &["events"])?;
    let J::Arr(items) = f[0] else {
        return Err(OErr::new("$.log.events", "expected an array"));
    };
    let claimed = items
        .iter()
        .enumerate()
        .map(|(i, e)| dec_fire(e, &format!("$.log.events[{i}]")))
        .collect::<Result<Vec<_>, _>>()?;
    if inst.rows.len() as u64 > fx.lim.rows {
        return Ok(Answer::Unfinished("rows".into()));
    }
    let budget = usize::try_from(fx.lim.firings).unwrap_or(usize::MAX);
    let mut work = Work::new(fx.lim.work);
    Ok(
        match verify_log_metered(&inst, &rules, &claimed, budget, &mut work) {
            Err(Halt::Clash(c)) => Answer::Contradicted(enc_clash(&c)),
            Err(Halt::Work) => Answer::Unfinished("work".into()),
            Err(Halt::Invalid(e)) => Answer::Invalid(e),
            Ok(Ok(Run::Saturated(t))) => Answer::Done(J::obj(vec![
                ("verified", J::Bool(true)),
                ("events", J::Int(t.events.len() as i128)),
                ("rows", enc_rows(&t.target)),
            ])),
            Ok(Ok(Run::Unfinished { .. })) => Answer::Unfinished("firings".into()),
            Ok(Err(e)) => {
                let (kind, at) = match e {
                    ReplayError::Truncated { at } => ("truncated", at),
                    ReplayError::WrongNextEvent { at } => ("wrong_next_event", at),
                };
                Answer::Refused(J::obj(vec![
                    ("refusal", J::s(kind)),
                    ("event", J::Int(at as i128)),
                ]))
            }
        },
    )
}

/// `verify_log` over a production migration log (F3, C-5/C-6): the expected
/// goal, schema, intent (bindings, adoptions, target pin) and origin/destination rows
/// are supplied separately; every event is re-derived by the oracle's own
/// chase and compared byte for byte.
fn verify_migration_log(fx: &Fixture) -> Result<Answer, OErr> {
    let log = fx.input("log", "brix.world.chase-log@1")?;
    let goal = fx.input("goal", "brix.world.migration-goal@1")?;
    expected_migration_spec(goal)?;
    let origin = ground(fx.input("origin", "brix.oracle.rows@1")?)?;
    let it = decode_intent(fx.input("intent", "brix.oracle.intent@1")?)?;
    pin_is_rooted(fx, &it.target)?;
    let mut work = Work::new(fx.lim.work);
    // With the plan inputs the destination is rebuilt exactly as the planner
    // builds it (frame, releases, rewires, revisions); otherwise the caller's
    // `dest` is taken to be that already-repaired chase destination.
    let schema = crate::gate::GSchema::decode(fx.input("schema", "brix.oracle.schema@1")?)?;
    let dest = if fx.inputs.iter().any(|(k, _)| k == "plan_inputs") {
        let pi = PlanRows::decode(fx.input("plan_inputs", "brix.oracle.plan@1")?)?;
        match crate::plan::chase_dest(goal, &schema, &pi.sources, &pi.frame, &pi.now, &mut work) {
            Ok(d) => d,
            Err(crate::plan::Stop::Limit(l)) => return Ok(Answer::Unfinished(l.into())),
            Err(crate::plan::Stop::Invalid(why)) => {
                return Ok(Answer::Invalid(OErr::new("$", why)))
            }
        }
    } else {
        ground(fx.input("dest", "brix.oracle.rows@1")?)?
    };
    let refuse = |why: &str, at: usize| {
        Ok(Answer::Refused(J::obj(vec![
            ("refusal", J::s(why)),
            ("event", J::Int(at as i128)),
        ])))
    };
    let mut firings = Work::new(fx.lim.firings);
    let mut unions = Work::new(fx.lim.unions);
    Ok(
        match replay_claimed(
            log,
            goal,
            &schema,
            &origin,
            &dest,
            &it,
            &mut work,
            &mut firings,
            &mut unions,
        ) {
            Err(Stop::Work) => Answer::Unfinished("work".into()),
            Err(Stop::Firings) => Answer::Unfinished("firings".into()),
            Err(Stop::Unions) => Answer::Unfinished("unions".into()),
            Err(Stop::Invalid(why)) => Answer::Invalid(OErr::new("$", why)),
            Ok(Err((why, at))) => return refuse(why, at),
            Ok(Ok((r, events))) => Answer::Done(J::obj(vec![
                ("verified", J::Bool(true)),
                ("events", J::Int(events as i128)),
                ("denied", J::Int(r.denied as i128)),
                ("clash", r.clash.unwrap_or(J::Null)),
                (
                    "demanded",
                    J::Arr(
                        r.demanded
                            .iter()
                            .map(|((rel, key), f, prod)| {
                                J::obj(vec![
                                    (
                                        "id",
                                        J::obj(vec![("relation", J::s(rel)), ("key", J::s(key))]),
                                    ),
                                    (
                                        "fields",
                                        J::Obj(
                                            f.iter().map(|(k, v)| (k.clone(), J::s(v))).collect(),
                                        ),
                                    ),
                                    (
                                        "producers",
                                        J::Arr(
                                            prod.iter().map(|p| J::Int(i128::from(*p))).collect(),
                                        ),
                                    ),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ])),
        },
    )
}

/// The intent of a migration run: operator bindings, adoption references,
/// the target pin and the resolved adoptions.
struct Intent {
    bindings: Vec<J>,
    refs: J,
    target: J,
    adoptions: Vec<crate::migrate::Adoption>,
}

fn decode_intent(intent: &J) -> Result<Intent, OErr> {
    use crate::migrate::Adoption;
    let get = |k: &str| {
        intent
            .get(k)
            .cloned()
            .ok_or_else(|| OErr::new(format!("$.intent.{k}"), "missing field"))
    };
    let J::Arr(bindings) = get("bindings")? else {
        return Err(OErr::new("$.intent.bindings", "expected an array"));
    };
    // The expected target is a typed pin, never any JSON value.
    crate::model::dec_pin(&get("target")?, "$.intent.target")?;
    let J::Arr(adoption_refs) = get("adoption_refs")? else {
        return Err(OErr::new("$.intent.adoption_refs", "expected an array"));
    };
    for (i, r) in adoption_refs.iter().enumerate() {
        dec_ref(r, &format!("$.intent.adoption_refs[{i}]"))?;
    }
    let mut adoptions = Vec::new();
    if let Some(J::Arr(items)) = intent.get("adoptions") {
        for (i, a) in items.iter().enumerate() {
            let p = format!("$.intent.adoptions[{i}]");
            let (Some(J::Str(b)), Some(J::Str(v)), Some(r)) =
                (a.get("birth"), a.get("value"), a.get("adoption"))
            else {
                return Err(OErr::new(p, "expected birth, value and adoption"));
            };
            let birth = crate::model::dec_ref(
                &J::obj(vec![("format", J::s("x")), ("digest", J::s(b))]),
                &p,
            )?
            .digest;
            adoptions.push(Adoption {
                birth,
                value: v.clone(),
                adoption: r.clone(),
            });
        }
    }
    Ok(Intent {
        bindings,
        refs: get("adoption_refs")?,
        target: get("target")?,
        adoptions,
    })
}

/// The expected target must be one of the provided digest-bound roots when
/// any are provided.
fn pin_is_rooted(fx: &Fixture, target: &J) -> Result<crate::model::Pin, OErr> {
    let pin = crate::model::dec_pin(target, "$.intent.target")?;
    if !fx.roots.is_empty() && !fx.roots.contains(&pin) {
        return Err(OErr::new("$.intent.target", "pin is not a provided root"));
    }
    Ok(pin)
}

fn expected_migration_spec(goal: &J) -> Result<&J, OErr> {
    if let Some(J::Arr(pins)) = goal.get("enrolled") {
        let distinct: std::collections::BTreeSet<Vec<u8>> = pins.iter().map(canon).collect();
        if distinct.len() != pins.len() {
            return Err(OErr::new("$.goal.enrolled", "duplicate set member"));
        }
    }
    let path = "$.goal.spec_ref";
    let spec = goal
        .get("spec")
        .ok_or_else(|| OErr::new("$.goal.spec", "missing field"))?;
    if spec.get("refutation_profile").is_some() {
        return Err(OErr::new(
            "$.goal.spec.refutation_profile",
            "this oracle does not issue Lean refutations",
        ));
    }
    if let Some(reference) = goal.get("spec_ref").filter(|r| !matches!(r, J::Null)) {
        let reference = crate::model::dec_ref(reference, path)?;
        let format = "brix.world.migration-spec@1";
        if reference.format != format || reference.digest != doc_digest(format, spec) {
            return Err(OErr::new(path, "spec does not match its content address"));
        }
    }
    crate::migrate::typed_egd_order(spec).map_err(|why| OErr::new("$.goal.spec.egd_order", why))?;
    crate::migrate::typed_target_births(spec)
        .map_err(|why| OErr::new("$.goal.spec.target_births", why))?;
    Ok(spec)
}

/// The goal's identity. `enrolled` is a set, so it is hashed in wire-set
/// order (the canonical bytes of each member) however it was supplied.
fn goal_ref_j(goal: &J) -> J {
    let mut goal = goal.clone();
    if let J::Obj(fields) = &mut goal {
        for (name, value) in fields.iter_mut() {
            if let (true, J::Arr(pins)) = (name == "enrolled", value) {
                pins.sort_by_key(canon);
            }
        }
    }
    J::obj(vec![
        ("format", J::s("brix.world.migration-goal@1")),
        (
            "digest",
            J::Str(hex(&doc_digest("brix.world.migration-goal@1", &goal))),
        ),
    ])
}

/// `Ok(Err((refusal, event)))` is a log that is not the canonical one.
type ReplayOutcome =
    Result<Result<(crate::migrate::Replayed, usize), (&'static str, usize)>, crate::migrate::Stop>;

/// Replay a claimed migration log against the expected goal and intent:
/// `Ok(Err((refusal, event)))` when it is not the canonical log.
#[allow(clippy::too_many_arguments)]
fn replay_claimed(
    log: &J,
    goal: &J,
    schema: &crate::gate::GSchema,
    origin: &GRows,
    dest: &GRows,
    it: &Intent,
    work: &mut Work,
    firings: &mut Work,
    unions: &mut Work,
) -> ReplayOutcome {
    use crate::migrate::Chase;
    let spec = goal
        .get("spec")
        .ok_or_else(|| Stop::Invalid("$.goal.spec: missing field".into()))?;
    let same = |a: Option<&J>, b: &J| a.is_some_and(|a| canon(a) == canon(b));
    // Each header field is decoded as its own type before it is compared.
    let typed =
        |a: Option<&J>| a.is_some_and(|a| crate::model::dec_pin(a, "$.log.current").is_ok());
    let header_ok = same(log.get("goal"), &goal_ref_j(goal))
        && typed(log.get("current"))
        && same(log.get("current"), &it.target)
        && same(log.get("bindings"), &J::Arr(it.bindings.clone()))
        && same(log.get("adoptions"), &it.refs);
    if !header_ok {
        return Ok(Err(("log_is_for_another_intent", 0)));
    }
    let Some(J::Arr(events)) = log.get("events") else {
        return Err(Stop::Invalid("$.log.events: expected an array".into()));
    };
    let mut chase = Chase::new(
        spec,
        schema,
        origin,
        dest,
        &it.bindings,
        &it.adoptions,
        work,
        firings,
        unions,
    )?;
    for (k, claimed) in events.iter().enumerate() {
        let Some(expected) = chase.step()? else {
            return Ok(Err(("events_past_saturation", k)));
        };
        if canon(&expected) != canon(claimed) {
            return Ok(Err(("not_the_canonical_next_event", k)));
        }
    }
    if chase.step()?.is_some() {
        return Ok(Err(("log_stops_before_saturation", events.len())));
    }
    Ok(Ok((chase.finish()?, events.len())))
}

/// The row sets of `brix.oracle.plan@1`: the pinned sources (origin first),
/// the destination frame and the current rows.
struct PlanRows {
    sources: Vec<(u64, GRows)>,
    frame: GRows,
    now: GRows,
}

impl PlanRows {
    fn decode(pi: &J) -> Result<Self, OErr> {
        let rows_of = |j: Option<&J>, path: &str| -> Result<GRows, OErr> {
            ground(&J::obj(vec![(
                "rows",
                j.cloned().ok_or_else(|| OErr::new(path, "missing field"))?,
            )]))
        };
        let mut sources = Vec::new();
        let Some(J::Arr(srcs)) = pi.get("sources") else {
            return Err(OErr::new("$.plan_inputs.sources", "expected an array"));
        };
        for (i, s) in srcs.iter().enumerate() {
            let p = format!("$.plan_inputs.sources[{i}]");
            let Some(J::Int(seq)) = s.get("seq") else {
                return Err(OErr::new(format!("{p}.seq"), "expected a count"));
            };
            sources.push((
                u64::try_from(*seq)
                    .map_err(|_| OErr::new(format!("{p}.seq"), "expected a count"))?,
                rows_of(s.get("rows"), &format!("{p}.rows"))?,
            ));
        }
        // A set of pins: the origin is the earliest revision.
        sources.sort_by_key(|(seq, _)| *seq);
        if sources.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(OErr::new(
                "$.plan_inputs.sources",
                "two source pins name one revision",
            ));
        }
        if sources.is_empty() {
            return Err(OErr::new("$.plan_inputs.sources", "needs the origin pin"));
        }
        Ok(Self {
            sources,
            frame: rows_of(pi.get("frame"), "$.plan_inputs.frame")?,
            now: rows_of(pi.get("now"), "$.plan_inputs.now")?,
        })
    }
}

fn meters<'a>(
    work: &'a mut Work,
    firings: &'a mut Work,
    unions: &'a mut Work,
) -> crate::record::Meters<'a> {
    crate::record::Meters {
        work,
        firings,
        unions,
    }
}

fn planning_halt(e: OErr) -> Result<Answer, OErr> {
    Ok(match e.reason.as_str() {
        "work" | "firings" | "unions" => Answer::Unfinished(e.reason),
        _ => Answer::Invalid(e),
    })
}

/// `plot` and `verify_plan` (see [`crate::plan`]). Inputs: `goal`
/// (`brix.world.migration-goal@1`), `intent` (`brix.oracle.intent@1`),
/// `schema` (`brix.oracle.schema@1`) and `plan_inputs` (`brix.oracle.plan@1`:
/// `sources` `[{seq, rows}]`, `frame`, `now`, `gates`, optional `final_check`);
/// `verify_plan` adds the supplied `plan` (`brix.world.migration-plan@1`).
///
/// A `policy` is what ties these inputs to a world. With one, `verify_plan` also
/// needs `world`, and `revision` and `history` as far back as the goal's pins,
/// and refuses any row set, policy or identity that is not the one the expected
/// target commits to. Without one, the gates are the caller's own and the answer
/// says so: `inputs_checked` is false.
fn plan_op(fx: &Fixture, verify: bool) -> Result<Answer, OErr> {
    use crate::plan::{decode_gates, diagnose_at, plot_at, MigOut, PlanIn, PlotOut};
    let goal = fx.input("goal", "brix.world.migration-goal@1")?;
    let spec = expected_migration_spec(goal)?;
    let mut it = decode_intent(fx.input("intent", "brix.oracle.intent@1")?)?;
    let schema = crate::gate::GSchema::decode(fx.input("schema", "brix.oracle.schema@1")?)?;
    let pi = fx.input("plan_inputs", "brix.oracle.plan@1")?;
    let supplied = if verify {
        Some(fx.input("plan", "brix.world.migration-plan@1")?)
    } else {
        None
    };
    let PlanRows {
        sources,
        frame,
        now,
    } = PlanRows::decode(pi)?;
    let admitted = fx.admitted_policy()?;
    let gates = if let Some(policy) = &admitted {
        use crate::plan::{Change, Gate, On};
        use crate::policy::{Change as PC, On as PO, Requirement, Role};
        let encoded = crate::policy::enc_schema(&policy.schema);
        let catalogue = encoded.get("catalogue").expect("encoded catalogue");
        let given = fx.input("schema", "brix.oracle.schema@1")?;
        let empty = J::Arr(vec![]);
        if catalogue.get("relations").map(canon) != given.get("relations").map(canon)
            || canon(catalogue.get("equations").unwrap_or(&empty))
                != canon(given.get("equations").unwrap_or(&empty))
        {
            return Err(OErr::new(
                "$.inputs.schema",
                "schema differs from admitted catalogue",
            ));
        }
        let mut gates = Vec::new();
        for (name, gate) in &policy.schema.policy.gates {
            let formula = match &gate.requirement {
                Requirement::KernelHolds { prop, .. } => crate::policy::enc_formula(prop),
                Requirement::DecisionAllows { .. } => {
                    crate::policy::enc_requirement(&gate.requirement)
                }
            };
            let on = match &gate.on {
                PO::Row { relation, change } => On::Row(
                    relation.clone(),
                    match change {
                        PC::Add => Change::Add,
                        PC::Remove => Change::Remove,
                        PC::Update => Change::Update,
                    },
                ),
                PO::EveryUnit => On::EveryUnit,
                PO::FinishIntegrity => On::Finish,
            };
            gates.push(Gate {
                name: name.clone(),
                authorization: gate.role == Role::Authorization,
                on,
                formula,
            });
        }
        gates
    } else {
        decode_gates(pi.get("gates").unwrap_or(&J::Arr(vec![])))?
    };
    let final_check = match pi.get("final_check") {
        None | Some(J::Null) => None,
        Some(c) => Some(c),
    };
    let st_empty = !matches!(spec.get("st"), Some(J::Arr(a)) if !a.is_empty());
    let base = pin_is_rooted(fx, &it.target)?;
    let mut work = Work::new(fx.lim.work);
    let mut firings = Work::new(fx.lim.firings);
    let mut unions = Work::new(fx.lim.unions);
    let refuse = |why: &str, detail: J| {
        Ok(Answer::Refused(J::obj(vec![
            ("refusal", J::s(why)),
            ("detail", detail),
        ])))
    };
    // A plan verified under a policy must come from that policy's own world, so
    // all of it is needed. A plot answers from whatever it is given, but what is
    // given must still belong to the expected target.
    let named = |names: &[&str]| names.iter().any(|name| fx.has(name));
    let mut inputs_checked = false;
    let past = match &admitted {
        None if named(&["world", "revision", "history"]) => {
            return refuse("world_cannot_be_checked_without_its_policy", J::Null)
        }
        None => None,
        Some(policy) => {
            let mut program = None;
            if verify && !fx.has("world") {
                return refuse("world_not_supplied", J::Null);
            }
            if fx.has("world") {
                let world = fx.input("world", "brix.oracle.world@1")?;
                program = authenticated_program(world, &it.target, policy)?;
                let Some(program) = program else {
                    return refuse("policy_manifest_mismatch", J::Null);
                };
                let ids = [
                    ("schema", crate::policy::schema_digest(&policy.schema)),
                    (
                        "policy",
                        crate::policy::policy_digest(&policy.schema.policy),
                    ),
                    ("program", program),
                    ("profile", policy.schema.profile.digest),
                ];
                let ids = J::obj(ids.map(|(k, d)| (k, J::s(&hex(&d)))).to_vec());
                if pi
                    .get("ids")
                    .is_some_and(|given| canon(given) != canon(&ids))
                {
                    return refuse("plan_names_other_world_identities", J::Null);
                }
            }
            if verify || named(&["revision", "history"]) {
                let past = match trusted_past(fx, &base, &now, &policy.schema, &mut work)? {
                    Ok(past) => past,
                    Err(answer) => return Ok(answer),
                };
                inputs_checked = program.is_some();
                Some((policy, past))
            } else {
                None
            }
        }
    };
    if let (Some((policy, past)), false) = (&past, verify) {
        // `verify_plan` checks the same rows when it resolves the adoptions.
        match crate::record::planned_adoptions(
            goal,
            None,
            (&sources, &frame, &now),
            &policy.schema,
            &base,
            past,
            &mut meters(&mut work, &mut firings, &mut unions),
        ) {
            Err(e) => return planning_halt(e),
            Ok(Err(why)) => return refuse(&why, J::Null),
            Ok(Ok(_)) => {}
        }
    }
    // The migration chase runs over the repaired destination, derived here
    // from the frame, releases, rewires and revisions; the actual current
    // rows stay the diff's and the schedule's starting point.
    let dest = match crate::plan::chase_dest(goal, &schema, &sources, &frame, &now, &mut work) {
        Ok(d) => d,
        Err(crate::plan::Stop::Limit(l)) => return Ok(Answer::Unfinished(l.into())),
        Err(crate::plan::Stop::Invalid(why)) => return Ok(Answer::Invalid(OErr::new("$", why))),
    };
    // The migration chase, verified or derived by the oracle's own chase.
    let mut mig = None;
    if let Some(plan) = supplied {
        let same = |a: Option<&J>, b: &J| a.is_some_and(|a| canon(a) == canon(b));
        if !same(plan.get("goal"), &goal_ref_j(goal))
            || !same(plan.get("bindings"), &J::Arr(it.bindings.clone()))
            || !same(plan.get("adoptions"), &it.refs)
        {
            return refuse("plan_is_for_another_intent", J::Null);
        }
        if !same(plan.get("current"), &it.target) {
            return refuse("plan_is_bound_to_another_parent", J::Null);
        }
        let want_spec = goal.get("spec_ref").cloned().unwrap_or(J::Null);
        if !same(Some(plan.get("spec").unwrap_or(&J::Null)), &want_spec) {
            return refuse("plan_names_another_spec", J::Null);
        }
        let record = plan.get("migration").filter(|m| !matches!(m, J::Null));
        if (st_empty && plan.get("migration").is_some())
            || (want_spec == J::Null && plan.get("spec").is_some())
        {
            return refuse("plan_has_an_unchecked_field", J::Null);
        }
        if st_empty != record.is_none() {
            return refuse("migration_record_does_not_match_the_goal", J::Null);
        }
        let none = J::Arr(vec![]);
        let docs = record.and_then(|m| m.get("adoption_docs")).unwrap_or(&none);
        let (J::Arr(refs), J::Arr(docs)) = (&it.refs, docs) else {
            return refuse("migration_record_is_malformed", J::Null);
        };
        if past.is_none() && !(refs.is_empty() && docs.is_empty()) {
            return refuse("adoption_documents_cannot_be_checked", J::Null);
        }
        if let Some((policy, past)) = &past {
            let resolved = match crate::record::planned_adoptions(
                goal,
                Some((refs, docs)),
                (&sources, &frame, &now),
                &policy.schema,
                &base,
                past,
                &mut meters(&mut work, &mut firings, &mut unions),
            ) {
                Err(e) => return planning_halt(e),
                Ok(Err(why)) => return refuse(&why, J::Null),
                Ok(Ok(adoptions)) => adoptions,
            };
            // Resolved values may be omitted, never contradicted.
            it.adoptions.sort_by_key(|a| a.birth);
            if !it.adoptions.is_empty() && it.adoptions != resolved {
                return refuse("intent_adoptions_are_not_the_documented_ones", J::Null);
            }
            it.adoptions = resolved;
        } else if !it.adoptions.is_empty() {
            return refuse("intent_adoptions_are_not_the_documented_ones", J::Null);
        }
        if let Some(rec) = record {
            let log = rec
                .get("log")
                .ok_or_else(|| OErr::new("$.plan.migration.log", "missing field"))?;
            match replay_claimed(
                log,
                goal,
                &schema,
                &sources[0].1,
                &dest,
                &it,
                &mut work,
                &mut firings,
                &mut unions,
            ) {
                Err(Stop::Work) => return Ok(Answer::Unfinished("work".into())),
                Err(Stop::Firings) => return Ok(Answer::Unfinished("firings".into())),
                Err(Stop::Unions) => return Ok(Answer::Unfinished("unions".into())),
                Err(Stop::Invalid(why)) => return Ok(Answer::Invalid(OErr::new("$", why))),
                Ok(Err((why, at))) => {
                    return refuse(
                        "migration_log_rejected",
                        J::obj(vec![("reason", J::s(why)), ("event", J::Int(at as i128))]),
                    )
                }
                Ok(Ok(_)) => {}
            }
        }
    }
    if !st_empty {
        use crate::migrate::Chase;
        let run = (|| -> Result<MigOut, Stop> {
            let mut chase = Chase::new(
                spec,
                &schema,
                &sources[0].1,
                &dest,
                &it.bindings,
                &it.adoptions,
                &mut work,
                &mut firings,
                &mut unions,
            )?;
            let (mut open, mut conflicts) = (0usize, Vec::new());
            while let Some(ev) = chase.step()? {
                match ev.get("kind") {
                    Some(J::Str(k)) if k == "open" => open += 1,
                    Some(J::Str(k)) if k == "conflict" || k == "tgd_conflict" => {
                        if let Some(r) = ev.get("row") {
                            if let (Some(J::Str(a)), Some(J::Str(b))) =
                                (r.get("relation"), r.get("key"))
                            {
                                conflicts.push((
                                    (a.clone(), b.clone()),
                                    "demanded row key is occupied by an incompatible row".into(),
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            let r = chase.finish()?;
            Ok(MigOut {
                demanded: r.demanded,
                denied: r.denied,
                clash: r.clash,
                open,
                conflicts,
            })
        })();
        match run {
            Ok(m) => mig = Some(m),
            Err(Stop::Work) => return Ok(Answer::Unfinished("work".into())),
            Err(Stop::Firings) => return Ok(Answer::Unfinished("firings".into())),
            Err(Stop::Unions) => return Ok(Answer::Unfinished("unions".into())),
            Err(Stop::Invalid(why)) => return Ok(Answer::Invalid(OErr::new("$", why))),
        }
    }
    let inp = PlanIn {
        schema: &schema,
        goal,
        sources,
        frame,
        now,
        gates,
        policy: admitted.as_ref(),
        final_check,
        mig,
    };
    let out = match plot_at(&inp, Some(&base), &mut work) {
        Ok(o) => o,
        Err(crate::plan::Stop::Limit(l)) => return Ok(Answer::Unfinished(l.into())),
        Err(crate::plan::Stop::Invalid(why)) => return Ok(Answer::Invalid(OErr::new("$", why))),
    };
    let outcome = |name: &str, rest: Vec<(&str, J)>| {
        let mut v = vec![("outcome", J::s(name))];
        v.extend(rest);
        J::obj(v)
    };
    Ok(match (out, supplied) {
        (PlotOut::Contradicted(c), None) => Answer::Contradicted(c),
        (PlotOut::Ready(p), None) => Answer::Done(outcome(
            "ready",
            vec![
                ("steps", p.steps_j()),
                ("edges", p.edges_j()),
                ("units", p.units_j()),
            ],
        )),
        (PlotOut::Satisfied { checked }, None) => {
            Answer::Done(outcome("satisfied", vec![("checked", J::Bool(checked))]))
        }
        (PlotOut::Blocked(r), None) => {
            Answer::Done(outcome("blocked", vec![("residual", J::Arr(r))]))
        }
        (PlotOut::NeedsBindings(n), None) => {
            Answer::Done(outcome("needs_bindings", vec![("open", J::Int(n as i128))]))
        }
        (PlotOut::Ready(p), Some(plan)) => {
            match diagnose_at(&p, plan, &inp, Some(&base), &mut work) {
                Err(crate::plan::Stop::Limit(l)) => return Ok(Answer::Unfinished(l.into())),
                Err(crate::plan::Stop::Invalid(why)) => {
                    return Ok(Answer::Invalid(OErr::new("$", why)))
                }
                Ok(Some((why, detail))) => return refuse(why, detail),
                Ok(None) => {
                    match crate::plan::identity_refusal(plan, &inp, pi.get("ids"), &mut work) {
                        Err(crate::plan::Stop::Limit(l)) => {
                            return Ok(Answer::Unfinished(l.into()))
                        }
                        Err(crate::plan::Stop::Invalid(why)) => {
                            return Ok(Answer::Invalid(OErr::new("$", why)))
                        }
                        Ok(Some((why, detail))) => return refuse(why, detail),
                        Ok(None) => Answer::Done(J::obj(vec![
                            ("verified", J::Bool(true)),
                            ("steps", J::Int(p.step_ids().len() as i128)),
                            ("units", J::Int(p.units.len() as i128)),
                            ("inputs_checked", J::Bool(inputs_checked)),
                        ])),
                    }
                }
            }
        }
        (_, Some(_)) => return refuse("no_plan_is_derivable_at_the_expected_target", J::Null),
    })
}

/// `impact` (F6 footprint classification, see [`crate::impact`]): `before` and
/// `after` rows plus the `claims` document (`brix.oracle.impact@1`).
fn impact_op(fx: &Fixture) -> Result<Answer, OErr> {
    let before = ground(fx.input("before", "brix.oracle.rows@1")?)?;
    let after = ground(fx.input("after", "brix.oracle.rows@1")?)?;
    let claims = fx.input("claims", "brix.oracle.impact@1")?;
    let mut work = Work::new(fx.lim.work);
    Ok(
        match crate::impact::impact(claims, &before, &after, &mut work)? {
            Ok(report) => Answer::Done(report),
            Err(limit) => Answer::Unfinished(limit.into()),
        },
    )
}

/// Bind the supplied Schema2 to the retained program bytes and the expected
/// base manifest. This authenticates neither the base itself nor the parent rows.
fn authenticated_program(
    world: &J,
    base: &J,
    admitted: &crate::policy::Admitted,
) -> Result<Option<Digest32>, OErr> {
    use brix_canon::{CanonWriter, Domain};
    use std::collections::BTreeSet;
    const PROGRAM: &str = "brix.world.proof-world-policy@2";
    let parts = keys_exact(world, "$.world", &["world_id", "program_hex"])?;
    let name = text(parts[0], "$.world.world_id")?;
    let raw = unhex(
        text(parts[1], "$.world.program_hex")?,
        "$.world.program_hex",
    )?;
    let envelope = parse(&raw, &Limits::BETA1)?;
    if name.is_empty()
        || name.len() > 256
        || envelope.get("format") != Some(&J::s(PROGRAM))
        || envelope.get("admitted_schema2").map(canon)
            != Some(canon(&crate::policy::enc_schema(&admitted.schema)))
    {
        return Ok(None);
    }
    let mut program = CanonWriter::new();
    program.write_tag(PROGRAM);
    program.write_bytes(&raw);
    let mut manifest = CanonWriter::new();
    manifest.write_tag("brix.world@1");
    manifest.write_ident("brix.world.transition@1");
    manifest.write_ident("brix.world.transition@1");
    manifest.write_str(name);
    manifest.write_str("genesis");
    let digest = *program.digest(Domain::Value).as_bytes();
    manifest.write_bytes(&digest);
    let relations = &admitted.schema.catalogue.relations;
    manifest.write_uint(relations.len() as u64);
    for (name, relation) in relations {
        // Map entry and declaration each carry the relation name.
        manifest.write_ident(name);
        manifest.write_ident(name);
        manifest.write_uint(1);
        manifest.write_ident(&relation.key_field);
        let fields: BTreeSet<_> = relation
            .attributes
            .keys()
            .chain(relation.arrows.keys())
            .collect();
        manifest.write_uint(fields.len() as u64);
        for field in fields {
            manifest.write_ident(field);
        }
        manifest.write_uint(0); // No secondary indexes in transition worlds.
    }
    let expected = J::s(&hex(manifest.digest(Domain::Value).as_bytes()));
    Ok((base.get("manifest_digest") == Some(&expected)).then_some(digest))
}

/// `rows` and every supplied ancestor, each checked against the pin or the
/// revision after it. `Err` is the answer to give instead.
fn trusted_past(
    fx: &Fixture,
    pin: &Pin,
    rows: &GRows,
    schema: &crate::policy::Schema2,
    work: &mut Work,
) -> Result<Result<crate::record::Past, Answer>, OErr> {
    let refused = |why: &str| Ok(Err(Answer::Refused(J::obj(vec![("refusal", J::s(why))]))));
    let optional =
        |name: &str, format: &str| fx.has(name).then(|| fx.input(name, format)).transpose();
    if rows.len() as u64 > fx.lim.rows {
        return Ok(Err(Answer::Unfinished("rows".into())));
    }
    let revision = optional("revision", "brix.oracle.revision@1")?;
    if pin.revision_seq != 0 && revision.is_none() {
        return refused("missing_parent_revision");
    }
    match parent::check(pin, revision, Some(rows), schema, work) {
        Err(e) if e.reason == "work" => return Ok(Err(Answer::Unfinished("work".into()))),
        Err(e) => return Err(e),
        Ok(false) => return refused("parent_revision_mismatch"),
        Ok(true) => {}
    }
    let history = optional("history", "brix.oracle.history@1")?;
    match history::authenticate(
        (pin, revision, rows.clone()),
        history,
        schema,
        work,
        fx.lim.rows,
    ) {
        Err(e) if matches!(e.reason.as_str(), "work" | "rows") => {
            Ok(Err(Answer::Unfinished(e.reason)))
        }
        Err(e) => Err(e),
        Ok(None) => refused("history_does_not_reach_the_base"),
        Ok(Some(past)) => Ok(Ok(past)),
    }
}

/// Proof records require a separately supplied base, schema, policy and
/// parent, plus brix.oracle.world@1 for the managed program. Non-genesis
/// bases require the parent revision. Other formats receive a canonical digest.
fn record(fx: &Fixture) -> Result<Answer, OErr> {
    let (_, r) = fx
        .inputs
        .iter()
        .find(|(k, _)| k == "record")
        .ok_or_else(|| OErr::new("$.body.inputs.record", "missing input"))?;
    let body = fx.any_input("record")?;
    const PROOF: &str = "brix.world.proof-transition-record@2";
    if r.format != PROOF && body.get("format") == Some(&J::s(PROOF)) {
        return Ok(Answer::Refused(J::obj(vec![(
            "refusal",
            J::s("record_format_mismatch"),
        )])));
    }
    if r.format == PROOF {
        if !fx.inputs.iter().any(|(k, _)| k == "policy") {
            return Ok(Answer::Refused(J::obj(vec![(
                "refusal",
                J::s("record_semantic_verification_requires_policy"),
            )])));
        }
        // Semantic verification: the record is re-derived, not just hashed.
        let policy = fx.admitted_policy()?.expect("policy input checked above");
        let policy = &policy;
        let policy_schema = &policy.schema;
        let schema_body = fx.input("schema", "brix.oracle.schema@1")?;
        if crate::policy::enc_schema(policy_schema)
            .get("catalogue")
            .map(canon)
            != Some(canon(schema_body))
        {
            return Ok(Answer::Refused(J::obj(vec![(
                "refusal",
                J::s("schema_catalogue_mismatch"),
            )])));
        }
        let base = fx.input("base", "brix.oracle.base@1")?;
        if body.get("request").and_then(|r| r.get("base")).map(canon) != Some(canon(base)) {
            return Ok(Answer::Refused(J::obj(vec![(
                "refusal",
                J::s("request_base_mismatch"),
            )])));
        }
        let program = if fx.inputs.iter().any(|(name, _)| name == "world") {
            authenticated_program(fx.input("world", "brix.oracle.world@1")?, base, policy)?
        } else {
            None
        };
        let Some(program) = program else {
            return Ok(Answer::Refused(J::obj(vec![(
                "refusal",
                J::s("policy_manifest_mismatch"),
            )])));
        };
        let parent = ground(fx.input("parent", "brix.oracle.rows@1")?)?;
        let mut work = Work::new(fx.lim.work);
        if parent.len() as u64 > fx.lim.rows {
            return Ok(Answer::Unfinished("rows".into()));
        }
        let pin = dec_pin(base, "$.base")?;
        if !fx.roots.is_empty() && !fx.roots.contains(&pin) {
            return Ok(Answer::Refused(J::obj(vec![(
                "refusal",
                J::s("base_outside_supplied_roots"),
            )])));
        }
        let past = match trusted_past(fx, &pin, &parent, policy_schema, &mut work)? {
            Ok(past) => past,
            Err(answer) => return Ok(answer),
        };
        let mut meters = crate::record::Meters {
            work: &mut work,
            firings: &mut Work::new(fx.lim.firings),
            unions: &mut Work::new(fx.lim.unions),
        };
        return Ok(
            match crate::record::verify(
                body,
                policy,
                &parent,
                &past,
                &mut meters,
                fx.lim.rows,
                program,
            ) {
                Err(e) if matches!(e.reason.as_str(), "work" | "rows" | "firings" | "unions") => {
                    Answer::Unfinished(e.reason)
                }
                Err(e) => Answer::Invalid(e),
                Ok(Ok(summary)) => Answer::Done(J::obj(vec![
                    ("format", J::s(&r.format)),
                    ("digest", J::s(&hex(&r.digest))),
                    (
                        "canonical_bytes",
                        J::Int(doc_bytes(&r.format, body).len() as i128),
                    ),
                    (
                        "bytes_hex",
                        J::Str(
                            doc_bytes(&r.format, body)
                                .iter()
                                .map(|b| format!("{b:02x}"))
                                .collect(),
                        ),
                    ),
                    ("manifest_checked", J::Bool(true)),
                    ("parent_checked", J::Bool(true)),
                    ("verification", summary),
                ])),
                Ok(Err(why)) => Answer::Refused(J::obj(vec![("refusal", J::s(&why))])),
            },
        );
    }
    let bytes = doc_bytes(&r.format, body);
    Ok(Answer::Done(J::obj(vec![
        ("format", J::s(&r.format)),
        ("digest", J::Str(hex(&doc_digest(&r.format, body)))),
        ("canonical_bytes", J::Int(bytes.len() as i128)),
    ])))
}

fn decode_rules(rules: &J) -> Result<Vec<Rule>, OErr> {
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
    Ok(rs)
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
    let (bytes, code, _) = answer_explained(input);
    (bytes, code)
}

/// As [`answer_bytes`], with the document that the answer only names by its
/// digest when it refuses, contradicts or cannot read the fixture.
pub fn answer_explained(input: &[u8]) -> (Vec<u8>, i32, Option<String>) {
    let answer = match decode_fixture(input) {
        Ok(fx) => run(&fx),
        Err(e) => Answer::Invalid(e),
    };
    let witnessed = |status: &str, format: &str, body: &J, code: i32| {
        let why = String::from_utf8_lossy(&canon(body)).into_owned();
        let doc = answer_doc(status, None, Some((format, body)), None);
        (canon(&doc), code, Some(format!("{status}: {why}")))
    };
    match answer {
        Answer::Done(body) => {
            let doc = answer_doc("completed", Some((RESULT_FORMAT, &body)), None, None);
            (canon(&doc), 0, None)
        }
        Answer::Unfinished(limit) => {
            let stop = J::obj(vec![("limit", J::s(&limit))]);
            let doc = answer_doc("unfinished", None, None, Some(stop));
            (canon(&doc), 0, None)
        }
        Answer::Refused(body) => witnessed("refused", "brix.oracle.refusal@1", &body, 0),
        Answer::Contradicted(body) => witnessed("contradicted", "brix.oracle.clash@1", &body, 0),
        Answer::Invalid(e) => {
            let body = J::obj(vec![("path", J::s(&e.path)), ("reason", J::s(&e.reason))]);
            witnessed("invalid", "brix.oracle.invalid@1", &body, 2)
        }
    }
}
