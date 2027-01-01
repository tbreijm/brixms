//! Command-line argument parsing and invocation structure.

use std::path::PathBuf;

/// Exit codes according to the alpha CLI specification:
/// - Exit 0: accepted or verified. Help and version exit 0.
/// - Exit 1: rejected or Unknown.
/// - Exit 2: usage error or IO error.
pub const EXIT_SUCCESS: u8 = 0;
pub const EXIT_REJECTED_OR_UNKNOWN: u8 = 1;
pub const EXIT_USAGE_OR_IO: u8 = 2;

/// Parsed CLI subcommand invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Inspect or validate a canonical context independently of world mutation.
    Context {
        file: PathBuf,
        expect: Option<String>,
        store: Option<PathBuf>,
        profile: String,
        simulation: bool,
        json: bool,
    },
    Describe {
        file: PathBuf,
        world: Option<PathBuf>,
        package_paths: Vec<PathBuf>,
        json: bool,
    },
    Check {
        file: PathBuf,
        deny_pruned_inputs: bool,
        input_paths: Vec<PathBuf>,
        json: bool,
        package_paths: Vec<PathBuf>,
        /// `--typing-profile cmp1` selects `brix.typing.cmp@1` (Beta 1 lane T).
        cmp1: bool,
    },
    Run {
        file: PathBuf,
        input_paths: Vec<PathBuf>,
        json: bool,
        package_paths: Vec<PathBuf>,
    },
    Audit {
        file: PathBuf,
        bundle_out: PathBuf,
        input_paths: Vec<PathBuf>,
        force: bool,
        json: bool,
        package_paths: Vec<PathBuf>,
    },
    Verify {
        expect_program: String,
        file: PathBuf,
        bundle: PathBuf,
        profile: VerifyProfile,
        input_paths: Vec<PathBuf>,
        json: bool,
        package_paths: Vec<PathBuf>,
    },
    Why {
        file: PathBuf,
        candidate: String,
        /// `--entity INDEX` (ADR-0043): required when `candidate` is a
        /// `decide`-block candidate, ignored otherwise.
        entity: Option<usize>,
        input_paths: Vec<PathBuf>,
        json: bool,
        package_paths: Vec<PathBuf>,
    },
    WhyNot {
        file: PathBuf,
        candidate: String,
        /// `--entity INDEX` (ADR-0043): required when `candidate` is a
        /// `decide`-block candidate, ignored otherwise.
        entity: Option<usize>,
        input_paths: Vec<PathBuf>,
        json: bool,
        package_paths: Vec<PathBuf>,
    },
    Test {
        files: Vec<PathBuf>,
        json: bool,
    },
    /// `brix kb <op> ...` — the persistent, revisable knowledge base (ADR-0041).
    Kb {
        op: KbOp,
        json: bool,
    },
    /// `brix world <op> ...` — the persistent world runtime (ADR-0046).
    World {
        op: WorldOp,
        json: bool,
    },
    /// `brix serve --stdio` — the embeddable JSON-lines protocol (ADR-0044).
    Serve,
    /// Explicitly host-owned stdio channel for scoped queries/request contexts.
    ServeHost,
    Help,
    Version,
}

/// A `brix world` sub-operation and its arguments (ADR-0046 P5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldOp {
    Transition(TransitionOp),
    QueryMany {
        dir: PathBuf,
    },
    Checks {
        dir: PathBuf,
    },
    CheckBatch {
        dir: PathBuf,
        batch_file: PathBuf,
        checks: Vec<String>,
        skip_unknown_relations: bool,
    },
    Sync {
        dir: PathBuf,
        bindings: PathBuf,
    },
    SyncChanges {
        dir: PathBuf,
        changes: PathBuf,
        since_revision: u64,
    },
    NamedQuery {
        dir: PathBuf,
        name: String,
        arguments: String,
        host_scope: PathBuf,
        rev: Option<u64>,
        limit: Option<usize>,
        cursor: Option<String>,
    },
    Upgrade {
        dir: PathBuf,
        program: PathBuf,
        package_paths: Vec<PathBuf>,
        dry_run: bool,
    },
    Init {
        dir: PathBuf,
        program: PathBuf,
        package_paths: Vec<PathBuf>,
        modules: Vec<String>,
    },
    Batch {
        dir: PathBuf,
        batch_file: PathBuf,
        replay: bool,
        profile: bool,
        skip_unknown_relations: bool,
        chunk_operations: Option<usize>,
    },
    Query {
        dir: PathBuf,
        relation: String,
        cursor: Option<String>,
        limit: Option<usize>,
        rev: Option<u64>,
        expect_digest: Option<String>,
        typed: bool,
        as_of: Option<i64>,
        replay: bool,
    },
    Decide {
        dir: PathBuf,
        decide: Option<String>,
        entity: Option<String>,
        replay: bool,
    },
    Show {
        dir: PathBuf,
        rev: Option<u64>,
        replay: bool,
    },
    Explain {
        dir: PathBuf,
        entity: String,
        decide: Option<String>,
        rev: Option<u64>,
        replay: bool,
    },
    /// Open a world and report how (restored or replayed); optionally check the restored
    /// state against a replay and/or refresh the state-cache sidecar.
    OpenCheck {
        dir: PathBuf,
        verify_state: bool,
        refresh_state: bool,
        /// Also audit every pack body checksum and index (O(store size)).
        verify_store: bool,
    },
    /// Garbage-collect and compact the node store (single writer; see `world::gc`).
    Gc {
        dir: PathBuf,
        dry_run: bool,
        /// Keep only the newest N revisions readable (default: all).
        keep_revisions: Option<u64>,
    },
    Audit {
        dir: PathBuf,
        out: PathBuf,
        from_checkpoint: Option<u64>,
    },
    Verify {
        expect_head: String,
        expect_program: String,
        trust_checkpoint: Option<String>,
        max_work: Option<u64>,
        in_place: Option<PathBuf>,
        bundle: Option<PathBuf>,
    },
    ImportKb {
        kb_dir: PathBuf,
        world_dir: PathBuf,
    },
    Evidence {
        dir: PathBuf,
        rev: u64,
        decide: String,
        entity: String,
        caller: Option<String>,
        grants: Vec<String>,
        out: Option<PathBuf>,
        include_bundle: bool,
    },
    VerifyEvidence {
        evidence: PathBuf,
        expect_world: String,
        expect_program: String,
        expect_rev: u64,
        expect_rev_digest: String,
        expect_decide: String,
        expect_entity: String,
        expect_entity_composite: bool,
        expect_candidate: Option<String>,
        expect_value_digest: Option<String>,
        expect_caller: Option<String>,
        expect_grants: Vec<String>,
        expect_release: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionOp {
    Init {
        dir: PathBuf,
        world_id: String,
        schema: PathBuf,
    },
    Status {
        dir: PathBuf,
    },
    Preview {
        dir: PathBuf,
        schema: PathBuf,
        base: PathBuf,
        rule: PathBuf,
        request_key: String,
    },
    Apply {
        dir: PathBuf,
        schema: PathBuf,
        proposal: PathBuf,
    },
    Verify {
        dir: PathBuf,
        schema: PathBuf,
        revision: u64,
        expect_digest: String,
    },
    /// Beta 1 contract F8 commands (see `commands::world_transition_f8`).
    F8(F8Args),
}

/// Arguments of an F8 transition command: `--world DIR --input FILE`
/// `[--artifact FILE] [--engine scan|indexed] [--limit NAME=N]...`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct F8Args {
    pub command: String,
    pub world: Option<PathBuf>,
    pub input: Option<PathBuf>,
    pub artifact: Option<PathBuf>,
    pub engine: Option<String>,
    pub limits: Vec<(String, u64)>,
}

/// A `brix kb` sub-operation and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbOp {
    Init {
        dir: PathBuf,
        program: PathBuf,
        input_paths: Vec<PathBuf>,
        package_paths: Vec<PathBuf>,
    },
    Assert {
        dir: PathBuf,
        input_paths: Vec<PathBuf>,
        package_paths: Vec<PathBuf>,
    },
    Retract {
        dir: PathBuf,
        names: Vec<String>,
        package_paths: Vec<PathBuf>,
    },
    Program {
        dir: PathBuf,
        program: PathBuf,
        package_paths: Vec<PathBuf>,
    },
    Log {
        dir: PathBuf,
        package_paths: Vec<PathBuf>,
    },
    Show {
        dir: PathBuf,
        rev: Option<u64>,
        package_paths: Vec<PathBuf>,
    },
    Diff {
        dir: PathBuf,
        rev_a: u64,
        rev_b: u64,
        package_paths: Vec<PathBuf>,
    },
    Audit {
        dir: PathBuf,
        rev: u64,
        bundle_out: PathBuf,
        force: bool,
        package_paths: Vec<PathBuf>,
    },
    Verify {
        dir: PathBuf,
        package_paths: Vec<PathBuf>,
    },
}

/// Verification profile option for `brix verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyProfile {
    FiniteDecision,
    L3V1,
}

impl VerifyProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FiniteDecision => "finite-decision",
            Self::L3V1 => "l3-v1",
        }
    }
}

/// CLI parsing error (categorized as usage 2 or IO 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliUsageError {
    pub message: String,
    pub is_json: bool,
    pub command: Option<String>,
}

impl CliUsageError {
    pub fn usage(message: impl Into<String>, is_json: bool, command: Option<String>) -> Self {
        Self {
            message: message.into(),
            is_json,
            command,
        }
    }
}

/// Parse command-line arguments into a [`Command`] or return a usage error (exit code 2).
pub fn parse_args<I, T>(args: I) -> Result<Command, CliUsageError>
where
    I: IntoIterator<Item = T>,
    T: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    let json_requested = args.iter().any(|a| a == "--json");

    if args.is_empty() {
        return Err(CliUsageError::usage(
            "usage: brix <check|run|audit|verify|why|whynot|kb> [options] [operands]\nRun 'brix --help' for usage details.",
            json_requested,
            None,
        ));
    }

    // Exact surface: only --help and --version globally
    let first = &args[0];
    if first == "--help" {
        if args.len() > 1 {
            return Err(CliUsageError::usage(
                "unexpected arguments after '--help'",
                json_requested,
                None,
            ));
        }
        return Ok(Command::Help);
    }
    if first == "--version" {
        if args.len() > 1 {
            return Err(CliUsageError::usage(
                "unexpected arguments after '--version'",
                json_requested,
                None,
            ));
        }
        return Ok(Command::Version);
    }

    // Reject extra help/version subcommands and short aliases
    if first == "help" || first == "version" {
        return Err(CliUsageError::usage(
            format!("unknown command: '{first}'\nRun 'brix --help' for usage details."),
            json_requested,
            Some(first.clone()),
        ));
    }
    if first == "-h" || first == "-V" || first == "-v" {
        return Err(CliUsageError::usage(
            format!("unknown option: '{first}'\nRun 'brix --help' for usage details."),
            json_requested,
            None,
        ));
    }

    let subcmd = first.as_str();
    let subcmd_args = &args[1..];

    match subcmd {
        "context" => parse_context_args(subcmd_args, json_requested),
        "check" => parse_check_args(subcmd_args, json_requested),
        "describe" => parse_describe_args(subcmd_args, json_requested),
        "run" => parse_run_args(subcmd_args, json_requested),
        "audit" => parse_audit_args(subcmd_args, json_requested),
        "verify" => parse_verify_args(subcmd_args, json_requested),
        "why" => parse_why_args(subcmd_args, json_requested, false),
        "whynot" => parse_why_args(subcmd_args, json_requested, true),
        "test" => parse_test_args(subcmd_args, json_requested),
        "kb" => parse_kb_args(subcmd_args, json_requested),
        "world" => parse_world_args(subcmd_args, json_requested),
        "serve" => parse_serve_args(subcmd_args),
        _ => Err(CliUsageError::usage(
            format!("unknown command: '{subcmd}'\nRun 'brix --help' for usage details."),
            json_requested,
            Some(subcmd.to_string()),
        )),
    }
}

