//! Independent replay of supported formula gate reports. Unsupported formulae
//! and decision evidence remain refused rather than accepted on their claims.
use super::{text, Id};
use crate::dpo::GRows;
use crate::json::{canon, OErr, J};
use crate::matcher::Work;
use crate::model::{doc_bytes, doc_digest, hex, Digest32};
use crate::policy::{
    self, AttrTy, Change, Formula, GTerm, On, Op, Requirement, Role, Scalar, Schema2, VarRef,
};
use brix_canon::{CanonWriter, Digest, Domain};

fn raw(j: &J) -> String {
    String::from_utf8(canon(j)).expect("JSON is UTF-8")
}
fn field(j: &J, k: &str) -> Option<String> {
    j.get(k).map(raw)
}
fn ordered(j: &J, fields: &[&str]) -> Option<String> {
    Some(format!(
        "{{{}}}",
        fields
            .iter()
            .map(|k| Some(format!("{}:{}", raw(&J::s(k)), field(j, k)?)))
            .collect::<Option<Vec<_>>>()?
            .join(",")
    ))
}
fn rows(j: &J) -> Option<String> {
    let J::Arr(rows) = j else { return None };
    Some(format!(
        "[{}]",
        rows.iter()
            .map(|r| {
                let id = ordered(r.get("id")?, &["relation", "key"])?;
                Some(format!(
                    "{{\"id\":{id},\"fields\":{}}}",
                    field(r, "fields")?
                ))
            })
            .collect::<Option<Vec<_>>>()?
            .join(",")
    ))
}
fn rule(j: &J) -> Option<String> {
    Some(format!(
        "{{\"left\":{},\"interface\":{},\"right\":{}}}",
        rows(j.get("left")?)?,
        rows(j.get("interface")?)?,
        rows(j.get("right")?)?
    ))
}
pub(super) fn request_digest(request: &J) -> Option<Digest32> {
    if request.get("intent").is_some() {
        return None;
    }
    let purpose = request.get("purpose")?;
    let purpose_bytes = match text(purpose.get("kind"))? {
        "direct" if matches!(purpose, J::Obj(fields) if fields.len() == 1) => {
            br#"{"kind":"direct"}"#.to_vec()
        }
        "finish" => super::finish::purpose_bytes(purpose)?,
        _ => return None,
    };
    let base = ordered(
        request.get("base")?,
        &["manifest_digest", "revision_seq", "revision_digest"],
    )?;
    let J::Arr(steps) = request.get("steps")? else {
        return None;
    };
    let steps = steps
        .iter()
        .map(|s| {
            if text(s.get("form")) == Some("rule2") {
                Some(format!(
                    "{{\"form\":\"rule2\",\"rule\":{}}}",
                    rule(s.get("rule")?)?
                ))
            } else {
                rule(s)
            }
        })
        .collect::<Option<Vec<_>>>()?
        .join(",");
    let bytes = format!("{{\"base\":{base},\"request_key\":{},\"expected_result_digest\":{},\"purpose\":{},\"steps\":[{steps}]}}",field(request,"request_key")?,field(request,"expected_result_digest")?,String::from_utf8(purpose_bytes).ok()?);
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.transition.request@2");
    w.write_bytes(bytes.as_bytes());
    Some(*w.digest(Domain::Value).as_bytes())
}
fn hash(bytes: &[u8]) -> Digest {
    Digest::of(Domain::Value, bytes)
}

struct GroundProof {
    proposition: Vec<u8>,
    term: Vec<u8>,
    reads: J,
}

