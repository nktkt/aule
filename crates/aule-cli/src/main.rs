use aule_check::{check_module, Type};
use aule_diag::{CheckReport, JsonValue};
use aule_host::{
    run_goal, CapabilityPolicy, ExecutionTrace, GoalConfig, LlmConfig, RealHost, ReplayHost,
    TxSummary,
};
use aule_syntax::{format_module, parse_module, FnKind};
use aule_vm::{compile_module, run_tests, Value, Vm};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Json,
    Pretty,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let cmd = args[0].as_str();
    let mut format = OutputFormat::Json;
    let mut check_only = false;
    let mut transactional = true;
    let mut entry: Option<String> = None;
    let mut trace_path: Option<String> = None;
    let mut record_path: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut save_dir: Option<String> = None;
    let mut model_profile = "reason".to_string();
    let mut max_attempts: usize = 5;
    let mut grants: Vec<String> = Vec::new();
    let mut call_args: Vec<String> = Vec::new();
    let mut file_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                if let Some(val) = args.get(i + 1) {
                    format = match val.as_str() {
                        "pretty" => OutputFormat::Pretty,
                        "json" => OutputFormat::Json,
                        other => {
                            eprintln!("Unknown --format `{other}` (use `json` or `pretty`)");
                            return ExitCode::from(2);
                        }
                    };
                    i += 2;
                    continue;
                }
            }
            "--pretty" => format = OutputFormat::Pretty,
            "--json" => format = OutputFormat::Json,
            "--check" => check_only = true,
            "--no-tx" => transactional = false,
            "--entry" => {
                if let Some(val) = args.get(i + 1) {
                    entry = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--workspace" => {
                if let Some(val) = args.get(i + 1) {
                    workspace = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--save-dir" => {
                if let Some(val) = args.get(i + 1) {
                    save_dir = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--model" => {
                if let Some(val) = args.get(i + 1) {
                    model_profile = val.clone();
                    i += 2;
                    continue;
                }
            }
            "--max-attempts" => {
                if let Some(val) = args.get(i + 1) {
                    max_attempts = match val.parse::<usize>() {
                        Ok(n) if n >= 1 => n,
                        _ => {
                            eprintln!("Invalid `--max-attempts` value `{val}` (must be >= 1)");
                            return ExitCode::from(2);
                        }
                    };
                    i += 2;
                    continue;
                }
            }
            "--grant" => {
                if let Some(val) = args.get(i + 1) {
                    grants.push(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--arg" => {
                if let Some(val) = args.get(i + 1) {
                    call_args.push(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--record" => {
                if let Some(val) = args.get(i + 1) {
                    record_path = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--trace" => {
                if let Some(val) = args.get(i + 1) {
                    trace_path = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            other if !other.starts_with('-') && file_arg.is_none() => {
                file_arg = Some(other.to_string());
            }
            other => {
                eprintln!("Unknown argument `{other}`");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    if cmd == "goal" {
        let Some(goal_text) = file_arg else {
            eprintln!("Missing `<goal>` prompt string for `aule goal`");
            print_usage();
            return ExitCode::from(2);
        };
        return cmd_goal(
            goal_text,
            workspace,
            grants,
            model_profile,
            max_attempts,
            transactional,
            save_dir,
            format,
        );
    }

    let Some(path) = file_arg else {
        eprintln!("Missing `<file.aule>` argument for `{cmd}`");
        print_usage();
        return ExitCode::from(2);
    };

    let src = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            let err = JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                ("error", JsonValue::from(format!("Failed to read `{path}`: {e}"))),
            ]);
            println!("{}", err.to_pretty_string());
            return ExitCode::from(1);
        }
    };

    match cmd {
        "check" => cmd_check(&path, &src, format),
        "test" => cmd_test(&path, &src, format),
        "inspect" => cmd_inspect(&path, &src, format),
        "fmt" => cmd_fmt(&path, &src, check_only),
        "run" => cmd_run(
            &path,
            &src,
            entry,
            call_args,
            grants,
            transactional,
            record_path,
            format,
        ),
        "replay" => cmd_replay(&path, &src, trace_path, format),
        other => {
            eprintln!("Unknown subcommand `{other}`");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn cmd_check(path: &str, src: &str, format: OutputFormat) -> ExitCode {
    let (module, mut diags) = parse_module(path, src);
    if !diags.has_errors() {
        let (_, check_diags) = check_module(&module);
        diags.extend(check_diags.items);
    }
    let report = CheckReport::from_bag(path, diags);
    match format {
        OutputFormat::Json => println!("{}", report.to_json().to_pretty_string()),
        OutputFormat::Pretty => {
            if report.ok {
                println!(
                    "ok: `{path}` passed syntax, type, capability, secret, and budget checks."
                );
            } else {
                for d in &report.diagnostics {
                    println!("{}\n", d.format_pretty());
                }
            }
        }
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn cmd_test(path: &str, src: &str, format: OutputFormat) -> ExitCode {
    let (module, mut diags) = parse_module(path, src);
    if !diags.has_errors() {
        let (checked, check_diags) = check_module(&module);
        diags.extend(check_diags.items);
        if !diags.has_errors() {
            let compiled = compile_module(&checked);
            let suite = run_tests(&compiled);
            match format {
                OutputFormat::Json => println!("{}", suite.to_json().to_pretty_string()),
                OutputFormat::Pretty => {
                    println!(
                        "test suite `{}`: {}/{} passed",
                        suite.file, suite.passed, suite.total
                    );
                    for c in &suite.cases {
                        let status = if c.passed { "PASS" } else { "FAIL" };
                        println!(
                            "  [{status}] {} ({} steps, {}ms, {} host events)",
                            c.name,
                            c.usage.steps,
                            c.usage.elapsed_ms,
                            c.journal.len()
                        );
                        if let Some(err) = &c.error {
                            println!("    {}", err.format_pretty().replace('\n', "\n    "));
                        }
                        if !c.locals_snapshot.is_empty() {
                            println!(
                                "    locals: {}",
                                JsonValue::Object(c.locals_snapshot.clone()).to_compact_string()
                            );
                        }
                    }
                }
            }
            return if suite.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            };
        }
    }

    emit_check_failure(path, diags, format);
    ExitCode::from(1)
}

fn cmd_inspect(path: &str, src: &str, format: OutputFormat) -> ExitCode {
    let (module, mut diags) = parse_module(path, src);
    if !diags.has_errors() {
        let (checked, check_diags) = check_module(&module);
        diags.extend(check_diags.items);
        if !diags.has_errors() {
            let compiled = compile_module(&checked);
            let mut bytecode_ops = BTreeMap::new();
            for (name, f) in &compiled.functions {
                bytecode_ops.insert(name.clone(), JsonValue::from(f.chunk.ops.len()));
            }
            let out = JsonValue::object([
                ("ok", JsonValue::Bool(true)),
                ("manifest", checked.manifest.to_json()),
                ("bytecode_op_counts", JsonValue::Object(bytecode_ops)),
            ]);
            match format {
                OutputFormat::Json => println!("{}", out.to_pretty_string()),
                OutputFormat::Pretty => {
                    println!("Module: {}", checked.manifest.file);
                    println!(
                        "Capabilities: [{}]",
                        checked.manifest.all_capabilities.join(", ")
                    );
                    println!("Types: {}", checked.manifest.types.len());
                    for f in &checked.manifest.functions {
                        let caps: Vec<String> = f.requires.iter().map(|c| c.to_string()).collect();
                        println!(
                            "  - {} {} -> {} | requires [{}] | budget steps={} mem={}B llm_calls={}",
                            f.kind.as_str(),
                            f.name,
                            f.ret,
                            caps.join(", "),
                            f.budget.steps,
                            f.budget.mem_bytes,
                            f.budget.llm_calls
                        );
                    }
                    println!("Tests: {}", checked.manifest.tests.len());
                }
            }
            return ExitCode::SUCCESS;
        }
    }

    emit_check_failure(path, diags, format);
    ExitCode::from(1)
}

#[allow(clippy::too_many_arguments)]
fn cmd_run(
    path: &str,
    src: &str,
    entry_opt: Option<String>,
    raw_args: Vec<String>,
    grants: Vec<String>,
    transactional: bool,
    record_path: Option<String>,
    format: OutputFormat,
) -> ExitCode {
    let (module, mut diags) = parse_module(path, src);
    if !diags.has_errors() {
        let (checked, check_diags) = check_module(&module);
        diags.extend(check_diags.items);
        if !diags.has_errors() {
            let entry_name = match entry_opt {
                Some(name) => name,
                None => checked
                    .manifest
                    .functions
                    .iter()
                    .find(|f| f.kind == FnKind::Workflow)
                    .or_else(|| checked.manifest.functions.first())
                    .map(|f| f.name.clone())
                    .unwrap_or_default(),
            };

            let Some(sig) = checked.fn_sigs.get(&entry_name).cloned() else {
                let err = JsonValue::object([
                    ("ok", JsonValue::Bool(false)),
                    (
                        "error",
                        JsonValue::from(format!("Entry function `{entry_name}` not found")),
                    ),
                ]);
                println!("{}", err.to_pretty_string());
                return ExitCode::from(1);
            };

            if raw_args.len() != sig.params.len() {
                let err = JsonValue::object([
                    ("ok", JsonValue::Bool(false)),
                    (
                        "error",
                        JsonValue::from(format!(
                            "Entry `{entry_name}` expects {} `--arg` value(s), got {}",
                            sig.params.len(),
                            raw_args.len()
                        )),
                    ),
                ]);
                println!("{}", err.to_pretty_string());
                return ExitCode::from(2);
            }

            let mut typed_args = Vec::with_capacity(raw_args.len());
            for (raw, (pname, pty)) in raw_args.iter().zip(sig.params.iter()) {
                match parse_cli_arg(raw, pty) {
                    Ok(v) => typed_args.push(v),
                    Err(e) => {
                        let err = JsonValue::object([
                            ("ok", JsonValue::Bool(false)),
                            (
                                "error",
                                JsonValue::from(format!("Invalid `--arg` for `{pname}: {pty}`: {e}")),
                            ),
                        ]);
                        println!("{}", err.to_pretty_string());
                        return ExitCode::from(2);
                    }
                }
            }

            let mut policy = CapabilityPolicy::new();
            for g in &grants {
                if let Err(e) = policy.add_grant_str(g) {
                    let err = JsonValue::object([
                        ("ok", JsonValue::Bool(false)),
                        ("error", JsonValue::from(e)),
                    ]);
                    println!("{}", err.to_pretty_string());
                    return ExitCode::from(2);
                }
            }

            let compiled = compile_module(&checked);
            let budget = compiled.functions[&entry_name].budget.clone();
            let mut host = RealHost::new(policy, transactional, LlmConfig::from_env());
            let mut vm = Vm::new(&compiled, &mut host, budget);

            match vm.call_entry(&entry_name, typed_args.clone()) {
                Ok(run) => {
                    let is_err_val = matches!(run.value, Value::Result(Err(_)));
                    let tx_summaries: Vec<TxSummary> = if is_err_val {
                        host.rollback_transactions()
                    } else {
                        match host.commit_transactions() {
                            Ok(s) => s,
                            Err(e) => {
                                let err = JsonValue::object([
                                    ("ok", JsonValue::Bool(false)),
                                    ("error", JsonValue::from(e)),
                                ]);
                                println!("{}", err.to_pretty_string());
                                return ExitCode::from(1);
                            }
                        }
                    };

                    if let Some(rec) = &record_path {
                        let trace = ExecutionTrace {
                            file: path.to_string(),
                            entry: entry_name.clone(),
                            args: typed_args,
                            events: run.journal.clone(),
                            final_value: Some(run.value.clone()),
                        };
                        if let Err(e) = trace.save(Path::new(rec)) {
                            eprintln!("Warning: {e}");
                        }
                    }

                    let out = JsonValue::object([
                        ("ok", JsonValue::Bool(!is_err_val)),
                        ("entry", JsonValue::from(entry_name.clone())),
                        ("value", run.value.to_diagnostic_json()),
                        ("usage", run.usage.to_json()),
                        (
                            "transactions",
                            JsonValue::Array(
                                tx_summaries.iter().map(TxSummary::to_json).collect(),
                            ),
                        ),
                        ("events_count", JsonValue::from(run.journal.len())),
                    ]);

                    match format {
                        OutputFormat::Json => println!("{}", out.to_pretty_string()),
                        OutputFormat::Pretty => {
                            let status = if is_err_val { "ERR" } else { "OK" };
                            println!(
                                "[{status}] {entry_name} -> {} ({} steps, {}ms, {} llm calls, {} tokens)",
                                run.value,
                                run.usage.steps,
                                run.usage.elapsed_ms,
                                run.usage.llm_calls,
                                run.usage.tokens
                            );
                            for t in &tx_summaries {
                                let state = if t.committed { "COMMITTED" } else { "ROLLED BACK" };
                                println!(
                                    "  tx [{state}] ({}) {} (writes={}, removes={})",
                                    t.mode,
                                    t.root.display(),
                                    t.written_files.len(),
                                    t.removed_files.len()
                                );
                            }
                        }
                    }
                    return if is_err_val {
                        ExitCode::from(1)
                    } else {
                        ExitCode::SUCCESS
                    };
                }
                Err(diag) => {
                    let rolled = host.rollback_transactions();
                    let out = JsonValue::object([
                        ("ok", JsonValue::Bool(false)),
                        ("entry", JsonValue::from(entry_name)),
                        ("error", diag.to_json()),
                        (
                            "transactions",
                            JsonValue::Array(rolled.iter().map(TxSummary::to_json).collect()),
                        ),
                    ]);
                    match format {
                        OutputFormat::Json => println!("{}", out.to_pretty_string()),
                        OutputFormat::Pretty => {
                            println!("{}", diag.format_pretty());
                            for t in &rolled {
                                println!(
                                    "  tx [ROLLED BACK] ({}) {}",
                                    t.mode,
                                    t.root.display()
                                );
                            }
                        }
                    }
                    return ExitCode::from(1);
                }
            }
        }
    }

    emit_check_failure(path, diags, format);
    ExitCode::from(1)
}

fn cmd_replay(
    path: &str,
    src: &str,
    trace_path: Option<String>,
    format: OutputFormat,
) -> ExitCode {
    let Some(tpath) = trace_path else {
        eprintln!("`aule replay` requires `--trace <trace.json>`");
        return ExitCode::from(2);
    };
    let trace = match ExecutionTrace::load(Path::new(&tpath)) {
        Ok(t) => t,
        Err(e) => {
            let err = JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                ("error", JsonValue::from(e)),
            ]);
            println!("{}", err.to_pretty_string());
            return ExitCode::from(1);
        }
    };

    let (module, mut diags) = parse_module(path, src);
    if !diags.has_errors() {
        let (checked, check_diags) = check_module(&module);
        diags.extend(check_diags.items);
        if !diags.has_errors() {
            let compiled = compile_module(&checked);
            let Some(func) = compiled.functions.get(&trace.entry) else {
                let err = JsonValue::object([
                    ("ok", JsonValue::Bool(false)),
                    (
                        "error",
                        JsonValue::from(format!("Trace entry `{}` not found in `{path}`", trace.entry)),
                    ),
                ]);
                println!("{}", err.to_pretty_string());
                return ExitCode::from(1);
            };
            let budget = func.budget.clone();
            let mut replay_host = ReplayHost::new(trace.events);
            let mut vm = Vm::new(&compiled, &mut replay_host, budget);
            match vm.call_entry(&trace.entry, trace.args) {
                Ok(run) => {
                    let matches_recorded = trace
                        .final_value
                        .as_ref()
                        .map(|expected| expected == &run.value)
                        .unwrap_or(true);
                    let remaining = replay_host.remaining_events();
                    let ok = matches_recorded && remaining == 0;
                    let out = JsonValue::object([
                        ("ok", JsonValue::Bool(ok)),
                        ("entry", JsonValue::from(trace.entry.clone())),
                        ("matches_recorded", JsonValue::Bool(matches_recorded)),
                        ("remaining_unconsumed_events", JsonValue::from(remaining)),
                        ("value", run.value.to_diagnostic_json()),
                        ("usage", run.usage.to_json()),
                    ]);
                    match format {
                        OutputFormat::Json => println!("{}", out.to_pretty_string()),
                        OutputFormat::Pretty => {
                            let status = if ok { "REPLAY OK" } else { "REPLAY DIVERGED" };
                            println!(
                                "[{status}] {} -> {} ({} steps, {} tokens, unconsumed={remaining})",
                                trace.entry, run.value, run.usage.steps, run.usage.tokens
                            );
                        }
                    }
                    return if ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    };
                }
                Err(diag) => {
                    let out = JsonValue::object([
                        ("ok", JsonValue::Bool(false)),
                        ("entry", JsonValue::from(trace.entry)),
                        ("error", diag.to_json()),
                    ]);
                    match format {
                        OutputFormat::Json => println!("{}", out.to_pretty_string()),
                        OutputFormat::Pretty => println!("{}", diag.format_pretty()),
                    }
                    return ExitCode::from(1);
                }
            }
        }
    }

    emit_check_failure(path, diags, format);
    ExitCode::from(1)
}

fn parse_cli_arg(raw: &str, ty: &Type) -> Result<Value, String> {
    match ty {
        Type::Path => Ok(Value::Path(raw.to_string())),
        Type::String => Ok(Value::String(raw.to_string())),
        Type::Int => raw
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|e| format!("expected Int: {e}")),
        Type::Float => raw
            .parse::<f64>()
            .map(Value::Float)
            .map_err(|e| format!("expected Float: {e}")),
        Type::Bool => raw
            .parse::<bool>()
            .map(Value::Bool)
            .map_err(|e| format!("expected Bool (`true`/`false`): {e}")),
        other => Err(format!("CLI `--arg` does not support `{other}` directly yet")),
    }
}

fn emit_check_failure(path: &str, diags: aule_diag::DiagnosticBag, format: OutputFormat) {
    let report = CheckReport::from_bag(path, diags);
    match format {
        OutputFormat::Json => println!("{}", report.to_json().to_pretty_string()),
        OutputFormat::Pretty => {
            for d in &report.diagnostics {
                println!("{}\n", d.format_pretty());
            }
        }
    }
}

fn cmd_fmt(path: &str, src: &str, check_only: bool) -> ExitCode {
    let (module, diags) = parse_module(path, src);
    if diags.has_errors() {
        let report = CheckReport::from_bag(path, diags);
        println!("{}", report.to_json().to_pretty_string());
        return ExitCode::from(1);
    }
    let formatted = format_module(&module);
    if check_only {
        if formatted == src {
            return ExitCode::SUCCESS;
        } else {
            eprintln!("`{path}` is not in canonical Aule format");
            return ExitCode::from(1);
        }
    }
    if let Err(e) = fs::write(path, formatted) {
        eprintln!("Failed to write `{path}`: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

#[allow(clippy::too_many_arguments)]
fn cmd_goal(
    goal: String,
    workspace: Option<String>,
    grants: Vec<String>,
    model_profile: String,
    max_attempts: usize,
    transactional: bool,
    save_dir: Option<String>,
    format: OutputFormat,
) -> ExitCode {
    let mut policy = CapabilityPolicy::new();
    for g in &grants {
        if let Err(e) = policy.add_grant_str(g) {
            let err = JsonValue::object([
                ("ok", JsonValue::Bool(false)),
                ("error", JsonValue::from(e)),
            ]);
            println!("{}", err.to_pretty_string());
            return ExitCode::from(2);
        }
    }

    let report = run_goal(GoalConfig {
        goal,
        workspace: workspace.map(PathBuf::from),
        policy,
        llm: LlmConfig::from_env(),
        model_profile,
        max_attempts,
        transactional,
        save_dir: save_dir.map(PathBuf::from),
    });

    match format {
        OutputFormat::Json => println!("{}", report.to_json().to_pretty_string()),
        OutputFormat::Pretty => {
            let status = if report.ok { "GOAL OK" } else { "GOAL FAILED" };
            println!(
                "[{status}] {} ({} attempt(s), {} total tokens)",
                report.goal,
                report.attempts.len(),
                report.total_tokens
            );
            for a in &report.attempts {
                let mark = if a.passed { "PASS" } else { "RETRY" };
                println!(
                    "  attempt #{}: [{mark}] gate={} module=`{}` tokens={}",
                    a.attempt, a.gate_reached, a.module_name, a.tokens_used
                );
            }
            if let Some(val) = &report.final_value {
                println!("  result: {}", val.to_compact_string());
            }
            for tx in &report.transactions {
                let state = if tx.committed { "COMMITTED" } else { "ROLLED BACK" };
                println!(
                    "  tx [{state}] ({}) {} (writes={}, removes={})",
                    tx.mode,
                    tx.root.display(),
                    tx.written_files.len(),
                    tx.removed_files.len()
                );
            }
            if let Some(p) = &report.saved_module_path {
                println!("  forged module: {p}");
            }
            if let Some(p) = &report.saved_trace_path {
                println!("  replay trace:  {p}");
            }
            if let Some(err) = &report.error {
                println!("  error: {err}");
            }
        }
    }

    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn print_usage() {
    eprintln!(
        "Aule v0.1 — AI-Native Autonomous Harness & Language\n\n\
         USAGE:\n\
         \taule check   <file.aule> [--json | --pretty]\n\
         \taule test    <file.aule> [--json | --pretty]\n\
         \taule inspect <file.aule> [--json | --pretty]\n\
         \taule fmt     <file.aule> [--check]\n\
         \taule run     <file.aule> [--entry <fn>] [--arg <v>...] [--grant <cap>...] [--no-tx] [--record <trace.json>] [--json | --pretty]\n\
         \taule replay  <file.aule> --trace <trace.json> [--json | --pretty]\n\
         \taule goal    \"<goal>\" [--workspace <dir>] [--grant <cap>...] [--model reason|fast] [--max-attempts N] [--save-dir <dir>] [--no-tx] [--json | --pretty]"
    );
}
