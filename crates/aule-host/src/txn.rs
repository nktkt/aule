use aule_diag::JsonValue;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TX_COUNTER: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn clonefile(src: *const std::ffi::c_char, dst: *const std::ffi::c_char, flags: u32) -> i32;
}

#[derive(Debug, Clone)]
pub struct TxSummary {
    pub root: PathBuf,
    pub mode: String, // "apfs_clonefile" | "copy_fallback"
    pub committed: bool,
    pub written_files: Vec<String>,
    pub removed_files: Vec<String>,
}

impl TxSummary {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("root", JsonValue::from(self.root.to_string_lossy().into_owned())),
            ("mode", JsonValue::from(self.mode.clone())),
            ("committed", JsonValue::Bool(self.committed)),
            (
                "written_files",
                JsonValue::Array(
                    self.written_files
                        .iter()
                        .cloned()
                        .map(JsonValue::from)
                        .collect(),
                ),
            ),
            (
                "removed_files",
                JsonValue::Array(
                    self.removed_files
                        .iter()
                        .cloned()
                        .map(JsonValue::from)
                        .collect(),
                ),
            ),
        ])
    }
}

#[derive(Debug)]
struct ActiveStage {
    root: PathBuf,
    staging: PathBuf,
    mode: String,
    written: Vec<String>,
    removed: Vec<String>,
    finalized: bool,
}

/// Manages copy-on-write (macOS APFS `clonefile(2)`) staging directories for all writable roots.
/// If dropped without calling `commit_all()`, all staging directories are discarded cleanly.
#[derive(Debug, Default)]
pub struct WorkspaceTransactions {
    pub enabled: bool,
    stages: BTreeMap<PathBuf, ActiveStage>,
}

impl WorkspaceTransactions {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            stages: BTreeMap::new(),
        }
    }

    /// Ensures a CoW staging clone exists for `root` (when transactional mode is enabled),
    /// and translates `target_path` (inside `root`) into the staging path.
    pub fn map_write_path(&mut self, root: &Path, target: &Path) -> Result<PathBuf, String> {
        if !self.enabled {
            return Ok(target.to_path_buf());
        }
        self.ensure_stage(root)?;
        let stage = self.stages.get(root).unwrap();
        let rel = target
            .strip_prefix(root)
            .map_err(|_| format!("path `{}` is not inside `{}`", target.display(), root.display()))?;
        Ok(stage.staging.join(rel))
    }

    /// Maps a read path to the active staging directory if a transaction has already been opened
    /// for its ancestor root (read-your-own-writes isolation).
    pub fn map_read_path(&self, target: &Path) -> PathBuf {
        if !self.enabled {
            return target.to_path_buf();
        }
        for (root, stage) in &self.stages {
            if let Ok(rel) = target.strip_prefix(root) {
                return stage.staging.join(rel);
            }
        }
        target.to_path_buf()
    }

    pub fn record_write(&mut self, root: &Path, target: &Path) {
        if let Some(stage) = self.stages.get_mut(root) {
            let p = target.to_string_lossy().into_owned();
            if !stage.written.contains(&p) {
                stage.written.push(p);
            }
        }
    }

    pub fn record_remove(&mut self, root: &Path, target: &Path) {
        if let Some(stage) = self.stages.get_mut(root) {
            let p = target.to_string_lossy().into_owned();
            if !stage.removed.contains(&p) {
                stage.removed.push(p);
            }
        }
    }

    fn ensure_stage(&mut self, root: &Path) -> Result<(), String> {
        if self.stages.contains_key(root) {
            return Ok(());
        }
        if !root.is_dir() {
            return Err(format!(
                "Transactional fs.write root `{}` must be an existing directory",
                root.display()
            ));
        }
        let parent = root
            .parent()
            .ok_or_else(|| format!("Cannot stage root directory `{}`", root.display()))?;
        let id = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let staging = parent.join(format!(".aule_tx_{pid}_{id}"));

        let mode = clone_or_copy_dir(root, &staging)?;
        self.stages.insert(
            root.to_path_buf(),
            ActiveStage {
                root: root.to_path_buf(),
                staging,
                mode,
                written: Vec::new(),
                removed: Vec::new(),
                finalized: false,
            },
        );
        Ok(())
    }

    /// Atomically swaps each staged directory into place.
    pub fn commit_all(&mut self) -> Result<Vec<TxSummary>, String> {
        let mut summaries = Vec::new();
        for stage in self.stages.values_mut() {
            if stage.finalized {
                continue;
            }
            let parent = stage.root.parent().unwrap();
            let id = TX_COUNTER.fetch_add(1, Ordering::Relaxed);
            let backup = parent.join(format!(".aule_bak_{}_{id}", std::process::id()));

            // Two-phase rename swap with instant recovery if step 2 fails.
            fs::rename(&stage.root, &backup)
                .map_err(|e| format!("Transaction commit failed moving original to backup: {e}"))?;
            if let Err(e) = fs::rename(&stage.staging, &stage.root) {
                let _ = fs::rename(&backup, &stage.root);
                return Err(format!(
                    "Transaction commit failed promoting staging (restored original): {e}"
                ));
            }
            let _ = fs::remove_dir_all(&backup);
            stage.finalized = true;

            summaries.push(TxSummary {
                root: stage.root.clone(),
                mode: stage.mode.clone(),
                committed: true,
                written_files: stage.written.clone(),
                removed_files: stage.removed.clone(),
            });
        }
        Ok(summaries)
    }

    /// Discards all staged modifications without touching the original workspace.
    pub fn rollback_all(&mut self) -> Vec<TxSummary> {
        let mut summaries = Vec::new();
        for stage in self.stages.values_mut() {
            if stage.finalized {
                continue;
            }
            let _ = fs::remove_dir_all(&stage.staging);
            stage.finalized = true;
            summaries.push(TxSummary {
                root: stage.root.clone(),
                mode: stage.mode.clone(),
                committed: false,
                written_files: stage.written.clone(),
                removed_files: stage.removed.clone(),
            });
        }
        summaries
    }
}

impl Drop for WorkspaceTransactions {
    fn drop(&mut self) {
        let _ = self.rollback_all();
    }
}

fn clone_or_copy_dir(src: &Path, dst: &Path) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let (Ok(s), Ok(d)) = (
            CString::new(src.as_os_str().as_bytes()),
            CString::new(dst.as_os_str().as_bytes()),
        ) {
            let rc = unsafe { clonefile(s.as_ptr(), d.as_ptr(), 0) };
            if rc == 0 {
                return Ok("apfs_clonefile".into());
            }
        }
    }

    copy_dir_recursive(src, dst)?;
    Ok("copy_fallback".into())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("create_dir_all `{}`: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("read_dir `{}`: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &dst_path)
                .map_err(|e| format!("copy `{}`: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}
