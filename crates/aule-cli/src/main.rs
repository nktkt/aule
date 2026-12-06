use aule_check::check_module;
use aule_diag::{CheckReport, JsonValue};
use aule_syntax::{format_module, parse_module};
use aule_vm::{compile_module, run_tests};
use std::collections::BTreeMap;
use std::env;
use std::fs;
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

    let report = CheckReport::from_bag(path, diags);
    match format {
        OutputFormat::Json => println!("{}", report.to_json().to_pretty_string()),
        OutputFormat::Pretty => {
            for d in &report.diagnostics {
                println!("{}\n", d.format_pretty());
            }
        }
    }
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

    let report = CheckReport::from_bag(path, diags);
    match format {
        OutputFormat::Json => println!("{}", report.to_json().to_pretty_string()),
        OutputFormat::Pretty => {
            for d in &report.diagnostics {
                println!("{}\n", d.format_pretty());
            }
        }
    }
    ExitCode::from(1)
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

fn print_usage() {
    eprintln!(
        "Aule v0.1 — AI-Native Autonomous Harness & Language\n\n\
         USAGE:\n\
         \taule check   <file.aule> [--json | --pretty]\n\
         \taule test    <file.aule> [--json | --pretty]\n\
         \taule inspect <file.aule> [--json | --pretty]\n\
         \taule fmt     <file.aule> [--check]"
    );
}
