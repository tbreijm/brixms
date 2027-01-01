//! Finite-decision gate evidence: the retained input shard, audit bundle and
//! settlement receipt.
//!
//! Three things must agree. This crate reads the inputs and picks the winner
//! with its own evaluator. The authoritative checker, called through its public
//! verification API, establishes that the bundle settles this source at these
//! inputs. That checker accepts a step for *any* declared proposal, so the
//! bundle's one step must also be the winner's: without this, a well-formed
//! bundle for a losing proposal would pass.
use super::ground::{reads_doc, Stop};
use super::Id;
use crate::dpo::GRows;
use crate::gate::{decision::Decision, GSchema, GateOutcome};
use crate::json::{canon, J};
use crate::matcher::Work;
use crate::model::{canonical_i64, hex};
use crate::policy::{enc_schema, AttrTy, Input, InputRead, Requirement, Schema2};
use brix_canon::{CanonWriter, Digest, Domain};
use brix_lower::{
    check_finite_decision_audit_input_bundle_from_source_with_inputs_v1 as check_bundle,
    decode_audit_input_bundle_v1, AuditDecodeLimits, FiniteDecisionProgramId, InputSnapshot,
    InputValue, PlanLimitsV1,
};
use std::collections::BTreeMap;

const MAX_RULES: u64 = 256;

pub(super) struct Judged {
    pub reads: J,
    pub evidence: J,
    pub blobs: J,
}

fn refused<T>(why: &'static str) -> Result<T, Stop> {
    Err(Stop::Refused(why))
}

/// The raw value of one input and every row that was read for it, in order.
fn raw_input(
    read: &InputRead,
    schema: &Schema2,
    rows: &GRows,
    subject: Option<&Id>,
) -> Result<(String, Vec<Id>), Stop> {
    const MISSING: Stop = Stop::Refused("gate_reads_a_missing_value");
    let relation = |id: &Id| schema.catalogue.relations.get(&id.0).ok_or(MISSING);
    let subject = || subject.cloned().ok_or(MISSING);
    let mut visited = Vec::new();
    let mut value = |id: &Id, field: &str| {
        let fields = rows.get(id).ok_or(MISSING)?;
        visited.push(id.clone());
        if field == relation(id)?.key_field {
            return Ok(id.1.clone());
        }
        fields.get(field).cloned().ok_or(MISSING)
    };
    let raw = match read {
        InputRead::Fixed { row, field } => value(&(row.relation.clone(), row.key.clone()), field)?,
        InputRead::Subject { field } => value(&subject()?, field)?,
        InputRead::Path { arrows, field } => {
            let mut at = subject()?;
            for arrow in arrows {
                let target = relation(&at)?.arrows.get(arrow).ok_or(MISSING)?;
                at = (target.clone(), value(&at, arrow)?);
            }
            value(&at, field)?
        }
        InputRead::IncomingCount { relation, arrow } => {
            let target = subject()?;
            visited.extend(
                rows.iter()
                    .filter(|(id, fields)| {
                        id.0 == *relation && fields.get(arrow) == Some(&target.1)
                    })
                    .map(|(id, _)| id.clone()),
            );
            visited.len().to_string()
        }
    };
    Ok((raw, visited))
}

fn typed(ty: AttrTy, raw: &str) -> Result<(&'static str, InputValue), Stop> {
    let malformed = Stop::Refused("gate_reads_a_malformed_value");
    match ty {
        AttrTy::Str => Ok(("Str", InputValue::Str(raw.to_owned()))),
        AttrTy::Int => canonical_i64(raw)
            .map(|n| ("Int", InputValue::Int(n)))
            .map_err(|_| malformed),
        AttrTy::Bool => match raw {
            "true" => Ok(("Bool", InputValue::Bool(true))),
            "false" => Ok(("Bool", InputValue::Bool(false))),
            _ => Err(malformed),
        },
        // The independent evaluator has no date inputs to compare with.
        AttrTy::Date => refused("gate_decision_program_not_supported"),
    }
}

