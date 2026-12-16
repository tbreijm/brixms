//! Operator commands for the managed-world transition profile.

use brix_kb::strict_json::MAX_KB_JSON_BYTES;
use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, Base, Preview, PreviewError, Rule, Schema,
    TransitionRequest,
};
use brix_kb::world::WorldError;
use serde_json::{json, Value};
use std::io::Read;
use std::path::Path;

use crate::cli::{TransitionOp, EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS, EXIT_USAGE_OR_IO};
use crate::json::emit_result_json;

const RESULT_SCHEMA: &str = "brix.cli.world-transition-result@1";

pub(super) fn execute(op: &TransitionOp) -> u8 {
    if let TransitionOp::F8(args) = op {
        return super::world_transition_f8::execute(args);
    }
    let (exit, payload) = match run(op) {
        Ok(payload) => (EXIT_SUCCESS, payload),
        Err(error) => refusal(error),
    };
    emit_result_json(&payload);
    exit
}

fn run(op: &TransitionOp) -> Result<Value, PreviewError> {
    match op {
        TransitionOp::F8(_) => unreachable!("F8 commands are dispatched before `run`"),
        TransitionOp::Init {
            dir,
            world_id,
            schema,
        } => {
            let schema = read(schema, Schema::from_json)?;
            Ok(json!(init(dir, world_id, &schema)?))
        }
        TransitionOp::Status { dir } => Ok(json!(current_base(dir)?)),
        TransitionOp::Preview {
            dir,
            schema,
            base,
            rule,
            request_key,
        } => {
            let schema = read(schema, Schema::from_json)?;
            let base = read(base, Base::from_json)?;
            let rule = read(rule, Rule::from_json)?;
            match preview(dir, base, &schema, &rule)? {
                Preview::Blocked(violation) => Err(PreviewError::Blocked(Box::new(violation))),
                Preview::Ready {
                    result_digest,
                    gate_reports,
                    ..
                } => {
                    let proposal = TransitionRequest::new(base, rule, request_key, result_digest)?;
                    if !gate_reports.is_empty() {
                        eprintln!(
                            "{}",
                            json!({
                                "schema": RESULT_SCHEMA,
                                "status": "gates-checked",
                                "gates": gate_reports,
                            })
                        );
                    }
                    Ok(json!(proposal))
                }
            }
        }
        TransitionOp::Apply {
            dir,
            schema,
            proposal,
        } => {
            let schema = read(schema, Schema::from_json)?;
            let proposal = read(proposal, TransitionRequest::from_json)?;
            let receipt = apply(
                dir,
                proposal.base,
                &schema,
                &proposal.rule,
                &proposal.request_key,
                proposal.expected_result_digest,
            )?;
            Ok(json!({
                "schema": RESULT_SCHEMA,
                "status": "committed",
                "revision_seq": receipt.revision_seq,
                "revision_digest": receipt.revision_digest.to_hex(),
                "request_key": receipt.idempotency_key,
                "is_idempotent_replay": receipt.is_idempotent_replay,
            }))
        }
        TransitionOp::Verify {
            dir,
            schema,
            revision,
            expect_digest,
        } => {
            let expected =
                super::world::parse_digest_hex(expect_digest).map_err(PreviewError::Document)?;
            let schema = read(schema, Schema::from_json)?;
            let result = verify(dir, &schema, *revision, expected)?;
            Ok(json!({
                "schema": RESULT_SCHEMA,
                "status": "verified",
                "revision_seq": revision,
                "revision_digest": expected.to_hex(),
                "result_digest": result.to_hex(),
            }))
        }
    }
}

fn read<T>(path: &Path, decode: fn(&[u8]) -> Result<T, PreviewError>) -> Result<T, PreviewError> {
    let io = |error: std::io::Error| {
        WorldError::Io(std::io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        ))
    };
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(io)?
        .take(MAX_KB_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() > MAX_KB_JSON_BYTES {
        return Err(PreviewError::BudgetExceeded);
    }
    decode(&bytes).map_err(|error| match error {
        PreviewError::Document(message) => {
            PreviewError::Document(format!("{}: {message}", path.display()))
        }
        error => error,
    })
}

fn refusal(error: PreviewError) -> (u8, Value) {
    let exit = match &error {
        PreviewError::World(WorldError::Io(_)) => EXIT_USAGE_OR_IO,
        _ => EXIT_REJECTED_OR_UNKNOWN,
    };
    let payload = match &error {
        PreviewError::Blocked(violation) => json!({
            "schema": RESULT_SCHEMA,
            "status": "blocked",
            "blocker": violation,
        }),
        PreviewError::World(WorldError::StaleBaseRevision { expected, current }) => json!({
            "schema": RESULT_SCHEMA,
            "status": "stale",
            "expected_revision": expected,
            "current_revision": current,
        }),
        PreviewError::GateInconclusive { gate, reason } => json!({
            "schema": RESULT_SCHEMA,
            "status": "inconclusive",
            "gate": gate,
            "reason": reason,
        }),
        PreviewError::IncompleteCatalogue
        | PreviewError::IncompleteScan(_)
        | PreviewError::BudgetExceeded
        | PreviewError::World(WorldError::RevisionNotFound(_) | WorldError::RevisionCompacted(_)) =>
        {
            json!({
                "schema": RESULT_SCHEMA,
                "status": "inconclusive",
                "reason": format!("{error:?}"),
            })
        }
        PreviewError::World(WorldError::Io(error)) => json!({
            "schema": RESULT_SCHEMA,
            "status": "io-error",
            "reason": error.to_string(),
        }),
        _ => json!({
            "schema": RESULT_SCHEMA,
            "status": "rejected",
            "reason": format!("{error:?}"),
        }),
    };
    (exit, payload)
}
