use aule_check::{Type, UserTypeDef};
use aule_diag::JsonValue;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    Path(String),
    DurationMs(u64),
    Bytes(Vec<u8>),
    Unit,
    /// Opaque secret value: never exposed via Display, Debug, or JSON serialization.
    Secret(String),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
    Record {
        type_name: String,
        fields: BTreeMap<String, Value>,
    },
    Enum {
        enum_name: String,
        variant: String,
        payload: Option<Box<Value>>,
    },
    Option(Option<Box<Value>>),
    Result(std::result::Result<Box<Value>, Box<Value>>),
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Secret(_) => write!(f, "Secret(<REDACTED>)"),
            Value::Int(v) => write!(f, "Int({v})"),
            Value::Float(v) => write!(f, "Float({v})"),
            Value::Bool(v) => write!(f, "Bool({v})"),
            Value::String(s) => write!(f, "String({s:?})"),
            Value::Path(p) => write!(f, "Path({p:?})"),
            Value::DurationMs(ms) => write!(f, "Duration({ms}ms)"),
            Value::Bytes(b) => write!(f, "Bytes(len={})", b.len()),
            Value::Unit => write!(f, "()"),
            Value::List(xs) => f.debug_list().entries(xs).finish(),
            Value::Map(m) => f.debug_map().entries(m).finish(),
            Value::Record { type_name, fields } => {
                write!(f, "{type_name} ")?;
                f.debug_map().entries(fields).finish()
            }
            Value::Enum {
                enum_name,
                variant,
                payload,
            } => match payload {
                Some(p) => write!(f, "{enum_name}::{variant}({p:?})"),
                None => write!(f, "{enum_name}::{variant}"),
            },
            Value::Option(Some(v)) => write!(f, "Some({v:?})"),
            Value::Option(None) => write!(f, "None"),
            Value::Result(Ok(v)) => write!(f, "Ok({v:?})"),
            Value::Result(Err(e)) => write!(f, "Err({e:?})"),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Secret(_) => write!(f, "<REDACTED_SECRET>"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v}"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::String(s) => write!(f, "{s}"),
            Value::Path(p) => write!(f, "{p}"),
            Value::DurationMs(ms) => write!(f, "{ms}ms"),
            Value::Bytes(b) => write!(f, "<bytes:{}>", b.len()),
            Value::Unit => write!(f, "()"),
            Value::List(xs) => {
                let s: Vec<String> = xs.iter().map(|v| format!("{v:?}")).collect();
                write!(f, "[{}]", s.join(", "))
            }
            Value::Map(m) => {
                let s: Vec<String> = m.iter().map(|(k, v)| format!("{k:?}: {v:?}")).collect();
                write!(f, "Map {{ {} }}", s.join(", "))
            }
            Value::Record { type_name, fields } => {
                let s: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {v:?}")).collect();
                write!(f, "{type_name} {{ {} }}", s.join(", "))
            }
            Value::Enum {
                enum_name,
                variant,
                payload,
            } => match payload {
                Some(p) => write!(f, "{enum_name}::{variant}({p:?})"),
                None => write!(f, "{enum_name}::{variant}"),
            },
            Value::Option(Some(v)) => write!(f, "Some({v:?})"),
            Value::Option(None) => write!(f, "None"),
            Value::Result(Ok(v)) => write!(f, "Ok({v:?})"),
            Value::Result(Err(e)) => write!(f, "Err({e:?})"),
        }
    }
}

