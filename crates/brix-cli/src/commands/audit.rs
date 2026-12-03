//! `brix audit` — run, audit journal, and atomically write an audit input bundle (ADR-0026, ADR-0030).

use std::io::Write;
use std::path::{Path, PathBuf};

use brix_lower::audit_bundle::produce_finite_decision_audit_input_bundle_v1;
use brix_lower::finite_decision::FINITE_DECISION_PROFILE;
use soc_core::audit::AuditResult;
use soc_core::audit_bundle::AuditDecodeLimits;

use crate::cli::{EXIT_REJECTED_OR_UNKNOWN, EXIT_SUCCESS, EXIT_USAGE_OR_IO};
use crate::commands::{
    candidate_disposition_to_json, decision_to_json, fact_to_json, format_finite_decision_human,
    unknown_reason_to_code_and_detail,
};
use crate::json::{ArtifactJson, CliResultJson, BRIX_CLI_SCHEMA};
use crate::pipeline;

/// Execute `brix audit <file.brix> --bundle <out> [--force] [--input <path>...]`.
pub fn execute_audit(
    file: &Path,
    bundle_out: &Path,
    force: bool,
    json: bool,
    package_paths: &[PathBuf],
    input_paths: &[PathBuf],
) -> u8 {
    let invocation = match crate::request_evidence::InvocationEvidenceContext::from_environment() {
        Ok(context) => context,
        Err(message) => return pipeline::invocation_evidence_error("audit", message, json),
    };
    execute_audit_with_context(
        file,
        bundle_out,
        force,
        json,
        package_paths,
        input_paths,
        &invocation,
    )
}

