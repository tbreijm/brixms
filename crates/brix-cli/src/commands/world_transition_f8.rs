//! Beta 1 contract F8: `brix world transition <command>` over the categorical
//! production API.
//!
//! Every command is a thin layer: it decodes strict F0 documents, opens the
//! world through the authenticated proof policy, calls ONE production entry
//! point and renders its answer as `brix.cli.transition-result@2` (success) or
//! `brix.cli.transition-error@2` (failure). No capability is deserialized: a
//! plan, log, completion or view is re-derived by its production verifier
//! before it is reported as verified.
//!
//! Exit families reuse the alpha ones: `0` success, `1` rejected / unfinished /
//! unknown / stale / violated, `2` usage or I/O. `no_match` and `no_steps` are
//! the only empty answers that exit `0`.

use brix_kb::strict_json::MAX_KB_JSON_BYTES;
use brix_kb::world::categorical::chase::{
    admit_read_only_spec, verify_read_only_log, ReadOnlyFinish, ReadOnlyGoal, ReadOnlyLog,
    ReadOnlySpec,
};
use brix_kb::world::categorical::delta::{delta_view, View};
use brix_kb::world::categorical::execute::{
    complete, execute_next, plot, plot_with, verify_completion, verify_migration_log, verify_plan,
    Bind, BoundIntent, Complete, Completion, Plan, Plot,
};
use brix_kb::world::categorical::migrate_chase::{AdoptionDoc, MEvent, MigrateLog};
use brix_kb::world::categorical::morphism::{
    check_morphism, CheckedMorphism, MapCheck, MapResult, MappingKind, Morphism, RetainedArtifacts,
    VerifyContext,
};
use brix_kb::world::categorical::pi::{pi, Pi};
use brix_kb::world::categorical::plot::{Blocker, Goal};
use brix_kb::world::categorical::sigma::{sigma, Sigma};
use brix_kb::world::categorical::{
    check_pattern, check_template, find, independent, instantiate_detailed, scan_at, Catalogue,
    PinnedStore,
};
use brix_kb::world::impact::classify::Extractors;
use brix_kb::world::impact::delta::{verify_delta, VerifiedEdge};
use brix_kb::world::impact::transport::{
    impact, impact_edge, recheck_at_with, recheck_proposed_gate_at, recheck_read_finish_at,
    record_deps_at, ClaimRef, ClaimSource, EdgeImpact, Inventory, InventoryScope, Recheck,
    RecheckTarget,
};
use brix_kb::world::projection::{
    resolve_projection_inventory, verify_projection, ProjectionMap, ProjectionReceipt,
    ProjectionTarget, WorldProgram,
};
use brix_kb::world::transition_contract::{
    decode_doc_admit, decode_doc_canonical, doc_digest_of_bytes, doc_ref, encode_doc, parse_strict,
    write_canonical_value, ApplyError, DepError, Engine, Id, Map, Matches, Meter, MeterLimits,
    OrderMode, Pattern, Pin, Point, Query, Ref, Residual, Response, Rule2, Run, RunFailure,
    RunReport, Selection, Stop, Template, WireDoc, WireLimits, WorldIds,
};
use brix_kb::world::transition_preview::proof_gate::wire::Site as GateSite;
use brix_kb::world::transition_preview::proof_publication::v2::{
    self, ApplyReceipt, Edge as PubEdge, Purpose, Refusal, StepDto, UnitRequest,
};
use brix_kb::world::transition_preview::{PreviewError, Schema};
use brix_kernel::Budget;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::cli::{F8Args, EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS, EXIT_USAGE_OR_IO};

pub const RESULT_FORMAT: &str = "brix.cli.transition-result@2";
pub const ERROR_FORMAT: &str = "brix.cli.transition-error@2";

/// Commands handled here (`preview` and `verify` are F8 forms only when given
/// flags; the alpha positional forms keep their behaviour).
pub const F8_COMMANDS: &[&str] = &[
    "match",
    "instantiate",
    "independence",
    "preview",
    "plot",
    "execute-next",
    "finish",
    "verify-completion",
    "verify",
    "verify-plan",
    "verify-log",
    "verify-view",
    "morphism-check",
    "delta",
    "sigma",
    "pi",
    "impact",
    "recheck-claim",
    "verify-projection",
];

// ---------------------------------------------------------------------------
// Failure and report plumbing
// ---------------------------------------------------------------------------

/// A command failure: an exit family, an error body and optional residual.
struct Fail {
    exit: u8,
    error: Box<ApplyError>,
    residual: Option<Box<Residual>>,
    stop: Option<Box<Stop>>,
    committed: Vec<ApplyReceipt>,
}

impl Fail {
    fn new(exit: u8, kind: &str, message: impl Into<String>) -> Fail {
        Fail {
            exit,
            error: Box::new(match kind {
                "usage" => ApplyError::Usage {
                    message: message.into(),
                },
                "io" => ApplyError::Io {
                    message: message.into(),
                },
                _ => ApplyError::Rejected {
                    reason: kind.into(),
                    message: message.into(),
                },
            }),
            residual: None,
            stop: None,
            committed: Vec::new(),
        }
    }
    fn usage(message: impl Into<String>) -> Fail {
        Fail::new(EXIT_USAGE_OR_IO, "usage", message)
    }
    fn io(message: impl Into<String>) -> Fail {
        Fail::new(EXIT_USAGE_OR_IO, "io", message)
    }
    fn refused(kind: &str, message: impl Into<String>) -> Fail {
        Fail::new(EXIT_REJECTED_OR_UNKNOWN, kind, message)
    }
    fn residual(mut self, residual: Residual) -> Fail {
        self.residual = Some(Box::new(residual));
        self
    }
    fn input(error: impl std::fmt::Debug) -> Fail {
        Fail::new(
            EXIT_REJECTED_OR_UNKNOWN,
            "invalid_input",
            format!("{error:?}"),
        )
    }
    fn preview(error: PreviewError) -> Fail {
        if let PreviewError::DeliveryIndeterminate {
            base,
            request_key,
            request_digest,
        } = &error
        {
            return Fail {
                exit: EXIT_REJECTED_OR_UNKNOWN,
                error: Box::new(ApplyError::DeliveryIndeterminate {
                    base: **base,
                    intent: *request_digest,
                    request_key: request_key.clone(),
                }),
                residual: None,
                stop: None,
                committed: Vec::new(),
            };
        }
        let refusal = Refusal::from_error(&error, None, None);
        let exit = match &error {
            PreviewError::World(brix_kb::world::WorldError::Io(_)) => EXIT_USAGE_OR_IO,
            _ => EXIT_REJECTED_OR_UNKNOWN,
        };
        Fail {
            exit,
            error: Box::new(ApplyError::Refused { refusal }),
            residual: None,
            stop: None,
            committed: Vec::new(),
        }
    }
}

impl From<PreviewError> for Fail {
    fn from(e: PreviewError) -> Fail {
        Fail::preview(e)
    }
}
impl From<brix_kb::world::transition_contract::InputError> for Fail {
    fn from(e: brix_kb::world::transition_contract::InputError) -> Fail {
        Fail::input(e)
    }
}
impl From<brix_kb::world::categorical::execute::ExecError> for Fail {
    fn from(e: brix_kb::world::categorical::execute::ExecError) -> Fail {
        use brix_kb::world::categorical::execute::ExecError;
        match e {
            ExecError::Preview(p) => Fail::preview(p),
            ExecError::Refused(r) => Fail::refused("refused", r),
            ExecError::Input(i) => Fail::input(i),
            ExecError::Plot(p) => Fail::refused("plot", p.to_string()),
        }
    }
}
impl From<brix_kb::world::transition_contract::DepError> for Fail {
    fn from(e: brix_kb::world::transition_contract::DepError) -> Fail {
        Fail::refused("dependency", format!("{e:?}"))
    }
}
impl From<Box<Refusal>> for Fail {
    fn from(refusal: Box<Refusal>) -> Fail {
        Fail {
            exit: EXIT_REJECTED_OR_UNKNOWN,
            error: Box::new(ApplyError::Refused { refusal: *refusal }),
            residual: None,
            stop: None,
            committed: Vec::new(),
        }
    }
}

/// The successful shape of one command.
struct Out {
    outcome: Value,
    exit: u8,
    inputs: Map<Ref>,
    pins: Vec<Pin>,
    plan: Option<Ref>,
    stop: Option<Stop>,
    committed: Vec<ApplyReceipt>,
}

impl Out {
    fn finished<T: Serialize>(value: &T) -> Out {
        Out::raw(json!({"kind": "finished", "value": value}), EXIT_SUCCESS)
    }
    fn raw(outcome: Value, exit: u8) -> Out {
        Out {
            outcome,
            exit,
            inputs: Map::new(),
            pins: Vec::new(),
            plan: None,
            stop: None,
            committed: Vec::new(),
        }
    }
    fn unfinished(stop: Stop) -> Out {
        let mut out = Out::raw(
            json!({"kind": "unfinished", "value": stop}),
            EXIT_REJECTED_OR_UNKNOWN,
        );
        out.stop = Some(stop);
        out
    }
    fn input(mut self, name: &str, r: Ref) -> Out {
        self.inputs.insert(name.into(), r);
        self
    }
    fn pin(mut self, pin: Pin) -> Out {
        self.pins.push(pin);
        self
    }
}

/// Run state shared by a command: the arguments and the single meter.
struct Cx<'a> {
    args: &'a F8Args,
    meter: Meter,
    budget: Budget,
}