fn parse_context_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let error = |message: &str| CliUsageError::usage(message, json, Some("context".into()));
    let mut file = None;
    let mut expect = None;
    let mut store = None;
    let mut profile = "typing".to_string();
    let mut simulation = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--simulation" => simulation = true,
            "--expect" | "--store" | "--profile" => {
                let flag = args[i].as_str();
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| error("context option needs a value"))?;
                match flag {
                    "--expect" => expect = Some(value.clone()),
                    "--store" => store = Some(PathBuf::from(value)),
                    _ => profile = value.clone(),
                }
            }
            value if value.starts_with('-') => return Err(error("unknown context option")),
            value => {
                if file.replace(PathBuf::from(value)).is_some() {
                    return Err(error("context takes exactly one canonical envelope file"));
                }
            }
        }
        i += 1;
    }
    if profile != "typing" && profile != "kernel" {
        return Err(error("context profile must be typing or kernel"));
    }
    Ok(Command::Context {
        file: file.ok_or_else(|| error("context requires a canonical envelope file"))?,
        expect,
        store,
        profile,
        simulation,
        json,
    })
}

/// Parse an `--input` argument from `args` at index `*i`.
///
/// Handles separated `--input <path>` and joined `--input=<path>`.
/// A separated `--input` followed by an option token (starting with `-`) or EOF reports a missing argument error.
/// Paths beginning with a dash can be supplied via `--input=-name`.
pub fn try_parse_input_flag(
    arg: &str,
    args: &[String],
    i: &mut usize,
    input_paths: &mut Vec<PathBuf>,
    cmd_name: &str,
    json: bool,
) -> Result<bool, CliUsageError> {
    if arg == "--input" {
        *i += 1;
        if *i >= args.len() || args[*i].starts_with('-') {
            return Err(CliUsageError::usage(
                "missing argument for '--input'",
                json,
                Some(cmd_name.to_string()),
            ));
        }
        if args[*i].is_empty() {
            return Err(CliUsageError::usage(
                "empty value for '--input'",
                json,
                Some(cmd_name.to_string()),
            ));
        }
        input_paths.push(PathBuf::from(&args[*i]));
        Ok(true)
    } else if let Some(stripped) = arg.strip_prefix("--input=") {
        if stripped.is_empty() {
            return Err(CliUsageError::usage(
                "empty value for '--input'",
                json,
                Some(cmd_name.to_string()),
            ));
        }
        input_paths.push(PathBuf::from(stripped));
        Ok(true)
    } else {
        Ok(false)
    }
}

fn parse_describe_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let fail = || {
        CliUsageError::usage(
            "usage: brix describe FILE [--world DIR] [--package-path DIR] [--json]",
            json,
            Some("describe".into()),
        )
    };
    let mut args = args.iter();
    let mut file = None;
    let mut world = None;
    let mut package_paths = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => {}
            "--world" if world.is_none() => {
                let value = args
                    .next()
                    .filter(|arg| !arg.starts_with('-'))
                    .ok_or_else(fail)?;
                world = Some(PathBuf::from(value));
            }
            "--package-path" => {
                let value = args
                    .next()
                    .filter(|arg| !arg.starts_with('-'))
                    .ok_or_else(fail)?;
                package_paths.push(PathBuf::from(value));
            }
            filename if !filename.starts_with('-') && file.is_none() => {
                file = Some(PathBuf::from(filename));
            }
            _ => return Err(fail()),
        }
    }
    Ok(Command::Describe {
        file: file.ok_or_else(fail)?,
        world,
        package_paths,
        json,
    })
}

fn parse_check_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut deny_pruned_inputs = false;
    let mut cmp1 = false;
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_input_flag(arg, args, &mut i, &mut input_paths, "check", json)?
        {
            // Handled
        } else if arg == "--deny-pruned-inputs" {
            deny_pruned_inputs = true;
        } else if arg == "--typing-profile" || arg.starts_with("--typing-profile=") {
            let value = match arg.strip_prefix("--typing-profile=") {
                Some(value) => value.to_string(),
                None => {
                    i += 1;
                    args.get(i).cloned().unwrap_or_default()
                }
            };
            match value.as_str() {
                "cmp1" => cmp1 = true,
                "legacy" => cmp1 = false,
                other => {
                    return Err(CliUsageError::usage(
                        format!("unknown typing profile '{other}' (expected 'legacy' or 'cmp1')"),
                        json,
                        Some("check".to_string()),
                    ))
                }
            }
        } else if arg == "--package-path" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--package-path'",
                    json,
                    Some("check".to_string()),
                ));
            }
            package_paths.push(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--package-path=") {
            package_paths.push(PathBuf::from(stripped));
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some("check".to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            "missing required file operand for 'brix check'",
            json,
            Some("check".to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some("check".to_string()),
        ));
    }

    Ok(Command::Check {
        file: positionals.remove(0),
        deny_pruned_inputs,
        input_paths,
        json,
        package_paths,
        cmp1,
    })
}

fn parse_run_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_input_flag(arg, args, &mut i, &mut input_paths, "run", json)?
        {
            // Handled
        } else if arg == "--package-path" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--package-path'",
                    json,
                    Some("run".to_string()),
                ));
            }
            package_paths.push(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--package-path=") {
            package_paths.push(PathBuf::from(stripped));
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some("run".to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            "missing required file operand for 'brix run'",
            json,
            Some("run".to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some("run".to_string()),
        ));
    }

    Ok(Command::Run {
        file: positionals.remove(0),
        input_paths,
        json,
        package_paths,
    })
}

fn parse_audit_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut bundle_out: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--force" {
            force = true;
        } else if arg == "--bundle" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--bundle'",
                    json,
                    Some("audit".to_string()),
                ));
            }
            bundle_out = Some(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--bundle=") {
            bundle_out = Some(PathBuf::from(stripped));
        } else if try_parse_input_flag(arg, args, &mut i, &mut input_paths, "audit", json)? {
            // Handled
        } else if arg == "--package-path" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--package-path'",
                    json,
                    Some("audit".to_string()),
                ));
            }
            package_paths.push(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--package-path=") {
            package_paths.push(PathBuf::from(stripped));
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some("audit".to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            "missing required file operand for 'brix audit'",
            json,
            Some("audit".to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some("audit".to_string()),
        ));
    }

    let bundle_out = match bundle_out {
        Some(b) => b,
        None => {
            return Err(CliUsageError::usage(
                "missing required '--bundle <out>' option for 'brix audit'",
                json,
                Some("audit".to_string()),
            ));
        }
    };

    Ok(Command::Audit {
        file: positionals.remove(0),
        bundle_out,
        input_paths,
        force,
        json,
        package_paths,
    })
}

fn parse_verify_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut expect_program: Option<String> = None;
    let mut profile = VerifyProfile::FiniteDecision;
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--expect-program" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--expect-program'",
                    json,
                    Some("verify".to_string()),
                ));
            }
            expect_program = Some(args[i].clone());
        } else if let Some(stripped) = arg.strip_prefix("--expect-program=") {
            expect_program = Some(stripped.to_string());
        } else if arg == "--profile" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--profile'",
                    json,
                    Some("verify".to_string()),
                ));
            }
            match args[i].as_str() {
                "finite-decision" => profile = VerifyProfile::FiniteDecision,
                "l3-v1" => profile = VerifyProfile::L3V1,
                other => {
                    return Err(CliUsageError::usage(
                        format!(
                            "invalid profile: '{other}' (expected 'finite-decision' or 'l3-v1')"
                        ),
                        json,
                        Some("verify".to_string()),
                    ));
                }
            }
        } else if let Some(stripped) = arg.strip_prefix("--profile=") {
            match stripped {
                "finite-decision" => profile = VerifyProfile::FiniteDecision,
                "l3-v1" => profile = VerifyProfile::L3V1,
                other => {
                    return Err(CliUsageError::usage(
                        format!(
                            "invalid profile: '{other}' (expected 'finite-decision' or 'l3-v1')"
                        ),
                        json,
                        Some("verify".to_string()),
                    ));
                }
            }
        } else if try_parse_input_flag(arg, args, &mut i, &mut input_paths, "verify", json)? {
            // Handled
        } else if arg == "--package-path" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--package-path'",
                    json,
                    Some("verify".to_string()),
                ));
            }
            package_paths.push(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--package-path=") {
            package_paths.push(PathBuf::from(stripped));
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some("verify".to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if profile == VerifyProfile::L3V1 && !input_paths.is_empty() {
        return Err(CliUsageError::usage(
            "--input is not supported for profile 'l3-v1'",
            json,
            Some("verify".to_string()),
        ));
    }

    let expect_program = match expect_program {
        Some(pin) => {
            if pin.len() != 64 || !pin.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(CliUsageError::usage(
                    format!("invalid hex for '--expect-program': expected 64 hex characters, found '{pin}'"),
                    json,
                    Some("verify".to_string()),
                ));
            }
            pin
        }
        None => {
            return Err(CliUsageError::usage(
                "missing required '--expect-program <hex>' option for 'brix verify'",
                json,
                Some("verify".to_string()),
            ));
        }
    };

    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            "missing required operands for 'brix verify': requires FILE and BUNDLE",
            json,
            Some("verify".to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2].display()),
            json,
            Some("verify".to_string()),
        ));
    }

    let bundle = positionals.pop().unwrap();
    let file = positionals.pop().unwrap();

    Ok(Command::Verify {
        expect_program,
        file,
        bundle,
        profile,
        input_paths,
        json,
        package_paths,
    })
}

/// Parse a `--entity` argument (ADR-0043): a nonnegative decimal index.
fn parse_entity_index(raw: &str, json: bool, cmd_name: &str) -> Result<usize, CliUsageError> {
    raw.parse::<usize>().map_err(|_| {
        CliUsageError::usage(
            format!("invalid '--entity' value '{raw}': expected a nonnegative integer index"),
            json,
            Some(cmd_name.to_string()),
        )
    })
}

