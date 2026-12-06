use crate::deepseek::{call_deepseek_structured, LlmConfig};
use crate::glob::glob_files;
use crate::http::curl_request;
use crate::kv::TransactionalKvStore;
use crate::macos;
use crate::policy::CapabilityPolicy;
use crate::txn::{TxSummary, WorkspaceTransactions};
use aule_check::{CapScope, UserTypeDef};
use aule_diag::{Diagnostic, ErrorCode, JsonValue, Span};
use aule_vm::{ForgeRequest, HostRuntime, InferRequest, JournalEvent, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct RealHost {
    pub policy: CapabilityPolicy,
    pub tx: WorkspaceTransactions,
    pub kv: TransactionalKvStore,
    pub llm: LlmConfig,
    events: Vec<JournalEvent>,
    seq: u64,
}

impl RealHost {
    pub fn new(policy: CapabilityPolicy, transactional: bool, llm: LlmConfig) -> Self {
        Self::new_with_state(policy, transactional, llm, None)
    }

    pub fn new_with_state(
        policy: CapabilityPolicy,
        transactional: bool,
        llm: LlmConfig,
        state_dir: Option<PathBuf>,
    ) -> Self {
        let kv = match state_dir {
            Some(dir) => TransactionalKvStore::new(dir),
            None => TransactionalKvStore::open_default(),
        };
        Self {
            policy,
            tx: WorkspaceTransactions::new(transactional),
            kv,
            llm,
            events: Vec::new(),
            seq: 0,
        }
    }

    pub fn commit_transactions(&mut self) -> Result<Vec<TxSummary>, String> {
        let fs_summaries = self.tx.commit_all()?;
        self.kv.commit_all()?;
        Ok(fs_summaries)
    }

    pub fn rollback_transactions(&mut self) -> Vec<TxSummary> {
        let _ = self.kv.rollback_all();
        self.tx.rollback_all()
    }

    fn record(&mut self, kind: &str, target: &str, args: &[Value], result: &Value, tokens: u64) {
        self.seq += 1;
        self.events.push(JournalEvent {
            seq: self.seq,
            kind: kind.into(),
            target: target.into(),
            args: args.iter().map(Value::to_diagnostic_json).collect(),
            result: result.to_diagnostic_json(),
            tagged_result: result.to_tagged_json(),
            tokens,
        });
    }
}

impl HostRuntime for RealHost {
    fn call_host(
        &mut self,
        namespace: &str,
        action: &str,
        args: Vec<Value>,
        span: &Span,
    ) -> Result<Value, Diagnostic> {
        let target = format!("{namespace}.{action}");
        let result = match (namespace, action) {
            ("fs", "read") => {
                let raw = expect_path_arg(&args, 0, span)?;
                let logical = self.policy.resolve_read_path(&raw, span)?;
                let physical = self.tx.map_read_path(&logical);
                match fs::read_to_string(&physical) {
                    Ok(content) => Value::Result(Ok(Box::new(Value::String(content)))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(format!(
                        "fs.read `{raw}`: {e}"
                    ))))),
                }
            }
            ("fs", "read_many") => {
                let paths = match args.first() {
                    Some(Value::List(xs)) => xs.clone(),
                    _ => {
                        return Err(Diagnostic::error(
                            ErrorCode::RuntimeError,
                            span.clone(),
                            "`fs.read_many` expects List<Path>",
                        ));
                    }
                };
                let max_bytes: usize = match args.get(1) {
                    Some(Value::Int(n)) if *n > 0 => *n as usize,
                    _ => 1024 * 1024,
                };
                let mut total: usize = 0;
                let mut contents = Vec::with_capacity(paths.len());
                let mut err_msg: Option<String> = None;
                for pval in paths {
                    let raw = match pval {
                        Value::Path(s) | Value::String(s) => s,
                        _ => continue,
                    };
                    let logical = self.policy.resolve_read_path(&raw, span)?;
                    let physical = self.tx.map_read_path(&logical);
                    match fs::read_to_string(&physical) {
                        Ok(text) => {
                            total += text.len();
                            if total > max_bytes {
                                err_msg = Some(format!(
                                    "fs.read_many exceeded max_bytes limit ({total} > {max_bytes})"
                                ));
                                break;
                            }
                            contents.push(Value::String(text));
                        }
                        Err(e) => {
                            err_msg = Some(format!("fs.read_many `{raw}`: {e}"));
                            break;
                        }
                    }
                }
                match err_msg {
                    Some(e) => Value::Result(Err(Box::new(Value::String(e)))),
                    None => Value::Result(Ok(Box::new(Value::List(contents)))),
                }
            }
            ("fs", "glob") => {
                let raw_root = expect_path_arg(&args, 0, span)?;
                let pattern = expect_string_arg(&args, 1, span)?;
                let logical_root = self.policy.resolve_read_path(&raw_root, span)?;
                let physical_root = self.tx.map_read_path(&logical_root);
                match glob_files(&physical_root, &logical_root, &pattern) {
                    Ok(paths) => Value::Result(Ok(Box::new(Value::List(
                        paths
                            .into_iter()
                            .map(|p| Value::Path(p.to_string_lossy().into_owned()))
                            .collect(),
                    )))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("fs", "exists") => {
                let raw = expect_path_arg(&args, 0, span)?;
                let logical = self.policy.resolve_read_path(&raw, span)?;
                let physical = self.tx.map_read_path(&logical);
                Value::Result(Ok(Box::new(Value::Bool(physical.exists()))))
            }
            ("fs", "write") => {
                let raw = expect_path_arg(&args, 0, span)?;
                let content = expect_string_arg(&args, 1, span)?;
                let (root, logical) = self.policy.resolve_write_path(&raw, span)?;
                let physical = self.tx.map_write_path(&root, &logical).map_err(|e| {
                    Diagnostic::error(ErrorCode::RuntimeError, span.clone(), e)
                })?;
                if let Some(parent) = physical.parent() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        let res = Value::Result(Err(Box::new(Value::String(format!(
                            "fs.write mkdir `{raw}`: {e}"
                        )))));
                        self.record("host", &target, &args, &res, 0);
                        return Ok(res);
                    }
                }
                match fs::write(&physical, content.as_bytes()) {
                    Ok(()) => {
                        self.tx.record_write(&root, &logical);
                        Value::Result(Ok(Box::new(Value::Unit)))
                    }
                    Err(e) => Value::Result(Err(Box::new(Value::String(format!(
                        "fs.write `{raw}`: {e}"
                    ))))),
                }
            }
            ("fs", "remove") => {
                let raw = expect_path_arg(&args, 0, span)?;
                let (root, logical) = self.policy.resolve_write_path(&raw, span)?;
                let physical = self.tx.map_write_path(&root, &logical).map_err(|e| {
                    Diagnostic::error(ErrorCode::RuntimeError, span.clone(), e)
                })?;
                match fs::remove_file(&physical) {
                    Ok(()) => {
                        self.tx.record_remove(&root, &logical);
                        Value::Result(Ok(Box::new(Value::Unit)))
                    }
                    Err(e) => Value::Result(Err(Box::new(Value::String(format!(
                        "fs.remove `{raw}`: {e}"
                    ))))),
                }
            }
            ("http", "get") => {
                let url = expect_string_arg(&args, 0, span)?;
                self.policy.check_http_url(&url, span)?;
                let mut hdrs = Vec::new();
                if let Some(Value::Map(m)) = args.get(1) {
                    for (k, v) in m {
                        if let Value::String(vs) = v {
                            hdrs.push((k.clone(), vs.clone()));
                        }
                    }
                }
                match curl_request("GET", &url, &hdrs, None, 30) {
                    Ok(resp) => Value::Result(Ok(Box::new(make_http_response(resp.status, resp.body)))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("http", "get_auth") => {
                let url = expect_string_arg(&args, 0, span)?;
                let header_name = expect_string_arg(&args, 1, span)?;
                let secret_val = match args.get(2) {
                    Some(Value::Secret(s)) => s.clone(),
                    _ => {
                        return Err(Diagnostic::error(
                            ErrorCode::RuntimeError,
                            span.clone(),
                            "`http.get_auth` 3rd argument must be Secret<String>",
                        ));
                    }
                };
                self.policy.check_http_url(&url, span)?;
                let hdrs = vec![(header_name, secret_val)];
                match curl_request("GET", &url, &hdrs, None, 30) {
                    Ok(resp) => Value::Result(Ok(Box::new(make_http_response(resp.status, resp.body)))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("secret", "get") => {
                let name = expect_string_arg(&args, 0, span)?;
                self.policy.check_secret(&name, span)?;
                match std::env::var(&name) {
                    Ok(val) => Value::Result(Ok(Box::new(Value::Secret(val)))),
                    Err(_) => Value::Result(Err(Box::new(Value::String(format!(
                        "Secret environment variable `{name}` is not set"
                    ))))),
                }
            }
            ("sys", "now_ms") => {
                self.policy.check_clock(span)?;
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                Value::Int(ms)
            }
            ("log", "info") => {
                let msg = expect_string_arg(&args, 0, span)?;
                eprintln!("[aule:info] {msg}");
                self.record("log", "log.info", &args, &Value::Unit, 0);
                return Ok(Value::Unit);
            }
            ("kv", "get") => {
                let ns = expect_string_arg(&args, 0, span)?;
                let key = expect_string_arg(&args, 1, span)?;
                self.policy.check_kv_read(&ns, span)?;
                match self.kv.get(&ns, &key) {
                    Ok(opt) => Value::Result(Ok(Box::new(Value::Option(
                        opt.map(|s| Box::new(Value::String(s))),
                    )))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("kv", "set") => {
                let ns = expect_string_arg(&args, 0, span)?;
                let key = expect_string_arg(&args, 1, span)?;
                let val = expect_string_arg(&args, 2, span)?;
                self.policy.check_kv_write(&ns, span)?;
                match self.kv.set(&ns, &key, val) {
                    Ok(()) => Value::Result(Ok(Box::new(Value::Unit))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("kv", "delete") => {
                let ns = expect_string_arg(&args, 0, span)?;
                let key = expect_string_arg(&args, 1, span)?;
                self.policy.check_kv_write(&ns, span)?;
                match self.kv.delete(&ns, &key) {
                    Ok(()) => Value::Result(Ok(Box::new(Value::Unit))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("kv", "keys") => {
                let ns = expect_string_arg(&args, 0, span)?;
                self.policy.check_kv_read(&ns, span)?;
                match self.kv.keys(&ns) {
                    Ok(ks) => Value::Result(Ok(Box::new(Value::List(
                        ks.into_iter().map(Value::String).collect(),
                    )))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("macos", "notify") => {
                let title = expect_string_arg(&args, 0, span)?;
                let body = expect_string_arg(&args, 1, span)?;
                self.policy.check_macos_notify(span)?;
                match macos::send_notification(&title, &body) {
                    Ok(()) => Value::Result(Ok(Box::new(Value::Unit))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("macos", "spotlight") => {
                let raw_root = expect_path_arg(&args, 0, span)?;
                let query = expect_string_arg(&args, 1, span)?;
                let canon = self.policy.resolve_spotlight_root(&raw_root, span)?;
                match macos::spotlight_search(&canon, &query) {
                    Ok(paths) => Value::Result(Ok(Box::new(Value::List(
                        paths
                            .into_iter()
                            .map(|p| Value::Path(p.to_string_lossy().into_owned()))
                            .collect(),
                    )))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("macos", "keychain_get") => {
                let service = expect_string_arg(&args, 0, span)?;
                let account = expect_string_arg(&args, 1, span)?;
                self.policy.check_macos_keychain(&service, span)?;
                match macos::keychain_get(&service, &account) {
                    Ok(secret) => Value::Result(Ok(Box::new(Value::Secret(secret)))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("macos", "clipboard_read") => {
                self.policy.check_macos_clipboard_read(span)?;
                match macos::clipboard_read() {
                    Ok(text) => Value::Result(Ok(Box::new(Value::String(text)))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            ("macos", "clipboard_write") => {
                let text = expect_string_arg(&args, 0, span)?;
                self.policy.check_macos_clipboard_write(span)?;
                match macos::clipboard_write(&text) {
                    Ok(()) => Value::Result(Ok(Box::new(Value::Unit))),
                    Err(e) => Value::Result(Err(Box::new(Value::String(e)))),
                }
            }
            _ => {
                return Err(Diagnostic::error(
                    ErrorCode::RuntimeError,
                    span.clone(),
                    format!("Unsupported host call `{namespace}.{action}`"),
                ));
            }
        };

        self.record("host", &target, &args, &result, 0);
        Ok(result)
    }

    fn infer(
        &mut self,
        req: InferRequest,
        type_defs: &BTreeMap<String, UserTypeDef>,
        span: &Span,
    ) -> Result<(Value, u64), Diagnostic> {
        self.policy.check_llm_profile(&req.model, span)?;
        let (val, tokens) = call_deepseek_structured(&self.llm, &req, type_defs).map_err(|e| {
            Diagnostic::error(ErrorCode::RuntimeError, span.clone(), e)
        })?;
        self.record(
            "infer",
            &format!("llm.call({})", req.model),
            &[Value::String(req.model.clone())],
            &val,
            tokens,
        );
        Ok((val, tokens))
    }

    fn forge(&mut self, req: ForgeRequest, span: &Span) -> Result<Value, Diagnostic> {
        self.policy.check_forge(span)?;
        let file = format!("<forged:{}>.aule", req.name);
        let name_arg = [Value::String(req.name.clone())];

        let (module, mut diags) = aule_syntax::parse_module(&file, &req.source);
        if diags.has_errors() {
            let err_json = diags.to_json().to_compact_string();
            let res = Value::Result(Err(Box::new(Value::String(err_json))));
            self.record("forge", &req.name, &name_arg, &res, 0);
            return Ok(res);
        }
        let (checked, check_diags) = aule_check::check_module(&module);
        diags.extend(check_diags.items);
        if diags.has_errors() {
            let err_json = diags.to_json().to_compact_string();
            let res = Value::Result(Err(Box::new(Value::String(err_json))));
            self.record("forge", &req.name, &name_arg, &res, 0);
            return Ok(res);
        }

        // Double-lock capability check against granted subset
        for sig in checked.fn_sigs.values() {
            for needed in &sig.requires {
                let allowed = req.grant_caps.iter().any(|g| {
                    g.subsumes(needed)
                        || (g.namespace == needed.namespace
                            && g.action == needed.action
                            && matches!(needed.scope, CapScope::Param(_)))
                });
                if !allowed {
                    let diag = Diagnostic::error(
                        ErrorCode::CapEscalation,
                        span.clone(),
                        format!(
                            "Forged module `{}` function `{}` requires `{needed}`, which exceeds granted capabilities",
                            req.name, sig.name
                        ),
                    );
                    let err_json = JsonValue::Array(vec![diag.to_json()]).to_compact_string();
                    let res = Value::Result(Err(Box::new(Value::String(err_json))));
                    self.record("forge", &req.name, &name_arg, &res, 0);
                    return Ok(res);
                }
            }
        }

        let compiled = aule_vm::compile_module(&checked);
        let test_report = aule_vm::run_tests(&compiled);
        if req.require_tests && (test_report.total == 0 || !test_report.ok) {
            let err_json = test_report.to_json().to_compact_string();
            let res = Value::Result(Err(Box::new(Value::String(err_json))));
            self.record("forge", &req.name, &name_arg, &res, 0);
            return Ok(res);
        }

        let mut fields = BTreeMap::new();
        fields.insert("name".into(), Value::String(req.name.clone()));
        fields.insert("passed_tests".into(), Value::Int(test_report.passed as i64));
        fields.insert(
            "capabilities".into(),
            Value::List(
                req.grant_caps
                    .into_iter()
                    .map(|c| Value::String(c.to_string()))
                    .collect(),
            ),
        );
        let artifact = Value::Record {
            type_name: "ForgeArtifact".into(),
            fields,
        };
        let res = Value::Result(Ok(Box::new(artifact)));
        self.record("forge", &req.name, &name_arg, &res, 0);
        Ok(res)
    }

    fn journal(&self) -> &[JournalEvent] {
        &self.events
    }
}

fn expect_path_arg(args: &[Value], idx: usize, span: &Span) -> Result<String, Diagnostic> {
    match args.get(idx) {
        Some(Value::Path(s)) | Some(Value::String(s)) => Ok(s.clone()),
        other => Err(Diagnostic::error(
            ErrorCode::RuntimeError,
            span.clone(),
            format!("Expected Path argument at index {idx}, got {other:?}"),
        )),
    }
}

fn expect_string_arg(args: &[Value], idx: usize, span: &Span) -> Result<String, Diagnostic> {
    match args.get(idx) {
        Some(Value::String(s)) => Ok(s.clone()),
        other => Err(Diagnostic::error(
            ErrorCode::RuntimeError,
            span.clone(),
            format!("Expected String argument at index {idx}, got {other:?}"),
        )),
    }
}

fn make_http_response(status: i64, body: String) -> Value {
    let mut fields = BTreeMap::new();
    fields.insert("status".into(), Value::Int(status));
    fields.insert("body".into(), Value::String(body));
    Value::Record {
        type_name: "HttpResponse".into(),
        fields,
    }
}
