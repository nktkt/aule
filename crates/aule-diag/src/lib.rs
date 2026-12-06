pub mod json;

pub use json::{parse_json, JsonValue};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub fn new(file: impl Into<String>, start: usize, end: usize, line: usize, col: usize) -> Self {
        Self {
            file: file.into(),
            start,
            end,
            line,
            col,
        }
    }

    pub fn synthetic(file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            start: 0,
            end: 0,
            line: 1,
            col: 1,
        }
    }

    pub fn merge(&self, other: &Span) -> Span {
        Span {
            file: self.file.clone(),
            start: self.start.min(other.start),
            end: self.end.max(other.end),
            line: self.line.min(other.line),
            col: if self.line <= other.line {
                self.col
            } else {
                other.col
            },
        }
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("file", JsonValue::from(self.file.clone())),
            ("start", JsonValue::from(self.start)),
            ("end", JsonValue::from(self.end)),
            ("line", JsonValue::from(self.line)),
            ("col", JsonValue::from(self.col)),
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    Lex,
    Parse,
    TypeMismatch,
    UnknownIdent,
    DuplicateDecl,
    EffectViolation,
    CapMissing,
    CapEscalation,
    SecretLeak,
    MatchNonExhaustive,
    Mutability,
    BudgetRequired,
    BudgetInvalid,
    LoopBound,
    InvalidReturn,
    RuntimeBudget,
    RuntimeError,
    AssertFailed,
    EnsuresFailed,
    MockMissing,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ErrorCode::Lex => "E_LEX",
            ErrorCode::Parse => "E_PARSE",
            ErrorCode::TypeMismatch => "E_TYPE_MISMATCH",
            ErrorCode::UnknownIdent => "E_UNKNOWN_IDENT",
            ErrorCode::DuplicateDecl => "E_DUPLICATE_DECL",
            ErrorCode::EffectViolation => "E_EFFECT_VIOLATION",
            ErrorCode::CapMissing => "E_CAP_MISSING",
            ErrorCode::CapEscalation => "E_CAP_ESCALATION",
            ErrorCode::SecretLeak => "E_SECRET_LEAK",
            ErrorCode::MatchNonExhaustive => "E_MATCH_NON_EXHAUSTIVE",
            ErrorCode::Mutability => "E_MUTABILITY",
            ErrorCode::BudgetRequired => "E_BUDGET_REQUIRED",
            ErrorCode::BudgetInvalid => "E_BUDGET_INVALID",
            ErrorCode::LoopBound => "E_LOOP_BOUND",
            ErrorCode::InvalidReturn => "E_INVALID_RETURN",
            ErrorCode::RuntimeBudget => "E_RUNTIME_BUDGET",
            ErrorCode::RuntimeError => "E_RUNTIME_ERROR",
            ErrorCode::AssertFailed => "E_ASSERT_FAILED",
            ErrorCode::EnsuresFailed => "E_ENSURES_FAILED",
            ErrorCode::MockMissing => "E_MOCK_MISSING",
        };
        write!(f, "{s}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: ErrorCode,
    pub severity: Severity,
    pub span: Span,
    pub message: String,
    pub expected: Option<String>,
    pub found: Option<String>,
    pub available: Option<Vec<String>>,
    pub hint: Option<String>,
}

impl Diagnostic {
    pub fn error(code: ErrorCode, span: Span, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: Severity::Error,
            span,
            message: message.into(),
            expected: None,
            found: None,
            available: None,
            hint: None,
        }
    }

    pub fn warning(code: ErrorCode, span: Span, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: Severity::Warning,
            span,
            message: message.into(),
            expected: None,
            found: None,
            available: None,
            hint: None,
        }
    }

    pub fn with_expected(mut self, expected: impl Into<String>) -> Self {
        self.expected = Some(expected.into());
        self
    }

    pub fn with_found(mut self, found: impl Into<String>) -> Self {
        self.found = Some(found.into());
        self
    }

    pub fn with_available(mut self, available: Vec<String>) -> Self {
        self.available = Some(available);
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("code".into(), JsonValue::from(self.code.to_string()));
        map.insert("severity".into(), JsonValue::from(self.severity.as_str()));
        map.insert("span".into(), self.span.to_json());
        map.insert("message".into(), JsonValue::from(self.message.clone()));
        if let Some(exp) = &self.expected {
            map.insert("expected".into(), JsonValue::from(exp.clone()));
        }
        if let Some(fnd) = &self.found {
            map.insert("found".into(), JsonValue::from(fnd.clone()));
        }
        if let Some(avail) = &self.available {
            map.insert(
                "available".into(),
                JsonValue::Array(avail.iter().cloned().map(JsonValue::from).collect()),
            );
        }
        if let Some(hint) = &self.hint {
            map.insert("hint".into(), JsonValue::from(hint.clone()));
        }
        JsonValue::Object(map)
    }

    pub fn format_pretty(&self) -> String {
        let level = self.severity.as_str();
        let mut out = format!(
            "{level}[{}]: {}\n  --> {}:{}:{}",
            self.code, self.message, self.span.file, self.span.line, self.span.col
        );
        if let Some(exp) = &self.expected {
            out.push_str(&format!("\n  expected: {exp}"));
        }
        if let Some(fnd) = &self.found {
            out.push_str(&format!("\n  found:    {fnd}"));
        }
        if let Some(avail) = &self.available {
            out.push_str(&format!("\n  available: [{}]", avail.join(", ")));
        }
        if let Some(hint) = &self.hint {
            out.push_str(&format!("\n  hint: {hint}"));
        }
        out
    }
}

#[derive(Debug, Default, Clone)]
pub struct DiagnosticBag {
    pub items: Vec<Diagnostic>,
}

impl DiagnosticBag {
    pub fn new() -> Self {
        Self { items: Vec::new() }
    }

    pub fn push(&mut self, diag: Diagnostic) {
        self.items.push(diag);
    }

    pub fn extend(&mut self, other: impl IntoIterator<Item = Diagnostic>) {
        self.items.extend(other);
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.items.iter().filter(|d| d.severity == Severity::Error)
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.items.iter().map(Diagnostic::to_json).collect())
    }
}

#[derive(Debug, Clone)]
pub struct CheckReport {
    pub ok: bool,
    pub file: String,
    pub diagnostics: Vec<Diagnostic>,
}

impl CheckReport {
    pub fn from_bag(file: impl Into<String>, bag: DiagnosticBag) -> Self {
        let ok = !bag.has_errors();
        Self {
            ok,
            file: file.into(),
            diagnostics: bag.items,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("ok", JsonValue::from(self.ok)),
            ("file", JsonValue::from(self.file.clone())),
            (
                "diagnostics",
                JsonValue::Array(self.diagnostics.iter().map(Diagnostic::to_json).collect()),
            ),
        ])
    }
}
