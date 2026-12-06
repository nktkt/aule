use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Sends a macOS user notification using `osascript` with `on run argv` parameter passing
/// so neither title nor body can ever trigger AppleScript injection.
pub fn send_notification(title: &str, body: &str) -> Result<(), String> {
    let out = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg("on run argv")
        .arg("-e")
        .arg("display notification (item 2 of argv) with title (item 1 of argv)")
        .arg("-e")
        .arg("end run")
        .arg("--")
        .arg(title)
        .arg(body)
        .output()
        .map_err(|e| format!("Failed to invoke `/usr/bin/osascript`: {e}"))?;

    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "macos.notify failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Runs a macOS Spotlight query confined strictly to `canonical_root` via `/usr/bin/mdfind`.
pub fn spotlight_search(canonical_root: &Path, query: &str) -> Result<Vec<PathBuf>, String> {
    if query.trim().is_empty() {
        return Err("macos.spotlight query must not be empty".into());
    }
    let out = Command::new("/usr/bin/mdfind")
        .arg("-onlyin")
        .arg(canonical_root)
        .arg(query)
        .output()
        .map_err(|e| format!("Failed to invoke `/usr/bin/mdfind`: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "macos.spotlight failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut results: Vec<PathBuf> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.starts_with(canonical_root))
        .collect();
    results.sort();
    Ok(results)
}

/// Reads a generic password secret from macOS Keychain via `/usr/bin/security`.
/// The returned string MUST be immediately wrapped in `Value::Secret(...)`.
pub fn keychain_get(service: &str, account: &str) -> Result<String, String> {
    let out = Command::new("/usr/bin/security")
        .arg("find-generic-password")
        .arg("-s")
        .arg(service)
        .arg("-a")
        .arg(account)
        .arg("-w")
        .output()
        .map_err(|e| format!("Failed to invoke `/usr/bin/security`: {e}"))?;

    if out.status.success() {
        let val = String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        Ok(val)
    } else {
        Err(format!(
            "macos.keychain_get failed for service `{service}` account `{account}`: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Reads plain text from the macOS clipboard via `/usr/bin/pbpaste`.
pub fn clipboard_read() -> Result<String, String> {
    let out = Command::new("/usr/bin/pbpaste")
        .output()
        .map_err(|e| format!("Failed to invoke `/usr/bin/pbpaste`: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "macos.clipboard_read failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Writes plain text to the macOS clipboard via `/usr/bin/pbcopy` over stdin.
pub fn clipboard_write(text: &str) -> Result<(), String> {
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to invoke `/usr/bin/pbcopy`: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("Failed writing to pbcopy: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for pbcopy: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "macos.clipboard_write failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}
