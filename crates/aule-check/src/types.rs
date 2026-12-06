use aule_diag::JsonValue;
use aule_syntax::{CapExpr, ExprKind, FnKind, TypeExpr};
use std::collections::{BTreeMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Int,
    Float,
    Bool,
    String,
    Bytes,
    Path,
    Duration,
    Unit,
    SecretString,
    List(Box<Type>),
    Map(Box<Type>),
    Option(Box<Type>),
    Result(Box<Type>, Box<Type>),
    Named(String),
    Unknown,
    Error,
}

impl Type {
    pub fn from_ast(
        ty: &TypeExpr,
        defs: &BTreeMap<String, UserTypeDef>,
    ) -> std::result::Result<Type, String> {
        match ty.name.as_str() {
            "Int" => expect_arity(ty, 0, Type::Int),
            "Float" => expect_arity(ty, 0, Type::Float),
            "Bool" => expect_arity(ty, 0, Type::Bool),
            "String" => expect_arity(ty, 0, Type::String),
            "Bytes" => expect_arity(ty, 0, Type::Bytes),
            "Path" => expect_arity(ty, 0, Type::Path),
            "Duration" => expect_arity(ty, 0, Type::Duration),
            "Unit" => expect_arity(ty, 0, Type::Unit),
            "Secret" => {
                if ty.args.len() != 1 {
                    return Err(format!(
                        "`Secret` expects 1 type argument (`Secret<String>`), found {}",
                        ty.args.len()
                    ));
                }
                let inner = Type::from_ast(&ty.args[0], defs)?;
                if inner != Type::String {
                    return Err(format!(
                        "v0.1 only supports `Secret<String>`, found `Secret<{inner}>`"
                    ));
                }
                Ok(Type::SecretString)
            }
            "List" => {
                if ty.args.len() != 1 {
                    return Err(format!(
                        "`List` expects 1 type argument, found {}",
                        ty.args.len()
                    ));
                }
                Ok(Type::List(Box::new(Type::from_ast(&ty.args[0], defs)?)))
            }
            "Map" => {
                if ty.args.len() != 2 {
                    return Err(format!(
                        "`Map` expects 2 type arguments (`Map<String, V>`), found {}",
                        ty.args.len()
                    ));
                }
                let k = Type::from_ast(&ty.args[0], defs)?;
                if k != Type::String {
                    return Err(format!(
                        "`Map` key type must be `String` in v0.1, found `{k}`"
                    ));
                }
                let v = Type::from_ast(&ty.args[1], defs)?;
                Ok(Type::Map(Box::new(v)))
            }
            "Option" => {
                if ty.args.len() != 1 {
                    return Err(format!(
                        "`Option` expects 1 type argument, found {}",
                        ty.args.len()
                    ));
                }
                Ok(Type::Option(Box::new(Type::from_ast(&ty.args[0], defs)?)))
            }
            "Result" => {
                if ty.args.len() != 2 {
                    return Err(format!(
                        "`Result` expects 2 type arguments, found {}",
                        ty.args.len()
                    ));
                }
                Ok(Type::Result(
                    Box::new(Type::from_ast(&ty.args[0], defs)?),
                    Box::new(Type::from_ast(&ty.args[1], defs)?),
                ))
            }
            other => {
                if !ty.args.is_empty() {
                    return Err(format!(
                        "User-defined type `{other}` does not accept type arguments in v0.1"
                    ));
                }
                if defs.contains_key(other) {
                    Ok(Type::Named(other.to_string()))
                } else {
                    Err(format!("Unknown type `{other}`"))
                }
            }
        }
    }

    pub fn is_compatible(&self, other: &Type) -> bool {
        if matches!(self, Type::Error | Type::Unknown)
            || matches!(other, Type::Error | Type::Unknown)
        {
            return true;
        }
        match (self, other) {
            (Type::List(a), Type::List(b)) => a.is_compatible(b),
            (Type::Map(a), Type::Map(b)) => a.is_compatible(b),
            (Type::Option(a), Type::Option(b)) => a.is_compatible(b),
            (Type::Result(a1, a2), Type::Result(b1, b2)) => {
                a1.is_compatible(b1) && a2.is_compatible(b2)
            }
            _ => self == other,
        }
    }

