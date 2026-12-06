use crate::deepseek::{call_deepseek_structured, LlmConfig};
use crate::glob::glob_files;
use crate::policy::{canonicalize_root, CapabilityPolicy};
use crate::real_host::RealHost;
use crate::replay::ExecutionTrace;
use crate::toolbox::Toolbox;
use crate::txn::TxSummary;
use aule_check::{check_module, CapScope, Type, UserTypeDef};
use aule_diag::{Diagnostic, ErrorCode, JsonValue, Span};
use aule_syntax::{format_module, parse_module};
use aule_vm::{compile_module, run_tests, InferRequest, Value, Vm};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

const SPEC_COMPACT: &str = include_str!("../../../docs/SPEC_COMPACT.md");

#[derive(Debug, Clone)]
pub struct GoalConfig {
    pub goal: String,
    pub workspace: Option<PathBuf>,
    pub policy: CapabilityPolicy,
    pub llm: LlmConfig,
    pub model_profile: String,
    pub max_attempts: usize,
    pub transactional: bool,
    pub save_dir: Option<PathBuf>,
    pub toolbox_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub promote_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GoalAttempt {
    pub attempt: usize,
    pub module_name: String,
    pub entry: String,
    pub gate_reached: String,
    pub passed: bool,
    pub feedback: Option<String>,
    pub tokens_used: u64,
}

impl GoalAttempt {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("attempt".into(), JsonValue::from(self.attempt));
        map.insert("module_name".into(), JsonValue::from(self.module_name.clone()));
        map.insert("entry".into(), JsonValue::from(self.entry.clone()));
        map.insert("gate_reached".into(), JsonValue::from(self.gate_reached.clone()));
        map.insert("passed".into(), JsonValue::Bool(self.passed));
        map.insert("tokens_used".into(), JsonValue::from(self.tokens_used));
        if let Some(fb) = &self.feedback {
            map.insert("feedback".into(), JsonValue::from(fb.clone()));
        }
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone)]
pub struct GoalReport {
    pub ok: bool,
    pub goal: String,
    pub attempts: Vec<GoalAttempt>,
    pub total_tokens: u64,
    pub forged_module_name: Option<String>,
    pub forged_source: Option<String>,
    pub final_value: Option<JsonValue>,
    pub transactions: Vec<TxSummary>,
    pub saved_module_path: Option<String>,
    pub saved_trace_path: Option<String>,
    pub promoted_tool: Option<String>,
    pub error: Option<String>,
}

impl GoalReport {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("ok".into(), JsonValue::Bool(self.ok));
        map.insert("goal".into(), JsonValue::from(self.goal.clone()));
        map.insert("total_tokens".into(), JsonValue::from(self.total_tokens));
        map.insert(
            "attempts".into(),
            JsonValue::Array(self.attempts.iter().map(GoalAttempt::to_json).collect()),
        );
        if let Some(n) = &self.forged_module_name {
            map.insert("forged_module_name".into(), JsonValue::from(n.clone()));
        }
        if let Some(s) = &self.forged_source {
            map.insert("forged_source".into(), JsonValue::from(s.clone()));
        }
        if let Some(v) = &self.final_value {
            map.insert("final_value".into(), v.clone());
        }
        map.insert(
            "transactions".into(),
            JsonValue::Array(self.transactions.iter().map(TxSummary::to_json).collect()),
        );
        if let Some(p) = &self.saved_module_path {
            map.insert("saved_module_path".into(), JsonValue::from(p.clone()));
        }
        if let Some(p) = &self.saved_trace_path {
            map.insert("saved_trace_path".into(), JsonValue::from(p.clone()));
        }
        if let Some(pt) = &self.promoted_tool {
            map.insert("promoted_tool".into(), JsonValue::from(pt.clone()));
        }
        if let Some(e) = &self.error {
            map.insert("error".into(), JsonValue::from(e.clone()));
        }
        JsonValue::Object(map)
    }
}