fn parse_why_args(args: &[String], json: bool, is_whynot: bool) -> Result<Command, CliUsageError> {
    let cmd_name = if is_whynot { "whynot" } else { "why" };
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut candidate: Option<String> = None;
    let mut entity: Option<usize> = None;
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--candidate" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--candidate'",
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            candidate = Some(args[i].clone());
        } else if let Some(stripped) = arg.strip_prefix("--candidate=") {
            candidate = Some(stripped.to_string());
        } else if arg == "--entity" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--entity'",
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            entity = Some(parse_entity_index(&args[i], json, cmd_name)?);
        } else if let Some(stripped) = arg.strip_prefix("--entity=") {
            entity = Some(parse_entity_index(stripped, json, cmd_name)?);
        } else if try_parse_input_flag(arg, args, &mut i, &mut input_paths, cmd_name, json)? {
            // Handled
        } else if arg == "--package-path" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--package-path'",
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            package_paths.push(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--package-path=") {
            package_paths.push(PathBuf::from(stripped));
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required file operand for 'brix {cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }

    let candidate = match candidate {
        Some(c) => c,
        None => {
            return Err(CliUsageError::usage(
                format!("missing required '--candidate <name>' option for 'brix {cmd_name}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        }
    };

    let file = positionals.remove(0);
    if is_whynot {
        Ok(Command::WhyNot {
            file,
            candidate,
            entity,
            input_paths,
            json,
            package_paths,
        })
    } else {
        Ok(Command::Why {
            file,
            candidate,
            entity,
            input_paths,
            json,
            package_paths,
        })
    }
}

/// Parse `brix test <file.test.json>... [--json]` arguments.
///
/// Unlike the other subcommands, `test` accepts one or more positional suite file operands
/// (a suite carries its own `program` and `package_paths`, resolved relative to itself), and
/// takes no `--input` or `--package-path` options of its own.
fn parse_test_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    let mut files = Vec::new();
    let mut i = 0;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some("test".to_string()),
            ));
        } else {
            files.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if files.is_empty() {
        return Err(CliUsageError::usage(
            "missing required file operand for 'brix test'",
            json,
            Some("test".to_string()),
        ));
    }

    Ok(Command::Test { files, json })
}

/// Parse `brix serve --stdio` arguments. `--stdio` is required (the only
/// transport ADR-0044 defines so far) and no other flags or operands are
/// accepted; `--json` has no effect on `serve` (every response is already
/// JSON), so it is deliberately not recognized here.
fn parse_serve_args(args: &[String]) -> Result<Command, CliUsageError> {
    if args == ["--stdio", "--trusted-host"] || args == ["--trusted-host", "--stdio"] {
        return Ok(Command::ServeHost);
    }
    if args == ["--stdio"] {
        return Ok(Command::Serve);
    }
    if args.is_empty() {
        return Err(CliUsageError::usage(
            "usage: brix serve --stdio",
            false,
            Some("serve".to_string()),
        ));
    }
    Err(CliUsageError::usage(
        format!("unknown option(s) for 'brix serve': '{}'", args.join(" ")),
        false,
        Some("serve".to_string()),
    ))
}

/// Parse `--package-path <dir>` / `--package-path=<dir>`, matching
/// [`try_parse_input_flag`]'s conventions for a repeatable path option.
fn try_parse_package_path_flag(
    arg: &str,
    args: &[String],
    i: &mut usize,
    package_paths: &mut Vec<PathBuf>,
    cmd_name: &str,
    json: bool,
) -> Result<bool, CliUsageError> {
    if arg == "--package-path" {
        *i += 1;
        if *i >= args.len() {
            return Err(CliUsageError::usage(
                "missing argument for '--package-path'",
                json,
                Some(cmd_name.to_string()),
            ));
        }
        package_paths.push(PathBuf::from(&args[*i]));
        Ok(true)
    } else if let Some(stripped) = arg.strip_prefix("--package-path=") {
        package_paths.push(PathBuf::from(stripped));
        Ok(true)
    } else {
        Ok(false)
    }
}

fn parse_kb_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    if args.is_empty() {
        return Err(CliUsageError::usage(
            "usage: brix kb <init|assert|retract|program|log|show|diff|audit|verify> [options] [operands]",
            json,
            Some("kb".to_string()),
        ));
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    let op = match sub {
        "init" => parse_kb_init_args(rest, json)?,
        "assert" => parse_kb_assert_args(rest, json)?,
        "retract" => parse_kb_retract_args(rest, json)?,
        "program" => parse_kb_program_args(rest, json)?,
        "log" => parse_kb_log_args(rest, json)?,
        "show" => parse_kb_show_args(rest, json)?,
        "diff" => parse_kb_diff_args(rest, json)?,
        "audit" => parse_kb_audit_args(rest, json)?,
        "verify" => parse_kb_verify_args(rest, json)?,
        other => {
            return Err(CliUsageError::usage(
                format!("unknown 'brix kb' sub-command: '{other}'"),
                json,
                Some("kb".to_string()),
            ))
        }
    };
    Ok(Command::Kb { op, json })
}

fn parse_kb_init_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb init";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_input_flag(arg, args, &mut i, &mut input_paths, cmd_name, json)?
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR and PROGRAM"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let program = positionals.pop().unwrap();
    let dir = positionals.pop().unwrap();
    Ok(KbOp::Init {
        dir,
        program,
        input_paths,
        package_paths,
    })
}

fn parse_kb_assert_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb assert";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut input_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_input_flag(arg, args, &mut i, &mut input_paths, cmd_name, json)?
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if input_paths.is_empty() {
        return Err(CliUsageError::usage(
            format!("'{cmd_name}' requires at least one '--input <path>'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(KbOp::Assert {
        dir: positionals.remove(0),
        input_paths,
        package_paths,
    })
}

fn parse_kb_retract_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb retract";
    let mut dir: Option<PathBuf> = None;
    let mut names = Vec::new();
    let mut package_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else if dir.is_none() {
            dir = Some(PathBuf::from(arg));
        } else {
            names.push(arg.clone());
        }
        i += 1;
    }
    let Some(dir) = dir else {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    };
    if names.is_empty() {
        return Err(CliUsageError::usage(
            format!("'{cmd_name}' requires at least one INPUT-NAME operand"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(KbOp::Retract {
        dir,
        names,
        package_paths,
    })
}

fn parse_kb_program_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb program";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR and PROGRAM"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let program = positionals.pop().unwrap();
    let dir = positionals.pop().unwrap();
    Ok(KbOp::Program {
        dir,
        program,
        package_paths,
    })
}

fn parse_kb_log_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb log";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(KbOp::Log {
        dir: positionals.remove(0),
        package_paths,
    })
}

fn parse_kb_show_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb show";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut rev: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--rev" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--rev'",
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            rev = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(stripped) = arg.strip_prefix("--rev=") {
            rev = Some(parse_rev(stripped, cmd_name, json)?);
        } else if try_parse_package_path_flag(
            arg,
            args,
            &mut i,
            &mut package_paths,
            cmd_name,
            json,
        )? {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(KbOp::Show {
        dir: positionals.remove(0),
        rev,
        package_paths,
    })
}

fn parse_kb_diff_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb diff";
    let mut positionals: Vec<String> = Vec::new();
    let mut package_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }
    if positionals.len() < 3 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR, REV_A, and REV_B"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 3 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[3]),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let rev_b = parse_rev(&positionals[2], cmd_name, json)?;
    let rev_a = parse_rev(&positionals[1], cmd_name, json)?;
    let dir = PathBuf::from(&positionals[0]);
    Ok(KbOp::Diff {
        dir,
        rev_a,
        rev_b,
        package_paths,
    })
}