fn ground_atomic(
    formula: &Formula,
    policy: &Schema2,
    rows: &GRows,
    subject: Option<&Id>,
    work: &mut Work,
) -> Result<Option<GroundProof>, OErr> {
    let mut reads = CanonWriter::new();
    reads.write_tag("brix.world.gate-reads@1");
    let mut lookups = 0u64;
    let mut term = |term: &GTerm| -> Result<Option<Scalar>, OErr> {
        let (mut id, arrows, field, fixed) = match term {
            GTerm::Lit(s) => return Ok(Some(s.clone())),
            GTerm::Field {
                var: VarRef::Subject,
                arrows,
                field,
            } => {
                let Some(id) = subject else { return Ok(None) };
                (id.clone(), arrows.as_slice(), field.as_str(), false)
            }
            GTerm::Fixed { row, field } => (
                (row.relation.clone(), row.key.clone()),
                &[][..],
                field.as_str(),
                true,
            ),
            _ => return Ok(None),
        };
        for (index, arrow) in arrows
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(field))
            .enumerate()
        {
            let Some(relation) = policy.catalogue.relations.get(&id.0) else {
                return Ok(None);
            };
            let last = index == arrows.len();
            let is_key = last && arrow == relation.key_field;
            let value = if is_key && !fixed {
                id.1.clone()
            } else {
                if !work.charge(1) {
                    return Err(OErr::new("$.record.gates", "work"));
                }
                let Some(fields) = rows.get(&id) else {
                    return Ok(None);
                };
                let value = if arrow == relation.key_field {
                    Some(&id.1)
                } else {
                    fields.get(arrow)
                };
                let Some(value) = value else { return Ok(None) };
                reads.write_tag("lookup");
                reads.write_str(&id.0);
                reads.write_str(&id.1);
                reads.write_str(arrow);
                reads.write_str(value);
                lookups += 1;
                value.clone()
            };
            if !last {
                let Some(target) = relation.arrows.get(arrow) else {
                    return Ok(None);
                };
                id = (target.clone(), value);
                continue;
            }
            let scalar = match relation
                .attributes
                .get(arrow)
                .copied()
                .unwrap_or(AttrTy::Str)
            {
                AttrTy::Str => Scalar::Str(value),
                AttrTy::Int => match crate::model::canonical_i64(&value) {
                    Ok(v) => Scalar::Int(v),
                    Err(_) => return Ok(None),
                },
                AttrTy::Bool => match value.as_str() {
                    "true" => Scalar::Bool(true),
                    "false" => Scalar::Bool(false),
                    _ => return Ok(None),
                },
                AttrTy::Date if crate::model::valid_date(&value) => Scalar::Date(value),
                AttrTy::Date => return Ok(None),
            };
            return Ok(Some(scalar));
        }
        Ok(None)
    };
    let mut prop = CanonWriter::new();
    let mut proof = CanonWriter::new();
    match formula {
        Formula::True => {
            let top = hash(b"brix.kernel.gate.top@1");
            let object = |w: &mut CanonWriter| w.write_enum(0, |w| w.write_bytes(top.as_bytes()));
            prop.write_enum(4, |w| {
                object(w);
                object(w);
            });
            proof.write_enum(10, object);
        }
        Formula::Cmp { op, lhs, rhs } => {
            let (Some(a), Some(b)) = (term(lhs)?, term(rhs)?) else {
                return Ok(None);
            };
            let ordering = match (&a, &b) {
                (Scalar::Int(a), Scalar::Int(b)) => a.cmp(b),
                // Both operands have passed Gregorian YYYY-MM-DD validation.
                (Scalar::Date(a), Scalar::Date(b)) => a.cmp(b),
                (Scalar::Str(a), Scalar::Str(b)) if a.len() <= 4096 && b.len() <= 4096 => a.cmp(b),
                (Scalar::Bool(a), Scalar::Bool(b)) if matches!(op, Op::Eq | Op::Ne) => a.cmp(b),
                _ => return Ok(None),
            };
            let holds = match op {
                Op::Lt => ordering.is_lt(),
                Op::Le => ordering.is_le(),
                Op::Gt => ordering.is_gt(),
                Op::Ge => ordering.is_ge(),
                Op::Eq => ordering.is_eq(),
                Op::Ne => ordering.is_ne(),
            };
            if !holds {
                return Ok(None);
            }
            let scalar = |w: &mut CanonWriter, s: &Scalar| match s {
                Scalar::Int(v) => {
                    w.write_uint(0);
                    w.write_int(*v);
                }
                Scalar::Str(v) => {
                    w.write_uint(1);
                    w.write_str(v);
                }
                Scalar::Bool(v) => {
                    w.write_uint(2);
                    w.write_bool(*v);
                }
                Scalar::Date(v) => {
                    w.write_uint(3);
                    w.write_str(v);
                }
            };
            let scalar_id = |s: &Scalar| {
                let mut w = CanonWriter::new();
                w.write_tag("brix.kernel.scalar@1");
                scalar(&mut w, s);
                w.digest(Domain::Value)
            };
            let a_id = scalar_id(&a);
            let b_id = scalar_id(&b);
            let object =
                |w: &mut CanonWriter, id: Digest| w.write_enum(0, |w| w.write_bytes(id.as_bytes()));
            if matches!(op, Op::Eq) {
                prop.write_enum(4, |w| {
                    object(w, a_id);
                    object(w, b_id);
                });
                proof.write_enum(10, |w| object(w, a_id));
            } else {
                let ordinal = match op {
                    Op::Lt => 0,
                    Op::Le => 1,
                    Op::Gt => 2,
                    Op::Ge => 3,
                    Op::Eq => 4,
                    Op::Ne => 5,
                };
                let sort = match a {
                    Scalar::Int(_) => 0,
                    Scalar::Str(_) => 1,
                    Scalar::Bool(_) => 2,
                    Scalar::Date(_) => 3,
                };
                let mut pred = CanonWriter::new();
                pred.write_tag("brix.kernel.scalar-cmp@1");
                pred.write_uint(ordinal);
                pred.write_uint(sort);
                let pred = pred.digest(Domain::Value);
                prop.write_enum(6, |w| {
                    w.write_bytes(pred.as_bytes());
                    let mut a = CanonWriter::new();
                    object(&mut a, a_id);
                    let mut b = CanonWriter::new();
                    object(&mut b, b_id);
                    w.write_list([a.finish(), b.finish()]);
                });
                proof.write_enum(19, |w| {
                    w.write_uint(ordinal);
                    scalar(w, &a);
                    scalar(w, &b);
                });
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(GroundProof {
        proposition: prop.finish(),
        term: proof.finish(),
        reads: J::obj(vec![
            (
                "footprint",
                J::s(&hex(reads.digest(Domain::Value).as_bytes())),
            ),
            ("extents", J::Int(0)),
            ("lookups", J::Int(i128::from(lookups))),
        ]),
    }))
}
fn atomic_evidence(
    binding: &J,
    limits: &policy::ProofLimits,
    prop: Vec<u8>,
    term_kind: Vec<u8>,
    reads: J,
) -> Option<(J, J)> {
    if limits.nodes < 1 || limits.depth < 1 || limits.steps < 8 {
        return None;
    }
    let binding_bytes = doc_bytes("brix.world.gate-binding@1", binding);
    let bind_hash = hash(&binding_bytes);
    let ids = binding.get("ids")?;
    let program = J::obj(vec![
        ("schema", ids.get("schema")?.clone()),
        ("policy", ids.get("policy")?.clone()),
        ("managed_program", ids.get("program")?.clone()),
        ("gate_program", binding.get("gate_program")?.clone()),
    ]);
    let program_hash = hash(&doc_bytes("brix.world.gate-program-summary@1", &program));
    let mut ctx = CanonWriter::new();
    ctx.write_bytes(b"brix.semantic.context-model");
    ctx.write_uint(2);
    ctx.write_enum(0, |_| {});
    for (name, digest) in [
        ("brix.world.gate-program-summary@1", program_hash),
        ("brix.world.gate-binding@1", bind_hash),
    ] {
        ctx.write_enum(1, |w| {
            w.write_ident(name);
            w.write_bytes(digest.as_bytes());
        });
    }
    for _ in 0..4 {
        ctx.write_ident("brix.world.transition");
    }
    ctx.write_uint(0);
    ctx.write_enum(0, |_| {});
    ctx.write_uint(0);
    ctx.write_uint(u64::MAX);
    for _ in 0..3 {
        ctx.write_enum(0, |_| {});
    }
    for s in [
        "brix.world.transition",
        "brix.world.transition",
        "brix.kernel.gate@1",
        "brix.proof@1",
        "none",
    ] {
        ctx.write_ident(s);
    }
    for n in [0, u64::MAX, limits.steps, u64::from(limits.depth)] {
        ctx.write_uint(n);
    }
    ctx.write_uint(0);
    let context = hash(&ctx.finish());
    let mut term = CanonWriter::new();
    term.write_bytes(context.as_bytes());
    let mut term = term.finish();
    term.extend_from_slice(&term_kind);
    if term.len() > limits.bytes as usize {
        return None;
    }
    let mut verifier = CanonWriter::new();
    verifier.write_str("brix.kernel.gate@1");
    let verifier = verifier.digest(Domain::Value);
    let mut cert = CanonWriter::new();
    cert.write_bytes(b"brix.kernel.gate-certificate");
    cert.write_uint(1);
    cert.write_bytes(verifier.as_bytes());
    cert.write_bytes(context.as_bytes());
    cert.write_bytes(&prop);
    cert.write_bytes(&term);
    let cert = cert.digest(Domain::Value);
    Some((
        reads,
        J::kind(
            "kernel",
            vec![(
                "proof",
                J::obj(vec![
                    ("binding", J::s(&hex(bind_hash.as_bytes()))),
                    (
                        "context",
                        J::obj(vec![
                            ("format", J::s("brix.context.model@2")),
                            ("digest", J::s(&hex(context.as_bytes()))),
                        ]),
                    ),
                    ("context_id", J::s(&hex(context.as_bytes()))),
                    ("proposition_id", J::s(&hex(hash(&prop).as_bytes()))),
                    ("polarity", J::s("holds")),
                    ("grade", J::s("proven")),
                    (
                        "trusted_components",
                        J::Arr(vec![J::s("brix-kernel"), J::s("inst")]),
                    ),
                    (
                        "term_hex",
                        J::Str(term.iter().map(|b| format!("{b:02x}")).collect()),
                    ),
                    ("verifier", J::s(&hex(verifier.as_bytes()))),
                    ("certificate", J::s(&hex(cert.as_bytes()))),
                ]),
            )],
        ),
    ))
}

pub(super) struct Site<'a> {
    pub policy: &'a Schema2,
    pub base: &'a J,
    pub request_digest: Option<Digest32>,
    pub site: &'a J,
    pub before: &'a str,
    pub after: &'a str,
    pub unit_result: &'a str,
    pub parent_digest: &'a str,
    pub changes: &'a [(Id, Change)],
    pub net: bool,
    pub finish: bool,
    pub program: Digest32,
    pub parent: &'a GRows,
    pub result: &'a GRows,
}

