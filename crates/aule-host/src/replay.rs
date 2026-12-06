use aule_check::UserTypeDef;
use aule_diag::{parse_json, Diagnostic, ErrorCode, JsonValue, Span};
use aule_vm::{ForgeRequest, HostRuntime, InferRequest, JournalEvent, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ExecutionTrace {
    pub file: String,
    pub entry: String,
    pub args: Vec<Value>,
    pub events: Vec<JournalEvent>,
    pub final_value: Option<Value>,
}

impl ExecutionTrace {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("version".into(), JsonValue::from("aule-trace/0.1"));
        map.insert("file".into(), JsonValue::from(self.file.clone()));
        map.insert("entry".into(), JsonValue::from(self.entry.clone()));
        map.insert(
            "args".into(),
            JsonValue::Array(self.args.iter().map(Value::to_tagged_json).collect()),
        );
        map.insert(
            "events".into(),
            JsonValue::Array(self.events.iter().map(JournalEvent::to_json).collect()),
        );
        if let Some(v) = &self.final_value {
            map.insert("final_value".into(), v.to_tagged_json());
        }
        JsonValue::Object(map)
    }

    pub fn from_json(j: &JsonValue) -> Result<Self, String> {
        let file = j
            .get("file")
            .and_then(|v| v.as_str())
            .ok_or("trace missing `file`")?
            .to_string();
        let entry = j
            .get("entry")
            .and_then(|v| v.as_str())
            .ok_or("trace missing `entry`")?
            .to_string();
        let args_arr = j
            .get("args")
            .and_then(|v| v.as_array())
            .ok_or("trace missing `args`")?;
        let mut args = Vec::with_capacity(args_arr.len());
        for a in args_arr {
            args.push(Value::from_tagged_json(a)?);
        }
        let ev_arr = j
            .get("events")
            .and_then(|v| v.as_array())
            .ok_or("trace missing `events`")?;
        let mut events = Vec::with_capacity(ev_arr.len());
        for ev in ev_arr {
            events.push(JournalEvent::from_json(ev)?);
        }
        let final_value = match j.get("final_value") {
            Some(v) if !v.is_null() => Some(Value::from_tagged_json(v)?),
            _ => None,
        };
        Ok(Self {
            file,
            entry,
            args,
            events,
            final_value,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        fs::write(path, self.to_json().to_pretty_string())
            .map_err(|e| format!("Failed to write trace `{}`: {e}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Failed to read trace `{}`: {e}", path.display()))?;
        let j = parse_json(&raw)?;
        Self::from_json(&j)
    }
}

/// Deterministic offline host that replays previously recorded external I/O,
/// `infer` responses, and `forge` results without touching the filesystem or network.
pub struct ReplayHost {
    recorded: Vec<JournalEvent>,
    cursor: usize,
    replayed: Vec<JournalEvent>,
}

impl ReplayHost {
    pub fn new(events: Vec<JournalEvent>) -> Self {
        Self {
            recorded: events,
            cursor: 0,
            replayed: Vec::new(),
        }
    }

    pub fn remaining_events(&self) -> usize {
        self.recorded.len().saturating_sub(self.cursor)
    }

    fn consume_event(
        &mut self,
        expected_kind: &str,
        expected_target: &str,
        span: &Span,
    ) -> Result<(Value, u64), Diagnostic> {
        let Some(ev) = self.recorded.get(self.cursor).cloned() else {
            return Err(Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!(
                    "Replay diverged: unexpected `{expected_kind}` call to `{expected_target}` after trace ended (at event #{})",
                    self.cursor + 1
                ),
            )
            .with_hint("The module performed more external calls than recorded in the trace."));
        };
        if ev.kind != expected_kind || ev.target != expected_target {
            return Err(Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!(
                    "Replay diverged at event #{}: expected `{}:{}` but module called `{expected_kind}:{expected_target}`",
                    ev.seq, ev.kind, ev.target
                ),
            )
            .with_expected(format!("{}:{}", ev.kind, ev.target))
            .with_found(format!("{expected_kind}:{expected_target}")));
        }
        self.cursor += 1;
        let val = Value::from_tagged_json(&ev.tagged_result).map_err(|e| {
            Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!("Failed to decode recorded value at event #{}: {e}", ev.seq),
            )
        })?;
        let tokens = ev.tokens;
        self.replayed.push(ev);
        Ok((val, tokens))
    }
}

impl HostRuntime for ReplayHost {
    fn call_host(
        &mut self,
        namespace: &str,
        action: &str,
        _args: Vec<Value>,
        span: &Span,
    ) -> Result<Value, Diagnostic> {
        let kind = if namespace == "log" { "log" } else { "host" };
        let target = format!("{namespace}.{action}");
        let (val, _) = self.consume_event(kind, &target, span)?;
        Ok(val)
    }

    fn infer(
        &mut self,
        req: InferRequest,
        _type_defs: &BTreeMap<String, UserTypeDef>,
        span: &Span,
    ) -> Result<(Value, u64), Diagnostic> {
        let target = format!("llm.call({})", req.model);
        self.consume_event("infer", &target, span)
    }

    fn forge(&mut self, req: ForgeRequest, span: &Span) -> Result<Value, Diagnostic> {
        let (val, _) = self.consume_event("forge", &req.name, span)?;
        Ok(val)
    }

    fn journal(&self) -> &[JournalEvent] {
        &self.replayed
    }
}