fn parse_kb_audit_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb audit";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut rev: Option<u64> = None;
    let mut bundle_out: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--force" {
            force = true;
        } else if arg == "--rev" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--rev'",
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            rev = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(stripped) = arg.strip_prefix("--rev=") {
            rev = Some(parse_rev(stripped, cmd_name, json)?);
        } else if arg == "--bundle" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing argument for '--bundle'",
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            bundle_out = Some(PathBuf::from(&args[i]));
        } else if let Some(stripped) = arg.strip_prefix("--bundle=") {
            bundle_out = Some(PathBuf::from(stripped));
        } else if try_parse_package_path_flag(
            arg,
            args,
            &mut i,
            &mut package_paths,
            cmd_name,
            json,
        )? {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let Some(rev) = rev else {
        return Err(CliUsageError::usage(
            format!("missing required '--rev <N>' option for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    };
    let Some(bundle_out) = bundle_out else {
        return Err(CliUsageError::usage(
            format!("missing required '--bundle <out>' option for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    };
    Ok(KbOp::Audit {
        dir: positionals.remove(0),
        rev,
        bundle_out,
        force,
        package_paths,
    })
}

fn parse_kb_verify_args(args: &[String], json: bool) -> Result<KbOp, CliUsageError> {
    let cmd_name = "kb verify";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json"
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(KbOp::Verify {
        dir: positionals.remove(0),
        package_paths,
    })
}

fn parse_rev(raw: &str, cmd_name: &str, json: bool) -> Result<u64, CliUsageError> {
    raw.parse::<u64>().map_err(|_| {
        CliUsageError::usage(
            format!("invalid revision number: '{raw}' (expected a non-negative integer)"),
            json,
            Some(cmd_name.to_string()),
        )
    })
}

pub fn parse_world_args(args: &[String], json: bool) -> Result<Command, CliUsageError> {
    if args.is_empty() {
        return Err(CliUsageError::usage(
            "missing sub-command for 'brix world'\nUsage: brix world <init|batch|checks|check-batch|sync|upgrade|query|query-many|query-named|decide|show|explain|audit|verify|evidence|verify-evidence|import-kb|open-check|gc|transition> ...".to_string(),
            json,
            Some("world".to_string()),
        ));
    }
    let sub = &args[0];
    let rest = &args[1..];
    let op = match sub.as_str() {
        "transition" => WorldOp::Transition(parse_world_transition_args(rest, json)?),
        "init" => parse_world_init_args(rest, json)?,
        "upgrade" => parse_world_upgrade_args(rest, json)?,
        "batch" => parse_world_batch_args(rest, json)?,
        "check-batch" => parse_world_check_batch_args(rest, json)?,
        "query" => parse_world_query_args(rest, json)?,
        "query-many" => {
            let paths: Vec<_> = rest.iter().filter(|arg| arg.as_str() != "--json").collect();
            match paths.as_slice() {
                [dir] if !dir.starts_with('-') => WorldOp::QueryMany { dir: PathBuf::from(dir) },
                _ => return Err(CliUsageError::usage("usage: brix world query-many DIR --json", json, Some("world query-many".into()))),
            }
        }
        "query-named" => parse_world_named_query_args(rest, json)?,
        "sync" => parse_world_sync_args(rest, json)?,
        "checks" => {
            let paths: Vec<_> = rest.iter().filter(|arg| arg.as_str() != "--json").collect();
            match paths.as_slice() {
                [dir] if !dir.starts_with('-') => WorldOp::Checks { dir: PathBuf::from(dir) },
                _ => return Err(CliUsageError::usage("usage: brix world checks DIR [--json]", json, Some("world checks".into()))),
            }
        }
        "decide" => parse_world_decide_args(rest, json)?,
        "show" => parse_world_show_args(rest, json)?,
        "explain" => parse_world_explain_args(rest, json)?,
        "audit" => parse_world_audit_args(rest, json)?,
        "verify" => parse_world_verify_args(rest, json)?,
        "evidence" => parse_world_evidence_args(rest, json)?,
        "verify-evidence" => parse_world_verify_evidence_args(rest, json)?,
        "import-kb" => parse_world_import_kb_args(rest, json)?,
        "open-check" => parse_world_open_check_args(rest, json)?,
        "gc" => parse_world_gc_args(rest, json)?,
        other => {
            return Err(CliUsageError::usage(
                format!(
                    "unknown 'brix world' sub-command: '{other}'\nUsage: brix world <init|batch|checks|check-batch|sync|upgrade|query|query-many|query-named|decide|show|explain|audit|verify|evidence|verify-evidence|import-kb|open-check|gc|transition> ..."
                ),
                json,
                Some("world".to_string()),
            ))
        }
    };
    Ok(Command::World { op, json })
}

fn parse_world_transition_args(args: &[String], json: bool) -> Result<TransitionOp, CliUsageError> {
    let command = "world transition";
    let invalid = || {
        CliUsageError::usage(
            "usage: brix world transition <init|status|preview|apply|verify> ... (alpha, positional)\n   or: brix world transition <match|instantiate|independence|preview|plot|execute-next|finish|verify-completion|verify|verify-plan|verify-log|verify-view|morphism-check|delta|sigma|pi|impact|recheck-claim|verify-projection> --world DIR --input FILE [--artifact FILE] [--engine scan|indexed] [--limit NAME=N]\nRun 'brix --help' for every command's request shape.",
            json,
            Some(command.into()),
        )
    };
    let args: Vec<_> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| *arg != "--json")
        .collect();
    if let Some(first) = args.first() {
        let flagged = args.iter().any(|arg| arg.starts_with("--"));
        let alpha_positional = matches!(*first, "init" | "status" | "apply")
            || (matches!(*first, "preview" | "verify") && !flagged);
        if !alpha_positional && crate::commands::world_transition_f8::F8_COMMANDS.contains(first) {
            return parse_f8_args(first, &args[1..], json).map(TransitionOp::F8);
        }
    }
    if args
        .iter()
        .any(|arg| arg.is_empty() || arg.starts_with('-'))
    {
        return Err(invalid());
    }
    let operation = match args.as_slice() {
        ["init", dir, world_id, schema] => TransitionOp::Init {
            dir: PathBuf::from(dir),
            world_id: (*world_id).into(),
            schema: PathBuf::from(schema),
        },
        ["status", dir] => TransitionOp::Status {
            dir: PathBuf::from(dir),
        },
        ["preview", dir, schema, base, rule, request_key] => TransitionOp::Preview {
            dir: PathBuf::from(dir),
            schema: PathBuf::from(schema),
            base: PathBuf::from(base),
            rule: PathBuf::from(rule),
            request_key: (*request_key).into(),
        },
        ["apply", dir, schema, proposal] => TransitionOp::Apply {
            dir: PathBuf::from(dir),
            schema: PathBuf::from(schema),
            proposal: PathBuf::from(proposal),
        },
        ["verify", dir, schema, revision, digest] => {
            if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(CliUsageError::usage(
                    "expected a 64-digit hexadecimal commit digest",
                    json,
                    Some("world transition verify".into()),
                ));
            }
            TransitionOp::Verify {
                dir: PathBuf::from(dir),
                schema: PathBuf::from(schema),
                revision: parse_rev(revision, "world transition verify", json)?,
                expect_digest: (*digest).into(),
            }
        }
        _ => return Err(invalid()),
    };
    Ok(operation)
}

fn parse_f8_args(command: &str, args: &[&str], json: bool) -> Result<F8Args, CliUsageError> {
    let scope = format!("world transition {command}");
    let fail = |message: String| CliUsageError::usage(message, json, Some(scope.clone()));
    let mut out = F8Args {
        command: command.into(),
        ..F8Args::default()
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = |name: &str| -> Result<String, CliUsageError> {
            it.next()
                .filter(|v| !v.is_empty())
                .map(|v| (*v).to_string())
                .ok_or_else(|| fail(format!("missing value for '{name}'")))
        };
        match *flag {
            "--world" => out.world = Some(PathBuf::from(value("--world")?)),
            "--input" => out.input = Some(PathBuf::from(value("--input")?)),
            "--artifact" => out.artifact = Some(PathBuf::from(value("--artifact")?)),
            "--engine" => out.engine = Some(value("--engine")?),
            "--limit" => {
                let text = value("--limit")?;
                let (name, n) = text
                    .split_once('=')
                    .and_then(|(k, v)| v.parse::<u64>().ok().map(|n| (k.to_string(), n)))
                    .ok_or_else(|| fail(format!("expected --limit NAME=N, found '{text}'")))?;
                out.limits.push((name, n));
            }
            other => return Err(fail(format!("unknown option '{other}'"))),
        }
    }
    Ok(out)
}

fn parse_world_sync_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let fail = || {
        CliUsageError::usage(
        "usage: brix world sync DIR (--bindings FILE | --changes FILE --since-revision N) [--json]",
        json,
        Some("world sync".into()),
    )
    };
    let mut args = args.iter();
    let mut dir = None;
    let mut bindings = None;
    let mut changes = None;
    let mut since_revision = None;
    while let Some(arg) = args.next() {
        let path = |value: Option<&String>| {
            value
                .filter(|value| !value.starts_with('-'))
                .map(PathBuf::from)
                .ok_or_else(fail)
        };
        match arg.as_str() {
            "--json" => {}
            "--bindings" if bindings.is_none() => bindings = Some(path(args.next())?),
            "--changes" if changes.is_none() => changes = Some(path(args.next())?),
            "--since-revision" if since_revision.is_none() => {
                let value = args.next().ok_or_else(fail)?;
                since_revision = Some(parse_rev(value, "world sync", json)?);
            }
            filename if !filename.starts_with('-') && dir.is_none() => {
                dir = Some(PathBuf::from(filename));
            }
            _ => return Err(fail()),
        }
    }
    let dir = dir.ok_or_else(fail)?;
    match (bindings, changes, since_revision) {
        (Some(bindings), None, None) => Ok(WorldOp::Sync { dir, bindings }),
        (None, Some(changes), Some(since_revision)) => Ok(WorldOp::SyncChanges {
            dir,
            changes,
            since_revision,
        }),
        _ => Err(fail()),
    }
}

fn parse_world_upgrade_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let command = "world upgrade";
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let args: Vec<_> = args
        .iter()
        .filter(|arg| arg.as_str() != "--dry-run")
        .cloned()
        .collect();
    let WorldOp::Init {
        dir,
        program,
        package_paths,
        modules,
    } = parse_world_init_args(&args, json)?
    else {
        unreachable!("world init parser returns init");
    };
    if !modules.is_empty() {
        return Err(CliUsageError::usage(
            "use a program entrypoint for upgrade planning",
            json,
            Some(command.into()),
        ));
    }
    Ok(WorldOp::Upgrade {
        dir,
        program,
        package_paths,
        dry_run,
    })
}

fn parse_world_init_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world init";
    let mut positionals = Vec::new();
    let mut package_paths = Vec::new();
    let mut modules = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--modules" || arg == "--closure" {
            i += 1;
            let value = args
                .get(i)
                .filter(|value| !value.starts_with('-'))
                .ok_or_else(|| {
                    CliUsageError::usage("missing module name", json, Some(cmd_name.into()))
                })?;
            let names: Vec<_> = if arg == "--closure" {
                vec![value.as_str()]
            } else {
                value.split(',').map(str::trim).collect()
            };
            if names.iter().any(|name| name.is_empty()) {
                return Err(CliUsageError::usage(
                    "empty module name",
                    json,
                    Some(cmd_name.into()),
                ));
            }
            modules.extend(names.into_iter().map(str::to_owned));
        } else if arg == "--json"
            || try_parse_package_path_flag(arg, args, &mut i, &mut package_paths, cmd_name, json)?
        {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR and PROGRAM"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let program = positionals.pop().unwrap();
    let dir = positionals.pop().unwrap();
    Ok(WorldOp::Init {
        dir,
        program,
        package_paths,
        modules,
    })
}

fn parse_world_check_batch_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let fail = || {
        CliUsageError::usage(
        "usage: brix world check-batch DIR BATCH [--check NAME] [--skip-unknown-relations] [--json]",
        json,
        Some("world check-batch".into()),
    )
    };
    let mut args = args.iter();
    let mut paths = Vec::new();
    let mut checks = Vec::new();
    let mut skip_unknown_relations = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => {}
            "--skip-unknown-relations" => skip_unknown_relations = true,
            "--check" => checks.push(
                args.next()
                    .filter(|value| !value.starts_with('-'))
                    .ok_or_else(fail)?
                    .clone(),
            ),
            path if !path.starts_with('-') => paths.push(path),
            _ => return Err(fail()),
        }
    }
    let [dir, batch_file] = paths.as_slice() else {
        return Err(fail());
    };
    Ok(WorldOp::CheckBatch {
        dir: PathBuf::from(dir),
        batch_file: PathBuf::from(batch_file),
        checks,
        skip_unknown_relations,
    })
}

fn parse_world_batch_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world batch";
    let mut positionals = Vec::new();
    let mut replay = false;
    let mut profile = false;
    let mut skip_unknown_relations = false;
    let mut chunk_operations = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--replay" {
            replay = true;
        } else if arg == "--profile" {
            profile = true;
        } else if arg == "--skip-unknown-relations" {
            skip_unknown_relations = true;
        } else if arg == "--chunk-operations" {
            i += 1;
            let value = args
                .get(i)
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| {
                    CliUsageError::usage(
                        "--chunk-operations requires a positive integer",
                        json,
                        Some(cmd_name.into()),
                    )
                })?;
            chunk_operations = Some(value);
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR and BATCH_FILE"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let batch_file = positionals.pop().unwrap();
    let dir = positionals.pop().unwrap();
    Ok(WorldOp::Batch {
        dir,
        batch_file,
        replay,
        profile,
        skip_unknown_relations,
        chunk_operations,
    })
}

fn parse_world_named_query_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let command = "world query-named";
    let fail = |message: String| CliUsageError::usage(message, json, Some(command.into()));
    let mut positionals = Vec::new();
    let mut options = std::collections::BTreeMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--json" {
            index += 1;
            continue;
        }
        if arg.starts_with("--") {
            let (name, value) = if let Some((name, value)) = arg.split_once('=') {
                (name, value.to_string())
            } else {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| fail(format!("missing value for '{arg}'")))?;
                (arg.as_str(), value.clone())
            };
            if !["--args", "--host-scope", "--rev", "--limit", "--cursor"].contains(&name) {
                return Err(fail(format!("unknown option for '{command}': '{name}'")));
            }
            if options.insert(name.to_string(), value).is_some() {
                return Err(fail(format!("duplicate option '{name}'")));
            }
        } else if arg.starts_with('-') {
            return Err(fail(format!("unknown option '{arg}'")));
        } else {
            positionals.push(arg.clone());
        }
        index += 1;
    }
    if positionals.len() != 2 {
        return Err(fail("usage: brix world query-named DIR NAME --host-scope FILE [--args JSON] [--rev N] [--limit N] [--cursor TOKEN]".into()));
    }
    let host_scope = options
        .remove("--host-scope")
        .ok_or_else(|| fail("missing required '--host-scope FILE'".into()))?;
    let rev = options
        .remove("--rev")
        .map(|v| {
            v.parse::<u64>()
                .map_err(|_| fail("--rev must be a non-negative integer".into()))
        })
        .transpose()?;
    let limit = options
        .remove("--limit")
        .map(|v| {
            v.parse::<usize>()
                .map_err(|_| fail("--limit must be a non-negative integer".into()))
        })
        .transpose()?;
    Ok(WorldOp::NamedQuery {
        dir: PathBuf::from(&positionals[0]),
        name: positionals[1].clone(),
        arguments: options.remove("--args").unwrap_or_else(|| "{}".into()),
        host_scope: PathBuf::from(host_scope),
        rev,
        limit,
        cursor: options.remove("--cursor"),
    })
}

fn parse_world_query_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world query";
    let mut positionals = Vec::new();
    let mut cursor = None;
    let mut limit = None;
    let mut rev = None;
    let mut expect_digest = None;
    let mut typed = false;
    let mut as_of = None;
    let mut replay = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--replay" {
            replay = true;
        } else if arg == "--typed" {
            typed = true;
        } else if arg == "--as-of" || arg.starts_with("--as-of=") {
            let value = if let Some(value) = arg.strip_prefix("--as-of=") {
                Some(value)
            } else {
                i += 1;
                args.get(i).map(String::as_str)
            };
            as_of = Some(
                value
                    .and_then(|value| value.parse::<i64>().ok())
                    .ok_or_else(|| {
                        CliUsageError::usage(
                            "expected signed UTC epoch seconds for '--as-of'",
                            json,
                            Some(cmd_name.into()),
                        )
                    })?,
            );
        } else if arg == "--cursor" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--cursor'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            cursor = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--cursor=") {
            cursor = Some(val.to_string());
        } else if arg == "--rev" || arg == "--revision" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            let n: u64 = args[i].parse().map_err(|_| {
                CliUsageError::usage(
                    format!(
                        "invalid revision: '{}' (expected non-negative integer)",
                        args[i]
                    ),
                    json,
                    Some(cmd_name.to_string()),
                )
            })?;
            rev = Some(n);
        } else if let Some(val) = arg
            .strip_prefix("--rev=")
            .or_else(|| arg.strip_prefix("--revision="))
        {
            let n: u64 = val.parse().map_err(|_| {
                CliUsageError::usage(
                    format!("invalid revision: '{val}' (expected non-negative integer)"),
                    json,
                    Some(cmd_name.to_string()),
                )
            })?;
            rev = Some(n);
        } else if arg == "--expect-digest" || arg == "--expect-revision-digest" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_digest = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--expect-digest=")
            .or_else(|| arg.strip_prefix("--expect-revision-digest="))
        {
            expect_digest = Some(val.to_string());
        } else if arg == "--limit" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--limit'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            let n: usize = args[i].parse().map_err(|_| {
                CliUsageError::usage(
                    format!("invalid limit: '{}' (expected positive integer)", args[i]),
                    json,
                    Some(cmd_name.to_string()),
                )
            })?;
            limit = Some(n);
        } else if let Some(val) = arg.strip_prefix("--limit=") {
            let n: usize = val.parse().map_err(|_| {
                CliUsageError::usage(
                    format!("invalid limit: '{val}' (expected positive integer)"),
                    json,
                    Some(cmd_name.to_string()),
                )
            })?;
            limit = Some(n);
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR and RELATION"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2]),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let relation = positionals.pop().unwrap();
    let dir = PathBuf::from(positionals.pop().unwrap());
    Ok(WorldOp::Query {
        dir,
        relation,
        cursor,
        limit,
        rev,
        expect_digest,
        typed,
        as_of,
        replay,
    })
}

