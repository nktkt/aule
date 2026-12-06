use std::fs;
use std::path::{Path, PathBuf};

/// Walks `root` safely (does not follow symlinks out of the tree) and returns logical paths
/// matching `pattern` (supports `*`, `?`, and `**`), sorted deterministically.
pub fn glob_files(
    physical_root: &Path,
    logical_root: &Path,
    pattern: &str,
) -> Result<Vec<PathBuf>, String> {
    let mut results = Vec::new();
    walk(physical_root, physical_root, logical_root, pattern, &mut results)?;
    results.sort();
    Ok(results)
}

fn walk(
    dir: &Path,
    physical_root: &Path,
    logical_root: &Path,
    pattern: &str,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("Failed to read directory `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let ftype = entry.file_type().map_err(|e| e.to_string())?;
        if ftype.is_symlink() {
            // Skip symlinks during glob to prevent sandbox escape or cycles.
            continue;
        }
        let path = entry.path();
        if ftype.is_dir() {
            // Skip hidden Aule internal tx dirs
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(".aule_tx_") || n.starts_with(".aule_bak_"))
            {
                continue;
            }
            walk(&path, physical_root, logical_root, pattern, out)?;
        } else if ftype.is_file() {
            let rel = path
                .strip_prefix(physical_root)
                .map_err(|e| e.to_string())?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if glob_match(pattern, &rel_str) {
                out.push(logical_root.join(rel));
            }
        }
    }
    Ok(())
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let t_segs: Vec<&str> = text.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&p_segs, &t_segs)
}

fn match_segments(p: &[&str], t: &[&str]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    if p[0] == "**" {
        // Match zero or more directory segments
        if match_segments(&p[1..], t) {
            return true;
        }
        if !t.is_empty() {
            return match_segments(p, &t[1..]);
        }
        return false;
    }
    if t.is_empty() {
        return false;
    }
    if wildcard_match(p[0], t[0]) {
        match_segments(&p[1..], &t[1..])
    } else {
        false
    }
}

fn wildcard_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=t.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                c => c == t[j - 1] && dp[i - 1][j - 1],
            };
        }
    }
    dp[p.len()][t.len()]
}
