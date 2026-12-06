use aule_diag::{Diagnostic, ErrorCode, Span};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct CapabilityPolicy {
    pub fs_read: Vec<PathBuf>,
    pub fs_write: Vec<PathBuf>,
    pub http_hosts: BTreeSet<String>,
    pub llm_profiles: BTreeSet<String>,
    pub secret_names: BTreeSet<String>,
    pub forge_compile: bool,
    pub forge_promote: BTreeSet<String>,
    pub sys_clock: bool,
    pub kv_read: BTreeSet<String>,
    pub kv_write: BTreeSet<String>,
    pub macos_notify: bool,
    pub macos_spotlight: Vec<PathBuf>,
    pub macos_keychain: BTreeSet<String>,
    pub macos_clipboard_read: bool,
    pub macos_clipboard_write: bool,
}

impl CapabilityPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses a CLI grant string like:
    /// - `fs.read:/path/to/dir`
    /// - `fs.write:/path/to/dir`
    /// - `http.request:api.example.com`
    /// - `llm.call:fast` (or `*`)
    /// - `secret.use:DEEPSEEK_API_KEY`
    /// - `forge.compile`
    /// - `forge.promote:default`
    /// - `sys.clock`
    pub fn add_grant_str(&mut self, spec: &str) -> Result<(), String> {
        let (kind, scope) = match spec.split_once(':') {
            Some((k, s)) => (k.trim(), Some(s.trim())),
            None => (spec.trim(), None),
        };
        match kind {
            "fs.read" => {
                let p = scope.ok_or("`fs.read` grant requires a path: `fs.read:/dir`")?;
                self.fs_read.push(canonicalize_root(Path::new(p))?);
            }
            "fs.write" => {
                let p = scope.ok_or("`fs.write` grant requires a path: `fs.write:/dir`")?;
                let canon = canonicalize_root(Path::new(p))?;
                // Write grant also permits reading inside the same root.
                if !self.fs_read.contains(&canon) {
                    self.fs_read.push(canon.clone());
                }
                self.fs_write.push(canon);
            }
            "http.request" => {
                let host = scope.ok_or("`http.request` grant requires host: `http.request:host`")?;
                self.http_hosts.insert(host.to_lowercase());
            }
            "llm.call" => {
                let prof = scope.ok_or("`llm.call` grant requires profile: `llm.call:fast`")?;
                self.llm_profiles.insert(prof.to_string());
            }
            "secret.use" => {
                let name = scope.ok_or("`secret.use` grant requires name: `secret.use:ENV_VAR`")?;
                self.secret_names.insert(name.to_string());
            }
            "forge.compile" => {
                self.forge_compile = true;
            }
            "forge.promote" => {
                let ns = scope.unwrap_or("default");
                self.forge_promote.insert(ns.to_string());
            }
            "sys.clock" => {
                self.sys_clock = true;
            }
            "kv.read" => {
                let ns = scope.ok_or("`kv.read` grant requires namespace: `kv.read:ns`")?;
                self.kv_read.insert(ns.to_string());
            }
            "kv.write" => {
                let ns = scope.ok_or("`kv.write` grant requires namespace: `kv.write:ns`")?;
                self.kv_read.insert(ns.to_string());
                self.kv_write.insert(ns.to_string());
            }
            "macos.notify" => {
                self.macos_notify = true;
            }
            "macos.spotlight" => {
                let p = scope.ok_or("`macos.spotlight` grant requires a path: `macos.spotlight:/dir`")?;
                self.macos_spotlight.push(canonicalize_root(Path::new(p))?);
            }
            "macos.keychain" => {
                let svc = scope.ok_or("`macos.keychain` grant requires service: `macos.keychain:svc`")?;
                self.macos_keychain.insert(svc.to_string());
            }
            "macos.clipboard_read" => {
                self.macos_clipboard_read = true;
            }
            "macos.clipboard_write" => {
                self.macos_clipboard_write = true;
            }
            other => {
                return Err(format!(
                    "Unknown grant `{other}`. Valid grants: fs.read:<path>, fs.write:<path>, http.request:<host>, llm.call:<profile>, secret.use:<name>, forge.compile, forge.promote:<ns>, sys.clock, kv.read:<ns>, kv.write:<ns>, macos.notify, macos.spotlight:<path>, macos.keychain:<service>, macos.clipboard_read, macos.clipboard_write"
                ));
            }
        }
        Ok(())
    }

    pub fn resolve_read_path(&self, raw: &str, span: &Span) -> Result<PathBuf, Diagnostic> {
        let resolved = resolve_path_safely(Path::new(raw)).map_err(|e| {
            Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!("Invalid path `{raw}`: {e}"),
            )
        })?;
        for root in &self.fs_read {
            if resolved.starts_with(root) {
                return Ok(resolved);
            }
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!(
                "Sandbox denied `fs.read` for `{}` (resolved: `{}`)",
                raw,
                resolved.display()
            ),
        )
        .with_available(
            self.fs_read
                .iter()
                .map(|p| format!("fs.read({})", p.display()))
                .collect(),
        )
        .with_hint("Pass `--grant fs.read:<dir>` to authorize reading within that directory."))
    }

    pub fn resolve_write_path(&self, raw: &str, span: &Span) -> Result<(PathBuf, PathBuf), Diagnostic> {
        let resolved = resolve_path_safely(Path::new(raw)).map_err(|e| {
            Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!("Invalid path `{raw}`: {e}"),
            )
        })?;
        for root in &self.fs_write {
            if resolved.starts_with(root) {
                return Ok((root.clone(), resolved));
            }
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!(
                "Sandbox denied `fs.write` for `{}` (resolved: `{}`)",
                raw,
                resolved.display()
            ),
        )
        .with_available(
            self.fs_write
                .iter()
                .map(|p| format!("fs.write({})", p.display()))
                .collect(),
        )
        .with_hint("Pass `--grant fs.write:<dir>` to authorize writing within that directory."))
    }

    pub fn check_http_url(&self, url: &str, span: &Span) -> Result<String, Diagnostic> {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .ok_or_else(|| {
                Diagnostic::error(
                    ErrorCode::CapMissing,
                    span.clone(),
                    format!("Only `http://` and `https://` URLs are allowed, got `{url}`"),
                )
            })?;
        let authority = rest.split('/').next().unwrap_or("");
        if authority.contains('@') {
            return Err(Diagnostic::error(
                ErrorCode::CapMissing,
                span.clone(),
                "Credentials in URL authority (`user@host`) are forbidden",
            ));
        }
        let host = authority.split(':').next().unwrap_or("").to_lowercase();
        if host.is_empty() {
            return Err(Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!("Malformed URL `{url}`"),
            ));
        }
        if self.http_hosts.contains("*") || self.http_hosts.contains(&host) {
            return Ok(host);
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied HTTP request to host `{host}`"),
        )
        .with_available(
            self.http_hosts
                .iter()
                .map(|h| format!("http.request(\"{h}\")"))
                .collect(),
        )
        .with_hint(format!("Pass `--grant http.request:{host}` to authorize.")))
    }

    pub fn check_llm_profile(&self, profile: &str, span: &Span) -> Result<(), Diagnostic> {
        if self.llm_profiles.contains("*") || self.llm_profiles.contains(profile) {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied `llm.call(\"{profile}\")`"),
        )
        .with_available(
            self.llm_profiles
                .iter()
                .map(|p| format!("llm.call(\"{p}\")"))
                .collect(),
        )
        .with_hint(format!("Pass `--grant llm.call:{profile}` to authorize.")))
    }

    pub fn check_secret(&self, name: &str, span: &Span) -> Result<(), Diagnostic> {
        if self.secret_names.contains("*") || self.secret_names.contains(name) {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied `secret.use(\"{name}\")`"),
        )
        .with_hint(format!("Pass `--grant secret.use:{name}` to authorize.")))
    }

    pub fn check_forge(&self, span: &Span) -> Result<(), Diagnostic> {
        if self.forge_compile {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            "Sandbox denied `forge.compile`",
        )
        .with_hint("Pass `--grant forge.compile` to authorize dynamic forging."))
    }

    pub fn check_clock(&self, span: &Span) -> Result<(), Diagnostic> {
        if self.sys_clock {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            "Sandbox denied `sys.clock`",
        )
        .with_hint("Pass `--grant sys.clock` to authorize clock reads."))
    }

    pub fn check_kv_read(&self, ns: &str, span: &Span) -> Result<(), Diagnostic> {
        if self.kv_read.contains("*") || self.kv_read.contains(ns) {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied `kv.read(\"{ns}\")`"),
        )
        .with_hint(format!(
            "Pass `--grant kv.read:{ns}` (or `kv.write:{ns}`) to authorize."
        )))
    }

    pub fn check_kv_write(&self, ns: &str, span: &Span) -> Result<(), Diagnostic> {
        if self.kv_write.contains("*") || self.kv_write.contains(ns) {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied `kv.write(\"{ns}\")`"),
        )
        .with_hint(format!("Pass `--grant kv.write:{ns}` to authorize.")))
    }

    pub fn check_macos_notify(&self, span: &Span) -> Result<(), Diagnostic> {
        if self.macos_notify {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            "Sandbox denied `macos.notify`",
        )
        .with_hint("Pass `--grant macos.notify` to authorize macOS notifications."))
    }

    pub fn resolve_spotlight_root(&self, raw: &str, span: &Span) -> Result<PathBuf, Diagnostic> {
        let resolved = resolve_path_safely(Path::new(raw)).map_err(|e| {
            Diagnostic::error(
                ErrorCode::RuntimeError,
                span.clone(),
                format!("Invalid Spotlight path `{raw}`: {e}"),
            )
        })?;
        for root in &self.macos_spotlight {
            if resolved.starts_with(root) {
                return Ok(resolved);
            }
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied `macos.spotlight` for `{raw}`"),
        )
        .with_available(
            self.macos_spotlight
                .iter()
                .map(|p| format!("macos.spotlight({})", p.display()))
                .collect(),
        )
        .with_hint("Pass `--grant macos.spotlight:<dir>` to authorize Spotlight search."))
    }

    pub fn check_macos_keychain(&self, service: &str, span: &Span) -> Result<(), Diagnostic> {
        if self.macos_keychain.contains("*") || self.macos_keychain.contains(service) {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            format!("Sandbox denied `macos.keychain(\"{service}\")`"),
        )
        .with_hint(format!(
            "Pass `--grant macos.keychain:{service}` to authorize Keychain access."
        )))
    }

    pub fn check_macos_clipboard_read(&self, span: &Span) -> Result<(), Diagnostic> {
        if self.macos_clipboard_read {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            "Sandbox denied `macos.clipboard_read`",
        )
        .with_hint("Pass `--grant macos.clipboard_read` to authorize reading the clipboard."))
    }

    pub fn check_macos_clipboard_write(&self, span: &Span) -> Result<(), Diagnostic> {
        if self.macos_clipboard_write {
            return Ok(());
        }
        Err(Diagnostic::error(
            ErrorCode::CapMissing,
            span.clone(),
            "Sandbox denied `macos.clipboard_write`",
        )
        .with_hint("Pass `--grant macos.clipboard_write` to authorize writing to the clipboard."))
    }
}

pub fn canonicalize_root(path: &Path) -> Result<PathBuf, String> {
    if path.exists() {
        fs::canonicalize(path).map_err(|e| format!("failed to canonicalize `{}`: {e}", path.display()))
    } else {
        resolve_path_safely(path)
    }
}

/// Resolves symlinks on the longest existing ancestor and normalizes remaining path segments,
/// preventing `..` traversal and symlink escape outside granted directories.
pub fn resolve_path_safely(path: &Path) -> Result<PathBuf, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(path)
    };

    // Lexical normalization first
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(seg) => normalized.push(seg),
        }
    }

    // Walk up until an existing ancestor is found, canonicalize it, then append suffix.
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = normalized.as_path();
    loop {
        if cursor.exists() {
            let mut real = fs::canonicalize(cursor).map_err(|e| e.to_string())?;
            for part in suffix.into_iter().rev() {
                real.push(part);
            }
            return Ok(real);
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                suffix.push(name.to_os_string());
                cursor = parent;
            }
            _ => return Ok(normalized),
        }
    }
}