fn limits_from(args: &F8Args) -> Result<(MeterLimits, Budget), Fail> {
    let mut l = MeterLimits {
        work: 50_000_000,
        bytes: 64 * 1024 * 1024,
        firings: 1_000_000,
        unions: 1_000_000,
        rows: 1_000_000,
        nulls: 100_000,
        depth: 256,
        matches: 1_000_000,
        attempts: 1_000_000,
    };
    let (mut steps, mut depth) = (5_000_000u64, 64u32);
    for (name, value) in &args.limits {
        match name.as_str() {
            "work" => l.work = *value,
            "bytes" => l.bytes = *value,
            "firings" => l.firings = *value,
            "unions" => l.unions = *value,
            "rows" => l.rows = *value,
            "nulls" => l.nulls = *value,
            "depth" => l.depth = *value as u32,
            "matches" => l.matches = *value,
            "attempts" => l.attempts = *value,
            "kernel_steps" => steps = *value,
            "kernel_depth" => depth = *value as u32,
            other => return Err(Fail::usage(format!("unknown limit `{other}`"))),
        }
    }
    Ok((l, Budget::new(steps as usize, depth as usize)))
}

fn engine_of(args: &F8Args) -> Result<Engine, Fail> {
    match args.engine.as_deref() {
        None | Some("indexed") => Ok(Engine::Indexed),
        Some("scan") => Ok(Engine::Scan),
        Some(other) => Err(Fail::usage(format!(
            "unknown engine `{other}` (expected scan or indexed)"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Input decoding
// ---------------------------------------------------------------------------

fn read_bytes(path: &Path) -> Result<Vec<u8>, Fail> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_KB_JSON_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| Fail::io(format!("{}: {e}", path.display())))?;
    if bytes.len() > MAX_KB_JSON_BYTES {
        return Err(Fail::refused(
            "budget",
            format!("{} exceeds the input size bound", path.display()),
        ));
    }
    Ok(bytes)
}

fn read_value(path: &Path) -> Result<Value, Fail> {
    let bytes = read_bytes(path)?;
    parse_strict(&bytes, &WireLimits::V1).map_err(Fail::from)
}

/// Set-valued request fields (`scope.keys`, `missing_scopes`): the strict
/// decoding of `transition_contract::wire_set_json` rejects a duplicate member
/// instead of absorbing it (F0 247, F8 702).
const SET_FIELDS: [&str; 2] = ["keys", "missing_scopes"];

fn reject_duplicate_members(value: &Value, at: &str) -> Result<(), Fail> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let here = format!("{at}.{k}");
                if let (true, Value::Array(items)) = (SET_FIELDS.contains(&k.as_str()), v) {
                    let mut seen = BTreeSet::new();
                    for item in items {
                        let mut bytes = Vec::new();
                        write_canonical_value(item, &mut bytes).map_err(Fail::input)?;
                        if !seen.insert(bytes) {
                            return Err(Fail::input(format!("{here}: duplicate set member")));
                        }
                    }
                }
                reject_duplicate_members(v, &here)?;
            }
            Ok(())
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| reject_duplicate_members(v, &format!("{at}[{i}]"))),
        _ => Ok(()),
    }
}

/// The exact fields of each inventory-scope variant, checked before anything
/// runs so an invalid variant never reaches the writer (F0 247, F8 702). The
/// error carries the path (`$.scope.keys`).
fn check_scope_shape(value: &Value) -> Result<(), Fail> {
    let Some(scope) = value.get("scope") else {
        return Ok(());
    };
    let Value::Object(map) = scope else {
        return Err(Fail::input("$.scope: expected an object"));
    };
    let allowed: &[&str] = match map.get("kind").and_then(Value::as_str) {
        Some("registered_world") => &["kind"],
        Some("explicit") => &["kind", "keys"],
        Some(other) => {
            return Err(Fail::input(format!(
                "$.scope.kind: unknown scope kind `{other}`"
            )))
        }
        None => return Err(Fail::input("$.scope.kind: missing field")),
    };
    for k in map.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(Fail::input(format!(
                "$.scope.{k}: unknown field for this scope kind"
            )));
        }
    }
    if map.get("kind").and_then(Value::as_str) == Some("explicit") && !map.contains_key("keys") {
        return Err(Fail::input("$.scope.keys: missing field"));
    }
    Ok(())
}

/// Decode a request object into a strict struct (unknown fields refused,
/// duplicate set members refused).
fn request<T: DeserializeOwned + Serialize>(args: &F8Args) -> Result<T, Fail> {
    let path = args
        .input
        .as_ref()
        .ok_or_else(|| Fail::usage("missing --input FILE"))?;
    let value = read_value(path)?;
    decode_strict(value, "$", "input")
}

/// The ONE strict decoder for every CLI input document (request, claims file,
/// recheck targets, retained intent and request documents): exact per-variant
/// scope fields, duplicate set members refused, and any input member the
/// decoder silently dropped refused with its path (R18).
fn decode_strict<T: DeserializeOwned + Serialize>(
    value: Value,
    at: &str,
    label: &str,
) -> Result<T, Fail> {
    check_scope_shape(&value)?;
    reject_duplicate_members(&value, at)?;
    let decoded: T =
        serde_json::from_value(value.clone()).map_err(|e| Fail::input(format!("{label}: {e}")))?;
    // serde silently drops sibling fields of an internally tagged unit
    // variant; re-encoding exposes every input member the decoder ignored.
    let echoed = serde_json::to_value(&decoded).map_err(Fail::input)?;
    reject_dropped_fields(&value, &echoed, at)?;
    Ok(decoded)
}

