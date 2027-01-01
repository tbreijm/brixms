//! Independent replay of gate reports. The whole report is rebuilt and compared,
//! so nothing in a record is accepted on its own claim.
use super::ground::{ground, Stop};
use super::{decision, text, Id};
use crate::dpo::GRows;
use crate::json::{canon, OErr, J};
use crate::matcher::Work;
use crate::model::{doc_bytes, doc_digest, hex, Digest32};
use crate::policy::{self, Change, On, Requirement, Role, Schema2};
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
    let intent = match request.get("intent") {
        Some(intent) => format!(
            ",\"intent\":{}",
            String::from_utf8(super::wire::retained(intent)?).ok()?
        ),
        None => String::new(),
    };
    let purpose = request.get("purpose")?;
    let purpose_bytes = match text(purpose.get("kind"))? {
        "direct" if matches!(purpose, J::Obj(fields) if fields.len() == 1) => {
            br#"{"kind":"direct"}"#.to_vec()
        }
        "finish" => super::finish::purpose_bytes(purpose)?,
        "continue" => super::wire::continuation(purpose)?,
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
    let bytes = format!("{{\"base\":{base},\"request_key\":{},\"expected_result_digest\":{},\"purpose\":{},\"steps\":[{steps}]{intent}}}",field(request,"request_key")?,field(request,"expected_result_digest")?,String::from_utf8(purpose_bytes).ok()?);
    Some(declared_digest("brix.world.transition.request@2", &bytes))
}
fn hash(bytes: &[u8]) -> Digest {
    Digest::of(Domain::Value, bytes)
}

/// The digest of a document that production writes in declaration order.
fn declared_digest(tag: &str, body: &str) -> Digest32 {
    let mut w = CanonWriter::new();
    w.write_tag(tag);
    w.write_bytes(body.as_bytes());
    *w.digest(Domain::Value).as_bytes()
}

/// A decision requirement in declaration order, without its `kind`.
fn decision_document(requirement: &J) -> Option<String> {
    let J::Obj(inputs) = requirement.get("inputs")? else {
        return None;
    };
    let mut inputs: Vec<_> = inputs.iter().collect();
    inputs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let inputs = inputs
        .into_iter()
        .map(|(alias, input)| {
            let read = input.get("read")?;
            let read = match text(read.get("kind"))? {
                "fixed" => format!(
                    "{{\"kind\":\"fixed\",\"row\":{},\"field\":{}}}",
                    ordered(read.get("row")?, &["relation", "key"])?,
                    field(read, "field")?
                ),
                "subject" => ordered(read, &["kind", "field"])?,
                "path" => ordered(read, &["kind", "arrows", "field"])?,
                "incoming_count" => ordered(read, &["kind", "relation", "arrow"])?,
                _ => return None,
            };
            let ty = field(input, "ty")?;
            Some(format!(
                "{}:{{\"read\":{read},\"ty\":{ty}}}",
                raw(&J::s(alias))
            ))
        })
        .collect::<Option<Vec<_>>>()?
        .join(",");
    Some(format!(
        "{{\"source\":{},\"inputs\":{{{inputs}}},\"profile\":{}}}",
        field(requirement, "source")?,
        ordered(requirement.get("profile")?, &["format", "digest"])?
    ))
}

/// Identity of what a gate executes, whichever kind it is.
fn program_digest(requirement: &Requirement) -> Digest32 {
    if let Requirement::KernelHolds { prop, .. } = requirement {
        return doc_digest("brix.world.gate-formula@1", &policy::enc_formula(prop));
    }
    let document = decision_document(&policy::enc_requirement(requirement))
        .expect("an admitted decision requirement has every field");
    declared_digest("brix.world.gate-decision@1", &document)
}

fn kernel_evidence(
    binding: &J,
    limits: &policy::ProofLimits,
    prop: Vec<u8>,
    term_kind: Vec<u8>,
    reads: J,
) -> Option<(J, J)> {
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
        let subject_id = subject.as_ref().map(|(id, _)| *id);
        let rows = if gate.role == Role::Authorization {
            site.parent
        } else {
            site.result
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
                J::s(&hex(&program_digest(&gate.requirement))),
            ),
        ]);
        let derived = match &gate.requirement {
            Requirement::KernelHolds { prop, limits } => {
                ground(prop, limits, site.policy, rows, subject_id, work).and_then(|g| {
                    kernel_evidence(&target, limits, g.proposition, g.term, g.reads)
                        .map(|(reads, evidence)| (reads, evidence, None))
                        .ok_or(Stop::Refused("gate_proof_exceeds_its_limits"))
                })
            }
            requirement => {
                let binding = hash(&doc_bytes("brix.world.gate-binding@1", &target));
                let decided = decision::judge(
                    requirement,
                    site.policy,
                    rows,
                    subject_id,
                    binding,
                    report,
                    work,
                );
                decided.map(|d| (d.reads, d.evidence, Some(d.blobs)))
            }
        };
        let (reads, evidence, blobs) = match derived {
            Ok(derived) => derived,
            Err(Stop::Refused(why)) => return Ok(Err(why.into())),
            Err(Stop::Work) => return Err(OErr::new("$.record.gates", "work")),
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
        let mut wanted = vec![
            ("target", target),
            ("judged_at", judged),
            ("reads", reads),
            ("evidence", evidence),
        ];
        wanted.extend(blobs.map(|blobs| ("blobs", blobs)));
        let wanted = J::obj(wanted);
        if canon(report) != canon(&wanted) {
            return Ok(Err("gate_report_mismatch".into()));
        }
    }
    Ok(Ok(()))
}
