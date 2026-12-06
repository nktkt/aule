use crate::deepseek::LlmConfig;
use crate::policy::{canonicalize_root, CapabilityPolicy};
use crate::real_host::RealHost;
use crate::replay::ExecutionTrace;
use crate::txn::TxSummary;
use aule_diag::JsonValue;
use aule_vm::{CompiledModule, Value, Vm};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct WatchConfig {
    pub file: String,
    pub entry: String,
    pub workspace: Option<PathBuf>,
    pub extra_args: Vec<Value>,
    pub policy: CapabilityPolicy,
    pub llm: LlmConfig,
    pub transactional: bool,
    pub state_dir: Option<PathBuf>,
    pub record_dir: Option<PathBuf>,
    pub interval_ms: u64,
    pub on_change_only: bool,
    pub max_ticks: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct WatchTickReport {
    pub tick: usize,
    pub trigger: String,
    pub ok: bool,
    pub value: Option<JsonValue>,
    pub error: Option<JsonValue>,
    pub steps: u64,
    pub tokens: u64,
    pub transactions: Vec<TxSummary>,
    pub trace_path: Option<String>,
}

impl WatchTickReport {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("tick".into(), JsonValue::from(self.tick));
        map.insert("trigger".into(), JsonValue::from(self.trigger.clone()));
        map.insert("ok".into(), JsonValue::Bool(self.ok));
        map.insert("steps".into(), JsonValue::from(self.steps));
        map.insert("tokens".into(), JsonValue::from(self.tokens));
        if let Some(v) = &self.value {
            map.insert("value".into(), v.clone());
        }
        if let Some(e) = &self.error {
            map.insert("error".into(), e.clone());
        }
        map.insert(
            "transactions".into(),
            JsonValue::Array(self.transactions.iter().map(TxSummary::to_json).collect()),
        );
        if let Some(tp) = &self.trace_path {
            map.insert("trace_path".into(), JsonValue::from(tp.clone()));
        }
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone)]
pub struct WatchReport {
    pub ok: bool,
    pub ticks_executed: usize,
    pub ticks_succeeded: usize,
    pub ticks_failed: usize,
    pub ticks: Vec<WatchTickReport>,
}

impl WatchReport {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("ok", JsonValue::Bool(self.ok)),
            ("ticks_executed", JsonValue::from(self.ticks_executed)),
            ("ticks_succeeded", JsonValue::from(self.ticks_succeeded)),
            ("ticks_failed", JsonValue::from(self.ticks_failed)),
            (
                "ticks",
                JsonValue::Array(self.ticks.iter().map(WatchTickReport::to_json).collect()),
            ),
        ])
    }
}