impl Value {
    pub fn estimated_bytes(&self) -> u64 {
        match self {
            Value::Int(_) | Value::Float(_) | Value::DurationMs(_) => 16,
            Value::Bool(_) | Value::Unit => 8,
            Value::String(s) | Value::Path(s) | Value::Secret(s) => 24 + s.len() as u64,
            Value::Bytes(b) => 24 + b.len() as u64,
            Value::List(xs) => 24 + xs.iter().map(Value::estimated_bytes).sum::<u64>(),
            Value::Map(m) => {
                32 + m
                    .iter()
                    .map(|(k, v)| 24 + k.len() as u64 + v.estimated_bytes())
                    .sum::<u64>()
            }
            Value::Record { type_name, fields } => {
                32 + type_name.len() as u64
                    + fields
                        .iter()
                        .map(|(k, v)| 24 + k.len() as u64 + v.estimated_bytes())
                        .sum::<u64>()
            }
            Value::Enum {
                enum_name,
                variant,
                payload,
            } => {
                32 + enum_name.len() as u64
                    + variant.len() as u64
                    + payload.as_deref().map_or(0, Value::estimated_bytes)
            }
            Value::Option(opt) => 16 + opt.as_deref().map_or(0, Value::estimated_bytes),
            Value::Result(Ok(v)) | Value::Result(Err(v)) => 16 + v.estimated_bytes(),
        }
    }

    pub fn to_safe_json(&self) -> std::result::Result<JsonValue, String> {
        match self {
            Value::Int(v) => Ok(JsonValue::Int(*v)),
            Value::Float(v) => Ok(JsonValue::Float(*v)),
            Value::Bool(v) => Ok(JsonValue::Bool(*v)),
            Value::String(s) | Value::Path(s) => Ok(JsonValue::String(s.clone())),
            Value::DurationMs(ms) => Ok(JsonValue::Int(*ms as i64)),
            Value::Bytes(b) => Ok(JsonValue::Array(
                b.iter().map(|byte| JsonValue::Int(*byte as i64)).collect(),
            )),
            Value::Unit => Ok(JsonValue::Null),
            Value::Secret(_) => Err("Refused to serialize Secret<String> to JSON".into()),
            Value::List(xs) => {
                let mut arr = Vec::with_capacity(xs.len());
                for x in xs {
                    arr.push(x.to_safe_json()?);
                }
                Ok(JsonValue::Array(arr))
            }
            Value::Map(m) => {
                let mut obj = BTreeMap::new();
                for (k, v) in m {
                    obj.insert(k.clone(), v.to_safe_json()?);
                }
                Ok(JsonValue::Object(obj))
            }
            Value::Record { fields, .. } => {
                let mut obj = BTreeMap::new();
                for (k, v) in fields {
                    obj.insert(k.clone(), v.to_safe_json()?);
                }
                Ok(JsonValue::Object(obj))
            }
            Value::Enum {
                variant, payload, ..
            } => match payload {
                None => Ok(JsonValue::String(variant.clone())),
                Some(p) => Ok(JsonValue::object([
                    ("variant", JsonValue::from(variant.clone())),
                    ("value", p.to_safe_json()?),
                ])),
            },
            Value::Option(None) => Ok(JsonValue::Null),
            Value::Option(Some(v)) => v.to_safe_json(),
            Value::Result(Ok(v)) => Ok(JsonValue::object([("Ok", v.to_safe_json()?)])),
            Value::Result(Err(e)) => Ok(JsonValue::object([("Err", e.to_safe_json()?)])),
        }
    }

    pub fn to_diagnostic_json(&self) -> JsonValue {
        match self {
            Value::Secret(_) => JsonValue::from("<REDACTED_SECRET>"),
            Value::List(xs) => {
                JsonValue::Array(xs.iter().map(Value::to_diagnostic_json).collect())
            }
            Value::Map(m) => {
                let mut obj = BTreeMap::new();
                for (k, v) in m {
                    obj.insert(k.clone(), v.to_diagnostic_json());
                }
                JsonValue::Object(obj)
            }
            Value::Record { type_name, fields } => {
                let mut obj = BTreeMap::new();
                obj.insert("__type".into(), JsonValue::from(type_name.clone()));
                for (k, v) in fields {
                    obj.insert(k.clone(), v.to_diagnostic_json());
                }
                JsonValue::Object(obj)
            }
            Value::Option(Some(v)) => JsonValue::object([("Some", v.to_diagnostic_json())]),
            Value::Option(None) => JsonValue::from("None"),
            Value::Result(Ok(v)) => JsonValue::object([("Ok", v.to_diagnostic_json())]),
            Value::Result(Err(e)) => JsonValue::object([("Err", e.to_diagnostic_json())]),
            other => other
                .to_safe_json()
                .unwrap_or_else(|_| JsonValue::from("<REDACTED>")),
        }
    }