fn unhex(j: Option<&J>) -> Option<Vec<u8>> {
    let J::Str(s) = j? else { return None };
    if s.len() % 2 != 0 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// The generator that settling `winner` commits, between the worlds the
/// checker has already confirmed for this program.
fn generator(program: Digest, winner: &str, src: Digest, dst: Digest) -> Digest {
    let mut w = CanonWriter::new();
    w.write_tag("brix.l3.finite-decision.generator@1");
    w.write_bytes(program.as_bytes());
    w.write_ident(winner);
    w.write_bytes(src.as_bytes());
    w.write_bytes(dst.as_bytes());
    Digest::of(Domain::Value, &w.finish())
}

/// Re-derive the whole report body of a decision gate. `report` supplies only
/// the bundle and the program identity to check; the caller compares the rest.
pub(super) fn judge(
    requirement: &Requirement,
    schema: &Schema2,
    rows: &GRows,
    subject: Option<&Id>,
    binding: Digest,
    report: &J,
    work: &mut Work,
) -> Result<Judged, Stop> {
    let Requirement::DecisionAllows { source, inputs, .. } = requirement else {
        return refused("gate_evidence_kind_mismatch");
    };
    let bundle_bytes = report
        .get("blobs")
        .and_then(|blobs| unhex(blobs.get("bundle_hex")))
        .ok_or(Stop::Refused("gate_decision_bundle_malformed"))?;
    let cost = rows.len() as u64 * (1 + inputs.len() as u64);
    if !work.charge(cost + (source.len() + bundle_bytes.len()) as u64) {
        return Err(Stop::Work);
    }

    let catalogue = enc_schema(schema);
    let winner = {
        let catalogue = catalogue.get("catalogue").expect("encoded catalogue");
        let relations = GSchema::decode(catalogue)
            .map_err(|_| Stop::Refused("gate_decision_program_not_supported"))?;
        let program = Decision::compile(requirement)
            .map_err(|_| Stop::Refused("gate_decision_program_not_supported"))?;
        match program.evaluate(&relations, rows, subject.cloned(), work) {
            GateOutcome::Judged {
                holds: true,
                witness: J::Str(name),
            } => name,
            GateOutcome::Judged { .. } => return refused("gate_does_not_hold"),
            GateOutcome::Unresolved(_) => return refused("gate_decision_is_unresolved"),
            GateOutcome::Stopped(_) => return Err(Stop::Work),
        }
    };

    let mut footprint = CanonWriter::new();
    footprint.write_tag("brix.world.gate-reads@1");
    let (mut lookups, mut extents) = (0u64, 0u64);
    let mut shard = Vec::new();
    let mut values = BTreeMap::new();
    for (alias, Input { read, ty }) in inputs {
        let (raw, visited) = raw_input(read, schema, rows, subject)?;
        lookups += 1 + visited.len() as u64;
        footprint.write_str(alias);
        footprint.write_str(&raw);
        for (relation, key) in &visited {
            footprint.write_str(relation);
            footprint.write_str(key);
        }
        if let (InputRead::IncomingCount { relation, arrow }, Some(target)) = (read, subject) {
            extents += 1;
            footprint.write_tag("incoming");
            for part in [relation, arrow, &target.0, &target.1] {
                footprint.write_str(part);
            }
        }
        let (sort, value) = typed(*ty, &raw)?;
        shard.push((alias.clone(), J::Str(format!("{sort}:{raw}"))));
        values.insert(alias.clone(), value);
    }
    let shard = canon(&J::Obj(shard));

    let claimed = report
        .get("evidence")
        .and_then(|e| e.get("proof"))
        .and_then(|proof| unhex(proof.get("expected_program")))
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .ok_or(Stop::Refused("gate_decision_bundle_malformed"))?;
    let limits = AuditDecodeLimits::strict();
    let bundle = decode_audit_input_bundle_v1(&bundle_bytes, &limits)
        .map_err(|_| Stop::Refused("gate_decision_bundle_malformed"))?;
    let checked = check_bundle(
        source.as_bytes(),
        FiniteDecisionProgramId(Digest::from_bytes(claimed)),
        brix_syntax::ParseLimits::strict(),
        &PlanLimitsV1 {
            max_selected_rules: MAX_RULES,
            ..PlanLimitsV1::generous()
        },
        &bundle,
        &limits,
        &InputSnapshot::from_values(values),
    )
    .map_err(|_| Stop::Refused("gate_decision_bundle_not_verified"))?;
    let ([receipt], [entry]) = (checked.receipt_ids.as_slice(), bundle.entries.as_slice()) else {
        return refused("gate_decision_bundle_not_verified");
    };
    let program = checked.program.digest();
    let step = &entry.step_material;
    let committed = generator(program, &winner, step.src.digest(), step.dst.digest());
    if !matches!(step.generators.as_slice(), [only] if only.digest() == committed) {
        return refused("gate_decision_bundle_settles_another_proposal");
    }
    // One value has one encoding, so the retained bytes are the checked ones.
    if bundle.encode(&limits).ok().as_deref() != Some(&bundle_bytes) {
        return refused("gate_decision_bundle_malformed");
    }

    let digest = |d: Digest| J::s(&hex(d.as_bytes()));
    let reference =
        |format: &str, d: Digest| J::obj(vec![("format", J::s(format)), ("digest", digest(d))]);
    let bytes_hex =
        |bytes: &[u8]| J::Str(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
    Ok(Judged {
        reads: reads_doc(footprint, extents, lookups),
        evidence: J::kind(
            "decision",
            vec![(
                "proof",
                J::obj(vec![
                    ("binding", digest(binding)),
                    ("expected_program", digest(program)),
                    (
                        "inputs",
                        reference(
                            "brix.world.gate-input-shard@1",
                            Digest::of(Domain::Value, &shard),
                        ),
                    ),
                    (
                        "bundle",
                        reference("brix.world.gate-audit-bundle@1", checked.bundle_id.digest()),
                    ),
                    ("decision_context", digest(checked.context.digest())),
                    ("candidate", J::s(&winner)),
                    ("allowed", J::Bool(true)),
                    ("receipt", digest(receipt.digest())),
                ]),
            )],
        ),
        blobs: J::obj(vec![
            ("inputs_hex", bytes_hex(&shard)),
            ("bundle_hex", bytes_hex(&bundle_bytes)),
        ]),
    })
}