    pub fn unify(&self, other: &Type) -> Type {
        match (self, other) {
            (Type::Error, _) | (_, Type::Error) => Type::Error,
            (Type::Unknown, t) | (t, Type::Unknown) => t.clone(),
            (Type::List(a), Type::List(b)) => Type::List(Box::new(a.unify(b))),
            (Type::Map(a), Type::Map(b)) => Type::Map(Box::new(a.unify(b))),
            (Type::Option(a), Type::Option(b)) => Type::Option(Box::new(a.unify(b))),
            (Type::Result(a1, a2), Type::Result(b1, b2)) => {
                Type::Result(Box::new(a1.unify(b1)), Box::new(a2.unify(b2)))
            }
            _ => self.clone(),
        }
    }

    pub fn contains_secret(&self, defs: &BTreeMap<String, UserTypeDef>) -> bool {
        let mut visited = HashSet::new();
        self.contains_secret_inner(defs, &mut visited)
    }

    fn contains_secret_inner(
        &self,
        defs: &BTreeMap<String, UserTypeDef>,
        visited: &mut HashSet<String>,
    ) -> bool {
        match self {
            Type::SecretString => true,
            Type::List(t) | Type::Map(t) | Type::Option(t) => {
                t.contains_secret_inner(defs, visited)
            }
            Type::Result(ok, err) => {
                ok.contains_secret_inner(defs, visited) || err.contains_secret_inner(defs, visited)
            }
            Type::Named(name) => {
                if !visited.insert(name.clone()) {
                    return false;
                }
                match defs.get(name) {
                    Some(UserTypeDef::Record(fields)) => fields
                        .values()
                        .any(|t| t.contains_secret_inner(defs, visited)),
                    Some(UserTypeDef::Enum(variants)) => variants
                        .values()
                        .flatten()
                        .any(|t| t.contains_secret_inner(defs, visited)),
                    None => false,
                }
            }
            _ => false,
        }
    }

    pub fn to_json_schema(&self, defs: &BTreeMap<String, UserTypeDef>) -> JsonValue {
        let mut visited = HashSet::new();
        self.to_json_schema_inner(defs, &mut visited)
    }