/// Runs an autonomous event-driven / scheduled watch loop over a compiled Aule workflow.
/// Features:
/// - Deterministic workspace snapshot diffing (`on_change_only`)
/// - Anti-self-trigger guard: updates baseline snapshot immediately after APFS commit
/// - Per-tick isolated APFS + KV transactions with automatic rollback on error/ensures failure
pub fn run_watch<F>(
    compiled: &CompiledModule,
    cfg: WatchConfig,
    mut on_tick: F,
) -> Result<WatchReport, String>
where
    F: FnMut(&WatchTickReport),
{
    let func = compiled
        .functions
        .get(&cfg.entry)
        .ok_or_else(|| format!("Watch entry `{}` not found", cfg.entry))?;
    let budget = func.budget.clone();

    let canonical_ws = match &cfg.workspace {
        Some(w) => Some(canonicalize_root(w)?),
        None => None,
    };

    let mut last_snapshot: Option<BTreeMap<String, (u64, u128)>> = None;
    let mut ticks = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut tick_num = 0usize;

    loop {
        if let Some(max) = cfg.max_ticks {
            if tick_num >= max {
                break;
            }
        }

        let trigger = if let Some(ws) = &canonical_ws {
            let current = snapshot_dir(ws)?;
            if cfg.on_change_only {
                match &last_snapshot {
                    None => {
                        last_snapshot = Some(current);
                        "initial".to_string()
                    }
                    Some(prev) if prev == &current => {
                        thread::sleep(Duration::from_millis(cfg.interval_ms.max(50)));
                        continue;
                    }
                    Some(_) => {
                        last_snapshot = Some(current);
                        "fs_change".to_string()
                    }
                }
            } else {
                last_snapshot = Some(current);
                if tick_num == 0 {
                    "initial".to_string()
                } else {
                    "interval".to_string()
                }
            }
        } else if tick_num == 0 {
            "initial".to_string()
        } else {
            "interval".to_string()
        };

        tick_num += 1;

        let mut args = Vec::new();
        if let Some(ws) = &canonical_ws {
            args.push(Value::Path(ws.to_string_lossy().into_owned()));
        }
        args.extend(cfg.extra_args.clone());

        let mut host = RealHost::new_with_state(
            cfg.policy.clone(),
            cfg.transactional,
            cfg.llm.clone(),
            cfg.state_dir.clone(),
        );
        let mut vm = Vm::new(compiled, &mut host, budget.clone());

        let tick_report = match vm.call_entry(&cfg.entry, args.clone()) {
            Ok(run) => {
                let is_err = matches!(run.value, Value::Result(Err(_)));
                let txs = if is_err {
                    host.rollback_transactions()
                } else {
                    host.commit_transactions()?
                };

                // Anti-self-trigger guard: refresh workspace snapshot after our own commit!
                if let Some(ws) = &canonical_ws {
                    if let Ok(post) = snapshot_dir(ws) {
                        last_snapshot = Some(post);
                    }
                }

                let trace_path = if let Some(rdir) = &cfg.record_dir {
                    let _ = fs::create_dir_all(rdir);
                    let tp = rdir.join(format!("tick_{tick_num:04}.trace.json"));
                    let trace = ExecutionTrace {
                        file: cfg.file.clone(),
                        entry: cfg.entry.clone(),
                        args,
                        events: run.journal,
                        final_value: Some(run.value.clone()),
                    };
                    if trace.save(&tp).is_ok() {
                        Some(tp.to_string_lossy().into_owned())
                    } else {
                        None
                    }
                } else {
                    None
                };

                if is_err {
                    failed += 1;
                } else {
                    succeeded += 1;
                }

                WatchTickReport {
                    tick: tick_num,
                    trigger,
                    ok: !is_err,
                    value: Some(run.value.to_diagnostic_json()),
                    error: None,
                    steps: run.usage.steps,
                    tokens: run.usage.tokens,
                    transactions: txs,
                    trace_path,
                }
            }
            Err(diag) => {
                let steps = vm.usage.steps;
                let tokens = vm.usage.tokens;
                drop(vm);
                let rolled = host.rollback_transactions();
                failed += 1;
                WatchTickReport {
                    tick: tick_num,
                    trigger,
                    ok: false,
                    value: None,
                    error: Some(diag.to_json()),
                    steps,
                    tokens,
                    transactions: rolled,
                    trace_path: None,
                }
            }
        };

        on_tick(&tick_report);
        ticks.push(tick_report);

        if let Some(max) = cfg.max_ticks {
            if tick_num >= max {
                break;
            }
        }
        if cfg.interval_ms > 0 {
            thread::sleep(Duration::from_millis(cfg.interval_ms));
        }
    }

    Ok(WatchReport {
        ok: failed == 0,
        ticks_executed: ticks.len(),
        ticks_succeeded: succeeded,
        ticks_failed: failed,
        ticks,
    })
}

pub fn snapshot_dir(root: &Path) -> Result<BTreeMap<String, (u64, u128)>, String> {
    let mut map = BTreeMap::new();
    snapshot_walk(root, root, &mut map)?;
    Ok(map)
}

fn snapshot_walk(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, (u64, u128)>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("watch snapshot read_dir `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if let Some(s) = name.to_str() {
            if s.starts_with(".aule_tx_") || s.starts_with(".aule_bak_") {
                continue;
            }
        }
        let path = entry.path();
        if ft.is_dir() {
            snapshot_walk(root, &path, out)?;
        } else if ft.is_file() {
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.insert(rel, (meta.len(), mtime));
        }
    }
    Ok(())
}