pub(super) fn check(
    site: Site<'_>,
    reports: &J,
    work: &mut Work,
) -> Result<Result<(), String>, OErr> {
    let J::Arr(reports) = reports else {
        return Ok(Err("gate_reports_malformed".into()));
    };
    let mut expected = Vec::new();
    for (name, g) in &site.policy.policy.gates {
        if !work.charge(1) {
            return Err(OErr::new("$.record.gates", "work"));
        }
        match &g.on {
            On::Row { relation, change } => {
                let mut rows = Vec::new();
                for (id, c) in site.changes {
                    if !work.charge(1) {
                        return Err(OErr::new("$.record.gates", "work"));
                    }
                    if &id.0 == relation && c == change {
                        if expected.len() + rows.len() >= reports.len() {
                            return Ok(Err("gate_report_count_mismatch".into()));
                        }
                        rows.push((id, c));
                    }
                }
                rows.sort_by(|a, b| a.0.cmp(b.0));
                for (id, _) in rows {
                    expected.push((name, g, Some((id, *change))));
                }
            }
            On::EveryUnit if site.net => {
                if expected.len() >= reports.len() {
                    return Ok(Err("gate_report_count_mismatch".into()));
                }
                expected.push((name, g, None));
            }
            On::FinishIntegrity if site.finish => {
                if expected.len() >= reports.len() {
                    return Ok(Err("gate_report_count_mismatch".into()));
                }
                expected.push((name, g, None));
            }
            _ => {}
        }
    }
    if reports.len() != expected.len() {
        return Ok(Err("gate_report_count_mismatch".into()));
    }
    if expected.is_empty() {
        return Ok(Ok(()));
    }
    let Some(req_digest) = site.request_digest else {
        return Ok(Err("gate_request_form_not_supported".into()));
    };
    for (report, (name, gate, subject)) in reports.iter().zip(expected) {
        if !work.charge(6) {
            return Err(OErr::new("$.record.gates", "work"));
        }
        let Requirement::KernelHolds { prop, limits } = &gate.requirement else {
            return Ok(Err("gate_evidence_not_yet_supported".into()));
        };
        let subject_id = subject.as_ref().map(|(id, _)| *id);
        let rows = if gate.role == Role::Authorization {
            site.parent
        } else {
            site.result
        };
        let Some(grounded) = ground_atomic(prop, site.policy, rows, subject_id, work)? else {
            return Ok(Err("gate_evidence_not_yet_supported_or_false".into()));
        };
        let role = match gate.role {
            Role::Authorization => "authorization",
            Role::Integrity => "integrity",
        };
        let action = subject.as_ref().map_or(J::Null, |(id, c)| {
            J::obj(vec![
                ("relation", J::s(&id.0)),
                (
                    "change",
                    J::s(match c {
                        Change::Add => "add",
                        Change::Remove => "remove",
                        Change::Update => "update",
                    }),
                ),
            ])
        });
        let subject = subject.map_or(J::Null, |(id, _)| {
            J::obj(vec![("relation", J::s(&id.0)), ("key", J::s(&id.1))])
        });
        let target = J::obj(vec![
            (
                "ids",
                J::obj(vec![
                    ("schema", J::s(&hex(&policy::schema_digest(site.policy)))),
                    (
                        "policy",
                        J::s(&hex(&policy::policy_digest(&site.policy.policy))),
                    ),
                    ("program", J::s(&hex(&site.program))),
                    ("profile", J::s(&hex(&site.policy.profile.digest))),
                ]),
            ),
            ("parent", site.base.clone()),
            ("request", J::s(&hex(&req_digest))),
            ("site", site.site.clone()),
            ("site_before", J::s(site.before)),
            ("site_after", J::s(site.after)),
            ("unit_result", J::s(site.unit_result)),
            ("action", action),
            ("subject", subject),
            ("gate", J::s(name)),
            ("role", J::s(role)),
            (
                "gate_program",
                J::s(&hex(&doc_digest(
                    "brix.world.gate-formula@1",
                    &policy::enc_formula(prop),
                ))),
            ),
        ]);
        let Some((reads, evidence)) = atomic_evidence(
            &target,
            limits,
            grounded.proposition,
            grounded.term,
            grounded.reads,
        ) else {
            return Ok(Err("gate_limits_unsupported".into()));
        };
        let judged = J::obj(vec![
            (
                "side",
                J::s(if gate.role == Role::Authorization {
                    "parent"
                } else {
                    "result"
                }),
            ),
            ("parent", site.base.clone()),
            (
                "rows",
                J::s(if gate.role == Role::Authorization {
                    site.parent_digest
                } else {
                    site.after
                }),
            ),
        ]);
        let wanted = J::obj(vec![
            ("target", target),
            ("judged_at", judged),
            ("reads", reads),
            ("evidence", evidence),
        ]);
        if canon(report) != canon(&wanted) {
            return Ok(Err("gate_report_mismatch".into()));
        }
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{parse, Limits};
    #[test]
    fn false_equality_is_not_positive_evidence() {
        let doc = parse(br#"{"catalogue":{"relations":{"A":{"key_field":"id","attributes":{"n":"int"},"arrows":{}}},"equations":[]},"policy":{"actions":[],"immutable_fields":[],"gates":{},"denials":[]},"profile":{"format":"brix.world.replay-profile@1","digest":"0000000000000000000000000000000000000000000000000000000000000000"}}"#, &Limits::BETA1).unwrap();
        let policy = policy::dec_schema(&doc, "$").unwrap();
        let id = ("A".to_owned(), "a".to_owned());
        let rows = GRows::from([(
            id.clone(),
            [("n".to_owned(), "5".to_owned())].into_iter().collect(),
        )]);
        let formula = Formula::Cmp {
            op: Op::Eq,
            lhs: GTerm::Field {
                var: VarRef::Subject,
                arrows: vec![],
                field: "n".into(),
            },
            rhs: GTerm::Lit(Scalar::Int(4)),
        };
        assert!(
            ground_atomic(&formula, &policy, &rows, Some(&id), &mut Work::unbounded())
                .unwrap()
                .is_none()
        );
    }
}