    fn to_json_schema_inner(
        &self,
        defs: &BTreeMap<String, UserTypeDef>,
        visited: &mut HashSet<String>,
    ) -> JsonValue {
        match self {
            Type::Int => JsonValue::object([("type", JsonValue::from("integer"))]),
            Type::Float => JsonValue::object([("type", JsonValue::from("number"))]),
            Type::Bool => JsonValue::object([("type", JsonValue::from("boolean"))]),
            Type::String | Type::Path => JsonValue::object([("type", JsonValue::from("string"))]),
            Type::Duration => JsonValue::object([
                ("type", JsonValue::from("integer")),
                ("description", JsonValue::from("milliseconds")),
            ]),
            Type::Bytes => JsonValue::object([
                ("type", JsonValue::from("string")),
                ("contentEncoding", JsonValue::from("base64")),
            ]),
            Type::Unit => JsonValue::object([("type", JsonValue::from("null"))]),
            Type::SecretString => JsonValue::object([("not", JsonValue::Object(BTreeMap::new()))]),
            Type::List(inner) => JsonValue::object([
                ("type", JsonValue::from("array")),
                ("items", inner.to_json_schema_inner(defs, visited)),
            ]),
            Type::Map(val) => JsonValue::object([
                ("type", JsonValue::from("object")),
                ("additionalProperties", val.to_json_schema_inner(defs, visited)),
            ]),
            Type::Option(inner) => JsonValue::object([(
                "anyOf",
                JsonValue::Array(vec![
                    inner.to_json_schema_inner(defs, visited),
                    JsonValue::object([("type", JsonValue::from("null"))]),
                ]),
            )]),
            Type::Result(ok, err) => JsonValue::object([(
                "oneOf",
                JsonValue::Array(vec![
                    JsonValue::object([
                        ("type", JsonValue::from("object")),
                        (
                            "properties",
                            JsonValue::object([("Ok", ok.to_json_schema_inner(defs, visited))]),
                        ),
                        ("required", JsonValue::Array(vec![JsonValue::from("Ok")])),
                        ("additionalProperties", JsonValue::Bool(false)),
                    ]),
                    JsonValue::object([
                        ("type", JsonValue::from("object")),
                        (
                            "properties",
                            JsonValue::object([("Err", err.to_json_schema_inner(defs, visited))]),
                        ),
                        ("required", JsonValue::Array(vec![JsonValue::from("Err")])),
                        ("additionalProperties", JsonValue::Bool(false)),
                    ]),
                ]),
            )]),
            Type::Named(name) => {
                if !visited.insert(name.clone()) {
                    return JsonValue::object([("$ref", JsonValue::from(format!("#/defs/{name}")))]);
                }
                let schema = match defs.get(name) {
                    Some(UserTypeDef::Record(fields)) => {
                        let mut props = BTreeMap::new();
                        let mut req = Vec::new();
                        for (k, v) in fields {
                            props.insert(k.clone(), v.to_json_schema_inner(defs, visited));
                            req.push(JsonValue::from(k.clone()));
                        }
                        JsonValue::object([
                            ("type", JsonValue::from("object")),
                            ("title", JsonValue::from(name.clone())),
                            ("properties", JsonValue::Object(props)),
                            ("required", JsonValue::Array(req)),
                            ("additionalProperties", JsonValue::Bool(false)),
                        ])
                    }
                    Some(UserTypeDef::Enum(variants)) => {
                        let all_unit = variants.values().all(|v| v.is_none());
                        if all_unit {
                            let names: Vec<JsonValue> =
                                variants.keys().cloned().map(JsonValue::from).collect();
                            JsonValue::object([
                                ("type", JsonValue::from("string")),
                                ("title", JsonValue::from(name.clone())),
                                ("enum", JsonValue::Array(names)),
                            ])
                        } else {
                            let mut one_of = Vec::new();
                            for (vname, payload) in variants {
                                if let Some(pty) = payload {
                                    one_of.push(JsonValue::object([
                                        ("type", JsonValue::from("object")),
                                        (
                                            "properties",
                                            JsonValue::object([
                                                (
                                                    "variant",
                                                    JsonValue::object([(
                                                        "const",
                                                        JsonValue::from(vname.clone()),
                                                    )]),
                                                ),
                                                ("value", pty.to_json_schema_inner(defs, visited)),
                                            ]),
                                        ),
                                        (
                                            "required",
                                            JsonValue::Array(vec![
                                                JsonValue::from("variant"),
                                                JsonValue::from("value"),
                                            ]),
                                        ),
                                        ("additionalProperties", JsonValue::Bool(false)),
                                    ]));
                                } else {
                                    one_of.push(JsonValue::object([
                                        ("type", JsonValue::from("object")),
                                        (
                                            "properties",
                                            JsonValue::object([(
                                                "variant",
                                                JsonValue::object([(
                                                    "const",
                                                    JsonValue::from(vname.clone()),
                                                )]),
                                            )]),
                                        ),
                                        (
                                            "required",
                                            JsonValue::Array(vec![JsonValue::from("variant")]),
                                        ),
                                        ("additionalProperties", JsonValue::Bool(false)),
                                    ]));
                                }
                            }
                            JsonValue::object([
                                ("title", JsonValue::from(name.clone())),
                                ("oneOf", JsonValue::Array(one_of)),
                            ])
                        }
                    }
                    None => JsonValue::Object(BTreeMap::new()),
                };
                visited.remove(name);
                schema
            }
            Type::Unknown | Type::Error => JsonValue::Object(BTreeMap::new()),
        }
    }
}

