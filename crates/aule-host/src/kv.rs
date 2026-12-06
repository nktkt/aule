use aule_diag::{parse_json, JsonValue};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Namespace-isolated transactional key-value store backed by JSON files under `~/.aule/state/`
/// (or `--state-dir`). Mutations stay buffered in memory until `commit_all()` atomically
/// persists them via write-temp-and-rename; `rollback_all()` discards all staged mutations.
#[derive(Debug, Clone)]
pub struct TransactionalKvStore {
    pub root: PathBuf,
    loaded: BTreeMap<String, BTreeMap<String, String>>,
    dirty_namespaces: BTreeMap<String, usize>,
}

impl TransactionalKvStore {
    pub fn default_dir() -> PathBuf {
        if let Ok(env_dir) = std::env::var("AULE_STATE_DIR") {
            if !env_dir.trim().is_empty() {
                return PathBuf::from(env_dir);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".aule").join("state");
        }
        PathBuf::from(".aule").join("state")
    }

    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            loaded: BTreeMap::new(),
            dirty_namespaces: BTreeMap::new(),
        }
    }

    pub fn open_default() -> Self {
        Self::new(Self::default_dir())
    }

    fn ns_path(&self, ns: &str) -> Result<PathBuf, String> {
        validate_namespace(ns)?;
        Ok(self.root.join(format!("{ns}.json")))
    }

    fn ensure_loaded(&mut self, ns: &str) -> Result<&mut BTreeMap<String, String>, String> {
        validate_namespace(ns)?;
        if !self.loaded.contains_key(ns) {
            let path = self.ns_path(ns)?;
            let mut map = BTreeMap::new();
            if path.is_file() {
                let raw = fs::read_to_string(&path)
                    .map_err(|e| format!("Failed reading KV namespace `{ns}`: {e}"))?;
                let parsed = parse_json(&raw)?;
                if let Some(obj) = parsed.as_object() {
                    for (k, v) in obj {
                        if let Some(s) = v.as_str() {
                            map.insert(k.clone(), s.to_string());
                        }
                    }
                }
            }
            self.loaded.insert(ns.to_string(), map);
        }
        Ok(self.loaded.get_mut(ns).unwrap())
    }

    pub fn get(&mut self, ns: &str, key: &str) -> Result<Option<String>, String> {
        let map = self.ensure_loaded(ns)?;
        Ok(map.get(key).cloned())
    }

    pub fn set(&mut self, ns: &str, key: &str, value: String) -> Result<(), String> {
        let map = self.ensure_loaded(ns)?;
        map.insert(key.to_string(), value);
        *self.dirty_namespaces.entry(ns.to_string()).or_insert(0) += 1;
        Ok(())
    }

    pub fn delete(&mut self, ns: &str, key: &str) -> Result<(), String> {
        let map = self.ensure_loaded(ns)?;
        map.remove(key);
        *self.dirty_namespaces.entry(ns.to_string()).or_insert(0) += 1;
        Ok(())
    }

    pub fn keys(&mut self, ns: &str) -> Result<Vec<String>, String> {
        let map = self.ensure_loaded(ns)?;
        Ok(map.keys().cloned().collect())
    }

    /// Atomically persists all modified KV namespaces via temporary file + rename.
    pub fn commit_all(&mut self) -> Result<Vec<(String, usize)>, String> {
        if self.dirty_namespaces.is_empty() {
            return Ok(Vec::new());
        }
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Failed creating KV state dir `{}`: {e}", self.root.display()))?;
        let mut committed = Vec::new();
        for (ns, writes) in std::mem::take(&mut self.dirty_namespaces) {
            let path = self.ns_path(&ns)?;
            let tmp = self
                .root
                .join(format!(".{ns}.{}.tmp", std::process::id()));
            let map = self.loaded.get(&ns).cloned().unwrap_or_default();
            let mut obj = BTreeMap::new();
            for (k, v) in map {
                obj.insert(k, JsonValue::from(v));
            }
            let payload = JsonValue::Object(obj).to_pretty_string();
            fs::write(&tmp, payload.as_bytes())
                .map_err(|e| format!("Failed writing KV temp file `{}`: {e}", tmp.display()))?;
            fs::rename(&tmp, &path)
                .map_err(|e| format!("Failed committing KV namespace `{ns}`: {e}"))?;
            committed.push((ns, writes));
        }
        Ok(committed)
    }

    /// Discards all staged in-memory KV mutations without touching disk.
    pub fn rollback_all(&mut self) -> usize {
        let count = self.dirty_namespaces.values().sum();
        self.dirty_namespaces.clear();
        self.loaded.clear();
        count
    }
}

fn validate_namespace(ns: &str) -> Result<(), String> {
    let ok = !ns.is_empty()
        && ns
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !ok {
        return Err(format!(
            "Invalid KV namespace `{ns}`: only `[A-Za-z0-9_-]+` is allowed"
        ));
    }
    Ok(())
}