/// Runs the full zero-human-intervention autonomous loop:
/// Goal -> DeepSeek generates `.aule` module + tests -> Gate 1 (check) -> Gate 2 (policy)
/// -> Gate 3 (deterministic mock tests) -> Gate 4 (APFS transactional execution + ensures)
/// -> Commit & save forged artifact + replay trace.
pub fn run_goal(cfg: GoalConfig) -> GoalReport {
    let max_attempts = cfg.max_attempts.max(1);
    let mut attempts = Vec::new();
    let mut total_tokens: u64 = 0;

    let canonical_ws = match &cfg.workspace {
        Some(w) => match canonicalize_root(w) {
            Ok(c) => Some(c),
            Err(e) => {
                return GoalReport {
                    ok: false,
                    goal: cfg.goal,
                    attempts,
                    total_tokens: 0,
                    forged_module_name: None,
                    forged_source: None,
                    final_value: None,
                    transactions: Vec::new(),
                    saved_module_path: None,
                    saved_trace_path: None,
                    promoted_tool: None,
                    error: Some(format!("Invalid workspace path: {e}")),
                };
            }
        },
        None => None,
    };

    let toolbox = match &cfg.toolbox_dir {
        Some(d) => Toolbox::open(d.clone()),
        None => Toolbox::open_default(),
    };
    let toolbox_summary = toolbox.summary_for_prompt();

    let ws_files = collect_workspace_preview(&canonical_ws, &cfg.policy);
    let granted_summary = describe_policy(&cfg.policy);
    let plan_defs = build_plan_type_defs();
    let plan_type = Type::Named("ForgedPlan".into());
    let plan_schema = plan_type.to_json_schema(&plan_defs);

    let entry_signature = if canonical_ws.is_some() {
        "workflow run_goal(root: Path) -> Result<String, String>"
    } else {
        "workflow run_goal() -> Result<String, String>"
    };

    let granted_str = granted_summary.join(", ");
    let system_prompt = format!(
        "You are Aule's autonomous code forge. Generate a COMPLETE, self-contained Aule v0.1 module that accomplishes the user's goal under strict capability and budget limits.\n\
         \n\
         MANDATORY RULES:\n\
         1. Define the entry workflow with exact signature:\n\
            `{entry_signature}`\n\
         2. Only declare capabilities in `requires [...]` that are within the granted policy: [{granted_str}]\n\
         3. CRITICAL: `ensures |out| ...` receives the UNWRAPPED `Ok` payload (`String`), NOT `Result<String, String>`! Write e.g. `ensures |out| out.len() > 0` — NEVER call `out.is_ok()` or match `Ok`/`Err` inside `ensures`.\n\
         4. CRITICAL: Do NOT write `use std;`. All builtins (`fs.*`, `json.*`, `int_to_string`, etc.) are automatically in scope. Only `use <name>;` modules listed in `available_toolbox`.\n\
         5. Set generous VM instruction budgets: e.g. `budget {{ steps: 200_000, mem: 32MB, time: 60s }}` (plus `llm_calls: 3, tokens: 20_000` if using `infer`). `steps` counts VM bytecode instructions, NOT source lines.\n\
         6. Include at least one `test \"...\" {{ ... }}` block that deterministically tests your logic using `mock` (returning `Ok(())` for `fs.write`) and `assert`.\n\
         7. Never use `while` loops; use `for x in list` or `loop max N`.\n\
         \n\
         AULE v0.1 COMPACT SPECIFICATION:\n\
         {SPEC_COMPACT}"
    );

    let mut previous_feedback: Option<String> = None;
    let mut previous_source: Option<String> = None;

    for attempt_idx in 1..=max_attempts {
        let mut input_obj = BTreeMap::new();
        input_obj.insert("goal".into(), JsonValue::from(cfg.goal.clone()));
        input_obj.insert(
            "granted_capabilities".into(),
            JsonValue::Array(
                granted_summary
                    .iter()
                    .cloned()
                    .map(JsonValue::from)
                    .collect(),
            ),
        );
        if !toolbox_summary.is_empty() {
            input_obj.insert(
                "available_toolbox".into(),
                JsonValue::Array(toolbox_summary.clone()),
            );
        }
        if let Some(ws) = &canonical_ws {
            input_obj.insert(
                "workspace".into(),
                JsonValue::from(ws.to_string_lossy().into_owned()),
            );
            input_obj.insert(
                "workspace_files".into(),
                JsonValue::Array(ws_files.iter().cloned().map(JsonValue::from).collect()),
            );
        }
        if let Some(prev_src) = &previous_source {
            input_obj.insert("previous_source".into(), JsonValue::from(prev_src.clone()));
        }
        if let Some(prev_fb) = &previous_feedback {
            input_obj.insert("previous_error_feedback".into(), JsonValue::from(prev_fb.clone()));
        }

        let prompt = if previous_feedback.is_some() {
            format!(
                "Attempt {attempt_idx}/{max_attempts}: Fix ALL issues reported in `previous_error_feedback` and return a corrected `ForgedPlan` JSON."
            )
        } else {
            format!(
                "Generate a `ForgedPlan` JSON containing `module_name`, `entry` (`\"run_goal\"`), `rationale`, and complete Aule `source` code to accomplish the goal."
            )
        };

        let req = InferRequest {
            model: cfg.model_profile.clone(),
            system: Some(system_prompt.clone()),
            prompt,
            input: JsonValue::Object(input_obj),
            output_type: plan_type.clone(),
            output_schema: plan_schema.clone(),
            retries: 2,
        };

        let (infer_val, used_tokens) = match call_deepseek_structured(&cfg.llm, &req, &plan_defs) {
            Ok(pair) => pair,
            Err(transport_err) => {
                attempts.push(GoalAttempt {
                    attempt: attempt_idx,
                    module_name: String::new(),
                    entry: "run_goal".into(),
                    gate_reached: "gate0_llm_transport".into(),
                    passed: false,
                    feedback: Some(transport_err.clone()),
                    tokens_used: 0,
                });
                previous_feedback = Some(transport_err);
                continue;
            }
        };
        total_tokens += used_tokens;

        let plan_fields = match infer_val {
            Value::Result(Ok(box_val)) => match *box_val {
                Value::Record { fields, .. } => fields,
                other => {
                    let fb = format!("Expected ForgedPlan record, got {other:?}");
                    attempts.push(GoalAttempt {
                        attempt: attempt_idx,
                        module_name: String::new(),
                        entry: "run_goal".into(),
                        gate_reached: "gate0_llm_schema".into(),
                        passed: false,
                        feedback: Some(fb.clone()),
                        tokens_used: used_tokens,
                    });
                    previous_feedback = Some(fb);
                    continue;
                }
            },
            Value::Result(Err(err_val)) => {
                let fb = format!("LLM infer failed: {err_val}");
                attempts.push(GoalAttempt {
                    attempt: attempt_idx,
                    module_name: String::new(),
                    entry: "run_goal".into(),
                    gate_reached: "gate0_llm_infer".into(),
                    passed: false,
                    feedback: Some(fb.clone()),
                    tokens_used: used_tokens,
                });
                previous_feedback = Some(fb);
                continue;
            }
            _ => unreachable!(),
        };

        let module_name = get_str_field(&plan_fields, "module_name", "forged_goal");
        let entry = get_str_field(&plan_fields, "entry", "run_goal");
        let source = get_str_field(&plan_fields, "source", "");
        previous_source = Some(source.clone());

        // Gate 1: Parse + Resolve Toolbox Imports + Static Check
        let virtual_file = format!("<goal:{module_name}>.aule");
        let (module, mut diags) = parse_module(&virtual_file, &source);
        if diags.has_errors() {
            let fb = diags.to_json().to_compact_string();
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate1_parse".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        }
        let (resolved_module, import_diags) =
            toolbox.resolve_imports(&module, canonical_ws.as_deref());
        diags.extend(import_diags.items);
        if diags.has_errors() {
            let fb = diags.to_json().to_compact_string();
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate1_imports".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        }
        let (checked, check_diags) = check_module(&resolved_module);
        diags.extend(check_diags.items);
        if diags.has_errors() {
            let fb = diags.to_json().to_compact_string();
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate1_check".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        }

        // Verify entry function signature matches expectation
        let Some(entry_sig) = checked.fn_sigs.get(&entry) else {
            let fb = format!(
                "Entry function `{entry}` not found. Available functions: {:?}",
                checked.fn_sigs.keys().collect::<Vec<_>>()
            );
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate1_entry_missing".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        };

        let expected_arity = if canonical_ws.is_some() { 1 } else { 0 };
        if entry_sig.params.len() != expected_arity {
            let fb = format!(
                "Entry `{entry}` must take {expected_arity} parameter(s) (`{entry_signature}`), found {}",
                entry_sig.params.len()
            );
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate1_entry_sig".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        }

        // Gate 2: Double-Lock Policy Verification before execution
        let policy_violations = verify_module_against_policy(&checked, &cfg.policy, &virtual_file);
        if !policy_violations.is_empty() {
            let fb = JsonValue::Array(policy_violations.iter().map(Diagnostic::to_json).collect())
                .to_compact_string();
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate2_policy".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        }

        // Gate 3: Built-in deterministic mock tests MUST exist and pass 100%
        let compiled = compile_module(&checked);
        let test_suite = run_tests(&compiled);
        if test_suite.total == 0 || !test_suite.ok {
            let fb = if test_suite.total == 0 {
                "Module must define at least one `test \"...\" { ... }` block verifying its behavior.".into()
            } else {
                test_suite.to_json().to_compact_string()
            };
            attempts.push(GoalAttempt {
                attempt: attempt_idx,
                module_name,
                entry,
                gate_reached: "gate3_tests".into(),
                passed: false,
                feedback: Some(fb.clone()),
                tokens_used: used_tokens,
            });
            previous_feedback = Some(fb);
            continue;
        }

        // Gate 4: Execute inside isolated APFS clonefile(2) transaction + ensures verification
        let entry_args = match &canonical_ws {
            Some(ws) => vec![Value::Path(ws.to_string_lossy().into_owned())],
            None => Vec::new(),
        };
        let budget = compiled.functions[&entry].budget.clone();
        let mut host = RealHost::new_with_state(
            cfg.policy.clone(),
            cfg.transactional,
            cfg.llm.clone(),
            cfg.state_dir.clone(),
        );
        let mut vm = Vm::new(&compiled, &mut host, budget);

        match vm.call_entry(&entry, entry_args.clone()) {
            Ok(run_res) => {
                total_tokens += run_res.usage.tokens;
                if matches!(run_res.value, Value::Result(Err(_))) {
                    let _ = host.rollback_transactions();
                    let fb = format!(
                        "Workflow returned Err at runtime (transaction rolled back): {}",
                        run_res.value
                    );
                    attempts.push(GoalAttempt {
                        attempt: attempt_idx,
                        module_name,
                        entry,
                        gate_reached: "gate4_runtime_err".into(),
                        passed: false,
                        feedback: Some(fb.clone()),
                        tokens_used: used_tokens + run_res.usage.tokens,
                    });
                    previous_feedback = Some(fb);
                    continue;
                }

                let tx_summaries = match host.commit_transactions() {
                    Ok(s) => s,
                    Err(e) => {
                        attempts.push(GoalAttempt {
                            attempt: attempt_idx,
                            module_name,
                            entry,
                            gate_reached: "gate4_commit".into(),
                            passed: false,
                            feedback: Some(e.clone()),
                            tokens_used: used_tokens + run_res.usage.tokens,
                        });
                        previous_feedback = Some(e);
                        continue;
                    }
                };

                let canonical_src = format_module(&module);
                let mut saved_module_path = None;
                let mut saved_trace_path = None;
                if let Some(save_dir) = &cfg.save_dir {
                    let _ = fs::create_dir_all(save_dir);
                    let mod_path = save_dir.join(format!("{module_name}.aule"));
                    if fs::write(&mod_path, &canonical_src).is_ok() {
                        saved_module_path = Some(mod_path.to_string_lossy().into_owned());
                    }
                    let trace_path = save_dir.join(format!("{module_name}.trace.json"));
                    let trace = ExecutionTrace {
                        file: saved_module_path
                            .clone()
                            .unwrap_or_else(|| virtual_file.clone()),
                        entry: entry.clone(),
                        args: entry_args,
                        events: run_res.journal,
                        final_value: Some(run_res.value.clone()),
                    };
                    if trace.save(&trace_path).is_ok() {
                        saved_trace_path = Some(trace_path.to_string_lossy().into_owned());
                    }
                }

                let promoted_tool = match &cfg.promote_name {
                    Some(pname) => match toolbox.promote(
                        pname,
                        &canonical_src,
                        &cfg.goal,
                        canonical_ws.as_deref(),
                    ) {
                        Ok(ent) => Some(ent.name),
                        Err(_) => None,
                    },
                    None => None,
                };

                attempts.push(GoalAttempt {
                    attempt: attempt_idx,
                    module_name: module_name.clone(),
                    entry: entry.clone(),
                    gate_reached: "committed".into(),
                    passed: true,
                    feedback: None,
                    tokens_used: used_tokens + run_res.usage.tokens,
                });

                return GoalReport {
                    ok: true,
                    goal: cfg.goal,
                    attempts,
                    total_tokens,
                    forged_module_name: Some(module_name),
                    forged_source: Some(canonical_src),
                    final_value: Some(run_res.value.to_diagnostic_json()),
                    transactions: tx_summaries,
                    saved_module_path,
                    saved_trace_path,
                    promoted_tool,
                    error: None,
                };
            }
            Err(diag) => {
                let _ = host.rollback_transactions();
                let fb = format!(
                    "Runtime/ensures execution failed (all filesystem changes rolled back cleanly): {}",
                    diag.to_json().to_compact_string()
                );
                attempts.push(GoalAttempt {
                    attempt: attempt_idx,
                    module_name,
                    entry,
                    gate_reached: "gate4_runtime_or_ensures".into(),
                    passed: false,
                    feedback: Some(fb.clone()),
                    tokens_used: used_tokens,
                });
                previous_feedback = Some(fb);
            }
        }
    }

    GoalReport {
        ok: false,
        goal: cfg.goal,
        attempts,
        total_tokens,
        forged_module_name: None,
        forged_source: previous_source,
        final_value: None,
        transactions: Vec::new(),
        saved_module_path: None,
        saved_trace_path: None,
        promoted_tool: None,
        error: Some(format!(
            "Failed to satisfy goal within {max_attempts} autonomous attempt(s). Last feedback: {}",
            previous_feedback.unwrap_or_default()
        )),
    }
}

fn verify_module_against_policy(
    checked: &aule_check::CheckedModule,
    policy: &CapabilityPolicy,
    file: &str,
) -> Vec<Diagnostic> {
    let mut errs = Vec::new();
    let span = Span::synthetic(file);
    for sig in checked.fn_sigs.values() {
        for cap in &sig.requires {
            let ok = match (cap.namespace.as_str(), cap.action.as_str()) {
                ("fs", "read") => !policy.fs_read.is_empty(),
                ("fs", "write") => !policy.fs_write.is_empty(),
                ("http", "request") => match &cap.scope {
                    CapScope::Literal(h) => {
                        policy.http_hosts.contains("*")
                            || policy.http_hosts.contains(&h.to_lowercase())
                    }
                    _ => !policy.http_hosts.is_empty(),
                },
                ("llm", "call") => match &cap.scope {
                    CapScope::Literal(p) => {
                        policy.llm_profiles.contains("*") || policy.llm_profiles.contains(p)
                    }
                    _ => !policy.llm_profiles.is_empty(),
                },
                ("secret", "use") => match &cap.scope {
                    CapScope::Literal(n) => {
                        policy.secret_names.contains("*") || policy.secret_names.contains(n)
                    }
                    _ => !policy.secret_names.is_empty(),
                },
                ("forge", "compile") => policy.forge_compile,
                ("forge", "promote") => !policy.forge_promote.is_empty(),
                ("sys", "clock") => policy.sys_clock,
                ("kv", "read") => match &cap.scope {
                    CapScope::Literal(ns) => {
                        policy.kv_read.contains("*") || policy.kv_read.contains(ns)
                    }
                    _ => !policy.kv_read.is_empty(),
                },
                ("kv", "write") => match &cap.scope {
                    CapScope::Literal(ns) => {
                        policy.kv_write.contains("*") || policy.kv_write.contains(ns)
                    }
                    _ => !policy.kv_write.is_empty(),
                },
                ("macos", "notify") => policy.macos_notify,
                ("macos", "spotlight") => !policy.macos_spotlight.is_empty(),
                ("macos", "keychain") => match &cap.scope {
                    CapScope::Literal(s) => {
                        policy.macos_keychain.contains("*") || policy.macos_keychain.contains(s)
                    }
                    _ => !policy.macos_keychain.is_empty(),
                },
                ("macos", "clipboard_read") => policy.macos_clipboard_read,
                ("macos", "clipboard_write") => policy.macos_clipboard_write,
                _ => false,
            };
            if !ok {
                errs.push(
                    Diagnostic::error(
                        ErrorCode::CapEscalation,
                        span.clone(),
                        format!(
                            "Generated function `{}` demands capability `{cap}`, which is not permitted by runtime policy",
                            sig.name
                        ),
                    )
                    .with_expected(cap.to_string())
                    .with_available(describe_policy(policy))
                    .with_hint("Only declare capabilities present in `granted_capabilities`."),
                );
            }
        }
    }
    errs
}

fn build_plan_type_defs() -> BTreeMap<String, UserTypeDef> {
    let mut fields = BTreeMap::new();
    fields.insert("module_name".into(), Type::String);
    fields.insert("entry".into(), Type::String);
    fields.insert("rationale".into(), Type::String);
    fields.insert("source".into(), Type::String);
    let mut defs = BTreeMap::new();
    defs.insert("ForgedPlan".into(), UserTypeDef::Record(fields));
    defs
}

fn get_str_field(fields: &BTreeMap<String, Value>, key: &str, default: &str) -> String {
    match fields.get(key) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => default.to_string(),
    }
}

fn collect_workspace_preview(ws: &Option<PathBuf>, policy: &CapabilityPolicy) -> Vec<String> {
    let Some(root) = ws else {
        return Vec::new();
    };
    if !policy.fs_read.iter().any(|r| root.starts_with(r)) {
        return Vec::new();
    }
    match glob_files(root, root, "**/*") {
        Ok(paths) => paths
            .into_iter()
            .take(100)
            .filter_map(|p| {
                p.strip_prefix(root)
                    .ok()
                    .map(|rel| rel.to_string_lossy().into_owned())
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn describe_policy(policy: &CapabilityPolicy) -> Vec<String> {
    let mut out = Vec::new();
    for p in &policy.fs_read {
        out.push(format!("fs.read({})", p.display()));
    }
    for p in &policy.fs_write {
        out.push(format!("fs.write({})", p.display()));
    }
    for h in &policy.http_hosts {
        out.push(format!("http.request(\"{h}\")"));
    }
    for m in &policy.llm_profiles {
        out.push(format!("llm.call(\"{m}\")"));
    }
    for s in &policy.secret_names {
        out.push(format!("secret.use(\"{s}\")"));
    }
    if policy.forge_compile {
        out.push("forge.compile".into());
    }
    if policy.sys_clock {
        out.push("sys.clock".into());
    }
    for ns in &policy.kv_read {
        out.push(format!("kv.read(\"{ns}\")"));
    }
    for ns in &policy.kv_write {
        out.push(format!("kv.write(\"{ns}\")"));
    }
    if policy.macos_notify {
        out.push("macos.notify".into());
    }
    for p in &policy.macos_spotlight {
        out.push(format!("macos.spotlight({})", p.display()));
    }
    for s in &policy.macos_keychain {
        out.push(format!("macos.keychain(\"{s}\")"));
    }
    if policy.macos_clipboard_read {
        out.push("macos.clipboard_read".into());
    }
    if policy.macos_clipboard_write {
        out.push("macos.clipboard_write".into());
    }
    out
}