fn expect_arity(ty: &TypeExpr, expected: usize, ok: Type) -> std::result::Result<Type, String> {
    if ty.args.len() != expected {
        Err(format!(
            "`{}` expects {expected} type arguments, found {}",
            ty.name,
            ty.args.len()
        ))
    } else {
        Ok(ok)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Int => write!(f, "Int"),
            Type::Float => write!(f, "Float"),
            Type::Bool => write!(f, "Bool"),
            Type::String => write!(f, "String"),
            Type::Bytes => write!(f, "Bytes"),
            Type::Path => write!(f, "Path"),
            Type::Duration => write!(f, "Duration"),
            Type::Unit => write!(f, "Unit"),
            Type::SecretString => write!(f, "Secret<String>"),
            Type::List(t) => write!(f, "List<{t}>"),
            Type::Map(v) => write!(f, "Map<String, {v}>"),
            Type::Option(t) => write!(f, "Option<{t}>"),
            Type::Result(ok, err) => write!(f, "Result<{ok}, {err}>"),
            Type::Named(n) => write!(f, "{n}"),
            Type::Unknown => write!(f, "_"),
            Type::Error => write!(f, "<error>"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum UserTypeDef {
    Record(BTreeMap<String, Type>),
    Enum(BTreeMap<String, Option<Type>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapScope {
    None,
    Literal(String),
    Param(String),
    Dynamic,
}

impl fmt::Display for CapScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CapScope::None => write!(f, ""),
            CapScope::Literal(s) => write!(f, "\"{s}\""),
            CapScope::Param(p) => write!(f, "{p}"),
            CapScope::Dynamic => write!(f, "<expr>"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapSpec {
    pub namespace: String,
    pub action: String,
    pub scope: CapScope,
}

impl CapSpec {
    pub fn from_ast(cap: &CapExpr, param_names: &[String]) -> Self {
        let scope = match &cap.arg {
            None => CapScope::None,
            Some(expr) => extract_scope(expr, param_names),
        };
        Self {
            namespace: cap.namespace.clone(),
            action: cap.action.clone(),
            scope,
        }
    }

    pub fn key(&self) -> String {
        format!("{}.{}", self.namespace, self.action)
    }

    pub fn subsumes(&self, needed: &CapSpec) -> bool {
        if self.namespace != needed.namespace || self.action != needed.action {
            return false;
        }
        match (&self.scope, &needed.scope) {
            (CapScope::None, CapScope::None) => true,
            (CapScope::Literal(a), CapScope::Literal(b)) => {
                if self.namespace == "fs"
                    || (self.namespace == "macos" && self.action == "spotlight")
                {
                    path_within(a, b)
                } else {
                    a == "*" || a == b
                }
            }
            (CapScope::Param(a), CapScope::Param(b)) => a == b,
            (_, CapScope::Dynamic) => true,
            (CapScope::Literal(a), _) if a == "*" => true,
            _ => false,
        }
    }

    pub fn substitute_param(&self, param_map: &BTreeMap<String, CapScope>) -> CapSpec {
        let scope = match &self.scope {
            CapScope::Param(name) => param_map
                .get(name)
                .cloned()
                .unwrap_or_else(|| CapScope::Param(name.clone())),
            other => other.clone(),
        };
        CapSpec {
            namespace: self.namespace.clone(),
            action: self.action.clone(),
            scope,
        }
    }
}

pub fn extract_scope(expr: &aule_syntax::Expr, param_names: &[String]) -> CapScope {
    match &expr.kind {
        ExprKind::String(s) => CapScope::Literal(s.clone()),
        ExprKind::Ident(name) => {
            if param_names.iter().any(|p| p == name) {
                CapScope::Param(name.clone())
            } else {
                CapScope::Dynamic
            }
        }
        ExprKind::Call { callee, args } => {
            if matches!(&callee.kind, ExprKind::Ident(n) if n == "Path")
                && args.len() == 1
                && matches!(&args[0].value.kind, ExprKind::String(_))
            {
                if let ExprKind::String(s) = &args[0].value.kind {
                    return CapScope::Literal(s.clone());
                }
            }
            if let ExprKind::FieldAccess { object, field } = &callee.kind {
                if field == "join" {
                    return extract_scope(object, param_names);
                }
            }
            CapScope::Dynamic
        }
        _ => CapScope::Dynamic,
    }
}

fn path_within(parent: &str, child: &str) -> bool {
    let p = parent.trim_end_matches('/');
    let c = child.trim_end_matches('/');
    if p == "*" || p == c {
        return true;
    }
    if p.is_empty() {
        return c.starts_with('/');
    }
    c.starts_with(p) && c.as_bytes().get(p.len()) == Some(&b'/')
}

impl fmt::Display for CapSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.scope {
            CapScope::None => write!(f, "{}.{}", self.namespace, self.action),
            scope => write!(f, "{}.{}({scope})", self.namespace, self.action),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub steps: u64,
    pub mem_bytes: u64,
    pub time_ms: u64,
    pub llm_calls: u64,
    pub tokens: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: 100_000,
            mem_bytes: 32 * 1024 * 1024,
            time_ms: 30_000,
            llm_calls: 0,
            tokens: 0,
        }
    }
}

impl Budget {
    pub fn default_for(kind: FnKind) -> Self {
        match kind {
            FnKind::Pure => Self {
                steps: 100_000,
                mem_bytes: 16 * 1024 * 1024,
                time_ms: 10_000,
                llm_calls: 0,
                tokens: 0,
            },
            FnKind::Tool => Self {
                steps: 200_000,
                mem_bytes: 64 * 1024 * 1024,
                time_ms: 30_000,
                llm_calls: 0,
                tokens: 0,
            },
            FnKind::Workflow => Self {
                steps: 1_000_000,
                mem_bytes: 128 * 1024 * 1024,
                time_ms: 120_000,
                llm_calls: 10,
                tokens: 100_000,
            },
        }
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("steps", JsonValue::from(self.steps)),
            ("mem_bytes", JsonValue::from(self.mem_bytes)),
            ("time_ms", JsonValue::from(self.time_ms)),
            ("llm_calls", JsonValue::from(self.llm_calls)),
            ("tokens", JsonValue::from(self.tokens)),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub kind: FnKind,
    pub name: String,
    pub params: Vec<(String, Type)>,
    pub ret: Type,
    pub requires: Vec<CapSpec>,
    pub budget: Budget,
    pub has_ensures: bool,
}

impl FnSig {
    pub fn to_json(&self) -> JsonValue {
        let params = JsonValue::Array(
            self.params
                .iter()
                .map(|(n, t)| {
                    JsonValue::object([
                        ("name", JsonValue::from(n.clone())),
                        ("type", JsonValue::from(t.to_string())),
                    ])
                })
                .collect(),
        );
        let reqs = JsonValue::Array(
            self.requires
                .iter()
                .map(|c| JsonValue::from(c.to_string()))
                .collect(),
        );
        JsonValue::object([
            ("kind", JsonValue::from(self.kind.as_str())),
            ("name", JsonValue::from(self.name.clone())),
            ("params", params),
            ("return_type", JsonValue::from(self.ret.to_string())),
            ("requires", reqs),
            ("budget", self.budget.to_json()),
            ("has_ensures", JsonValue::from(self.has_ensures)),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct ModuleManifest {
    pub file: String,
    pub types: BTreeMap<String, JsonValue>,
    pub functions: Vec<FnSig>,
    pub tests: Vec<String>,
    pub all_capabilities: Vec<String>,
}

impl ModuleManifest {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("file", JsonValue::from(self.file.clone())),
            ("types", JsonValue::Object(self.types.clone())),
            (
                "functions",
                JsonValue::Array(self.functions.iter().map(FnSig::to_json).collect()),
            ),
            (
                "tests",
                JsonValue::Array(self.tests.iter().cloned().map(JsonValue::from).collect()),
            ),
            (
                "all_capabilities",
                JsonValue::Array(
                    self.all_capabilities
                        .iter()
                        .cloned()
                        .map(JsonValue::from)
                        .collect(),
                ),
            ),
        ])
    }
}
