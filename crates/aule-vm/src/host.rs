use crate::value::Value;
use aule_check::{CapScope, CapSpec, Type, UserTypeDef};
use aule_diag::{Diagnostic, ErrorCode, JsonValue, Span};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct InferRequest {
    pub model: String,
    pub system: Option<String>,
    pub prompt: String,
    pub input: JsonValue,
    pub output_type: Type,
    pub output_schema: JsonValue,
    pub retries: i64,
}

#[derive(Debug, Clone)]
pub struct ForgeRequest {
    pub name: String,
    pub source: String,
    pub grant_caps: Vec<CapSpec>,
    pub require_tests: bool,
}

#[derive(Debug, Clone)]
pub struct JournalEvent {
    pub seq: u64,
    pub kind: String,
    pub target: String,
    pub args: Vec<JsonValue>,
    pub result: JsonValue,
    pub tagged_result: JsonValue,
    pub tokens: u64,
}

impl JournalEvent {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("seq", JsonValue::from(self.seq)),
            ("kind", JsonValue::from(self.kind.clone())),
            ("target", JsonValue::from(self.target.clone())),
            ("args", JsonValue::Array(self.args.clone())),
            ("result", self.result.clone()),
            ("tagged_result", self.tagged_result.clone()),
            ("tokens", JsonValue::from(self.tokens)),
        ])
    }

    pub fn from_json(j: &JsonValue) -> std::result::Result<Self, String> {
        Ok(Self {
            seq: j.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
            kind: j
                .get("kind")
                .and_then(|v| v.as_str())
                .ok_or("journal event missing `kind`")?
                .to_string(),
            target: j
                .get("target")
                .and_then(|v| v.as_str())
                .ok_or("journal event missing `target`")?
                .to_string(),
            args: j
                .get("args")
                .and_then(|v| v.as_array())
                .map(|s| s.to_vec())
                .unwrap_or_default(),
            result: j.get("result").cloned().unwrap_or(JsonValue::Null),
            tagged_result: j
                .get("tagged_result")
                .cloned()
                .ok_or("journal event missing `tagged_result`")?,
            tokens: j.get("tokens").and_then(|v| v.as_u64()).unwrap_or(0),
        })
    }
}

pub trait HostRuntime {
    fn call_host(
        &mut self,
        namespace: &str,
        action: &str,
        args: Vec<Value>,
        span: &Span,
    ) -> std::result::Result<Value, Diagnostic>;

    fn infer(
        &mut self,
        req: InferRequest,
        type_defs: &BTreeMap<String, UserTypeDef>,
        span: &Span,
    ) -> std::result::Result<(Value, u64), Diagnostic>;

    fn forge(
        &mut self,
        req: ForgeRequest,
        span: &Span,
    ) -> std::result::Result<Value, Diagnostic>;

    fn register_mock(
        &mut self,
        _namespace: String,
        _action: String,
        _args: Vec<Value>,
        _response: Value,
    ) {
    }

    fn journal(&self) -> &[JournalEvent];
}

#[derive(Debug, Clone)]
struct MockRule {
    namespace: String,
    action: String,
    args: Vec<Value>,
    response: Value,
}

/// Deterministic offline host used by `aule test` and dry verification.
#[derive(Debug, Default)]
pub struct MockHost {
    rules: Vec<MockRule>,
    events: Vec<JournalEvent>,
    seq: u64,
}

impl MockHost {
    pub fn new() -> Self {
        Self::default()
    }

    fn record(&mut self, kind: &str, target: &str, args: &[Value], result: &Value) {
        self.seq += 1;
        self.events.push(JournalEvent {
            seq: self.seq,
            kind: kind.into(),
            target: target.into(),
            args: args.iter().map(Value::to_diagnostic_json).collect(),
            result: result.to_diagnostic_json(),
            tagged_result: result.to_tagged_json(),
            tokens: if kind == "infer" { 100 } else { 0 },
        });
    }

    fn find_mock(&self, namespace: &str, action: &str, args: &[Value]) -> Option<Value> {
        for rule in self.rules.iter().rev() {
            if rule.namespace == namespace && rule.action == action && args_match(&rule.args, args) {
                return Some(rule.response.clone());
            }
        }
        for rule in self.rules.iter().rev() {
            if rule.namespace == namespace && rule.action == action && rule.args.is_empty() {
                return Some(rule.response.clone());
            }
        }
        None
    }
}

fn args_match(rule_args: &[Value], actual: &[Value]) -> bool {
    if rule_args.len() != actual.len() {
        return false;
    }
    rule_args.iter().zip(actual.iter()).all(|(r, a)| match (r, a) {
        (Value::String(rs), Value::Path(ap)) | (Value::Path(rs), Value::String(ap)) => rs == ap,
        _ => r == a,
    })
}