/// Execute audit under an explicitly snapshotted evidence policy. Server
/// callers pass `Empty` or a host policy; only the legacy CLI wrapper above
/// reads environment variables.
pub fn execute_audit_with_context(
    file: &Path,
    bundle_out: &Path,
    force: bool,
    json: bool,
    package_paths: &[PathBuf],
    input_paths: &[PathBuf],
    invocation: &crate::request_evidence::InvocationEvidenceContext,
) -> u8 {
    // Refusal: if bundle destination already exists and force was not specified, refuse immediately.
    if bundle_out.exists() && !force {
        let msg = format!(
            "destination file '{}' already exists (use --force to overwrite)",
            bundle_out.display()
        );
        if json {
            let res = CliResultJson::failure("audit", None, None, None, "io-error", vec![msg]);
            crate::json::emit_result_json(&res);
        } else {
            eprintln!("brix audit: refused: {msg}");
        }
        return EXIT_USAGE_OR_IO;
    }

    let file_display = file.display().to_string();

    let source = match pipeline::stage_read_source("audit", file, json) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let parsed = match pipeline::stage_parse("audit", &file_display, &source, json) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let resolved_module =
        match pipeline::stage_resolve_imports("audit", &file_display, &parsed, package_paths, json)
        {
            Ok(m) => m,
            Err(code) => return code,
        };

    let mut resolved_module = resolved_module;
    crate::commands::prepare_finite_decision_module(&mut resolved_module);

    let plan = match pipeline::stage_lower_plan(
        "audit",
        None,
        &file_display,
        &source,
        &parsed.source_map,
        &resolved_module,
        json,
    ) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let program_hex = pipeline::program_id_hex(&plan);
    let profile = Some(FINITE_DECISION_PROFILE.to_string());

    let evidence_context = match pipeline::stage_authorize_evidence(
        "audit",
        profile.clone(),
        Some(program_hex.clone()),
        &plan,
        invocation,
        json,
    ) {
        Ok(context) => context,
        Err(code) => return code,
    };

    // Capture once, then feed those same bytes to the existing bounded loader
    // and to the portable wrapper. No caller path is reopened for the snapshot.
    let portable_inputs = match crate::request_audit::capture_input_files(input_paths) {
        Ok(inputs) => inputs,
        Err(err) => {
            let msg = format!("audit input capture failed: {err}");
            if json {
                crate::json::emit_result_json_with_request_context(
                    &CliResultJson::failure(
                        "audit",
                        profile.clone(),
                        Some(program_hex.clone()),
                        None,
                        "io-error",
                        vec![msg],
                    ),
                    evidence_context.id(),
                );
            } else {
                eprintln!("brix audit: IO error: {msg}");
            }
            return EXIT_USAGE_OR_IO;
        }
    };
    let materialized = match crate::request_audit::MaterializedAuditInputs::create(&portable_inputs)
    {
        Ok(inputs) => inputs,
        Err(err) => {
            let msg = format!("audit input materialization failed: {err}");
            if json {
                crate::json::emit_result_json_with_request_context(
                    &CliResultJson::failure(
                        "audit",
                        profile.clone(),
                        Some(program_hex.clone()),
                        None,
                        "io-error",
                        vec![msg],
                    ),
                    evidence_context.id(),
                );
            } else {
                eprintln!("brix audit: IO error: {msg}");
            }
            return EXIT_USAGE_OR_IO;
        }
    };

    let snapshot = match pipeline::stage_load_snapshot_with_context(
        "audit",
        profile.clone(),
        Some(program_hex.clone()),
        materialized.paths(),
        json,
        &evidence_context,
    ) {
        Ok(s) => s,
        Err(code) => return code,
    };

    let runtime = match pipeline::stage_build_runtime(
        "audit",
        profile,
        Some(program_hex),
        &plan,
        &snapshot,
        json,
    ) {
        Ok(r) => r,
        Err(code) => return code,
    };
    let context_hex = runtime.context.digest().to_hex();
    let run = runtime.run();
    let (input_snapshot, inputs_json) = if !snapshot.is_empty() {
        (
            Some(snapshot.id().0.to_hex()),
            Some(
                run.inputs
                    .iter()
                    .map(crate::commands::bound_input_to_json)
                    .collect(),
            ),
        )
    } else {
        (None, None)
    };

    // The run itself must not be Unknown.
    if let Some(reason) = run.first_fault() {
        let (code, detail) = unknown_reason_to_code_and_detail(reason);
        if json {
            let res = CliResultJson::failure(
                "audit",
                Some(FINITE_DECISION_PROFILE.to_string()),
                Some(run.program.0.to_hex()),
                Some(context_hex),
                "unknown",
                vec![format!("{code}: {detail}")],
            )
            .with_inputs(input_snapshot, inputs_json);
            crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
        } else {
            let human =
                format_finite_decision_human(&run, Some(&context_hex), input_snapshot.as_deref());
            print!("{human}");
        }
        return EXIT_REJECTED_OR_UNKNOWN;
    }

    // Audit each step in the journal independently.
    let audit_results = runtime.audit(&run.journal);
    let mut audit_unknown_count = 0usize;
    let mut audit_lines = Vec::new();
    for (i, res) in audit_results.iter().enumerate() {
        match res {
            AuditResult::Audited(a) => {
                audit_lines.push(format!("audit[{i}]: audited {}", a.audited_id.to_hex()));
            }
            AuditResult::Unknown(reason) => {
                audit_unknown_count += 1;
                audit_lines.push(format!("audit[{i}]: unknown ({reason})"));
            }
        }
    }

    if audit_unknown_count > 0 {
        let msg = format!(
            "{audit_unknown_count} of {} steps unknown",
            audit_results.len()
        );
        if json {
            let res = CliResultJson::failure(
                "audit",
                Some(FINITE_DECISION_PROFILE.to_string()),
                Some(run.program.0.to_hex()),
                Some(context_hex),
                "unknown",
                audit_lines,
            )
            .with_inputs(input_snapshot, inputs_json);
            crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
        } else {
            let mut human =
                format_finite_decision_human(&run, Some(&context_hex), input_snapshot.as_deref());
            for line in &audit_lines {
                human.push_str(&format!("{line}\n"));
            }
            human.push_str(&format!("status: unknown ({msg})\n"));
            print!("{human}");
        }
        return EXIT_REJECTED_OR_UNKNOWN;
    }

    // Produce canonical audit input bundle.
    let bundle = match produce_finite_decision_audit_input_bundle_v1(&runtime, &run) {
        Ok(b) => b,
        Err(err) => {
            let msg = format!("bundle production error: {err}");
            if json {
                let res = CliResultJson::failure(
                    "audit",
                    Some(FINITE_DECISION_PROFILE.to_string()),
                    Some(run.program.0.to_hex()),
                    Some(context_hex),
                    "unknown",
                    vec![msg],
                )
                .with_inputs(input_snapshot, inputs_json);
                crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
            } else {
                eprintln!("brix audit: {msg}");
            }
            return EXIT_REJECTED_OR_UNKNOWN;
        }
    };

    let v1_bundle_bytes = match bundle.encode(&AuditDecodeLimits::strict()) {
        Ok(bytes) => bytes,
        Err(err) => {
            let msg = format!("bundle encoding error: {err:?}");
            if json {
                let res = CliResultJson::failure(
                    "audit",
                    Some(FINITE_DECISION_PROFILE.to_string()),
                    Some(run.program.0.to_hex()),
                    Some(context_hex),
                    "unknown",
                    vec![msg],
                )
                .with_inputs(input_snapshot, inputs_json);
                crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
            } else {
                eprintln!("brix audit: {msg}");
            }
            return EXIT_REJECTED_OR_UNKNOWN;
        }
    };

    let bundle_bytes = if !evidence_context.is_host() {
        // Keep evidence-free and legacy CLI artifacts byte-for-byte V1
        // compatible. Host-bound invocations need the additive wrapper.
        v1_bundle_bytes
    } else {
        if v1_bundle_bytes.len() > evidence_context.read_limits().max_evidence_bundle_bytes() {
            let msg = "audit V1 bundle exceeds request-context evidence bundle budget";
            if json {
                crate::json::emit_result_json_with_request_context(
                    &CliResultJson::failure(
                        "audit",
                        Some(FINITE_DECISION_PROFILE.to_string()),
                        Some(run.program.0.to_hex()),
                        Some(context_hex),
                        "rejected",
                        vec![msg.into()],
                    ),
                    evidence_context.id(),
                );
            } else {
                eprintln!("brix audit: rejected: {msg}");
            }
            return EXIT_REJECTED_OR_UNKNOWN;
        }
        let request_evidence = crate::request_audit::RequestAuditEvidenceV1 {
            v1_bundle: v1_bundle_bytes,
            context_id: evidence_context.id().map(|id| id.digest().to_hex()),
            context_bytes: evidence_context.canonical_bytes().map(ToOwned::to_owned),
            inputs: portable_inputs,
        };
        match request_evidence.encode() {
            Ok(bytes) => bytes,
            Err(err) => {
                let msg = format!("request audit wrapper error: {err}");
                if json {
                    crate::json::emit_result_json_with_request_context(
                        &CliResultJson::failure(
                            "audit",
                            Some(FINITE_DECISION_PROFILE.to_string()),
                            Some(run.program.0.to_hex()),
                            Some(context_hex),
                            "unknown",
                            vec![msg],
                        ),
                        evidence_context.id(),
                    );
                } else {
                    eprintln!("brix audit: {msg}");
                }
                return EXIT_REJECTED_OR_UNKNOWN;
            }
        }
    };

    // Race-safe creation, atomic rename, cleanup on every failure in the same directory.
    let parent = bundle_out.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() && !parent.exists() {
        let msg = format!("parent directory '{}' does not exist", parent.display());
        if json {
            let res = CliResultJson::failure("audit", None, None, None, "io-error", vec![msg]);
            crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
        } else {
            eprintln!("brix audit: IO error: {msg}");
        }
        return EXIT_USAGE_OR_IO;
    }

    struct TempFileGuard<'a> {
        path: &'a Path,
        disarmed: bool,
    }

    impl<'a> Drop for TempFileGuard<'a> {
        fn drop(&mut self) {
            if !self.disarmed && self.path.exists() {
                let _ = std::fs::remove_file(self.path);
            }
        }
    }

    let mut temp_pair = None;
    for attempt in 0..1000 {
        let temp_name = format!(
            ".tmp_bundle_{}_{}_{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            attempt
        );
        let temp_path = parent.join(temp_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => {
                temp_pair = Some((file, temp_path));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                let msg = format!("cannot create temporary bundle file: {err}");
                if json {
                    let res =
                        CliResultJson::failure("audit", None, None, None, "io-error", vec![msg]);
                    crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
                } else {
                    eprintln!("brix audit: IO error: {msg}");
                }
                return EXIT_USAGE_OR_IO;
            }
        }
    }

    let (mut f, temp_path) = match temp_pair {
        Some(p) => p,
        None => {
            let msg = "failed to create unique temporary file after 1000 attempts".to_string();
            if json {
                let res = CliResultJson::failure("audit", None, None, None, "io-error", vec![msg]);
                crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
            } else {
                eprintln!("brix audit: IO error: {msg}");
            }
            return EXIT_USAGE_OR_IO;
        }
    };

    let mut guard = TempFileGuard {
        path: &temp_path,
        disarmed: false,
    };

    let write_result = (|| -> Result<(), std::io::Error> {
        f.write_all(&bundle_bytes)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);

        if bundle_out.exists() && !force {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "destination file '{}' already exists (use --force to overwrite)",
                    bundle_out.display()
                ),
            ));
        }

        std::fs::rename(&temp_path, bundle_out)?;
        guard.disarmed = true;
        Ok(())
    })();

    if let Err(err) = write_result {
        let msg = format!(
            "cannot write bundle file to '{}': {err}",
            bundle_out.display()
        );
        if json {
            let res = CliResultJson::failure("audit", None, None, None, "io-error", vec![msg]);
            crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
        } else {
            eprintln!("brix audit: IO error: {msg}");
        }
        return EXIT_USAGE_OR_IO;
    }

    let bundle_id_hex = bundle.id().digest().to_hex();
    let final_chain_hex = bundle.final_chain_digest.to_hex();
    let receipts_count = bundle.entries.len();

    let (_context, registry, semantics) = runtime.audit_environment();
    let receipt_ids_vec: Option<Vec<String>> = soc_core::audit_bundle::check_audit_input_bundle_v1(
        &bundle,
        &registry,
        &semantics,
        &AuditDecodeLimits::strict(),
    )
    .ok()
    .map(|ids| ids.iter().map(|r| r.digest().to_hex()).collect());

    let artifact = ArtifactJson::bundle(
        Some(bundle_out.display().to_string()),
        bundle_id_hex.clone(),
        final_chain_hex.clone(),
        receipt_ids_vec,
        receipts_count.to_string(),
    );

    if json {
        let winning_name = run.decision.as_ref().map(|d| d.candidate.as_str());
        let facts_json = run.facts.iter().map(fact_to_json).collect();
        let candidates_json = run
            .dispositions
            .iter()
            .map(|d| candidate_disposition_to_json(d, winning_name))
            .collect();
        let decision_json = run.decision.as_ref().map(decision_to_json);

        let res = CliResultJson {
            schema: BRIX_CLI_SCHEMA.to_string(),
            command: "audit".to_string(),
            ok: true,
            profile: Some(FINITE_DECISION_PROFILE.to_string()),
            program: Some(run.program.0.to_hex()),
            context: Some(context_hex),
            input_snapshot,
            status: "audited".to_string(),
            inputs: inputs_json,
            facts: facts_json,
            candidates: candidates_json,
            decision: decision_json,
            artifacts: vec![artifact],
            diagnostics: Vec::new(),
            bindings: None,
            explanation: None,
            locations: None,
            shows: None,
            commits: None,
            entity_decisions: None,
        };
        crate::json::emit_result_json_with_request_context(&res, evidence_context.id());
    } else {
        let mut human =
            format_finite_decision_human(&run, Some(&context_hex), input_snapshot.as_deref());
        for line in audit_lines {
            human.push_str(&format!("{line}\n"));
        }
        human.push_str("status: audited\n");
        human.push_str("audit: audited\n");
        human.push_str(&format!("bundle: {}\n", bundle_out.display()));
        human.push_str(&format!("bundle_id: {bundle_id_hex}\n"));
        human.push_str(&format!("final_chain: {final_chain_hex}\n"));
        print!("{human}");
    }

    EXIT_SUCCESS
}