fn parse_world_decide_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world decide";
    let mut positionals = Vec::new();
    let mut decide = None;
    let mut entity = None;
    let mut replay = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--replay" {
            replay = true;
        } else if arg == "--decide" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--decide'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            decide = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--decide=") {
            decide = Some(val.to_string());
        } else if arg == "--entity" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--entity'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            entity = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--entity=") {
            entity = Some(val.to_string());
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required operand for '{cmd_name}': requires DIR"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let dir = positionals.pop().unwrap();
    Ok(WorldOp::Decide {
        dir,
        decide,
        entity,
        replay,
    })
}

fn parse_world_show_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world show";
    let mut positionals = Vec::new();
    let mut rev = None;
    let mut replay = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--replay" {
            replay = true;
        } else if arg == "--rev" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--rev'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            rev = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(val) = arg.strip_prefix("--rev=") {
            rev = Some(parse_rev(val, cmd_name, json)?);
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required operand for '{cmd_name}': requires DIR"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let dir = positionals.pop().unwrap();
    Ok(WorldOp::Show { dir, rev, replay })
}

fn parse_world_explain_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world explain";
    let mut positionals = Vec::new();
    let mut decide = None;
    let mut rev = None;
    let mut replay = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--replay" {
            replay = true;
        } else if arg == "--decide" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--decide'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            decide = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--decide=") {
            decide = Some(val.to_string());
        } else if arg == "--rev" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--rev'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            rev = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(val) = arg.strip_prefix("--rev=") {
            rev = Some(parse_rev(val, cmd_name, json)?);
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires DIR and ENTITY"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2]),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let entity = positionals.pop().unwrap();
    let dir = PathBuf::from(positionals.pop().unwrap());
    Ok(WorldOp::Explain {
        dir,
        entity,
        decide,
        rev,
        replay,
    })
}