impl HostRuntime for MockHost {
    fn call_host(
        &mut self,
        namespace: &str,
        action: &str,
        args: Vec<Value>,
        span: &Span,
    ) -> std::result::Result<Value, Diagnostic> {
        if namespace == "log" && action == "info" {
            self.record("log", "log.info", &args, &Value::Unit);
            return Ok(Value::Unit);
        }
        if let Some(resp) = self.find_mock(namespace, action, &args) {
            self.record("host", &format!("{namespace}.{action}"), &args, &resp);
            return Ok(resp);
        }
        let existing_same: Vec<String> = self
            .rules
            .iter()
            .filter(|r| r.namespace == namespace && r.action == action)
            .map(|r| format!("{namespace}.{action}({:?})", r.args))
            .collect();
        let mut diag = Diagnostic::error(
            ErrorCode::MockMissing,
            span.clone(),
            format!("No mock registered for `{namespace}.{action}` with args {args:?}"),
        )
        .with_hint(format!(
            "Match exact args or use a wildcard mock with empty parens: `mock {namespace}.{action}() => Ok(...);`."
        ));
        if !existing_same.is_empty() {
            diag = diag.with_available(existing_same);
        }
        Err(diag)
    }

    fn infer(
        &mut self,
        req: InferRequest,
        _type_defs: &BTreeMap<String, UserTypeDef>,
        span: &Span,
    ) -> std::result::Result<(Value, u64), Diagnostic> {
        let model_arg = vec![Value::String(req.model.clone())];
        if let Some(resp) = self.find_mock("llm", "call", &model_arg) {
            self.record("infer", &format!("llm.call({})", req.model), &model_arg, &resp);
            return Ok((resp, 100));
        }
        Err(Diagnostic::error(
            ErrorCode::MockMissing,
            span.clone(),
            format!("No mock registered for `llm.call({:?})`", req.model),
        )
        .with_hint(format!(
            "Add `mock llm.call({:?}) => Ok(...);` inside your `test` block.",
            req.model
        )))
    }

    fn forge(
        &mut self,
        req: ForgeRequest,
        span: &Span,
    ) -> std::result::Result<Value, Diagnostic> {
        let name_arg = vec![Value::String(req.name.clone())];
        if let Some(resp) = self.find_mock("forge", "compile", &name_arg) {
            self.record("forge", &format!("forge.compile({})", req.name), &name_arg, &resp);
            return Ok(resp);
        }

        let file = format!("<forged:{}>.aule", req.name);
        let (module, mut diags) = aule_syntax::parse_module(&file, &req.source);
        if diags.has_errors() {
            let err_json = diags.to_json().to_compact_string();
            let res = Value::Result(Err(Box::new(Value::String(err_json))));
            self.record("forge", &req.name, &name_arg, &res);
            return Ok(res);
        }
        let (checked, check_diags) = aule_check::check_module(&module);
        diags.extend(check_diags.items);
        if diags.has_errors() {
            let err_json = diags.to_json().to_compact_string();
            let res = Value::Result(Err(Box::new(Value::String(err_json))));
            self.record("forge", &req.name, &name_arg, &res);
            return Ok(res);
        }

        // Double-Lock Capability Isolation: child module must not demand capabilities beyond `grant`.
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
                    )
                    .with_expected(needed.to_string())
                    .with_available(req.grant_caps.iter().map(|c| c.to_string()).collect());
                    let err_json = JsonValue::Array(vec![diag.to_json()]).to_compact_string();
                    let res = Value::Result(Err(Box::new(Value::String(err_json))));
                    self.record("forge", &req.name, &name_arg, &res);
                    return Ok(res);
                }
            }
        }

        let compiled = crate::bytecode::compile_module(&checked);
        let test_report = crate::vm::run_tests(&compiled);
        if req.require_tests && (test_report.total == 0 || !test_report.ok) {
            let err_json = test_report.to_json().to_compact_string();
            let res = Value::Result(Err(Box::new(Value::String(err_json))));
            self.record("forge", &req.name, &name_arg, &res);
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
        self.record("forge", &req.name, &name_arg, &res);
        Ok(res)
    }

    fn register_mock(
        &mut self,
        namespace: String,
        action: String,
        args: Vec<Value>,
        response: Value,
    ) {
        self.rules.push(MockRule {
            namespace,
            action,
            args,
            response,
        });
    }

    fn journal(&self) -> &[JournalEvent] {
        &self.events
    }
}