    pub fn from_json_typed(
        json_val: &JsonValue,
        ty: &Type,
        defs: &BTreeMap<String, UserTypeDef>,
    ) -> std::result::Result<Value, String> {
        match ty {
            Type::Int => json_val
                .as_i64()
                .map(Value::Int)
                .ok_or_else(|| format!("expected integer, got {json_val}")),
            Type::Float => json_val
                .as_f64()
                .map(Value::Float)
                .ok_or_else(|| format!("expected number, got {json_val}")),
            Type::Bool => json_val
                .as_bool()
                .map(Value::Bool)
                .ok_or_else(|| format!("expected boolean, got {json_val}")),
            Type::String => json_val
                .as_str()
                .map(|s| Value::String(s.to_string()))
                .ok_or_else(|| format!("expected string, got {json_val}")),
            Type::Path => json_val
                .as_str()
                .map(|s| Value::Path(s.to_string()))
                .ok_or_else(|| format!("expected path string, got {json_val}")),
            Type::Duration => json_val
                .as_u64()
                .map(Value::DurationMs)
                .ok_or_else(|| format!("expected duration ms integer, got {json_val}")),
            Type::Unit => Ok(Value::Unit),
            Type::SecretString => Err("Cannot deserialize JSON into Secret<String>".into()),
            Type::List(inner) => {
                let arr = json_val
                    .as_array()
                    .ok_or_else(|| format!("expected JSON array, got {json_val}"))?;
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    out.push(Value::from_json_typed(item, inner, defs)?);
                }
                Ok(Value::List(out))
            }
            Type::Map(val_ty) => {
                let obj = json_val
                    .as_object()
                    .ok_or_else(|| format!("expected JSON object, got {json_val}"))?;
                let mut out = BTreeMap::new();
                for (k, v) in obj {
                    out.insert(k.clone(), Value::from_json_typed(v, val_ty, defs)?);
                }
                Ok(Value::Map(out))
            }
            Type::Option(inner) => {
                if json_val.is_null() {
                    Ok(Value::Option(None))
                } else {
                    Ok(Value::Option(Some(Box::new(Value::from_json_typed(
                        json_val, inner, defs,
                    )?))))
                }
            }
            Type::Named(name) => match defs.get(name) {
                Some(UserTypeDef::Record(schema)) => {
                    let obj = json_val
                        .as_object()
                        .ok_or_else(|| format!("expected object for `{name}`, got {json_val}"))?;
                    let mut fields = BTreeMap::new();
                    for (fname, fty) in schema {
                        let fval = obj
                            .get(fname)
                            .ok_or_else(|| format!("missing field `{fname}` in `{name}`"))?;
                        fields.insert(fname.clone(), Value::from_json_typed(fval, fty, defs)?);
                    }
                    Ok(Value::Record {
                        type_name: name.clone(),
                        fields,
                    })
                }
                Some(UserTypeDef::Enum(variants)) => {
                    if let Some(s) = json_val.as_str() {
                        match variants.get(s) {
                            Some(None) => Ok(Value::Enum {
                                enum_name: name.clone(),
                                variant: s.to_string(),
                                payload: None,
                            }),
                            Some(Some(_)) => {
                                Err(format!("variant `{name}::{s}` requires a payload"))
                            }
                            None => Err(format!("unknown variant `{s}` for `{name}`")),
                        }
                    } else if let Some(obj) = json_val.as_object() {
                        let vname = obj
                            .get("variant")
                            .and_then(|v| v.as_str())
                            .ok_or_else(|| format!("enum `{name}` object missing `variant`"))?;
                        match variants.get(vname) {
                            Some(Some(pty)) => {
                                let raw = obj.get("value").ok_or_else(|| {
                                    format!("enum `{name}::{vname}` missing `value`")
                                })?;
                                let payload = Value::from_json_typed(raw, pty, defs)?;
                                Ok(Value::Enum {
                                    enum_name: name.clone(),
                                    variant: vname.to_string(),
                                    payload: Some(Box::new(payload)),
                                })
                            }
                            Some(None) => Ok(Value::Enum {
                                enum_name: name.clone(),
                                variant: vname.to_string(),
                                payload: None,
                            }),
                            None => Err(format!("unknown variant `{vname}` for `{name}`")),
                        }
                    } else {
                        Err(format!("invalid JSON for enum `{name}`: {json_val}"))
                    }
                }
                None => Err(format!("unknown type `{name}`")),
            },
            other => Err(format!("JSON deserialization not supported for `{other}`")),
        }
    }

    /// Lossless tagged JSON representation for deterministic replay logs.
    /// Secrets are never written; they serialize as a redacted sentinel.
    pub fn to_tagged_json(&self) -> JsonValue {
        match self {
            Value::Int(v) => JsonValue::object([("t", "Int".into()), ("v", JsonValue::Int(*v))]),
            Value::Float(v) => {
                JsonValue::object([("t", "Float".into()), ("v", JsonValue::Float(*v))])
            }
            Value::Bool(b) => {
                JsonValue::object([("t", "Bool".into()), ("v", JsonValue::Bool(*b))])
            }
            Value::String(s) => {
                JsonValue::object([("t", "String".into()), ("v", JsonValue::from(s.clone()))])
            }
            Value::Path(p) => {
                JsonValue::object([("t", "Path".into()), ("v", JsonValue::from(p.clone()))])
            }
            Value::DurationMs(ms) => {
                JsonValue::object([("t", "Duration".into()), ("v", JsonValue::from(*ms))])
            }
            Value::Bytes(b) => JsonValue::object([
                ("t", "Bytes".into()),
                (
                    "v",
                    JsonValue::Array(b.iter().map(|x| JsonValue::Int(*x as i64)).collect()),
                ),
            ]),
            Value::Unit => JsonValue::object([("t", "Unit".into())]),
            Value::Secret(_) => JsonValue::object([("t", "Secret".into())]),
            Value::List(xs) => JsonValue::object([
                ("t", "List".into()),
                ("v", JsonValue::Array(xs.iter().map(Value::to_tagged_json).collect())),
            ]),
            Value::Map(m) => {
                let mut obj = BTreeMap::new();
                for (k, v) in m {
                    obj.insert(k.clone(), v.to_tagged_json());
                }
                JsonValue::object([("t", "Map".into()), ("v", JsonValue::Object(obj))])
            }
            Value::Record { type_name, fields } => {
                let mut obj = BTreeMap::new();
                for (k, v) in fields {
                    obj.insert(k.clone(), v.to_tagged_json());
                }
                JsonValue::object([
                    ("t", "Record".into()),
                    ("name", JsonValue::from(type_name.clone())),
                    ("fields", JsonValue::Object(obj)),
                ])
            }
            Value::Enum {
                enum_name,
                variant,
                payload,
            } => {
                let mut map = BTreeMap::new();
                map.insert("t".into(), "Enum".into());
                map.insert("enum_name".into(), JsonValue::from(enum_name.clone()));
                map.insert("variant".into(), JsonValue::from(variant.clone()));
                if let Some(p) = payload {
                    map.insert("payload".into(), p.to_tagged_json());
                }
                JsonValue::Object(map)
            }
            Value::Option(Some(v)) => {
                JsonValue::object([("t", "Some".into()), ("v", v.to_tagged_json())])
            }
            Value::Option(None) => JsonValue::object([("t", "None".into())]),
            Value::Result(Ok(v)) => {
                JsonValue::object([("t", "Ok".into()), ("v", v.to_tagged_json())])
            }
            Value::Result(Err(e)) => {
                JsonValue::object([("t", "Err".into()), ("v", e.to_tagged_json())])
            }
        }
    }

    pub fn from_tagged_json(j: &JsonValue) -> std::result::Result<Value, String> {
        let tag = j
            .get("t")
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("tagged value missing `t`: {j}"))?;
        match tag {
            "Int" => Ok(Value::Int(
                j.get("v")
                    .and_then(|v| v.as_i64())
                    .ok_or("invalid tagged Int")?,
            )),
            "Float" => Ok(Value::Float(
                j.get("v")
                    .and_then(|v| v.as_f64())
                    .ok_or("invalid tagged Float")?,
            )),
            "Bool" => Ok(Value::Bool(
                j.get("v")
                    .and_then(|v| v.as_bool())
                    .ok_or("invalid tagged Bool")?,
            )),
            "String" => Ok(Value::String(
                j.get("v")
                    .and_then(|v| v.as_str())
                    .ok_or("invalid tagged String")?
                    .to_string(),
            )),
            "Path" => Ok(Value::Path(
                j.get("v")
                    .and_then(|v| v.as_str())
                    .ok_or("invalid tagged Path")?
                    .to_string(),
            )),
            "Duration" => Ok(Value::DurationMs(
                j.get("v")
                    .and_then(|v| v.as_u64())
                    .ok_or("invalid tagged Duration")?,
            )),
            "Bytes" => {
                let arr = j
                    .get("v")
                    .and_then(|v| v.as_array())
                    .ok_or("invalid tagged Bytes")?;
                let mut out = Vec::with_capacity(arr.len());
                for x in arr {
                    out.push(x.as_i64().ok_or("invalid byte")? as u8);
                }
                Ok(Value::Bytes(out))
            }
            "Unit" => Ok(Value::Unit),
            "Secret" => Ok(Value::Secret("<REPLAY_REDACTED>".into())),
            "List" => {
                let arr = j
                    .get("v")
                    .and_then(|v| v.as_array())
                    .ok_or("invalid tagged List")?;
                let mut out = Vec::with_capacity(arr.len());
                for x in arr {
                    out.push(Value::from_tagged_json(x)?);
                }
                Ok(Value::List(out))
            }
            "Map" => {
                let obj = j
                    .get("v")
                    .and_then(|v| v.as_object())
                    .ok_or("invalid tagged Map")?;
                let mut out = BTreeMap::new();
                for (k, v) in obj {
                    out.insert(k.clone(), Value::from_tagged_json(v)?);
                }
                Ok(Value::Map(out))
            }
            "Record" => {
                let name = j
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or("invalid tagged Record name")?
                    .to_string();
                let obj = j
                    .get("fields")
                    .and_then(|v| v.as_object())
                    .ok_or("invalid tagged Record fields")?;
                let mut fields = BTreeMap::new();
                for (k, v) in obj {
                    fields.insert(k.clone(), Value::from_tagged_json(v)?);
                }
                Ok(Value::Record {
                    type_name: name,
                    fields,
                })
            }
            "Enum" => {
                let enum_name = j
                    .get("enum_name")
                    .and_then(|v| v.as_str())
                    .ok_or("invalid tagged Enum name")?
                    .to_string();
                let variant = j
                    .get("variant")
                    .and_then(|v| v.as_str())
                    .ok_or("invalid tagged Enum variant")?
                    .to_string();
                let payload = match j.get("payload") {
                    Some(p) => Some(Box::new(Value::from_tagged_json(p)?)),
                    None => None,
                };
                Ok(Value::Enum {
                    enum_name,
                    variant,
                    payload,
                })
            }
            "Some" => Ok(Value::Option(Some(Box::new(Value::from_tagged_json(
                j.get("v").ok_or("missing Some.v")?,
            )?)))),
            "None" => Ok(Value::Option(None)),
            "Ok" => Ok(Value::Result(Ok(Box::new(Value::from_tagged_json(
                j.get("v").ok_or("missing Ok.v")?,
            )?)))),
            "Err" => Ok(Value::Result(Err(Box::new(Value::from_tagged_json(
                j.get("v").ok_or("missing Err.v")?,
            )?)))),
            other => Err(format!("unknown tagged value type `{other}`")),
        }
    }
}