fn parse_world_audit_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world audit";
    let mut positionals = Vec::new();
    let mut out = None;
    let mut from_checkpoint = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--out" || arg == "-o" || arg == "--bundle" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            out = Some(PathBuf::from(&args[i]));
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--bundle=") {
            out = Some(PathBuf::from(val));
        } else if arg == "--from-checkpoint" || arg == "--checkpoint" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            from_checkpoint = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(val) = arg.strip_prefix("--from-checkpoint=") {
            from_checkpoint = Some(parse_rev(val, cmd_name, json)?);
        } else if let Some(val) = arg.strip_prefix("--checkpoint=") {
            from_checkpoint = Some(parse_rev(val, cmd_name, json)?);
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required DIR operand for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let Some(out) = out else {
        return Err(CliUsageError::usage(
            format!("missing required '--out <file>' option for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    };
    Ok(WorldOp::Audit {
        dir: positionals.remove(0),
        out,
        from_checkpoint,
    })
}

fn parse_world_verify_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world verify";
    let mut positionals = Vec::new();
    let mut expect_head = None;
    let mut expect_program = None;
    let mut trust_checkpoint = None;
    let mut max_work = None;
    let mut in_place = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--expect-head" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-head'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_head = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-head=") {
            expect_head = Some(val.to_string());
        } else if arg == "--expect-program" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-program'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_program = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-program=") {
            expect_program = Some(val.to_string());
        } else if arg == "--trust-checkpoint" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--trust-checkpoint'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            trust_checkpoint = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--trust-checkpoint=") {
            trust_checkpoint = Some(val.to_string());
        } else if arg == "--max-work" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--max-work'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            let n = args[i].parse::<u64>().map_err(|_| {
                CliUsageError::usage(
                    format!("invalid --max-work value: '{}' (expected integer)", args[i]),
                    json,
                    Some(cmd_name.to_string()),
                )
            })?;
            max_work = Some(n);
        } else if let Some(val) = arg.strip_prefix("--max-work=") {
            let n = val.parse::<u64>().map_err(|_| {
                CliUsageError::usage(
                    format!("invalid --max-work value: '{val}' (expected integer)"),
                    json,
                    Some(cmd_name.to_string()),
                )
            })?;
            max_work = Some(n);
        } else if arg == "--in-place" {
            if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                i += 1;
                in_place = Some(PathBuf::from(&args[i]));
            } else {
                in_place = Some(PathBuf::new());
            }
        } else if let Some(val) = arg.strip_prefix("--in-place=") {
            in_place = Some(PathBuf::from(val));
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }

    let Some(expect_head) = expect_head else {
        return Err(CliUsageError::usage(
            format!("missing required '--expect-head <hex>' option for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    };
    let Some(expect_program) = expect_program else {
        return Err(CliUsageError::usage(
            format!("missing required '--expect-program <hex>' option for '{cmd_name}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    };

    let mut bundle = None;
    if let Some(ref p) = in_place {
        if p.as_os_str().is_empty() {
            if positionals.is_empty() {
                return Err(CliUsageError::usage(
                    format!("missing required DIR operand for '{cmd_name} --in-place'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            in_place = Some(positionals.remove(0));
        }
    } else {
        if positionals.is_empty() {
            return Err(CliUsageError::usage(
                format!("missing required BUNDLE operand or '--in-place <dir>' for '{cmd_name}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        }
        bundle = Some(positionals.remove(0));
    }

    if !positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[0].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }

    Ok(WorldOp::Verify {
        expect_head,
        expect_program,
        trust_checkpoint,
        max_work,
        in_place,
        bundle,
    })
}

fn parse_world_evidence_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world evidence";
    let mut positionals = Vec::new();
    let mut dir = None;
    let mut rev = None;
    let mut decide = None;
    let mut entity = None;
    let mut caller = None;
    let mut grants = Vec::new();
    let mut out = None;
    let mut include_bundle = true;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--dir" || arg == "-d" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            dir = Some(PathBuf::from(&args[i]));
        } else if let Some(val) = arg.strip_prefix("--dir=") {
            dir = Some(PathBuf::from(val));
        } else if arg == "--rev" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--rev'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            rev = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(val) = arg.strip_prefix("--rev=") {
            rev = Some(parse_rev(val, cmd_name, json)?);
        } else if arg == "--decide" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--decide'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            decide = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--decide=") {
            decide = Some(val.to_string());
        } else if arg == "--entity" || arg == "--key" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            entity = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--entity=")
            .or_else(|| arg.strip_prefix("--key="))
        {
            entity = Some(val.to_string());
        } else if arg == "--caller" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--caller'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            caller = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--caller=") {
            caller = Some(val.to_string());
        } else if arg == "--grant" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--grant'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            grants.push(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--grant=") {
            grants.push(val.to_string());
        } else if arg == "--out" || arg == "-o" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            out = Some(PathBuf::from(&args[i]));
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out = Some(PathBuf::from(val));
        } else if arg == "--include-bundle" {
            include_bundle = true;
        } else if arg == "--no-bundle" || arg == "--omit-bundle" {
            include_bundle = false;
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option for '{cmd_name}': '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }

    let dir = match dir {
        Some(d) => d,
        None if !positionals.is_empty() => PathBuf::from(positionals.remove(0)),
        None => {
            return Err(CliUsageError::usage(
                "missing world directory (use '--dir <PATH>' or positional argument)".to_string(),
                json,
                Some(cmd_name.to_string()),
            ));
        }
    };

    let rev = rev.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--rev <N>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;

    let decide = decide.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--decide <NAME>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;

    let entity = match entity {
        Some(e) => e,
        None if !positionals.is_empty() => positionals.remove(0),
        None => {
            return Err(CliUsageError::usage(
                "missing required '--entity <ID>'".to_string(),
                json,
                Some(cmd_name.to_string()),
            ));
        }
    };

    Ok(WorldOp::Evidence {
        dir,
        rev,
        decide,
        entity,
        caller,
        grants,
        out,
        include_bundle,
    })
}

fn record_expect_entity_kind(
    selected: &mut Option<bool>,
    composite: bool,
    option: &str,
    json: bool,
    cmd_name: &str,
) -> Result<(), CliUsageError> {
    if selected.is_some_and(|previous| previous != composite) {
        return Err(CliUsageError::usage(
            format!("conflicting entity expectation options near '{option}'"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    *selected = Some(composite);
    Ok(())
}

fn parse_world_verify_evidence_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world verify-evidence";
    let mut positionals = Vec::new();
    let mut evidence = None;
    let mut expect_world = None;
    let mut expect_program = None;
    let mut expect_rev = None;
    let mut expect_rev_digest = None;
    let mut expect_decide = None;
    let mut expect_entity = None;
    let mut expect_entity_composite = false;
    let mut expect_entity_kind = None;
    let mut expect_candidate = None;
    let mut expect_value_digest = None;
    let mut expect_caller = None;
    let mut expect_grants = Vec::new();
    let mut expect_release = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--evidence" || arg == "-e" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            evidence = Some(PathBuf::from(&args[i]));
        } else if let Some(val) = arg.strip_prefix("--evidence=") {
            evidence = Some(PathBuf::from(val));
        } else if arg == "--expect-world" || arg == "--expect-manifest" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_world = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--expect-world=")
            .or_else(|| arg.strip_prefix("--expect-manifest="))
        {
            expect_world = Some(val.to_string());
        } else if arg == "--expect-program" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-program'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_program = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-program=") {
            expect_program = Some(val.to_string());
        } else if arg == "--expect-rev" || arg == "--expect-revision" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_rev = Some(parse_rev(&args[i], cmd_name, json)?);
        } else if let Some(val) = arg
            .strip_prefix("--expect-rev=")
            .or_else(|| arg.strip_prefix("--expect-revision="))
        {
            expect_rev = Some(parse_rev(val, cmd_name, json)?);
        } else if arg == "--expect-rev-digest" || arg == "--expect-revision-digest" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_rev_digest = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--expect-rev-digest=")
            .or_else(|| arg.strip_prefix("--expect-revision-digest="))
        {
            expect_rev_digest = Some(val.to_string());
        } else if arg == "--expect-decide" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-decide'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_decide = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-decide=") {
            expect_decide = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("--expect-entity-key-json=") {
            record_expect_entity_kind(&mut expect_entity_kind, true, arg, json, cmd_name)?;
            expect_entity_composite = true;
            expect_entity = Some(val.to_string());
        } else if arg == "--expect-entity-key-json" {
            record_expect_entity_kind(&mut expect_entity_kind, true, arg, json, cmd_name)?;
            expect_entity_composite = true;
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-entity-key-json'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_entity = Some(args[i].clone());
        } else if arg == "--expect-entity" || arg == "--expect-key" {
            record_expect_entity_kind(&mut expect_entity_kind, false, arg, json, cmd_name)?;
            expect_entity_composite = false;
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_entity = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--expect-entity=")
            .or_else(|| arg.strip_prefix("--expect-key="))
        {
            record_expect_entity_kind(&mut expect_entity_kind, false, arg, json, cmd_name)?;
            expect_entity_composite = false;
            expect_entity = Some(val.to_string());
        } else if arg == "--expect-candidate" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-candidate'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_candidate = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-candidate=") {
            expect_candidate = Some(val.to_string());
        } else if arg == "--expect-value-digest" || arg == "--expect-result" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    format!("missing value for '{arg}'"),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_value_digest = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--expect-value-digest=")
            .or_else(|| arg.strip_prefix("--expect-result="))
        {
            expect_value_digest = Some(val.to_string());
        } else if arg == "--expect-caller" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-caller'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_caller = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-caller=") {
            expect_caller = Some(val.to_string());
        } else if arg == "--expect-release" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-release'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_release = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-release=") {
            expect_release = Some(val.to_string());
        } else if arg == "--expect-grant" {
            i += 1;
            if i >= args.len() {
                return Err(CliUsageError::usage(
                    "missing value for '--expect-grant'".to_string(),
                    json,
                    Some(cmd_name.to_string()),
                ));
            }
            expect_grants.push(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--expect-grant=") {
            expect_grants.push(val.to_string());
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option for '{cmd_name}': '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(arg.clone());
        }
        i += 1;
    }

    let evidence = match evidence {
        Some(e) => e,
        None if !positionals.is_empty() => PathBuf::from(positionals.remove(0)),
        None => {
            return Err(CliUsageError::usage(
                "missing evidence file (use '--evidence <PATH>' or positional argument)"
                    .to_string(),
                json,
                Some(cmd_name.to_string()),
            ));
        }
    };

    let expect_world = expect_world.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--expect-world <HEX>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;
    let expect_program = expect_program.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--expect-program <HEX>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;
    let expect_rev = expect_rev.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--expect-rev <N>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;
    let expect_rev_digest = expect_rev_digest.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--expect-rev-digest <HEX>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;
    let expect_decide = expect_decide.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--expect-decide <NAME>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;
    let expect_entity = expect_entity.ok_or_else(|| {
        CliUsageError::usage(
            "missing required '--expect-entity <ID>'".to_string(),
            json,
            Some(cmd_name.to_string()),
        )
    })?;

    Ok(WorldOp::VerifyEvidence {
        evidence,
        expect_world,
        expect_program,
        expect_rev,
        expect_rev_digest,
        expect_decide,
        expect_entity,
        expect_entity_composite,
        expect_candidate,
        expect_value_digest,
        expect_caller,
        expect_grants,
        expect_release,
    })
}

fn parse_world_open_check_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world open-check";
    let mut positionals = Vec::new();
    let mut verify_state = false;
    let mut refresh_state = false;
    let mut verify_store = false;
    for arg in args {
        if arg == "--json" {
            // Handled
        } else if arg == "--verify-store" {
            verify_store = true;
        } else if arg == "--verify-state" {
            verify_state = true;
        } else if arg == "--refresh-state" {
            refresh_state = true;
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
    }
    if positionals.is_empty() {
        return Err(CliUsageError::usage(
            format!("missing required operand for '{cmd_name}': requires DIR"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 1 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[1].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(WorldOp::OpenCheck {
        dir: positionals.pop().unwrap(),
        verify_state,
        refresh_state,
        verify_store,
    })
}

fn parse_world_gc_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world gc";
    let mut positionals = Vec::new();
    let mut dry_run = false;
    let mut keep_revisions = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--keep-revisions" {
            i += 1;
            keep_revisions = Some(args.get(i).and_then(|v| v.parse::<u64>().ok()).ok_or_else(
                || {
                    CliUsageError::usage(
                        "--keep-revisions requires a number".to_string(),
                        json,
                        Some(cmd_name.to_string()),
                    )
                },
            )?);
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.len() != 1 {
        return Err(CliUsageError::usage(
            format!("'{cmd_name}' requires exactly one DIR operand"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    Ok(WorldOp::Gc {
        dir: positionals.pop().unwrap(),
        dry_run,
        keep_revisions,
    })
}

fn parse_world_import_kb_args(args: &[String], json: bool) -> Result<WorldOp, CliUsageError> {
    let cmd_name = "world import-kb";
    let mut positionals = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            // Handled
        } else if arg.starts_with('-') {
            return Err(CliUsageError::usage(
                format!("unknown option: '{arg}'"),
                json,
                Some(cmd_name.to_string()),
            ));
        } else {
            positionals.push(PathBuf::from(arg));
        }
        i += 1;
    }
    if positionals.len() < 2 {
        return Err(CliUsageError::usage(
            format!("missing required operands for '{cmd_name}': requires KB_DIR and WORLD_DIR"),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    if positionals.len() > 2 {
        return Err(CliUsageError::usage(
            format!("unexpected extra operand: '{}'", positionals[2].display()),
            json,
            Some(cmd_name.to_string()),
        ));
    }
    let world_dir = positionals.pop().unwrap();
    let kb_dir = positionals.pop().unwrap();
    Ok(WorldOp::ImportKb { kb_dir, world_dir })
}

pub fn print_help() {
    println!(
        "\
brix — the Brix toolchain command-line driver

Usage: brix <command> [options] [operands]

Commands:
  context <canonical-file> [--expect <context-hex>] [--store <directory>]
      [--profile <typing|kernel>] [--simulation] [--json]
      Inspect context dimensions, or validate against an independent identity pin.
      Inspection without --expect establishes no trust. Never publishes a theorem.

  describe <file.brix> [--world <dir>] [--package-path <dir>...] [--json]
      Show compiler-resolved modules, relation schemas and dependencies.

  check <file.brix> [--input <path>...] [--json] [--package-path <dir>...]
      Parse, resolve imports, and check a Brix module. Runs profile preflight for finite-decision.

  run <file.brix> [--input <path>...] [--json] [--package-path <dir>...]
      Execute a finite-decision deliberation plan to completion.

  audit <file.brix> --bundle <out> [--input <path>...] [--force] [--json] [--package-path <dir>...]
      Run and audit a finite-decision plan, producing an audit input bundle on success.

  verify --expect-program <hex> <file.brix> <bundle> [--profile <finite-decision|l3-v1>] [--input <path>...] [--json] [--package-path <dir>...]
      Verify an audit input bundle against source and external expected program pin.

  why <file.brix> --candidate <name> [--entity <index>] [--input <path>...] [--json] [--package-path <dir>...]
      Explain why a candidate was admitted or selected in deliberation. For a
      candidate inside a per-entity 'decide' block, --entity names the list element.

  whynot <file.brix> --candidate <name> [--entity <index>] [--input <path>...] [--json] [--package-path <dir>...]
      Explain why a candidate was not admitted or not selected in deliberation.

  test <file.test.json>... [--json]
      Run one or more regression test suites of the form \"these inputs -> this decision\".
      Each suite is a strict 'brix.test@1' JSON file naming a program, optional package
      paths, and cases with input files and expected status/decision/value/candidates/facts.
      Paths inside a suite resolve relative to the suite file's own directory.

  kb init <dir> <program.brix> [--input <path>...] [--package-path <dir>...] [--json]
      Create a persistent knowledge base at <dir> and its first revision (ADR-0041).

  kb assert <dir> --input <path>... [--package-path <dir>...] [--json]
      Upsert named input values, creating a new revision. A new value for an
      already-set name is a correction.

  kb retract <dir> <input-name>... [--package-path <dir>...] [--json]
      Remove named input values, creating a new revision.

  kb program <dir> <new.brix> [--package-path <dir>...] [--json]
      Change the knowledge base's program, creating a new revision. Existing
      input values undeclared under the new program are dropped and reported.

  kb log <dir> [--package-path <dir>...] [--json]
      List every revision (oldest first), replayed fresh.

  kb show <dir> [--rev <N>] [--package-path <dir>...] [--json]
      Show one revision's full decision report (defaults to the current HEAD).

  kb diff <dir> <revA> <revB> [--package-path <dir>...] [--json]
      Show what changed between two revisions, and why.

  kb audit <dir> --rev <N> --bundle <out> [--force] [--package-path <dir>...] [--json]
      Emit a standard audit bundle for one revision (verifiable with 'brix verify').

  kb verify <dir> [--package-path <dir>...] [--json]
      Verify the whole knowledge base: every revision's digest, parent chain,
      recomputed program/snapshot identities, and a fresh replay of its result.

  world <init|batch|checks|check-batch|sync|upgrade|query|query-many|query-named|decide|show|explain|audit|verify|evidence|verify-evidence|import-kb|open-check|gc|transition> <dir> ... [--json]
      The persistent world runtime (ADR-0046): facts, operator state and decisions in a
      content-addressed store; opening restores state without replaying facts and a
      commit costs time proportional to the change. 'open-check' reports how a world
      opens (--refresh-state, --verify-store); 'gc [--dry-run] [--keep-revisions N]'
      reclaims storage no retained revision references; 'import-kb' converts a 'brix kb'.
      See the README for a walkthrough.

  world query <dir> <relation> [--typed] [--as-of SECONDS] [--rev N] [--json]
  world query-many <dir> --json   Read JSON requests from stdin, emit one result per line
  world query-named <dir> <name> --host-scope <host-policy.json>
      [--args <JSON-object>] [--rev <N>] [--limit <N>] [--cursor <token>] [--json]
      Run a declared read with typed parameters, a pinned revision and host-owned scope.
      Supports Str, Int and Bool parameters in the initial query profile.

  world checks <dir> [--json]
      Report declared empty-relation checks with row counts, samples and explain handles.

  world check-batch <dir> <batch.json> [--check NAME] [--skip-unknown-relations]
      Evaluate a proposed batch and report checks without committing.

  world upgrade <dir> <program.brix> [--dry-run] [--json]
      Inspect program compatibility and affected operators.

  world init <dir> <program.brix> [--modules MODULE,...] [--json]
      Initialize a world with the selected modules and their dependencies.

  world sync <dir> --bindings <file.json> [--json]
  world sync <dir> --changes <batch.json> --since-revision N [--json]
      Reconcile a SQLite snapshot or apply a revision-bound changes file.

  world batch <dir> <batch.json> [--profile] [--skip-unknown-relations] [--chunk-operations N] [--json]
      The default mode applies one atomic batch. --profile includes bounded
      operator/view costs and whole-commit I/O observations for fresh commits.
      --chunk-operations commits up to N operations per revision. Earlier
      revisions endure after a failure. Retry with the same input and options.

  world transition init <dir> <world-id> <schema.json>
  world transition status <dir>
  world transition preview <dir> <schema.json> <base.json> <rule.json> <idempotency-key>
  world transition apply <dir> <schema.json> <proposal.json>
  world transition verify <dir> <schema.json> <revision> <expected-commit-digest>
      Checked transitions for managed worlds. Init and status emit base JSON.
      A ready preview emits proposal JSON suitable for apply.

  world transition <command> --world <dir> --input <request.json> [--artifact <file>]
      [--engine scan|indexed] [--limit NAME=N]...   (Beta 1 contract F8)
      Output: brix.cli.transition-result@2 / transition-error@2. Exit 0 success,
      1 rejected/unfinished/unknown/stale/violated, 2 usage or I/O. --limit names:
      work bytes firings unions rows nulls depth matches attempts kernel_steps kernel_depth.
      <request.json> is an object (unknown fields refused); F0 documents are {{format, body}}.
        match              {{pattern: Doc, query, pin}}
        instantiate        {{template: Doc, query, selection, pin}}
        independence       {{a: Doc<rule@2>, b: Doc<rule@2>, mode: parallel|sequential, pin}}
        preview            {{base, request_key, steps, [purpose], [claims], [scope]}}
        plot               {{goal: Doc, target, [bindings]}}
        execute-next       {{goal: Doc, intent, target, plan: Doc, [continue_units], [claims], [scope]}}
        finish             {{goal: Doc, target, [bindings]}}
        verify-completion  {{goal: Doc, intent, target, completion: Doc}}
        verify             {{edge}}
        verify-plan        {{goal: Doc, intent, target, artifact: Ref}}   + --artifact plan file
        verify-log         read-only log (read-only-log@2): {{goal: Doc, spec: Doc, artifact: Ref}}
                           migration log (chase-log@1): {{goal: Doc, intent, target: Pin, [adoption_docs: [Doc]], artifact: Ref}}
                           + --artifact log file; dispatched by the artifact's format
        verify-view        {{kind: delta|sigma|pi, other_schema, morphism: Doc, pin, artifact: Ref}}
                                                                        + --artifact view file
        morphism-check     {{source_schema, target_schema, morphism: Doc}}
        delta|sigma|pi     {{other_schema, morphism: Doc, pin}}  (world holds the target for delta,
                                                                the source for sigma and pi)
        impact             {{from, to | edge, scope, [claims]}}  (edge: every step and net; set fields reject duplicates)
        recheck-claim      {{target: claim | applied_gate | proposed_gate | read_finish | retained_violation}}
                           (proposed_gate also takes --artifact REQUEST_FILE, the unit request the
                           target's reference names; read_finish also takes --artifact BOUND_INTENT_FILE and
                           replays the named policy finish gate at the published target)
        verify-projection  {{target: {{source: edge, program_before, program_after, mapping: Ref,
                           required_scope}}, receipt: Doc<projection-receipt@1>, map: Doc<projection-map@1>,
                           program_world: DIR, [claims]}}   (--world is the managed source world)
                           Exit 0: verified, complete coverage. 1: refused, unfinished, or verified
                           with coverage gaps (listed). Declared exclusions are not gaps. Coverage
                           also needs the required_scope inventory to resolve complete at both
                           program pins. The CLI has no claim-extractor registry, so a
                           registered_world scope can only be partial here: use an explicit scope.

  serve --stdio [--trusted-host]
      Run a long-running JSON-lines protocol (schema 'brix.serve@1') over
      stdin/stdout: one request per line, one response per line, for
      embedding the engine in another process instead of spawning a CLI
      invocation per call. --trusted-host enables host-supplied query policy;
      the embedding host must own this channel and authenticate its callers.
      See spec/adr/ADR-0044_Serve_Protocol.md.

Input Format:
  External inputs are supplied via repeatable '--input <path>' files conforming to
  the strict 'brix.input@N' JSON schemas (@1 scalars, @2 records and variants,
  @3 bounded lists).

Global Options:
  --help       Print help information
  --version    Print version information
  --request-context <host-policy.json>
               Immutable host evidence policy for run/why/whynot/audit/verify
"
    );
}

pub fn print_version() {
    println!("brix {}", env!("CARGO_PKG_VERSION"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_query_requires_host_policy_and_unambiguous_options() {
        assert!(parse_args(["world", "query-named", "world", "catalogue"]).is_err());
        assert!(parse_args([
            "world",
            "query-named",
            "world",
            "catalogue",
            "--host-scope",
            "p.json",
            "--limit",
            "1",
            "--limit",
            "2"
        ])
        .is_err());
        assert!(parse_args([
            "world",
            "query-named",
            "world",
            "catalogue",
            "--host-scope=p.json",
            "--args={}",
            "--rev=0",
            "--json"
        ])
        .is_ok());
        assert_eq!(parse_args(["serve", "--stdio"]).unwrap(), Command::Serve);
        assert_eq!(
            parse_args(["serve", "--stdio", "--trusted-host"]).unwrap(),
            Command::ServeHost
        );
        assert!(parse_args(["serve", "--trusted-host"]).is_err());
    }

    const VALID_PIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn test_global_help_forms() {
        let cmd = parse_args(["--help"]).expect("--help should parse");
        assert_eq!(cmd, Command::Help);

        // Extra subcommand or short alias rejected
        assert!(parse_args(["help"]).is_err());
        assert!(parse_args(["-h"]).is_err());
    }

    #[test]
    fn test_global_version_forms() {
        let cmd = parse_args(["--version"]).expect("--version should parse");
        assert_eq!(cmd, Command::Version);

        // Extra subcommand or short alias rejected
        assert!(parse_args(["version"]).is_err());
        assert!(parse_args(["-V"]).is_err());
        assert!(parse_args(["-v"]).is_err());
    }

    #[test]
    fn test_subcommand_help_and_version_rejected() {
        // Subcommands reject help/version options and subcommands
        assert!(parse_args(["check", "--help"]).is_err());
        assert!(parse_args(["run", "-h"]).is_err());
        assert!(parse_args(["audit", "-V"]).is_err());
        assert!(parse_args(["verify", "--version"]).is_err());
    }

    #[test]
    fn test_check_command_shapes() {
        // Plain check
        let cmd = parse_args(["check", "program.brix"]).unwrap();
        assert_eq!(
            cmd,
            Command::Check {
                deny_pruned_inputs: false,
                file: PathBuf::from("program.brix"),
                json: false,
                package_paths: vec![],
                input_paths: vec![],
                cmp1: false,
            }
        );

        // Check with json flag after operand
        let cmd = parse_args(["check", "program.brix", "--json"]).unwrap();
        assert_eq!(
            cmd,
            Command::Check {
                deny_pruned_inputs: false,
                file: PathBuf::from("program.brix"),
                json: true,
                package_paths: vec![],
                input_paths: vec![],
                cmp1: false,
            }
        );

        // Check with json flag before operand
        let cmd = parse_args(["check", "--json", "program.brix"]).unwrap();
        assert_eq!(
            cmd,
            Command::Check {
                deny_pruned_inputs: false,
                file: PathBuf::from("program.brix"),
                json: true,
                package_paths: vec![],
                input_paths: vec![],
                cmp1: false,
            }
        );

        // Check with repeatable package-path
        let cmd = parse_args([
            "check",
            "program.brix",
            "--package-path",
            "/dir1",
            "--package-path=/dir2",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Check {
                deny_pruned_inputs: false,
                file: PathBuf::from("program.brix"),
                json: false,
                package_paths: vec![PathBuf::from("/dir1"), PathBuf::from("/dir2")],
                input_paths: vec![],
                cmp1: false,
            }
        );

        // Check with repeatable input
        let cmd = parse_args([
            "check",
            "program.brix",
            "--input",
            "shard1.json",
            "--input=shard2.json",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Check {
                deny_pruned_inputs: false,
                file: PathBuf::from("program.brix"),
                json: false,
                package_paths: vec![],
                input_paths: vec![PathBuf::from("shard1.json"), PathBuf::from("shard2.json")],
                cmp1: false,
            }
        );
    }

    #[test]
    fn test_run_command_shapes() {
        let cmd = parse_args(["run", "plan.brix"]).unwrap();
        assert_eq!(
            cmd,
            Command::Run {
                file: PathBuf::from("plan.brix"),
                json: false,
                package_paths: vec![],
                input_paths: vec![],
            }
        );

        let cmd = parse_args(["run", "plan.brix", "--json", "--package-path", "pkgs"]).unwrap();
        assert_eq!(
            cmd,
            Command::Run {
                file: PathBuf::from("plan.brix"),
                json: true,
                package_paths: vec![PathBuf::from("pkgs")],
                input_paths: vec![],
            }
        );

        let cmd = parse_args([
            "run",
            "--input=in.json",
            "plan.brix",
            "--json",
            "--input",
            "in2.json",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Run {
                file: PathBuf::from("plan.brix"),
                json: true,
                package_paths: vec![],
                input_paths: vec![PathBuf::from("in.json"), PathBuf::from("in2.json")],
            }
        );
    }

    #[test]
    fn test_audit_command_shapes() {
        // Audit requiring bundle
        let cmd = parse_args(["audit", "delib.brix", "--bundle", "bundle.bin"]).unwrap();
        assert_eq!(
            cmd,
            Command::Audit {
                file: PathBuf::from("delib.brix"),
                bundle_out: PathBuf::from("bundle.bin"),
                force: false,
                json: false,
                package_paths: vec![],
                input_paths: vec![],
            }
        );

        // Audit with long flags and --json
        let cmd = parse_args([
            "audit",
            "delib.brix",
            "--bundle",
            "bundle.bin",
            "--force",
            "--json",
            "--package-path",
            "p1",
            "--input",
            "in.json",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Audit {
                file: PathBuf::from("delib.brix"),
                bundle_out: PathBuf::from("bundle.bin"),
                force: true,
                json: true,
                package_paths: vec![PathBuf::from("p1")],
                input_paths: vec![PathBuf::from("in.json")],
            }
        );

        // Audit with --bundle=OUT syntax
        let cmd = parse_args(["audit", "delib.brix", "--bundle=out.bin", "--force"]).unwrap();
        assert_eq!(
            cmd,
            Command::Audit {
                file: PathBuf::from("delib.brix"),
                bundle_out: PathBuf::from("out.bin"),
                force: true,
                json: false,
                package_paths: vec![],
                input_paths: vec![],
            }
        );

        // Short flags -b and -f are rejected
        assert!(parse_args(["audit", "delib.brix", "-b", "bundle.bin"]).is_err());
        assert!(parse_args(["audit", "delib.brix", "--bundle", "b.bin", "-f"]).is_err());
    }

    #[test]
    fn test_verify_command_shapes() {
        // Verify default profile (finite-decision)
        let cmd = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "source.brix",
            "input.bundle",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Verify {
                expect_program: VALID_PIN.to_string(),
                file: PathBuf::from("source.brix"),
                bundle: PathBuf::from("input.bundle"),
                profile: VerifyProfile::FiniteDecision,
                json: false,
                package_paths: vec![],
                input_paths: vec![],
            }
        );

        // Verify with explicit --profile l3-v1
        let cmd = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "source.brix",
            "input.bundle",
            "--profile",
            "l3-v1",
            "--json",
            "--package-path",
            "root_dir",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Verify {
                expect_program: VALID_PIN.to_string(),
                file: PathBuf::from("source.brix"),
                bundle: PathBuf::from("input.bundle"),
                profile: VerifyProfile::L3V1,
                json: true,
                package_paths: vec![PathBuf::from("root_dir")],
                input_paths: vec![],
            }
        );

        // Verify with --profile=finite-decision and --input
        let cmd = parse_args([
            "verify",
            &format!("--expect-program={VALID_PIN}"),
            "--profile=finite-decision",
            "source.brix",
            "input.bundle",
            "--input",
            "in.json",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Verify {
                expect_program: VALID_PIN.to_string(),
                file: PathBuf::from("source.brix"),
                bundle: PathBuf::from("input.bundle"),
                profile: VerifyProfile::FiniteDecision,
                json: false,
                package_paths: vec![],
                input_paths: vec![PathBuf::from("in.json")],
            }
        );

        // Short flag -e rejected
        assert!(parse_args(["verify", "-e", VALID_PIN, "source.brix", "input.bundle",]).is_err());
    }

    #[test]
    fn test_why_and_whynot_command_shapes() {
        // why
        let cmd = parse_args(["why", "module.brix", "--candidate", "step_one"]).unwrap();
        assert_eq!(
            cmd,
            Command::Why {
                file: PathBuf::from("module.brix"),
                candidate: "step_one".to_string(),
                entity: None,
                json: false,
                package_paths: vec![],
                input_paths: vec![],
            }
        );

        // why with --json and --input
        let cmd = parse_args([
            "why",
            "module.brix",
            "--candidate",
            "step_one",
            "--json",
            "--package-path",
            "pkgs",
            "--input",
            "snap.json",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::Why {
                file: PathBuf::from("module.brix"),
                candidate: "step_one".to_string(),
                entity: None,
                json: true,
                package_paths: vec![PathBuf::from("pkgs")],
                input_paths: vec![PathBuf::from("snap.json")],
            }
        );

        // Short flag -c rejected
        assert!(parse_args(["why", "module.brix", "-c", "step_one"]).is_err());

        // whynot with --input
        let cmd = parse_args([
            "whynot",
            "module.brix",
            "--candidate=step_two",
            "--input=val.json",
        ])
        .unwrap();
        assert_eq!(
            cmd,
            Command::WhyNot {
                file: PathBuf::from("module.brix"),
                candidate: "step_two".to_string(),
                entity: None,
                json: false,
                package_paths: vec![],
                input_paths: vec![PathBuf::from("val.json")],
            }
        );
    }

    #[test]
    fn test_test_command_shapes() {
        // Single suite file
        let cmd = parse_args(["test", "suite.test.json"]).unwrap();
        assert_eq!(
            cmd,
            Command::Test {
                files: vec![PathBuf::from("suite.test.json")],
                json: false,
            }
        );

        // Multiple suite files, with --json interspersed
        let cmd = parse_args(["test", "a.test.json", "--json", "b.test.json"]).unwrap();
        assert_eq!(
            cmd,
            Command::Test {
                files: vec![PathBuf::from("a.test.json"), PathBuf::from("b.test.json")],
                json: true,
            }
        );

        // Missing file operand
        let err = parse_args(["test"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required file operand for 'brix test'"));

        // Unknown option rejected
        let err = parse_args(["test", "suite.test.json", "--bogus"]).unwrap_err();
        assert!(err.message.contains("unknown option: '--bogus'"));

        // Subcommand help/version rejected like other subcommands
        assert!(parse_args(["test", "--help"]).is_err());
        assert!(parse_args(["test", "-h"]).is_err());

        // --json usage error is reported as JSON-capable
        let err = parse_args(["test", "--json"]).unwrap_err();
        assert!(err.is_json);
        assert_eq!(err.command, Some("test".to_string()));
    }

    #[test]
    fn test_input_argument_validation() {
        // Empty --input value rejected
        assert!(parse_args(["check", "p.brix", "--input", ""]).is_err());
        assert!(parse_args(["check", "p.brix", "--input="]).is_err());
        assert!(parse_args(["run", "p.brix", "--input="]).is_err());
        assert!(parse_args(["audit", "p.brix", "--bundle", "b.bin", "--input="]).is_err());
        assert!(parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "p.brix",
            "b.bin",
            "--input="
        ])
        .is_err());
        assert!(parse_args(["why", "p.brix", "--candidate", "c", "--input="]).is_err());
        assert!(parse_args(["whynot", "p.brix", "--candidate", "c", "--input="]).is_err());

        // Missing --input argument at end of args or followed by another flag
        for cmd in ["check", "run", "why", "whynot"] {
            let extra = if cmd.starts_with("why") {
                vec!["--candidate", "c"]
            } else {
                vec![]
            };
            let mut args = vec![cmd, "p.brix"];
            args.extend(extra.clone());
            args.push("--input");
            let err = parse_args(args).unwrap_err();
            assert!(
                err.message.contains("missing argument for '--input'"),
                "expected missing argument error for {cmd} with trailing --input: {err:?}"
            );

            let mut args_flag = vec![cmd, "p.brix"];
            args_flag.extend(extra.clone());
            args_flag.extend(["--input", "--json"]);
            let err_flag = parse_args(args_flag).unwrap_err();
            assert!(
                err_flag.message.contains("missing argument for '--input'"),
                "expected missing argument error for {cmd} with --input --json: {err_flag:?}"
            );
        }

        // audit with trailing or separated flag
        let err = parse_args(["audit", "p.brix", "--bundle", "b.bin", "--input"]).unwrap_err();
        assert!(err.message.contains("missing argument for '--input'"));
        let err =
            parse_args(["audit", "p.brix", "--bundle", "b.bin", "--input", "--json"]).unwrap_err();
        assert!(err.message.contains("missing argument for '--input'"));

        // verify with trailing or separated flag
        let err = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "p.brix",
            "b.bin",
            "--input",
        ])
        .unwrap_err();
        assert!(err.message.contains("missing argument for '--input'"));
        let err = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "p.brix",
            "b.bin",
            "--input",
            "--json",
        ])
        .unwrap_err();
        assert!(err.message.contains("missing argument for '--input'"));

        // Joined --input=-name succeeds and treats value as path
        match parse_args(["check", "p.brix", "--input=-name"]).unwrap() {
            Command::Check { input_paths, .. } => {
                assert_eq!(input_paths, vec![PathBuf::from("-name")])
            }
            _ => unreachable!(),
        }
        match parse_args(["run", "p.brix", "--input=-name"]).unwrap() {
            Command::Run { input_paths, .. } => {
                assert_eq!(input_paths, vec![PathBuf::from("-name")])
            }
            _ => unreachable!(),
        }
        match parse_args(["audit", "p.brix", "--bundle", "b.bin", "--input=-name"]).unwrap() {
            Command::Audit { input_paths, .. } => {
                assert_eq!(input_paths, vec![PathBuf::from("-name")])
            }
            _ => unreachable!(),
        }
        match parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "p.brix",
            "b.bin",
            "--input=-name",
        ])
        .unwrap()
        {
            Command::Verify { input_paths, .. } => {
                assert_eq!(input_paths, vec![PathBuf::from("-name")])
            }
            _ => unreachable!(),
        }
        match parse_args(["why", "p.brix", "--candidate", "c", "--input=-name"]).unwrap() {
            Command::Why { input_paths, .. } => {
                assert_eq!(input_paths, vec![PathBuf::from("-name")])
            }
            _ => unreachable!(),
        }
        match parse_args(["whynot", "p.brix", "--candidate", "c", "--input=-name"]).unwrap() {
            Command::WhyNot { input_paths, .. } => {
                assert_eq!(input_paths, vec![PathBuf::from("-name")])
            }
            _ => unreachable!(),
        }

        // Verify with --profile l3-v1 rejects --input
        let err = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "p.brix",
            "b.bin",
            "--profile",
            "l3-v1",
            "--input",
            "in.json",
        ])
        .unwrap_err();
        assert!(err
            .message
            .contains("--input is not supported for profile 'l3-v1'"));
    }

    #[test]
    fn test_missing_operands_classification() {
        // Empty args
        let err = parse_args(Vec::<&str>::new()).unwrap_err();
        assert!(err.message.contains("usage: brix"));

        // Missing file on check
        let err = parse_args(["check"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required file operand for 'brix check'"));

        // Missing file on run
        let err = parse_args(["run"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required file operand for 'brix run'"));

        // Missing file on audit
        let err = parse_args(["audit", "--bundle", "out.bin"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required file operand for 'brix audit'"));

        // Missing bundle on audit
        let err = parse_args(["audit", "file.brix"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required '--bundle <out>' option"));

        // Missing expect-program on verify
        let err = parse_args(["verify", "file.brix", "bundle.bin"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required '--expect-program <hex>' option"));

        // Missing bundle operand on verify
        let err = parse_args(["verify", "--expect-program", VALID_PIN, "file.brix"]).unwrap_err();
        assert!(err.message.contains("requires FILE and BUNDLE"));

        // Missing candidate on why
        let err = parse_args(["why", "file.brix"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required '--candidate <name>' option"));

        // Missing candidate on whynot
        let err = parse_args(["whynot", "file.brix"]).unwrap_err();
        assert!(err
            .message
            .contains("missing required '--candidate <name>' option"));
    }

    #[test]
    fn test_invalid_operands_and_flags() {
        // Extra operand on check
        let err = parse_args(["check", "f1.brix", "f2.brix"]).unwrap_err();
        assert!(err.message.contains("unexpected extra operand"));

        // Extra operand on run
        let err = parse_args(["run", "f1.brix", "f2.brix"]).unwrap_err();
        assert!(err.message.contains("unexpected extra operand"));

        // Extra operand on verify
        let err = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "f.brix",
            "b.bin",
            "extra",
        ])
        .unwrap_err();
        assert!(err.message.contains("unexpected extra operand"));

        // Unknown option on check
        let err = parse_args(["check", "f.brix", "--bogus"]).unwrap_err();
        assert!(err.message.contains("unknown option: '--bogus'"));

        // Unknown subcommand
        let err = parse_args(["not-a-command"]).unwrap_err();
        assert!(err.message.contains("unknown command: 'not-a-command'"));

        // Invalid hex for expect-program (too short)
        let err =
            parse_args(["verify", "--expect-program", "1234abcd", "f.brix", "b.bin"]).unwrap_err();
        assert!(err.message.contains("invalid hex"));

        // Invalid hex for expect-program (non-hex characters)
        let non_hex = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";
        let err =
            parse_args(["verify", "--expect-program", non_hex, "f.brix", "b.bin"]).unwrap_err();
        assert!(err.message.contains("invalid hex"));

        // Invalid profile for verify
        let err = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "--profile",
            "unsupported",
            "f.brix",
            "b.bin",
        ])
        .unwrap_err();
        assert!(err.message.contains("invalid profile: 'unsupported'"));
    }

    #[test]
    fn test_prove_command_removed() {
        // Must refuse 'prove' as an unknown command
        let err = parse_args(["prove", "module.brix"]).unwrap_err();
        assert!(err.message.contains("unknown command: 'prove'"));
    }

    #[test]
    fn test_l3_v1_run_not_exposed() {
        // 'run' does not expose --profile or L3 v1 run
        let err = parse_args(["run", "--profile", "l3-v1", "module.brix"]).unwrap_err();
        assert!(err.message.contains("unknown option: '--profile'"));
    }

    #[test]
    fn test_missing_option_arguments() {
        let err = parse_args(["check", "f.brix", "--package-path"]).unwrap_err();
        assert!(err
            .message
            .contains("missing argument for '--package-path'"));

        let err = parse_args(["audit", "f.brix", "--bundle"]).unwrap_err();
        assert!(err.message.contains("missing argument for '--bundle'"));

        let err = parse_args(["why", "f.brix", "--candidate"]).unwrap_err();
        assert!(err.message.contains("missing argument for '--candidate'"));

        let err = parse_args(["verify", "--expect-program"]).unwrap_err();
        assert!(err
            .message
            .contains("missing argument for '--expect-program'"));

        let err = parse_args([
            "verify",
            "--expect-program",
            VALID_PIN,
            "f.brix",
            "b.bin",
            "--profile",
        ])
        .unwrap_err();
        assert!(err.message.contains("missing argument for '--profile'"));
    }

    #[test]
    fn test_json_flag_recognized_in_usage_error() {
        let err = parse_args(["check", "--json"]).unwrap_err();
        assert!(err.is_json);
        assert_eq!(err.command, Some("check".to_string()));

        let err2 = parse_args(["unknown-cmd", "--json"]).unwrap_err();
        assert!(err2.is_json);

        let err3 = parse_args(["--json"]).unwrap_err();
        assert!(err3.is_json);
    }

    #[test]
    fn verify_evidence_rejects_conflicting_entity_transport_options() {
        let err = parse_args([
            "world",
            "verify-evidence",
            "--evidence=evidence.json",
            "--expect-world=w",
            "--expect-program=p",
            "--expect-rev=1",
            "--expect-rev-digest=r",
            "--expect-decide=d",
            "--expect-entity=literal",
            "--expect-entity-key-json=[\"a\",\"b\"]",
        ])
        .unwrap_err();
        assert!(err
            .message
            .contains("conflicting entity expectation options"));
    }

    #[test]
    fn verify_evidence_accepts_equals_form_for_composite_entity_transport() {
        let parsed = parse_args([
            "world",
            "verify-evidence",
            "--evidence=evidence.json",
            "--expect-world=w",
            "--expect-program=p",
            "--expect-rev=1",
            "--expect-rev-digest=r",
            "--expect-decide=d",
            "--expect-entity-key-json=[\"a\",\"b\"]",
        ])
        .unwrap();
        let Command::World {
            op:
                WorldOp::VerifyEvidence {
                    expect_entity,
                    expect_entity_composite,
                    ..
                },
            ..
        } = parsed
        else {
            panic!("expected world verify-evidence command");
        };
        assert_eq!(expect_entity, "[\"a\",\"b\"]");
        assert!(expect_entity_composite);
    }
}
