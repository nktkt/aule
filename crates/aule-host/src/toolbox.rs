use aule_check::check_module;
use aule_diag::{parse_json, Diagnostic, DiagnosticBag, ErrorCode, JsonValue, Span};
use aule_syntax::{format_module, parse_module, Item, Module};
use aule_vm::{compile_module, run_tests};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct ToolboxEntry {
    pub name: String,
    pub description: String,
    pub exports: Vec<String>,
    pub capabilities: Vec<String>,
    pub passed_tests: usize,
    pub promoted_at_ms: u64,
    pub source_path: String,
}

impl ToolboxEntry {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("name", JsonValue::from(self.name.clone())),
            ("description", JsonValue::from(self.description.clone())),
            (
                "exports",
                JsonValue::Array(self.exports.iter().cloned().map(JsonValue::from).collect()),
            ),
            (
                "capabilities",
                JsonValue::Array(
                    self.capabilities
                        .iter()
                        .cloned()
                        .map(JsonValue::from)
                        .collect(),
                ),
            ),
            ("passed_tests", JsonValue::from(self.passed_tests)),
            ("promoted_at_ms", JsonValue::from(self.promoted_at_ms)),
            ("source_path", JsonValue::from(self.source_path.clone())),
        ])
    }

    pub fn from_json(j: &JsonValue) -> Result<Self, String> {
        let name = j
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or("toolbox entry missing `name`")?
            .to_string();
        let description = j
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let exports = j
            .get("exports")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let capabilities = j
            .get("capabilities")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let passed_tests = j
            .get("passed_tests")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let promoted_at_ms = j
            .get("promoted_at_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let source_path = j
            .get("source_path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok(Self {
            name,
            description,
            exports,
            capabilities,
            passed_tests,
            promoted_at_ms,
            source_path,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Toolbox {
    pub root: PathBuf,
}

impl Toolbox {
    pub fn default_dir() -> PathBuf {
        if let Ok(env_dir) = std::env::var("AULE_TOOLBOX_DIR") {
            if !env_dir.trim().is_empty() {
                return PathBuf::from(env_dir);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".aule").join("toolbox");
        }
        PathBuf::from(".aule").join("toolbox")
    }

    pub fn open(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn open_default() -> Self {
        Self::open(Self::default_dir())
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn module_path(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.aule"))
    }

    pub fn list(&self) -> Result<Vec<ToolboxEntry>, String> {
        let idx = self.index_path();
        if !idx.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&idx)
            .map_err(|e| format!("Failed to read toolbox index `{}`: {e}", idx.display()))?;
        let parsed = parse_json(&raw)?;
        let arr = parsed
            .get("tools")
            .and_then(|v| v.as_array())
            .ok_or("toolbox index missing `tools` array")?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            out.push(ToolboxEntry::from_json(item)?);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn save_index(&self, entries: &[ToolboxEntry]) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Failed creating toolbox dir `{}`: {e}", self.root.display()))?;
        let doc = JsonValue::object([
            ("version", JsonValue::from("aule-toolbox/0.1")),
            (
                "tools",
                JsonValue::Array(entries.iter().map(ToolboxEntry::to_json).collect()),
            ),
        ]);
        fs::write(self.index_path(), doc.to_pretty_string())
            .map_err(|e| format!("Failed writing toolbox index: {e}"))
    }

    /// Verification-gated promotion:
    /// Parses, resolves imports, runs full static checks, and requires >= 1 passing built-in test
    /// before saving the canonical formatted `.aule` module into the toolbox registry.
    pub fn promote(
        &self,
        name: &str,
        source: &str,
        description: &str,
        base_dir: Option<&Path>,
    ) -> Result<ToolboxEntry, String> {
        validate_module_name(name)?;

        let virtual_file = format!("toolbox:{name}.aule");
        let (parsed, parse_diags) = parse_module(&virtual_file, source);
        if parse_diags.has_errors() {
            return Err(format!(
                "Cannot promote `{name}` due to parse errors: {}",
                parse_diags.to_json().to_compact_string()
            ));
        }

        let (resolved, resolve_diags) = self.resolve_imports(&parsed, base_dir);
        if resolve_diags.has_errors() {
            return Err(format!(
                "Cannot promote `{name}` due to import errors: {}",
                resolve_diags.to_json().to_compact_string()
            ));
        }

        let (checked, check_diags) = check_module(&resolved);
        if check_diags.has_errors() {
            return Err(format!(
                "Cannot promote `{name}` due to static check errors: {}",
                check_diags.to_json().to_compact_string()
            ));
        }

        let compiled = compile_module(&checked);
        let suite = run_tests(&compiled);
        if suite.total == 0 {
            return Err(format!(
                "Cannot promote `{name}`: verification-gated promotion requires at least 1 `test` block"
            ));
        }
        if !suite.ok {
            return Err(format!(
                "Cannot promote `{name}`: {}/{} tests failed: {}",
                suite.failed,
                suite.total,
                suite.to_json().to_compact_string()
            ));
        }

        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Failed creating toolbox dir `{}`: {e}", self.root.display()))?;
        let canonical = format_module(&parsed);
        let mod_path = self.module_path(name);
        fs::write(&mod_path, &canonical)
            .map_err(|e| format!("Failed saving `{}`: {e}", mod_path.display()))?;

        // Collect exported signatures defined directly in this module (excluding imported items)
        let own_fn_names: HashSet<String> = parsed
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Fn(f) => Some(f.name.clone()),
                _ => None,
            })
            .collect();
        let mut exports = Vec::new();
        for f in &checked.manifest.functions {
            if own_fn_names.contains(&f.name) {
                let params: Vec<String> = f
                    .params
                    .iter()
                    .map(|(n, t)| format!("{n}: {t}"))
                    .collect();
                exports.push(format!(
                    "{} {}({}) -> {}",
                    f.kind.as_str(),
                    f.name,
                    params.join(", "),
                    f.ret
                ));
            }
        }
        for it in &parsed.items {
            match it {
                Item::Type(t) => exports.push(format!("type {}", t.name)),
                Item::Enum(e) => exports.push(format!("enum {}", e.name)),
                _ => {}
            }
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let entry = ToolboxEntry {
            name: name.to_string(),
            description: description.to_string(),
            exports,
            capabilities: checked.manifest.all_capabilities.clone(),
            passed_tests: suite.passed,
            promoted_at_ms: now_ms,
            source_path: mod_path.to_string_lossy().into_owned(),
        };

        let mut existing = self.list().unwrap_or_default();
        existing.retain(|e| e.name != name);
        existing.push(entry.clone());
        existing.sort_by(|a, b| a.name.cmp(&b.name));
        self.save_index(&existing)?;
        Ok(entry)
    }

    pub fn get(&self, name: &str) -> Result<Option<(ToolboxEntry, String)>, String> {
        let entries = self.list()?;
        let Some(entry) = entries.into_iter().find(|e| e.name == name) else {
            return Ok(None);
        };
        let src = fs::read_to_string(self.module_path(name))
            .map_err(|e| format!("Failed reading toolbox module `{name}`: {e}"))?;
        Ok(Some((entry, src)))
    }

    pub fn remove(&self, name: &str) -> Result<bool, String> {
        let mut entries = self.list()?;
        let before = entries.len();
        entries.retain(|e| e.name != name);
        let mod_path = self.module_path(name);
        if mod_path.exists() {
            let _ = fs::remove_file(&mod_path);
        }
        self.save_index(&entries)?;
        Ok(entries.len() < before)
    }

    /// Resolves `use <module>;` declarations recursively from `base_dir` (sibling `.aule` files)
    /// or from the verified toolbox directory (`~/.aule/toolbox/<module>.aule`).
    /// Imported `test` blocks are stripped so only declarations (`type`, `enum`, `fn`) are merged.
    pub fn resolve_imports(
        &self,
        root_module: &Module,
        base_dir: Option<&Path>,
    ) -> (Module, DiagnosticBag) {
        let mut diags = DiagnosticBag::new();
        let mut loaded: HashSet<String> = HashSet::new();
        let mut visiting: Vec<String> = Vec::new();
        let mut imported_items: Vec<Item> = Vec::new();

        self.collect_imports_rec(
            root_module,
            base_dir,
            &mut loaded,
            &mut visiting,
            &mut imported_items,
            &mut diags,
        );

        let mut final_items = imported_items;
        for item in &root_module.items {
            if !matches!(item, Item::Use(_)) {
                final_items.push(item.clone());
            }
        }

        (
            Module {
                file: root_module.file.clone(),
                items: final_items,
            },
            diags,
        )
    }

    fn collect_imports_rec(
        &self,
        module: &Module,
        base_dir: Option<&Path>,
        loaded: &mut HashSet<String>,
        visiting: &mut Vec<String>,
        out_items: &mut Vec<Item>,
        diags: &mut DiagnosticBag,
    ) {
        for item in &module.items {
            let Item::Use(use_decl) = item else {
                continue;
            };
            let name = &use_decl.module_name;
            if let Err(msg) = validate_module_name(name) {
                diags.push(Diagnostic::error(
                    ErrorCode::Parse,
                    use_decl.span.clone(),
                    msg,
                ));
                continue;
            }
            if visiting.contains(name) {
                diags.push(Diagnostic::error(
                    ErrorCode::Parse,
                    use_decl.span.clone(),
                    format!("Circular module import detected involving `{name}`"),
                ));
                continue;
            }
            if loaded.contains(name) {
                continue;
            }

            let Some(found_path) = self.locate_module(name, base_dir) else {
                let avail: Vec<String> = self
                    .list()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.name)
                    .collect();
                let hint = if matches!(name.as_str(), "std" | "core" | "fs" | "json" | "macos") {
                    format!(
                        "Remove `use {name};`. All Aule builtins (`fs.*`, `json.*`, `macos.*`, `int_to_string`, etc.) are automatically in scope."
                    )
                } else {
                    format!(
                        "Only `use` modules listed in `available_toolbox` or sibling `.aule` files."
                    )
                };
                diags.push(
                    Diagnostic::error(
                        ErrorCode::UnknownIdent,
                        use_decl.span.clone(),
                        format!(
                            "Imported module `{name}` not found in local directory or toolbox `{}`",
                            self.root.display()
                        ),
                    )
                    .with_available(avail)
                    .with_hint(hint),
                );
                continue;
            };

            let src = match fs::read_to_string(&found_path) {
                Ok(s) => s,
                Err(e) => {
                    diags.push(Diagnostic::error(
                        ErrorCode::RuntimeError,
                        use_decl.span.clone(),
                        format!("Failed reading imported module `{}`: {e}", found_path.display()),
                    ));
                    continue;
                }
            };

            let (child_mod, child_diags) =
                parse_module(found_path.to_string_lossy().into_owned(), &src);
            if child_diags.has_errors() {
                diags.extend(child_diags.items);
                continue;
            }

            visiting.push(name.clone());
            self.collect_imports_rec(
                &child_mod,
                found_path.parent(),
                loaded,
                visiting,
                out_items,
                diags,
            );
            visiting.pop();
            loaded.insert(name.clone());

            for child_item in child_mod.items {
                if !matches!(child_item, Item::Use(_) | Item::Test(_)) {
                    out_items.push(child_item);
                }
            }
        }
    }

    fn locate_module(&self, name: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = base_dir {
            let local = dir.join(format!("{name}.aule"));
            if local.is_file() {
                return Some(local);
            }
        }
        let tb = self.module_path(name);
        if tb.is_file() {
            return Some(tb);
        }
        None
    }

    /// Formats available toolbox entries as compact JSON for injection into `aule goal` prompts.
    pub fn summary_for_prompt(&self) -> Vec<JsonValue> {
        let Ok(entries) = self.list() else {
            return Vec::new();
        };
        entries
            .into_iter()
            .map(|e| {
                let mut map = BTreeMap::new();
                map.insert("use_stmt".into(), JsonValue::from(format!("use {};", e.name)));
                map.insert("description".into(), JsonValue::from(e.description));
                map.insert(
                    "exports".into(),
                    JsonValue::Array(e.exports.into_iter().map(JsonValue::from).collect()),
                );
                map.insert(
                    "requires".into(),
                    JsonValue::Array(e.capabilities.into_iter().map(JsonValue::from).collect()),
                );
                JsonValue::Object(map)
            })
            .collect()
    }
}

pub fn validate_module_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Module name cannot be empty".into());
    }
    let valid = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !valid {
        return Err(format!(
            "Invalid module name `{name}`: must be an ASCII identifier (`[A-Za-z_][A-Za-z0-9_]*`)"
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn _unused_span_import(_: Span) {}
