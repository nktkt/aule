use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct HttpOut {
    pub status: i64,
    pub body: String,
}

/// Executes an HTTP/HTTPS request via `/usr/bin/curl` passing all headers (including secrets)
/// and request body over `stdin` (`--config -` / `--data-binary`) so secrets never appear
/// in command-line arguments (`ps`) or temporary files on disk.
/// Redirects are strictly disabled (`--max-redirs 0`) to prevent host-policy bypass.
pub fn curl_request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout_secs: u64,
) -> Result<HttpOut, String> {
    let mut config = String::new();
    config.push_str(&format!("url = \"{}\"\n", escape_curl_config(url)));
    config.push_str(&format!("request = \"{}\"\n", escape_curl_config(method)));
    config.push_str("silent\n");
    config.push_str("show-error\n");
    config.push_str("max-redirs = 0\n");
    config.push_str("noproxy = \"127.0.0.1,localhost\"\n");
    config.push_str("header = \"Expect:\"\n");
    config.push_str(&format!("max-time = {timeout_secs}\n"));
    config.push_str("write-out = \"\\n__AULE_STATUS__%{http_code}\"\n");
    for (k, v) in headers {
        let line = format!("{k}: {v}");
        config.push_str(&format!("header = \"{}\"\n", escape_curl_config(&line)));
    }
    if let Some(b) = body {
        config.push_str(&format!("data-raw = \"{}\"\n", escape_curl_config(b)));
    }

    let mut child = Command::new("/usr/bin/curl")
        .arg("--config")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to launch `/usr/bin/curl`: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(config.as_bytes())
            .map_err(|e| format!("Failed writing curl config: {e}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for curl: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("HTTP transport error: {}", stderr.trim()));
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let marker = "\n__AULE_STATUS__";
    let (resp_body, status_str) = raw
        .rsplit_once(marker)
        .ok_or_else(|| "Unexpected curl response format (missing status marker)".to_string())?;
    let status = status_str
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("Invalid HTTP status `{status_str}`"))?;

    Ok(HttpOut {
        status,
        body: resp_body.to_string(),
    })
}

fn escape_curl_config(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}