/// Every object member of `input` must survive decoding (path-aware, R18).
fn reject_dropped_fields(input: &Value, decoded: &Value, at: &str) -> Result<(), Fail> {
    match (input, decoded) {
        (Value::Object(i), Value::Object(d)) => {
            for (k, v) in i {
                let here = format!("{at}.{k}");
                match d.get(k) {
                    Some(dv) => reject_dropped_fields(v, dv, &here)?,
                    None if v.is_null() => {}
                    None => return Err(Fail::input(format!("{here}: unknown field"))),
                }
            }
            Ok(())
        }
        (Value::Array(i), Value::Array(d)) => {
            for (n, v) in i.iter().enumerate() {
                let here = format!("{at}[{n}]");
                // Set members may be re-ordered by canonical encoding: accept
                // when any decoded element carries every input member.
                let mut first = None;
                let mut ok = false;
                for dv in d {
                    match reject_dropped_fields(v, dv, &here) {
                        Ok(()) => {
                            ok = true;
                            break;
                        }
                        Err(e) => first = first.or(Some(e)),
                    }
                }
                if !ok {
                    if let Some(e) = d.get(n).map(|dv| reject_dropped_fields(v, dv, &here)) {
                        e?;
                    }
                    if let Some(e) = first {
                        return Err(e);
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// A tagged document carried inside a request.
fn doc<T: WireDoc>(value: &Value) -> Result<T, Fail> {
    let bytes = serde_json::to_vec(value).map_err(Fail::input)?;
    // `decode_doc_admit` checks the wire shape of the whole body, so a member
    // the typed decoder would drop is already refused with its path.
    decode_doc_admit::<T>(&bytes, &WireLimits::V1).map_err(Fail::from)
}

fn world_root(args: &F8Args) -> Result<&Path, Fail> {
    args.world
        .as_deref()
        .ok_or_else(|| Fail::usage("missing --world DIR"))
}

fn open_world(args: &F8Args) -> Result<(PathBuf, PinnedStore, WorldIds), Fail> {
    let root = world_root(args)?.to_path_buf();
    // `brix world transition init` makes a managed world without a policy; these commands judge by one.
    if root.join("world.json").is_file() && !root.join("transition-proof-policy.json").exists() {
        return Err(Fail::usage(format!(
            "{} has no proof policy, which this command needs. A world with a policy is created from Rust \
             (`proof_publication::v2::init`). Without one, use init, status, preview, apply and verify \
             in their positional form.",
            root.display()
        )));
    }
    let (store, ids) = PinnedStore::open_proof_world(&root).map_err(Fail::preview)?;
    Ok((root, store, ids))
}

fn artifact_doc<T: WireDoc>(args: &F8Args, expected: &Ref) -> Result<T, Fail> {
    let path = args
        .artifact
        .as_ref()
        .ok_or_else(|| Fail::usage("missing --artifact FILE"))?;
    let bytes = read_bytes(path)?;
    if expected.format != T::FORMAT {
        return Err(Fail::refused(
            "artifact_format",
            format!("expected `{}`, found `{}`", T::FORMAT, expected.format),
        ));
    }
    if doc_digest_of_bytes(&expected.format, &bytes) != expected.digest {
        return Err(Fail::refused(
            "artifact_digest",
            "the artifact bytes do not match the expected reference",
        ));
    }
    decode_doc_canonical::<T>(&bytes, &WireLimits::V1).map_err(Fail::from)
}

fn embedded<T: WireDoc>(body: &T) -> Result<Value, Fail> {
    let bytes = encode_doc(body)?;
    serde_json::from_slice(&bytes).map_err(Fail::input)
}

macro_rules! finished {
    ($run:expr) => {
        match $run {
            Run::Finished(v) => v,
            Run::Unfinished(stop) => return Ok(Out::unfinished(stop)),
        }
    };
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn execute(args: &F8Args) -> u8 {
    let (limits, budget) = match limits_from(args) {
        Ok(v) => v,
        Err(f) => return emit_failure(args, MeterLimits::default(), &MeterLimits::default(), f),
    };
    // The operator's kernel allowance reaches every gate replay through the
    // meter: read paths draw it down, they never mint their own.
    let mut meter = Meter::new(limits);
    meter.set_kernel_budget(budget);
    let mut cx = Cx {
        args,
        meter,
        budget,
    };
    let result = dispatch(&mut cx).and_then(|out| name_remaining_scope(args, out));
    let used = *cx.meter.used();
    match result {
        Ok(out) => {
            let report = RunReport {
                inputs: out.inputs,
                pins: out.pins,
                plan: out.plan,
                engine: args.engine.clone().unwrap_or_else(|| "indexed".into()),
                limits,
                used,
                stop: out.stop,
                committed: out.committed,
            };
            match serde_json::from_value::<Run<Value>>(out.outcome) {
                Ok(outcome) => {
                    let committed = report.committed.clone();
                    if let Err(e) = emit(
                        RESULT_FORMAT,
                        &Response {
                            outcome,
                            run: report,
                        },
                    ) {
                        return delivery_indeterminate(&committed, &e);
                    }
                }
                Err(e) => {
                    eprintln!("internal: outcome is not a Run: {e}");
                    return EXIT_USAGE_OR_IO;
                }
            }
            out.exit
        }
        Err(f) => emit_failure(args, limits, &used, f),
    }
}

/// The response could not be delivered after the commit (F8 702, 714): the
/// original keys and the confirmed prefix go to stderr and the exit is nonzero;
/// a retry with the same keys returns the receipts.
fn delivery_indeterminate(committed: &[ApplyReceipt], cause: &str) -> u8 {
    let keys: Vec<&str> = committed.iter().map(|r| r.request_key.as_str()).collect();
    let receipts = serde_json::to_string(committed).unwrap_or_default();
    eprintln!(
        "delivery_indeterminate: {cause}; committed request_keys {keys:?}; retry with the same request_key; receipts {receipts}"
    );
    EXIT_USAGE_OR_IO
}

fn emit_failure(args: &F8Args, limits: MeterLimits, used: &MeterLimits, f: Fail) -> u8 {
    let report = RunReport {
        inputs: Map::new(),
        pins: Vec::new(),
        plan: None,
        engine: args.engine.clone().unwrap_or_else(|| "indexed".into()),
        limits,
        used: *used,
        stop: f.stop.map(|stop| *stop),
        committed: f.committed,
    };
    let committed = report.committed.clone();
    let exit = f.exit;
    match emit(
        ERROR_FORMAT,
        &RunFailure {
            error: *f.error,
            run: report,
            residual: f.residual.map(|residual| *residual),
        },
    ) {
        Ok(()) => exit,
        Err(e) => delivery_indeterminate(&committed, &e),
    }
}

/// Canonical bytes of `Doc{format, body}` followed by a newline.
fn emit<T: Serialize>(format: &str, body: &T) -> Result<(), String> {
    let value = json!({"format": format, "body": body});
    let mut out = Vec::new();
    write_canonical_value(&value, &mut out)
        .map_err(|e| format!("cannot canonicalize the response: {e:?}"))?;
    out.push(b'\n');
    use std::io::Write;
    // `std::io::Stdout` treats EBADF (a closed or read-only descriptor) as
    // success, which would lose a committed response silently; write through a
    // duplicate of the descriptor so every failure is reported.
    #[cfg(unix)]
    let mut sink: Box<dyn Write> = {
        use std::os::fd::AsFd;
        match std::io::stdout().as_fd().try_clone_to_owned() {
            Ok(fd) => Box::new(std::fs::File::from(fd)),
            Err(e) => return Err(format!("cannot open the response stream: {e}")),
        }
    };
    #[cfg(not(unix))]
    let mut sink: Box<dyn Write> = Box::new(std::io::stdout().lock());
    sink.write_all(&out)
        .and_then(|()| sink.flush())
        .map_err(|e| format!("cannot write the response: {e}"))
}

/// Every Unfinished outcome names the work it did not examine (C-8 172, F0
/// 253). A path that attached its own cursor keeps it; any other stop is
/// named by the whole request document (its exact bytes) and the phase of the
/// command, so no stop reports an empty remaining scope.
fn name_remaining_scope(args: &F8Args, mut out: Out) -> Result<Out, Fail> {
    use brix_kb::world::transition_contract::{Cursor, Phase, WorkScope};
    let Some(stop) = out.stop.as_mut() else {
        return Ok(out);
    };
    if !stop.unsearched.is_empty() {
        return Ok(out);
    }
    let phase = match args.command.as_str() {
        "delta" | "sigma" | "pi" | "morphism-check" => Phase::Mapping,
        "impact" | "recheck-claim" | "verify-projection" => Phase::Impact,
        "plot" | "execute-next" | "finish" | "verify-plan" | "verify-completion" => Phase::Plot,
        "verify-log" | "verify-view" | "verify" => Phase::Gate,
        _ => Phase::Scan,
    };
    let digest = match args.input.as_ref() {
        Some(p) => doc_digest_of_bytes("brix.cli.request@1", &read_bytes(p)?),
        None => doc_digest_of_bytes("brix.cli.request@1", &[]),
    };
    stop.unsearched.push(Cursor {
        phase,
        scope: WorkScope::Whole {
            input: Ref {
                format: "brix.cli.request@1".into(),
                digest,
            },
        },
    });
    out.outcome = json!({"kind": "unfinished", "value": stop});
    Ok(out)
}

fn dispatch(cx: &mut Cx) -> Result<Out, Fail> {
    match cx.args.command.as_str() {
        "match" => cmd_match(cx),
        "instantiate" => cmd_instantiate(cx),
        "independence" => cmd_independence(cx),
        "preview" => cmd_preview(cx),
        "plot" => cmd_plot(cx),
        "execute-next" => cmd_execute_next(cx),
        "finish" => cmd_finish(cx),
        "verify-completion" => cmd_verify_completion(cx),
        "verify" => cmd_verify(cx),
        "verify-plan" => cmd_verify_plan(cx),
        "verify-log" => cmd_verify_log(cx),
        "verify-view" => cmd_verify_view(cx),
        "morphism-check" => cmd_morphism_check(cx),
        "delta" => cmd_mapping(cx, MappingKind::Delta),
        "sigma" => cmd_mapping(cx, MappingKind::Sigma),
        "pi" => cmd_mapping(cx, MappingKind::Pi),
        "impact" => cmd_impact(cx),
        "recheck-claim" => cmd_recheck(cx),
        "verify-projection" => cmd_verify_projection(cx),
        other => Err(Fail::usage(format!("unknown transition command `{other}`"))),
    }
}

// ---------------------------------------------------------------------------
// match / instantiate / independence
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MatchReq {
    pattern: Value,
    query: Query,
    pin: Pin,
}

fn cmd_match(cx: &mut Cx) -> Result<Out, Fail> {
    let req: MatchReq = request(cx.args)?;
    let (_root, store, ids) = open_world(cx.args)?;
    let pattern: Pattern = doc(&req.pattern)?;
    let pattern_ref = doc_ref(&pattern)?;
    let checked = finished!(check_pattern(store.catalogue(), pattern, &mut cx.meter)?);
    let inst = finished!(scan_at(&store, req.pin, &ids, &mut cx.meter)?);
    let found = find(
        inst.instance(),
        &checked,
        &req.query,
        engine_of(cx.args)?,
        &mut cx.meter,
    )?;
    let exit = match &found.result {
        Run::Finished(Matches::Witness(_) | Matches::Exhaustive(_) | Matches::NoMatch) => {
            EXIT_SUCCESS
        }
        _ => EXIT_REJECTED_OR_UNKNOWN,
    };
    let stop = match &found.result {
        Run::Unfinished(s) => Some(s.clone()),
        _ => None,
    };
    let mut out = Out::raw(json!({"kind": "finished", "value": found}), exit)
        .input("pattern", pattern_ref)
        .pin(req.pin);
    out.stop = stop;
    Ok(out)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct InstantiateReq {
    template: Value,
    query: Query,
    selection: Selection,
    pin: Pin,
}

fn cmd_instantiate(cx: &mut Cx) -> Result<Out, Fail> {
    let req: InstantiateReq = request(cx.args)?;
    let (_root, store, ids) = open_world(cx.args)?;
    let template: Template = doc(&req.template)?;
    let template_ref = doc_ref(&template)?;
    let checked = finished!(check_template(store.catalogue(), template, &mut cx.meter)?);
    let inst = finished!(scan_at(&store, req.pin, &ids, &mut cx.meter)?);
    // The match set is produced here by the production matcher; a caller can
    // never supply the proposal that authorizes an expansion.
    let found = find(
        inst.instance(),
        checked.left(),
        &req.query,
        engine_of(cx.args)?,
        &mut cx.meter,
    )?;
    let scope = brix_kb::world::transition_contract::Scoped {
        at: brix_kb::world::transition_contract::At {
            pin: req.pin,
            logical: brix_kb::world::categorical::compose::rows_digest(inst.rows()),
        },
        ids,
    };
    let steps = instantiate_detailed(
        &scope,
        inst.rows(),
        &checked,
        &req.query,
        &req.selection,
        &found,
        &mut cx.meter,
    )
    .map_err(|e| Fail::refused("instantiate_refused", format!("{e:?}")))?;
    let steps = finished!(steps);
    let body = if steps.is_empty() {
        json!({"kind": "no_steps", "steps": []})
    } else {
        json!({"kind": "steps", "steps": steps})
    };
    Ok(Out::finished(&body)
        .input("template", template_ref)
        .pin(req.pin))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IndependenceReq {
    a: Value,
    b: Value,
    mode: OrderMode,
    pin: Pin,
}

fn cmd_independence(cx: &mut Cx) -> Result<Out, Fail> {
    let req: IndependenceReq = request(cx.args)?;
    let (root, store, _ids) = open_world(cx.args)?;
    let a: Rule2 = doc(&req.a)?;
    let b: Rule2 = doc(&req.b)?;
    let (ra, rb) = (doc_ref(&a)?, doc_ref(&b)?);
    let mut verdict = finished!(independent(
        &store,
        req.pin,
        &a,
        &b,
        req.mode,
        &mut cx.meter
    )?);
    // C-3 l.119: both orders must also be admitted by the managed policy.
    if verdict == brix_kb::world::transition_contract::Indep::Confirmed {
        if let Some(why) = v2::orders_admitted(&root, req.pin, &a, &b, cx.budget)? {
            verdict = brix_kb::world::transition_contract::Indep::Conflict {
                reason: format!("policy_order_refused:{why}"),
                rows: Default::default(),
            };
        }
    }
    let exit = match verdict {
        brix_kb::world::transition_contract::Indep::Confirmed => EXIT_SUCCESS,
        _ => EXIT_REJECTED_OR_UNKNOWN,
    };
    let mut out = Out::raw(json!({"kind": "finished", "value": verdict}), exit)
        .input("a", ra)
        .input("b", rb)
        .pin(req.pin);
    out.exit = exit;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Claim sources (declared by the operator; hints only)
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct ClaimFile {
    #[serde(default)]
    inventories: Vec<ClaimInventory>,
    /// Directory of retained dependency records, one `<digest>.json` per
    /// record; a relative path is taken from the claims file's directory.
    #[serde(default)]
    records: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ClaimInventory {
    at: Point,
    inventory: Inventory,
}

#[derive(Default)]
struct FileClaims {
    inventories: Vec<ClaimInventory>,
    records: Option<PathBuf>,
}

impl ClaimSource for FileClaims {
    fn inventory(&self, at: &Point) -> Inventory {
        self.inventories
            .iter()
            .find(|c| &c.at == at)
            .map(|c| c.inventory.clone())
            .unwrap_or(Inventory {
                scope: InventoryScope::RegisteredWorld,
                claims: Vec::new(),
                complete: false,
                missing_scopes: BTreeSet::from(["no_declared_claim_source".to_string()]),
            })
    }
    fn retained_deps(&self, c: &ClaimRef) -> Option<Ref> {
        c.evidence.clone()
    }
    /// The bytes filed under the reference's digest. They are only proposed:
    /// the library re-hashes them and re-derives the record before use.
    fn blob(&self, r: &Ref) -> Option<Vec<u8>> {
        let file = self
            .records
            .as_ref()?
            .join(format!("{}.json", r.digest.to_hex()));
        let limit = WireLimits::V1.max_bytes;
        let mut bytes = Vec::new();
        std::fs::File::open(file)
            .ok()?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() <= limit).then_some(bytes)
    }
}

fn claim_source(path: &Option<PathBuf>) -> Result<FileClaims, Fail> {
    match path {
        None => Ok(FileClaims::default()),
        Some(p) => {
            let value = read_value(p)?;
            let file: ClaimFile = decode_strict(value, "$.claims", "claims")?;
            let records = file
                .records
                .map(|dir| p.parent().unwrap_or(Path::new("")).join(dir));
            Ok(FileClaims {
                inventories: file.inventories,
                records,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// preview
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreviewReq {
    base: Pin,
    request_key: String,
    steps: Vec<StepDto>,
    #[serde(default)]
    purpose: Option<Purpose>,
    /// The retained goal closure of a `Continue` or intent-carrying `Finish`
    /// (the same material the published request carries).
    #[serde(default)]
    intent: Option<Box<v2::RetainedIntent>>,
    #[serde(default)]
    claims: Option<PathBuf>,
    #[serde(default)]
    scope: Option<InventoryScope>,
}

/// Replay `maps` (parent, then the rows after each step) and classify every
/// step and the net edge, for either rule form.
fn edge_impact_from_maps(
    store: &PinnedStore,
    parent: Pin,
    child: Option<Pin>,
    maps: Vec<brix_kb::world::transition_preview::Rows>,
    claims: &dyn ClaimSource,
    scope: &InventoryScope,
    meter: &mut Meter,
) -> Result<Run<EdgeImpact>, DepError> {
    match VerifiedEdge::from_maps(store, parent, child, maps, meter)? {
        Run::Unfinished(stop) => Ok(Run::Unfinished(stop)),
        Run::Finished(edge) => match Extractors::for_world_metered(store, meter)? {
            Run::Unfinished(stop) => Ok(Run::Unfinished(stop)),
            Run::Finished(ex) => impact_edge(store, &ex, &edge, claims, scope, meter),
        },
    }
}

/// Impact of a PUBLISHED edge: the edge verifies (every gate report and batch
/// replayed), then its steps come from the retained, verified trace
/// (`VerifiedEdge::published`, labelled `PublishedTrace`). Supplied step maps
/// are never trusted for a published child (B11).
fn published_edge_impact(
    store: &PinnedStore,
    root: &Path,
    edge: &PubEdge,
    claims: &dyn ClaimSource,
    scope: &InventoryScope,
    budget: Budget,
    meter: &mut Meter,
) -> Result<Run<EdgeImpact>, String> {
    match v2::verify_edge(root, edge, budget) {
        Ok(_) => {}
        // A spent replay allowance is an interruption, not an invalid edge (O3.1).
        Err(PreviewError::BudgetExceeded) => {
            return Ok(Run::Unfinished(Stop {
                limit: brix_kb::world::transition_contract::Limit::Work,
                checkpoint: None,
                outstanding: Vec::new(),
                contradicted: Vec::new(),
                found: Vec::new(),
                unsearched: Vec::new(),
            }))
        }
        Err(e) => return Err(format!("{e:?}")),
    }
    match VerifiedEdge::published(store, edge.parent, edge.child, meter)
        .map_err(|e| format!("{e:?}"))?
    {
        Run::Unfinished(stop) => Ok(Run::Unfinished(stop)),
        Run::Finished(e) => {
            match Extractors::for_world_metered(store, meter).map_err(|err| format!("{err:?}"))? {
                Run::Unfinished(stop) => Ok(Run::Unfinished(stop)),
                Run::Finished(ex) => impact_edge(store, &ex, &e, claims, scope, meter)
                    .map_err(|err| format!("{err:?}")),
            }
        }
    }
}

/// A short, deterministic name of an inventory scope for stop cursors.
fn scope_label(scope: &InventoryScope) -> String {
    match scope {
        InventoryScope::RegisteredWorld => "registered_world".into(),
        InventoryScope::Explicit { keys } => format!("explicit({})", keys.len()),
    }
}

/// An interrupted impact must name what it did not examine (C-8 172, F8 707).
fn name_unexamined(
    mut stop: Stop,
    at: Pin,
    constraint: brix_kb::world::transition_contract::D,
    label: &str,
) -> Stop {
    if stop.unsearched.is_empty() {
        stop.unsearched
            .push(brix_kb::world::transition_contract::Cursor {
                phase: brix_kb::world::transition_contract::Phase::Impact,
                scope: brix_kb::world::transition_contract::WorkScope::Subtree {
                    at: Point::Published(at),
                    constraint,
                    prefix: Map::new(),
                    label: label.into(),
                    first_key: None,
                },
            });
    }
    stop
}

fn cmd_preview(cx: &mut Cx) -> Result<Out, Fail> {
    let req: PreviewReq = request(cx.args)?;
    let (root, store, _ids) = open_world(cx.args)?;
    let (unit, maps) = v2::preview_steps_with_maps(
        &root,
        req.base,
        req.steps.clone(),
        &req.request_key,
        req.purpose.clone().unwrap_or(Purpose::Direct),
        req.intent.clone(),
        cx.budget,
    )?;
    let claims = claim_source(&req.claims)?;
    let scope = req.scope.clone().unwrap_or(InventoryScope::RegisteredWorld);
    let impact_value =
        match edge_impact_from_maps(&store, req.base, None, maps, &claims, &scope, &mut cx.meter) {
            Ok(Run::Finished(edge)) => json!({"kind": "finished", "value": edge.sites}),
            Ok(Run::Unfinished(stop)) => {
                // Nothing was published, so the post-commit exception does not
                // apply: the interruption is the outcome (F8 707, 714-719).
                let stop = name_unexamined(
                    stop,
                    req.base,
                    unit.digest().map_err(Fail::input)?,
                    "impact:step_replay_and_inventory",
                );
                let steps = unit.steps.len() as u64;
                let mut f = Fail::refused("unfinished", "the preview impact was interrupted")
                    .residual(Residual::Unevaluated {
                        obligation: vec![req.request_key.clone()],
                        remaining_units: vec![steps],
                        cursor: stop.unsearched.clone(),
                    });
                f.stop = Some(Box::new(stop));
                return Err(f);
            }
            Err(e) => json!({"kind": "unknown", "reason": format!("{e:?}")}),
        };
    Ok(Out::finished(&json!({"request": unit, "impact": impact_value})).pin(req.base))
}

// ---------------------------------------------------------------------------
// plot / execute-next / finish / verify-completion
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlotReq {
    goal: Value,
    target: Pin,
    #[serde(default)]
    bindings: Vec<Bind>,
}

fn cmd_plot(cx: &mut Cx) -> Result<Out, Fail> {
    let req: PlotReq = request(cx.args)?;
    let root = world_root(cx.args)?.to_path_buf();
    let goal: Goal = doc(&req.goal)?;
    let goal_ref = doc_ref(&goal)?;
    let result = finished!(plot(
        &root,
        &goal,
        req.target,
        &req.bindings,
        &mut cx.meter,
        cx.budget
    )?);
    match result {
        Plot::Ready(plan) => {
            let plan_ref = doc_ref(&plan)?;
            let body = json!({"kind": "ready", "plan": plan_ref, "artifact": embedded(&plan)?});
            let mut out = Out::finished(&body).input("goal", goal_ref).pin(req.target);
            out.plan = Some(plan_ref);
            Ok(out)
        }
        Plot::Satisfied(c) => {
            let body = json!({"kind": "satisfied", "completion": embedded(&c)?});
            Ok(Out::finished(&body).input("goal", goal_ref).pin(req.target))
        }
        Plot::Blocked { residual } => Err(Fail::refused("blocked", "no plan is derivable")
            .residual(Residual::Blocked { blockers: residual })),
        other => Err(plot_failure(other, "no plan is derivable")),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExecReq {
    goal: Value,
    intent: BoundIntent,
    target: Pin,
    plan: Value,
    /// Execute up to this many further units after the first (replotting at
    /// each new HEAD with the same meter). The committed prefix is kept on the
    /// wire even when a later step stops.
    #[serde(default)]
    continue_units: usize,
    #[serde(default)]
    claims: Option<PathBuf>,
    #[serde(default)]
    scope: Option<InventoryScope>,
}

fn cmd_execute_next(cx: &mut Cx) -> Result<Out, Fail> {
    let req: ExecReq = request(cx.args)?;
    let (root, _store, _ids) = open_world(cx.args)?;
    let goal: Goal = doc(&req.goal)?;
    let plan: Plan = doc(&req.plan)?;
    let plan_ref = doc_ref(&plan)?;
    let mut receipts = Vec::new();
    // The obligation (the first unit's step ids) and the remaining scope
    // (steps per unit) travel with any refusal of this invocation's unit.
    let obligation: Vec<String> = plan
        .units
        .first()
        .map(|u| u.steps.iter().map(|d| d.0.to_hex()).collect())
        .unwrap_or_default();
    let remaining: Vec<u64> = plan.units.iter().map(|u| u.steps.len() as u64).collect();
    let first = match execute_next(
        &root,
        &goal,
        &req.intent,
        req.target,
        &plan,
        &mut cx.meter,
        cx.budget,
    ) {
        Ok(Run::Finished(r)) => r,
        Ok(Run::Unfinished(stop)) => {
            let mut f = Fail::refused("unfinished", "execution stopped before publishing")
                .residual(Residual::Unevaluated {
                    obligation,
                    remaining_units: remaining,
                    cursor: stop.unsearched.clone(),
                });
            f.stop = Some(Box::new(stop));
            return Err(f);
        }
        Err(e) => {
            return Err(Fail::from(e).residual(Residual::RefusedUnit {
                obligation,
                remaining_units: remaining,
            }))
        }
    };
    receipts.push(first);
    let mut completion = None;
    // The adoption closure of the job travels with the whole intent through
    // every continuation replot (Astra r3 R12).
    let docs: Vec<AdoptionDoc> = plan
        .migration
        .as_ref()
        .map(|m| m.adoption_docs.clone())
        .unwrap_or_default();
    for _ in 0..req.continue_units {
        match continue_one(cx, &root, &goal, &req.intent, &docs, &receipts) {
            Ok(Step::Committed(r)) => receipts.push(r),
            Ok(Step::Satisfied(c)) => {
                completion = Some(c);
                break;
            }
            Err(f) => return Err(f),
        }
    }
    let applied: Vec<ApplyReceipt> = receipts.iter().map(ApplyReceipt::from).collect();
    // A valid commit with incomplete impact reporting still returns the
    // committed receipt, and says what could not be established.
    let scope = req.scope.clone().unwrap_or(InventoryScope::RegisteredWorld);
    // Every committed edge of the run is reported, in commit order, each with
    // its steps and Net (F6 648, F8 707-712).
    let unknown_all = |value: Value| vec![value; applied.len()];
    let impacts: Vec<Value> = match claim_source(&req.claims) {
        Err(failure) => unknown_all(json!({
            "kind": "unknown",
            "reason": "claim_source_unavailable",
            "error": failure.error,
        })),
        // Reopen at the actual children: the store opened before the commits
        // cannot see them.
        Ok(claims) => match open_world(cx.args) {
            Err(f) => unknown_all(
                json!({"kind": "unknown", "reason": "world_unavailable", "error": f.error}),
            ),
            Ok((_, store, _)) => applied
                .iter()
                .map(|r| committed_edge_impact(cx, &root, &store, &claims, &scope, &r.edge))
                .collect(),
        },
    };
    committed_out(&req, plan_ref, applied, &completion, impacts)
}

fn committed_edge_impact(
    cx: &mut Cx,
    root: &Path,
    store: &PinnedStore,
    claims: &FileClaims,
    scope: &InventoryScope,
    edge: &PubEdge,
) -> Value {
    let edge_impact =
        published_edge_impact(store, root, edge, claims, scope, cx.budget, &mut cx.meter);
    match edge_impact {
        Err(reason) => json!({"kind": "unknown", "reason": reason}),
        Ok(Run::Unfinished(stop)) => json!({
            "kind": "unfinished",
            "value": name_unexamined(
                stop,
                edge.parent,
                edge.request,
                "impact:step_replay_and_inventory"
            ),
        }),
        Ok(Run::Finished(report)) => json!({"kind": "finished", "value": report}),
    }
}

fn committed_out(
    req: &ExecReq,
    plan_ref: Ref,
    applied: Vec<ApplyReceipt>,
    completion: &Option<Completion>,
    impacts: Vec<Value>,
) -> Result<Out, Fail> {
    let mut body = json!({
        "receipt": applied[applied.len() - 1],
        "impact": impacts[impacts.len() - 1],
    });
    if req.continue_units > 0 {
        body["receipts"] = json!(applied);
        // One entry per committed edge, in commit order, aligned with `receipts`.
        body["impacts"] = json!(impacts);
        if let Some(c) = completion {
            body["completion"] = embedded(c).map_err(|mut failure| {
                failure.committed = applied.clone();
                failure
            })?;
        }
    }
    let mut out = Out::finished(&body)
        .pin(req.target)
        .input("goal", req.intent.goal.clone());
    out.plan = Some(plan_ref);
    out.committed = applied;
    Ok(out)
}

/// The non-success plot outcomes without a plan: still exit 1, with the
/// open null classes or the contradiction (both origins, scope, remainder).
fn plot_failure(plot: Plot, why: &str) -> Fail {
    match plot {
        Plot::NeedsBindings { open } => {
            Fail::refused("needs_bindings", why).residual(Residual::NeedsBindings { open })
        }
        Plot::Contradicted { contradiction, .. } => {
            let (origins, under_inputs) = match &contradiction.clash {
                MEvent::Clash {
                    origins,
                    under_inputs,
                    ..
                } => (origins.clone(), *under_inputs),
                _ => (Vec::new(), false),
            };
            Fail::refused("contradicted", why).residual(Residual::Contradicted {
                event: contradiction.event,
                clash: Box::new(contradiction.clash),
                origins,
                under_inputs,
                unexamined: contradiction.unexamined,
                constraints_unexamined: contradiction.constraints_unexamined,
            })
        }
        Plot::Blocked { residual } => {
            Fail::refused("blocked", why).residual(Residual::Blocked { blockers: residual })
        }
        Plot::Ready(_) | Plot::Satisfied(_) => Fail::refused("blocked", why),
    }
}

enum Step {
    Committed(brix_kb::world::transition_preview::proof_publication::ProofPublicationReceipt),
    Satisfied(Completion),
}

/// Replot at the current HEAD and execute the next unit. A failure carries the
/// already committed prefix, the refused obligation and the unevaluated scope.
fn continue_one(
    cx: &mut Cx,
    root: &Path,
    goal: &Goal,
    intent: &BoundIntent,
    docs: &[AdoptionDoc],
    prefix: &[brix_kb::world::transition_preview::proof_publication::ProofPublicationReceipt],
) -> Result<Step, Fail> {
    let with_prefix = |mut f: Fail| {
        f.committed = prefix.iter().map(ApplyReceipt::from).collect();
        f
    };
    let head = brix_kb::world::transition_preview::current_base(root)
        .map_err(|e| with_prefix(Fail::preview(e)))?;
    let plot_result = plot_with(root, goal, head, intent, docs, &mut cx.meter, cx.budget)
        .map_err(|e| with_prefix(Fail::from(e)))?;
    let plan = match plot_result {
        Run::Unfinished(stop) => {
            let mut f = Fail::refused("unfinished", "the next replot was interrupted").residual(
                Residual::Unevaluated {
                    obligation: Vec::new(),
                    remaining_units: Vec::new(),
                    cursor: stop.unsearched.clone(),
                },
            );
            f.stop = Some(Box::new(stop));
            return Err(with_prefix(f));
        }
        Run::Finished(Plot::Satisfied(c)) => return Ok(Step::Satisfied(c)),
        Run::Finished(Plot::Blocked { residual }) => {
            return Err(with_prefix(
                Fail::refused("blocked", "no plan is derivable after the committed prefix")
                    .residual(Residual::Blocked { blockers: residual }),
            ))
        }
        Run::Finished(Plot::Ready(plan)) => plan,
        Run::Finished(other) => {
            return Err(with_prefix(plot_failure(
                other,
                "no plan is derivable after the committed prefix",
            )))
        }
    };
    let obligation: Vec<String> = plan
        .units
        .first()
        .map(|u| u.steps.iter().map(|d| d.0.to_hex()).collect())
        .unwrap_or_default();
    let remaining: Vec<u64> = plan.units.iter().map(|u| u.steps.len() as u64).collect();
    match execute_next(root, goal, intent, head, &plan, &mut cx.meter, cx.budget) {
        Ok(Run::Finished(r)) => Ok(Step::Committed(r)),
        Ok(Run::Unfinished(stop)) => {
            let mut f = Fail::refused("unfinished", "the next unit was interrupted").residual(
                Residual::Unevaluated {
                    obligation: obligation.clone(),
                    remaining_units: remaining.clone(),
                    cursor: stop.unsearched.clone(),
                },
            );
            f.stop = Some(Box::new(stop));
            Err(with_prefix(f))
        }
        Err(e) => Err(with_prefix(Fail::from(e).residual(Residual::RefusedUnit {
            obligation,
            remaining_units: remaining,
        }))),
    }
}

fn cmd_finish(cx: &mut Cx) -> Result<Out, Fail> {
    let req: PlotReq = request(cx.args)?;
    let root = world_root(cx.args)?.to_path_buf();
    let goal: Goal = doc(&req.goal)?;
    let goal_ref = doc_ref(&goal)?;
    let intent = BoundIntent {
        goal: goal_ref.clone(),
        bindings: req.bindings.clone(),
        adoptions: Vec::new(),
    };
    // Issued only through the shared completion gate: an unbound or
    // differently-bound published Finish yields no completion (R11).
    let result = finished!(complete(
        &root,
        &goal,
        req.target,
        &intent,
        &[],
        &mut cx.meter
    )?);
    match result {
        Complete::Satisfied(completion) => {
            let body = json!({"kind": "satisfied", "completion": embedded(&*completion)?});
            Ok(Out::finished(&body).input("goal", goal_ref).pin(req.target))
        }
        Complete::Ineligible(why) => Err(Fail::refused("blocked", "no completion may be issued")
            .residual(Residual::Blocked {
                blockers: vec![Blocker::Unit { reason: why }],
            })),
        Complete::Remaining(items) => Err(Fail::refused(
            "unfinished",
            "the goal is not satisfied at the supplied pin",
        )
        .residual(Residual::Remaining { items })),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompletionReq {
    goal: Value,
    intent: BoundIntent,
    target: Pin,
    completion: Value,
}

fn cmd_verify_completion(cx: &mut Cx) -> Result<Out, Fail> {
    let req: CompletionReq = request(cx.args)?;
    let root = world_root(cx.args)?.to_path_buf();
    let goal: Goal = doc(&req.goal)?;
    let completion: Completion = doc(&req.completion)?;
    let check = finished!(verify_completion(
        &root,
        &goal,
        &req.intent,
        req.target,
        &completion,
        &mut cx.meter
    )?);
    // The finish record at the target says which goal (if any) it is bound to.
    let binding = brix_kb::world::transition_preview::proof_publication::v2::finish_binding(
        &root, req.target,
    )
    .map_err(Fail::preview)?;
    Ok(
        Out::finished(&json!({"kind": "verified", "check": check, "finish": binding}))
            .input("goal", req.intent.goal.clone())
            .pin(req.target),
    )
}

// ---------------------------------------------------------------------------
// verify / verify-plan / verify-log
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VerifyReq {
    edge: PubEdge,
}

fn cmd_verify(cx: &mut Cx) -> Result<Out, Fail> {
    let req: VerifyReq = request(cx.args)?;
    let root = world_root(cx.args)?.to_path_buf();
    v2::verify_edge(&root, &req.edge, cx.budget)?;
    let artifact = Ref {
        format: "brix.world.publication-record@2".into(),
        digest: req.edge.record,
    };
    Ok(Out::finished(&json!({
        "artifact": artifact,
        "verified_at": req.edge.child
    }))
    .pin(req.edge.parent)
    .pin(req.edge.child))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VerifyPlanReq {
    goal: Value,
    intent: BoundIntent,
    target: Pin,
    artifact: Ref,
}

fn cmd_verify_plan(cx: &mut Cx) -> Result<Out, Fail> {
    let req: VerifyPlanReq = request(cx.args)?;
    let root = world_root(cx.args)?.to_path_buf();
    let goal: Goal = doc(&req.goal)?;
    let plan: Plan = artifact_doc(cx.args, &req.artifact)?;
    let verified = finished!(verify_plan(
        &root,
        &goal,
        &req.intent,
        req.target,
        &plan,
        &mut cx.meter,
        cx.budget
    )?);
    let artifact = doc_ref(verified.plan())?;
    let mut out = Out::finished(&json!({"artifact": artifact, "verified_at": req.target}))
        .input("goal", req.intent.goal.clone())
        .pin(req.target);
    out.plan = Some(artifact);
    Ok(out)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VerifyLogReq {
    goal: Value,
    /// Read-only log: the spec the goal names.
    #[serde(default)]
    spec: Option<Value>,
    /// Migration log: the exact bound intent and the expected target.
    #[serde(default)]
    intent: Option<BoundIntent>,
    #[serde(default)]
    target: Option<Pin>,
    /// Migration log: the intent's adoption documents (verified by replay).
    #[serde(default)]
    adoption_docs: Vec<Value>,
    artifact: Ref,
}

fn cmd_verify_log(cx: &mut Cx) -> Result<Out, Fail> {
    let req: VerifyLogReq = request(cx.args)?;
    // Dispatch by artifact kind.
    if req.artifact.format == <MigrateLog as WireDoc>::FORMAT {
        return verify_migration_log_cmd(cx, req);
    }
    if req.intent.is_some() || req.target.is_some() || !req.adoption_docs.is_empty() {
        return Err(Fail::usage(
            "intent and target apply only to a migration log (brix.world.chase-log@1)",
        ));
    }
    let spec_value = req
        .spec
        .clone()
        .ok_or_else(|| Fail::usage("a read-only log needs `spec`"))?;
    let (_root, store, _ids) = open_world(cx.args)?;
    let goal: ReadOnlyGoal = doc(&req.goal)?;
    let spec: ReadOnlySpec = doc(&spec_value)?;
    let log: ReadOnlyLog = artifact_doc(cx.args, &req.artifact)?;
    let spec_ref = doc_ref(&spec)?;
    if goal.spec != spec_ref {
        return Err(Fail::refused(
            "goal_spec_mismatch",
            "the goal names a different spec",
        ));
    }
    let checked = finished!(admit_read_only_spec(
        store.catalogue(),
        spec,
        &mut cx.meter
    )?);
    let result = finished!(verify_read_only_log(
        &store,
        &goal,
        &checked,
        &log,
        &mut cx.meter
    )?);
    if result.log != log {
        return Err(Fail::refused(
            "log_differs",
            "the supplied log differs from the replayed log",
        ));
    }
    if result.finish != ReadOnlyFinish::Satisfied {
        return Err(Fail::refused(
            "unfinished",
            "the replayed log is not saturated",
        ));
    }
    Ok(
        Out::finished(&json!({"artifact": req.artifact, "verified_at": goal.pin}))
            .input("spec", spec_ref)
            .pin(goal.pin),
    )
}

fn verify_migration_log_cmd(cx: &mut Cx, req: VerifyLogReq) -> Result<Out, Fail> {
    let intent = req
        .intent
        .ok_or_else(|| Fail::usage("a migration log needs `intent`"))?;
    let target = req
        .target
        .ok_or_else(|| Fail::usage("a migration log needs `target`"))?;
    if req.spec.is_some() {
        return Err(Fail::usage("`spec` applies only to a read-only log"));
    }
    let root = world_root(cx.args)?.to_path_buf();
    let goal: Goal = doc(&req.goal)?;
    let log: MigrateLog = artifact_doc(cx.args, &req.artifact)?;
    let docs: Vec<AdoptionDoc> = req
        .adoption_docs
        .iter()
        .map(doc::<AdoptionDoc>)
        .collect::<Result<_, _>>()?;
    finished!(verify_migration_log(
        &root,
        &goal,
        &intent,
        target,
        &log,
        &docs,
        &mut cx.meter
    )?);
    Ok(
        Out::finished(&json!({"artifact": req.artifact, "verified_at": target}))
            .input("goal", intent.goal.clone())
            .pin(target),
    )
}

// ---------------------------------------------------------------------------
// Morphisms and Δ / Σ / Π
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MorphismReq {
    source_schema: Schema,
    target_schema: Schema,
    morphism: Value,
}

fn catalogue(schema: Schema) -> Result<Catalogue, Fail> {
    Catalogue::new(schema).map_err(Fail::from)
}

fn cmd_morphism_check(cx: &mut Cx) -> Result<Out, Fail> {
    let req: MorphismReq = request(cx.args)?;
    let (c, d) = (catalogue(req.source_schema)?, catalogue(req.target_schema)?);
    let m: Morphism = doc(&req.morphism)?;
    let m_ref = doc_ref(&m)?;
    let check = finished!(check_morphism(&c, &d, &m, &mut cx.meter)?);
    let exit = match check {
        MapCheck::Preserved(_) => EXIT_SUCCESS,
        MapCheck::NotPreserved { .. } => EXIT_REJECTED_OR_UNKNOWN,
    };
    Ok(
        Out::raw(json!({"kind": "finished", "value": check.to_dto()}), exit)
            .input("morphism", m_ref),
    )
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MappingReq {
    /// The schema of the side the world does NOT hold (Δ: source, Σ/Π: target).
    other_schema: Schema,
    morphism: Value,
    pin: Pin,
}

/// Admit the morphism between the world's catalogue and `other`.
fn checked_morphism(
    kind: MappingKind,
    store: &PinnedStore,
    req_other: Schema,
    morphism: &Value,
    meter: &mut Meter,
) -> Result<Result<CheckedMorphism, Out>, Fail> {
    let other = catalogue(req_other)?;
    let m: Morphism = doc(morphism)?;
    let world = store.catalogue().clone();
    let (c, d) = match kind {
        // Δ reads an instance of the TARGET.
        MappingKind::Delta => (other, world),
        _ => (world, other),
    };
    match check_morphism(&c, &d, &m, meter)? {
        Run::Unfinished(stop) => Ok(Err(Out::unfinished(stop))),
        Run::Finished(MapCheck::Preserved(cm)) => Ok(Ok(cm)),
        Run::Finished(not @ MapCheck::NotPreserved { .. }) => Ok(Err(Out::raw(
            json!({"kind": "finished", "value": not.to_dto()}),
            EXIT_REJECTED_OR_UNKNOWN,
        ))),
    }
}

fn map_result<T: WireDoc>(result: MapResult<T>) -> Result<Out, Fail> {
    Ok(match result {
        MapResult::Computed(v) => {
            let artifact = doc_ref(&v)?;
            let body = json!({
                "kind": "computed",
                "artifact": artifact,
                "document": embedded(&v)?,
            });
            Out::finished(&body)
        }
        MapResult::Unsupported { reason, object } => Out::raw(
            json!({"kind": "finished", "value": {"kind": "unsupported", "reason": reason, "object": object}}),
            EXIT_REJECTED_OR_UNKNOWN,
        ),
        MapResult::Contradicted(conflict) => Out::raw(
            json!({"kind": "finished", "value": {"kind": "contradicted", "conflict": conflict}}),
            EXIT_REJECTED_OR_UNKNOWN,
        ),
    })
}

fn cmd_mapping(cx: &mut Cx, kind: MappingKind) -> Result<Out, Fail> {
    let req: MappingReq = request(cx.args)?;
    let (_root, store, ids) = open_world(cx.args)?;
    let cm = match checked_morphism(kind, &store, req.other_schema, &req.morphism, &mut cx.meter)? {
        Ok(cm) => cm,
        Err(out) => return Ok(out),
    };
    let m_ref = cm.reference().clone();
    let inst = finished!(scan_at(&store, req.pin, &ids, &mut cx.meter)?);
    let out = match kind {
        MappingKind::Delta => {
            map_result::<View>(finished!(delta_view(&cm, &inst, &mut cx.meter)?))?
        }
        MappingKind::Sigma => map_result::<Sigma>(finished!(sigma(&cm, &inst, &mut cx.meter)?))?,
        MappingKind::Pi => map_result::<Pi>(finished!(pi(&cm, &inst, &mut cx.meter)?))?,
    };
    Ok(out.input("morphism", m_ref).pin(req.pin))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ViewReq {
    kind: String,
    other_schema: Schema,
    morphism: Value,
    pin: Pin,
    artifact: Ref,
}

fn cmd_verify_view(cx: &mut Cx) -> Result<Out, Fail> {
    let req: ViewReq = request(cx.args)?;
    let kind = match req.kind.as_str() {
        "delta" => MappingKind::Delta,
        "sigma" => MappingKind::Sigma,
        "pi" => MappingKind::Pi,
        other => return Err(Fail::usage(format!("unknown mapping kind `{other}`"))),
    };
    let (_root, store, ids) = open_world(cx.args)?;
    let cm = match checked_morphism(kind, &store, req.other_schema, &req.morphism, &mut cx.meter)? {
        Ok(cm) => cm,
        Err(out) => return Ok(out),
    };
    let path = cx
        .args
        .artifact
        .as_ref()
        .ok_or_else(|| Fail::usage("missing --artifact FILE"))?;
    let bytes = read_bytes(path)?;
    let mut retained = RetainedArtifacts::new();
    // The retained map is keyed by the reference the caller CLAIMS; the
    // production verifier re-hashes the bytes and refuses a mismatch.
    let claimed = retained.insert_raw(&req.artifact.format, bytes);
    if claimed != req.artifact {
        return Err(Fail::refused(
            "artifact_digest",
            "the artifact bytes do not match the expected reference",
        ));
    }
    let ctx = VerifyContext {
        ids: &ids,
        retained: &retained,
    };
    let verified = brix_kb::world::categorical::morphism::verify_mapping(
        &store,
        &ctx,
        kind,
        &cm,
        req.pin,
        &req.artifact,
        &mut cx.meter,
    )?;
    let _artifact = finished!(verified);
    Ok(
        Out::finished(&json!({"artifact": req.artifact, "verified_at": req.pin}))
            .input("morphism", cm.reference().clone())
            .pin(req.pin),
    )
}

// ---------------------------------------------------------------------------
// impact / recheck-claim
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ImpactReq {
    /// Two pins, or ...
    #[serde(default)]
    from: Option<Pin>,
    #[serde(default)]
    to: Option<Pin>,
    /// ... one published edge (F8 707-712): every step and the net.
    #[serde(default)]
    edge: Option<PubEdge>,
    #[serde(default)]
    claims: Option<PathBuf>,
    scope: InventoryScope,
}

fn cmd_impact(cx: &mut Cx) -> Result<Out, Fail> {
    let req: ImpactReq = request(cx.args)?;
    let (root, store, _ids) = open_world(cx.args)?;
    let claims = claim_source(&req.claims)?;
    if let Some(edge) = &req.edge {
        if req.from.is_some() || req.to.is_some() {
            return Err(Fail::usage(
                "name either `edge` or `from` and `to`, not both",
            ));
        }
        // The edge verifies (every gate report and batch replayed) before its
        // retained step maps are used.
        let report = match published_edge_impact(
            &store,
            &root,
            edge,
            &claims,
            &req.scope,
            cx.budget,
            &mut cx.meter,
        )
        .map_err(|e| Fail::refused("invalid_edge", e))?
        {
            Run::Finished(v) => v,
            // Name the exact edge and scope that was not examined (R20).
            Run::Unfinished(stop) => {
                let label = format!(
                    "impact:edge:{}->{}:{}",
                    edge.parent.revision_seq,
                    edge.child.revision_seq,
                    scope_label(&req.scope)
                );
                return Ok(Out::unfinished(name_unexamined(
                    stop,
                    edge.parent,
                    edge.request,
                    &label,
                )));
            }
        };
        let complete = report
            .sites
            .iter()
            .all(|s| s.report.before_inventory.complete && s.report.after_inventory.complete);
        let exit = if complete {
            EXIT_SUCCESS
        } else {
            EXIT_REJECTED_OR_UNKNOWN
        };
        let body = json!({"edge": embedded(&report)?});
        return Ok(Out::raw(json!({"kind": "finished", "value": body}), exit)
            .pin(edge.parent)
            .pin(edge.child));
    }
    let (Some(from), Some(to)) = (req.from, req.to) else {
        return Err(Fail::usage("impact needs `edge`, or both `from` and `to`"));
    };
    // A stop names the exact pin pair and scope it did not examine (R20).
    let label = format!(
        "impact:pins:{}->{}:{}",
        from.revision_seq,
        to.revision_seq,
        scope_label(&req.scope)
    );
    let named =
        |stop: Stop| Out::unfinished(name_unexamined(stop, from, to.revision_digest, &label));
    let delta = match verify_delta(&store, from, to, &mut cx.meter)? {
        Run::Finished(v) => v,
        Run::Unfinished(stop) => return Ok(named(stop)),
    };
    let ex = match Extractors::for_world_metered(&store, &mut cx.meter)? {
        Run::Finished(ex) => ex,
        Run::Unfinished(stop) => return Ok(named(stop)),
    };
    let report = match impact(&store, &ex, &delta, &claims, &req.scope, &mut cx.meter)? {
        Run::Finished(v) => v,
        Run::Unfinished(stop) => return Ok(named(stop)),
    };
    let complete = report.before_inventory.complete && report.after_inventory.complete;
    let summary = report.summary();
    let exit = if complete {
        EXIT_SUCCESS
    } else {
        EXIT_REJECTED_OR_UNKNOWN
    };
    let body = json!({"report": embedded(&report)?, "summary": summary});
    Ok(Out::raw(json!({"kind": "finished", "value": body}), exit)
        .pin(from)
        .pin(to))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecheckReq {
    target: Value,
}

/// The CLI-level extension of F8 `RecheckTarget`: replay a retained refusal.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RetainedViolation {
    #[allow(dead_code)]
    kind: String,
    request: UnitRequest,
    site: GateSite,
    evidence: Ref,
}

/// Replay a retained read-finish dual: the exact finish intent plus the
/// `brix.world.gate-violation@1` reference a ReadFinish recheck returned.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RetainedFinishViolation {
    #[allow(dead_code)]
    kind: String,
    intent: v2::FinishIntent,
    evidence: Ref,
}

fn cmd_recheck(cx: &mut Cx) -> Result<Out, Fail> {
    let req: RecheckReq = request(cx.args)?;
    let (root, store, _ids) = open_world(cx.args)?;
    if req.target.get("kind").and_then(Value::as_str) == Some("retained_finish_violation") {
        let rv: RetainedFinishViolation = decode_strict(req.target, "$.target", "target")?;
        let mut budget = cx.budget;
        return match v2::verify_finish_violation(&root, &rv.intent, &rv.evidence, &mut budget) {
            Ok(v) => Ok(Out::raw(
                json!({"kind": "finished", "value": {
                    "kind": "violated",
                    "grade": null,
                    "gate": v.gate(),
                    "site": v.site(),
                    "subject": v.subject(),
                    "evidence": v.evidence(),
                }}),
                EXIT_REJECTED_OR_UNKNOWN,
            )),
            Err(PreviewError::World(brix_kb::world::WorldError::Io(e)))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                Err(Fail::refused(
                    "missing_target",
                    "the retained violation is not present in the world",
                )
                .residual(Residual::Recheck {
                    state: "missing_target".into(),
                }))
            }
            Err(PreviewError::BudgetExceeded) => Err(Fail::refused(
                "interrupted",
                "the replay budget was exhausted before the dual was verified",
            )
            .residual(Residual::Recheck {
                state: "interrupted".into(),
            })),
            Err(e) => Err(Fail::preview(e)),
        };
    }
    if req.target.get("kind").and_then(Value::as_str) == Some("retained_violation") {
        let rv: RetainedViolation = decode_strict(req.target, "$.target", "target")?;
        return match v2::verify_violation(&root, &rv.request, &rv.site, &rv.evidence, cx.budget) {
            Ok(v) => Ok(Out::raw(
                json!({"kind": "finished", "value": {
                    "kind": "violated",
                    "grade": null,
                    "gate": v.gate(),
                    "site": v.site(),
                    "subject": v.subject(),
                    "evidence": v.evidence(),
                }}),
                EXIT_REJECTED_OR_UNKNOWN,
            )),
            Err(PreviewError::World(brix_kb::world::WorldError::Io(e)))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                Err(Fail::refused(
                    "missing_target",
                    "the retained violation is not present in the world",
                )
                .residual(Residual::Recheck {
                    state: "missing_target".into(),
                }))
            }
            Err(PreviewError::BudgetExceeded) => Err(Fail::refused(
                "interrupted",
                "the replay budget was exhausted before the dual was verified",
            )
            .residual(Residual::Recheck {
                state: "interrupted".into(),
            })),
            Err(e) => Err(Fail::preview(e)),
        };
    }
    let target: RecheckTarget = decode_strict(req.target, "$.target", "target")?;
    let mut retain = None;
    let result = match &target {
        RecheckTarget::ReadFinish { .. } => {
            // The exact bound intent travels as --artifact; the target names
            // it by reference and the shared finish-gate verifier re-hashes it.
            let path = cx.args.artifact.as_ref().ok_or_else(|| {
                Fail::refused(
                    "intent_not_supplied",
                    "a read_finish target needs --artifact BOUND_INTENT_FILE (the exact finish intent it names)",
                )
            })?;
            let bytes = read_bytes(path)?;
            let value = parse_strict(&bytes, &WireLimits::V1).map_err(Fail::from)?;
            let intent: BoundIntent = decode_strict(value, "$.intent", "intent document")?;
            finished!(recheck_read_finish_at(
                &store,
                &intent,
                &target,
                cx.budget,
                &mut cx.meter
            )?)
        }
        RecheckTarget::ProposedGate { .. } => {
            // The request document travels as --artifact; the target names it
            // by reference and the production checker re-hashes it.
            let path = cx.args.artifact.as_ref().ok_or_else(|| {
                Fail::usage("a proposed_gate target needs --artifact REQUEST_FILE")
            })?;
            let bytes = read_bytes(path)?;
            let value = parse_strict(&bytes, &WireLimits::V1).map_err(Fail::from)?;
            let request: UnitRequest = decode_strict(value, "$.request", "request document")?;
            finished!(recheck_proposed_gate_at(
                &store,
                &request,
                &target,
                cx.budget,
                &mut cx.meter
            )?)
        }
        RecheckTarget::Claim { .. } | RecheckTarget::AppliedGate { .. } => {
            let ex = finished!(Extractors::for_world_metered(&store, &mut cx.meter)?);
            let result = finished!(recheck_at_with(
                &store,
                &ex,
                &target,
                cx.budget,
                &mut cx.meter
            )?);
            // The dependency record of a judged claim, for the caller to file
            // and name in a later claim source.
            if let (
                RecheckTarget::Claim { at, key },
                Recheck::Established(_) | Recheck::Violated(_),
            ) = (&target, &result)
            {
                if let Some(r) = finished!(record_deps_at(&store, &ex, key, at, &mut cx.meter)?) {
                    retain = Some(json!({
                        "claim": r.claim,
                        "record": String::from_utf8(r.bytes).map_err(Fail::input)?,
                    }));
                }
            }
            result
        }
    };
    // Present only for a judged claim target; other targets keep their wire.
    let retaining = |mut value: Value| {
        if let Some(record) = &retain {
            value["retain"] = record.clone();
        }
        value
    };
    Ok(match result {
        Recheck::Established(j) => Out::finished(&retaining(json!({
            "kind": "established",
            "grade": j.at_grade(),
        }))),
        Recheck::EstablishedGate(gate) => Out::finished(&json!({
            "kind": "established",
            "grade": gate,
        })),
        Recheck::Violated(v) => Out::raw(
            json!({"kind": "finished", "value": retaining(json!({
                "kind": "violated",
                "grade": null,
                "binding": v.binding(),
                "locus": v.locus(),
                "witness": v.witness(),
                "polarity": v.polarity(),
                "gate_judgment": v.gate(),
            }))}),
            EXIT_REJECTED_OR_UNKNOWN,
        ),
        Recheck::Pending { reason } => Out::raw(
            json!({"kind": "finished", "value": {"kind": "pending", "reason": reason}}),
            EXIT_REJECTED_OR_UNKNOWN,
        ),
    })
}

// ---------------------------------------------------------------------------
// verify-projection
// ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProjectionReq {
    target: ProjectionTarget,
    receipt: Value,
    map: Value,
    /// Directory of the program (destination) world.
    program_world: PathBuf,
    /// Optional declared claim source for the expected inventory.
    #[serde(default)]
    claims: Option<PathBuf>,
}

/// F8 `verify_projection`: recompute both mapped snapshots and deltas from
/// the rows of the managed world (`--world`) and the program world at the
/// named pins. Exit 0 only for a verified projection with no coverage gap;
/// a verified but partial projection (an unmapped relation/field, or a
/// program change the source edge does not explain) lists its gaps and exits
/// 1, like an incomplete impact report.
fn cmd_verify_projection(cx: &mut Cx) -> Result<Out, Fail> {
    let req: ProjectionReq = request(cx.args)?;
    let receipt: ProjectionReceipt = doc(&req.receipt)?;
    let map: ProjectionMap = doc(&req.map)?;
    let (_root, store, _ids) = open_world(cx.args)?;
    let program = WorldProgram {
        root: req.program_world,
    };
    let verified =
        finished!(
            verify_projection(&store, &program, &req.target, &receipt, &map, &mut cx.meter)
                .map_err(|e| match e {
                    DepError::Invalid { reason } => Fail::refused("projection_invalid", reason),
                    other => Fail::from(other),
                })?
        );
    // Coverage is complete only when the expected inventory resolves complete
    // at both program endpoints, over rows read through the authenticated pin
    // journal, with no unexplained field or member. Empty gap sets alone prove
    // nothing about the claim inventory.
    let claims = claim_source(&req.claims)?;
    // No policy registry applies here: these are the PROGRAM world's claims,
    // and the managed world's standing gates are about its own rows.
    let (inv_before, inv_after) = finished!(resolve_projection_inventory(
        &verified,
        &Extractors::new(),
        &claims,
        &mut cx.meter
    )?);
    let unaccounted: Vec<Id> = verified.unaccounted_members().into_iter().collect();
    let partial = !verified.source_gaps().is_empty()
        || !verified.destination_gaps().is_empty()
        || !verified.destination_field_gaps().is_empty()
        || !unaccounted.is_empty()
        || !inv_before.complete
        || !inv_after.complete
        || !verified.authenticated_pin_evidence();
    let body = json!({
        "artifact": verified.receipt(),
        "verified_at": {
            "source": req.target.source,
            "program_before": req.target.program_before,
            "program_after": req.target.program_after,
        },
        "coverage": if partial { "partial" } else { "complete" },
        "covered_relations": verified.covered_relations(),
        "excluded_relations": verified.excluded_relations(),
        "source_gaps": verified.source_gaps(),
        "destination_gaps": verified.destination_gaps(),
        "destination_field_gaps": verified.destination_field_gaps(),
        "unaccounted_members": unaccounted,
        "program_evidence": verified.program_evidence(),
        "expected_inventory": {"before": inv_before, "after": inv_after},
        "mapped_edits": verified.mapped_delta().len(),
    });
    let exit = if partial {
        EXIT_REJECTED_OR_UNKNOWN
    } else {
        EXIT_SUCCESS
    };
    Ok(Out::raw(json!({"kind": "finished", "value": body}), exit)
        .input("mapping", req.target.mapping.clone())
        .pin(req.target.source.parent)
        .pin(req.target.source.child)
        .pin(req.target.program_before)
        .pin(req.target.program_after))
}
