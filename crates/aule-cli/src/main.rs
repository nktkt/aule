use aule_check::{check_module, Type};
use aule_diag::{CheckReport, DiagnosticBag, JsonValue};
use aule_host::{
    run_goal, run_watch, CapabilityPolicy, ExecutionTrace, GoalConfig, LlmConfig, RealHost,
    ReplayHost, Toolbox, TxSummary, WatchConfig,
};
use aule_syntax::{format_module, parse_module, FnKind, Module};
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
    if cmd == "toolbox" {
        return cmd_toolbox(&args[1..]);
    }

    let mut format = OutputFormat::Json;
    let mut check_only = false;
    let mut transactional = true;
    let mut entry: Option<String> = None;
    let mut trace_path: Option<String> = None;
    let mut record_path: Option<String> = None;
    let mut record_dir: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut save_dir: Option<String> = None;
    let mut toolbox_dir: Option<String> = None;
    let mut state_dir: Option<String> = None;
    let mut promote_name: Option<String> = None;
    let mut model_profile = "reason".to_string();
    let mut max_attempts: usize = 5;
    let mut interval_ms: u64 = 2_000;
    let mut on_change_only = false;
    let mut max_ticks: Option<usize> = None;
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
            "--toolbox" => {
                if let Some(val) = args.get(i + 1) {
                    toolbox_dir = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--state-dir" => {
                if let Some(val) = args.get(i + 1) {
                    state_dir = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--record-dir" => {
                if let Some(val) = args.get(i + 1) {
                    record_dir = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "--on-change" => on_change_only = true,
            "--interval" => {
                if let Some(val) = args.get(i + 1) {
                    interval_ms = parse_duration_arg(val).unwrap_or(2_000);
                    i += 2;
                    continue;
                }
            }
            "--max-ticks" => {
                if let Some(val) = args.get(i + 1) {
                    max_ticks = val.parse::<usize>().ok();
                    i += 2;
                    continue;
                }
            }
            "--promote" => {
                if let Some(val) = args.get(i + 1) {
                    promote_name = Some(val.clone());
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

    let toolbox = match &toolbox_dir {
        Some(d) => Toolbox::open(PathBuf::from(d)),
        None => Toolbox::open_default(),
    };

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
            toolbox_dir,
            state_dir,
            promote_name,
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
        "check" => cmd_check(&path, &src, &toolbox, format),
        "test" => cmd_test(&path, &src, &toolbox, format),
        "inspect" => cmd_inspect(&path, &src, &toolbox, format),
        "fmt" => cmd_fmt(&path, &src, check_only),
        "run" => cmd_run(
            &path,
            &src,
            &toolbox,
            entry,
            call_args,
            grants,
            transactional,
            record_path,
            state_dir,
            format,
        ),
        "replay" => cmd_replay(&path, &src, &toolbox, trace_path, format),
        "watch" => cmd_watch(
            &path,
            &src,
            &toolbox,
            entry,
            workspace,
            grants,
            transactional,
            state_dir,
            record_dir,
            interval_ms,
            on_change_only,
            max_ticks,
            format,
        ),
        other => {
            eprintln!("Unknown subcommand `{other}`");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn parse_and_resolve(path: &str, src: &str, toolbox: &Toolbox) -> (Module, DiagnosticBag) {
    let (module, mut diags) = parse_module(path, src);
    if diags.has_errors() {
        return (module, diags);
    }
    let base_dir = Path::new(path).parent();
    let (resolved, import_diags) = toolbox.resolve_imports(&module, base_dir);
    diags.extend(import_diags.items);
    (resolved, diags)
}

fn cmd_toolbox(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!(
            "USAGE:\n\
             \taule toolbox list [--toolbox <dir>] [--json | --pretty]\n\
             \taule toolbox promote <file.aule> --name <name> [--desc <text>] [--toolbox <dir>] [--json | --pretty]\n\
             \taule toolbox inspect <name> [--toolbox <dir>] [--json | --pretty]\n\
             \taule toolbox remove <name> [--toolbox <dir>]"
        );
        return ExitCode::from(2);
    }

    let sub = args[0].as_str();
    let mut format = OutputFormat::Json;
    let mut toolbox_dir: Option<String> = None;
    let mut name_opt: Option<String> = None;
    let mut desc = String::new();
    let mut pos_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--pretty" => format = OutputFormat::Pretty,
            "--json" => format = OutputFormat::Json,
            "--toolbox" => {
                if let Some(v) = args.get(i + 1) {
                    toolbox_dir = Some(v.clone());
                    i += 2;
                    continue;
                }
            }
            "--name" => {
                if let Some(v) = args.get(i + 1) {
                    name_opt = Some(v.clone());
                    i += 2;
                    continue;
                }
            }
            "--desc" => {
                if let Some(v) = args.get(i + 1) {
                    desc = v.clone();
                    i += 2;
                    continue;
                }
            }
            other if !other.starts_with('-') && pos_arg.is_none() => {
                pos_arg = Some(other.to_string());
            }
            other => {
                eprintln!("Unknown toolbox argument `{other}`");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let tb = match toolbox_dir {
        Some(d) => Toolbox::open(PathBuf::from(d)),
        None => Toolbox::open_default(),
    };

    match sub {
        "list" => match tb.list() {
            Ok(entries) => {
                match format {
                    OutputFormat::Json => {
                        let out = JsonValue::object([
                            ("ok", JsonValue::Bool(true)),
                            ("toolbox_dir", JsonValue::from(tb.root.to_string_lossy().into_owned())),
                            (
                                "tools",
                                JsonValue::Array(entries.iter().map(|e| e.to_json()).collect()),
                            ),
                        ]);
                        println!("{}", out.to_pretty_string());
                    }
                    OutputFormat::Pretty => {
                        println!("Toolbox ({}) — {} verified module(s):", tb.root.display(), entries.len());
                        for e in &entries {
                            println!(
                                "  - {} ({} tests) | caps=[{}] | exports=[{}]",
                                e.name,
                                e.passed_tests,
                                e.capabilities.join(", "),
                                e.exports.join(", ")
                            );
                            if !e.description.is_empty() {
                                println!("      {}", e.description);
                            }
                        }
                    }
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                println!(
                    "{}",
                    JsonValue::object([("ok", JsonValue::Bool(false)), ("error", JsonValue::from(e))])
                        .to_pretty_string()
                );
                ExitCode::from(1)
            }
        },
        "promote" => {
            let Some(file) = pos_arg else {
                eprintln!("`aule toolbox promote` requires `<file.aule>`");
                return ExitCode::from(2);
            };
            let name = name_opt.unwrap_or_else(|| {
                Path::new(&file)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "tool".into())
            });
            let src = match fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    println!(
                        "{}",
                        JsonValue::object([
                            ("ok", JsonValue::Bool(false)),
                            ("error", JsonValue::from(format!("Failed reading `{file}`: {e}"))),
                        ])
                        .to_pretty_string()
                    );
                    return ExitCode::from(1);
                }
            };
            match tb.promote(&name, &src, &desc, Path::new(&file).parent()) {
                Ok(entry) => {
                    match format {
                        OutputFormat::Json => {
                            let out = JsonValue::object([
                                ("ok", JsonValue::Bool(true)),
                                ("promoted", entry.to_json()),
                            ]);
                            println!("{}", out.to_pretty_string());
                        }
                        OutputFormat::Pretty => {
                            println!(
                                "[PROMOTED] `{}` ({} tests passed) -> {}",
                                entry.name, entry.passed_tests, entry.source_path
                            );
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    println!(
                        "{}",
                        JsonValue::object([("ok", JsonValue::Bool(false)), ("error", JsonValue::from(e))])
                            .to_pretty_string()
                    );
                    ExitCode::from(1)
                }
            }
        }
        "inspect" => {
            let Some(name) = pos_arg else {
                eprintln!("`aule toolbox inspect` requires `<name>`");
                return ExitCode::from(2);
            };
            match tb.get(&name) {
                Ok(Some((entry, src))) => {
                    match format {
                        OutputFormat::Json => {
                            let out = JsonValue::object([
                                ("ok", JsonValue::Bool(true)),
                                ("entry", entry.to_json()),
                                ("source", JsonValue::from(src)),
                            ]);
                            println!("{}", out.to_pretty_string());
                        }
                        OutputFormat::Pretty => {
                            println!("Tool: {} ({} tests)", entry.name, entry.passed_tests);
                            println!("Path: {}", entry.source_path);
                            println!("Capabilities: [{}]", entry.capabilities.join(", "));
                            println!("Exports:\n  {}", entry.exports.join("\n  "));
                            println!("\n--- source ---\n{src}");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Ok(None) => {
                    println!(
                        "{}",
                        JsonValue::object([
                            ("ok", JsonValue::Bool(false)),
                            ("error", JsonValue::from(format!("Tool `{name}` not found in toolbox"))),
                        ])
                        .to_pretty_string()
                    );
                    ExitCode::from(1)
                }
                Err(e) => {
                    println!(
                        "{}",
                        JsonValue::object([("ok", JsonValue::Bool(false)), ("error", JsonValue::from(e))])
                            .to_pretty_string()
                    );
                    ExitCode::from(1)
                }
            }
        }
        "remove" => {
            let Some(name) = pos_arg else {
                eprintln!("`aule toolbox remove` requires `<name>`");
                return ExitCode::from(2);
            };
            match tb.remove(&name) {
                Ok(removed) => {
                    println!(
                        "{}",
                        JsonValue::object([
                            ("ok", JsonValue::Bool(removed)),
                            ("name", JsonValue::from(name)),
                            ("removed", JsonValue::Bool(removed)),
                        ])
                        .to_pretty_string()
                    );
                    if removed {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(e) => {
                    println!(
                        "{}",
                        JsonValue::object([("ok", JsonValue::Bool(false)), ("error", JsonValue::from(e))])
                            .to_pretty_string()
                    );
                    ExitCode::from(1)
                }
            }
        }
        other => {
            eprintln!("Unknown toolbox subcommand `{other}`");
            ExitCode::from(2)
        }
    }
}

fn cmd_check(path: &str, src: &str, toolbox: &Toolbox, format: OutputFormat) -> ExitCode {
    let (module, mut diags) = parse_and_resolve(path, src, toolbox);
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
                    "ok: `{path}` passed syntax, import, type, capability, secret, and budget checks."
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

fn cmd_test(path: &str, src: &str, toolbox: &Toolbox, format: OutputFormat) -> ExitCode {
    let (module, mut diags) = parse_and_resolve(path, src, toolbox);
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

fn cmd_inspect(path: &str, src: &str, toolbox: &Toolbox, format: OutputFormat) -> ExitCode {
    let (module, mut diags) = parse_and_resolve(path, src, toolbox);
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
    toolbox: &Toolbox,
    entry_opt: Option<String>,
    raw_args: Vec<String>,
    grants: Vec<String>,
    transactional: bool,
    record_path: Option<String>,
    state_dir: Option<String>,
    format: OutputFormat,
) -> ExitCode {
    let (module, mut diags) = parse_and_resolve(path, src, toolbox);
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
            let mut host = RealHost::new_with_state(
                policy,
                transactional,
                LlmConfig::from_env(),
                state_dir.map(PathBuf::from),
            );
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
    toolbox: &Toolbox,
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

    let (module, mut diags) = parse_and_resolve(path, src, toolbox);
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

fn emit_check_failure(path: &str, diags: DiagnosticBag, format: OutputFormat) {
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
fn cmd_watch(
    path: &str,
    src: &str,
    toolbox: &Toolbox,
    entry_opt: Option<String>,
    workspace: Option<String>,
    grants: Vec<String>,
    transactional: bool,
    state_dir: Option<String>,
    record_dir: Option<String>,
    interval_ms: u64,
    on_change_only: bool,
    max_ticks: Option<usize>,
    format: OutputFormat,
) -> ExitCode {
    let (module, mut diags) = parse_and_resolve(path, src, toolbox);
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
            let mut policy = CapabilityPolicy::new();
            for g in &grants {
                if let Err(e) = policy.add_grant_str(g) {
                    println!(
                        "{}",
                        JsonValue::object([("ok", JsonValue::Bool(false)), ("error", JsonValue::from(e))])
                            .to_pretty_string()
                    );
                    return ExitCode::from(2);
                }
            }
            let compiled = compile_module(&checked);
            let cfg = WatchConfig {
                file: path.to_string(),
                entry: entry_name,
                workspace: workspace.map(PathBuf::from),
                extra_args: Vec::new(),
                policy,
                llm: LlmConfig::from_env(),
                transactional,
                state_dir: state_dir.map(PathBuf::from),
                record_dir: record_dir.map(PathBuf::from),
                interval_ms,
                on_change_only,
                max_ticks,
            };
            match run_watch(&compiled, cfg, |tick| match format {
                OutputFormat::Json => {
                    println!("{}", tick.to_json().to_compact_string());
                }
                OutputFormat::Pretty => {
                    let st = if tick.ok { "OK" } else { "ERR" };
                    let detail = tick
                        .value
                        .as_ref()
                        .map(JsonValue::to_compact_string)
                        .or_else(|| tick.error.as_ref().map(JsonValue::to_compact_string))
                        .unwrap_or_default();
                    println!(
                        "[tick #{} {} | {}] {} ({} steps, {} tokens)",
                        tick.tick, st, tick.trigger, detail, tick.steps, tick.tokens
                    );
                }
            }) {
                Ok(rep) => {
                    return if rep.ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    };
                }
                Err(e) => {
                    println!(
                        "{}",
                        JsonValue::object([("ok", JsonValue::Bool(false)), ("error", JsonValue::from(e))])
                            .to_pretty_string()
                    );
                    return ExitCode::from(1);
                }
            }
        }
    }
    emit_check_failure(path, diags, format);
    ExitCode::from(1)
}

fn parse_duration_arg(raw: &str) -> Option<u64> {
    if let Some(ms) = raw.strip_suffix("ms") {
        ms.parse::<u64>().ok()
    } else if let Some(s) = raw.strip_suffix('s') {
        s.parse::<u64>().ok().map(|v| v * 1000)
    } else if let Some(m) = raw.strip_suffix('m') {
        m.parse::<u64>().ok().map(|v| v * 60_000)
    } else {
        raw.parse::<u64>().ok().map(|v| v * 1000)
    }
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
    toolbox_dir: Option<String>,
    state_dir: Option<String>,
    promote_name: Option<String>,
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
        toolbox_dir: toolbox_dir.map(PathBuf::from),
        state_dir: state_dir.map(PathBuf::from),
        promote_name,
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
            if let Some(pt) = &report.promoted_tool {
                println!("  promoted tool: {pt}");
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
         \taule check   <file.aule> [--toolbox <dir>] [--json | --pretty]\n\
         \taule test    <file.aule> [--toolbox <dir>] [--json | --pretty]\n\
         \taule inspect <file.aule> [--toolbox <dir>] [--json | --pretty]\n\
         \taule fmt     <file.aule> [--check]\n\
         \taule run     <file.aule> [--entry <fn>] [--arg <v>...] [--grant <cap>...] [--no-tx] [--record <trace.json>] [--state-dir <dir>] [--toolbox <dir>] [--json | --pretty]\n\
         \taule replay  <file.aule> --trace <trace.json> [--toolbox <dir>] [--json | --pretty]\n\
         \taule watch   <file.aule> [--entry <fn>] [--workspace <dir>] [--grant <cap>...] [--interval 5s] [--on-change] [--max-ticks N] [--state-dir <dir>] [--record-dir <dir>] [--json | --pretty]\n\
         \taule goal    \"<goal>\" [--workspace <dir>] [--grant <cap>...] [--model reason|fast] [--max-attempts N] [--save-dir <dir>] [--state-dir <dir>] [--promote <name>] [--toolbox <dir>] [--no-tx] [--json | --pretty]\n\
         \taule toolbox <list | promote | inspect | remove> ..."
    );
}
