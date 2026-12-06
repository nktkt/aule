pub mod deepseek;
pub mod glob;
pub mod http;
pub mod policy;
pub mod real_host;
pub mod replay;
pub mod txn;

pub use deepseek::LlmConfig;
pub use policy::CapabilityPolicy;
pub use real_host::RealHost;
pub use replay::{ExecutionTrace, ReplayHost};
pub use txn::{TxSummary, WorkspaceTransactions};

#[cfg(test)]
mod tests {
    use super::*;
    use aule_check::check_module;
    use aule_diag::ErrorCode;
    use aule_syntax::parse_module;
    use aule_vm::{compile_module, Value, Vm};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn make_temp_dir(label: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aule_host_test_{}_{}_{}",
            label,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn compile(src: &str) -> aule_vm::CompiledModule {
        let (module, diags) = parse_module("test.aule", src);
        assert!(!diags.has_errors(), "parse errors: {:?}", diags.items);
        let (checked, check_diags) = check_module(&module);
        assert!(
            !check_diags.has_errors(),
            "check errors: {:?}",
            check_diags.items
        );
        compile_module(&checked)
    }

    #[test]
    fn transactional_apfs_commit_and_ensures_rollback() {
        let dir = make_temp_dir("apfs_tx");
        let original_file = dir.join("note.txt");
        fs::write(&original_file, "original").unwrap();

        // 1. Successful workflow commits staged writes atomically.
        let ok_src = r#"
workflow update_note(root: Path) -> Result<String, String>
  requires [fs.read(root), fs.write(root)]
  budget   { steps: 50_000, mem: 16MB, time: 10s }
  ensures  |out| out == "updated!"
{
  let target = root.join("note.txt");
  fs.write(target, "updated!")?;
  // Read-your-own-writes inside the transaction staging dir
  let read_back = fs.read(target)?;
  return Ok(read_back);
}
"#;
        let compiled = compile(ok_src);
        let mut policy = CapabilityPolicy::new();
        policy
            .add_grant_str(&format!("fs.write:{}", dir.display()))
            .unwrap();
        let mut host = RealHost::new(policy.clone(), true, LlmConfig::from_env());
        let budget = compiled.functions["update_note"].budget.clone();
        let mut vm = Vm::new(&compiled, &mut host, budget);
        let run = vm
            .call_entry("update_note", vec![Value::Path(dir.to_string_lossy().into_owned())])
            .expect("workflow should succeed");
        assert_eq!(
            run.value,
            Value::Result(Ok(Box::new(Value::String("updated!".into()))))
        );
        let summaries = host.commit_transactions().unwrap();
        assert_eq!(summaries.len(), 1);
        assert!(summaries[0].committed);
        #[cfg(target_os = "macos")]
        assert_eq!(summaries[0].mode, "apfs_clonefile");
        assert_eq!(fs::read_to_string(&original_file).unwrap(), "updated!");

        // 2. Failing `ensures` postcondition rolls back completely without touching disk!
        let fail_src = r#"
workflow corrupt_note(root: Path) -> Result<String, String>
  requires [fs.write(root)]
  budget   { steps: 50_000, mem: 16MB, time: 10s }
  ensures  |out| out == "MUST_BE_VALID"
{
  fs.write(root.join("note.txt"), "CORRUPTED_DATA")?;
  fs.write(root.join("junk.txt"), "should vanish")?;
  return Ok("BAD_RESULT");
}
"#;
        let compiled_fail = compile(fail_src);
        let mut host2 = RealHost::new(policy, true, LlmConfig::from_env());
        let budget2 = compiled_fail.functions["corrupt_note"].budget.clone();
        let mut vm2 = Vm::new(&compiled_fail, &mut host2, budget2);
        let err = vm2
            .call_entry("corrupt_note", vec![Value::Path(dir.to_string_lossy().into_owned())])
            .expect_err("ensures should fail");
        assert_eq!(err.code, ErrorCode::EnsuresFailed);
        let rolled = host2.rollback_transactions();
        assert_eq!(rolled.len(), 1);
        assert!(!rolled[0].committed);

        // Disk MUST remain untouched!
        assert_eq!(fs::read_to_string(&original_file).unwrap(), "updated!");
        assert!(!dir.join("junk.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sandbox_blocks_symlink_and_parent_traversal_escape() {
        let dir = make_temp_dir("sandbox");
        let outside = make_temp_dir("outside");
        let secret_file = outside.join("secret.txt");
        fs::write(&secret_file, "TOP_SECRET").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret_file, dir.join("escape_link.txt")).unwrap();
        }

        let src = r#"
tool read_file(p: Path) -> Result<String, String>
  requires [fs.read(p)]
  budget   { steps: 10_000 }
{
  return fs.read(p);
}
"#;
        let compiled = compile(src);
        let mut policy = CapabilityPolicy::new();
        policy
            .add_grant_str(&format!("fs.read:{}", dir.display()))
            .unwrap();

        // Attempt 1: symlink pointing outside sandbox
        let mut host = RealHost::new(policy.clone(), false, LlmConfig::from_env());
        let mut vm = Vm::new(&compiled, &mut host, compiled.functions["read_file"].budget.clone());
        let err = vm
            .call_entry(
                "read_file",
                vec![Value::Path(dir.join("escape_link.txt").to_string_lossy().into_owned())],
            )
            .expect_err("symlink escape must be denied");
        assert_eq!(err.code, ErrorCode::CapMissing);

        // Attempt 2: `../` path traversal
        let traversal = format!("{}/../{}/secret.txt", dir.display(), outside.file_name().unwrap().to_string_lossy());
        let mut host2 = RealHost::new(policy, false, LlmConfig::from_env());
        let mut vm2 = Vm::new(&compiled, &mut host2, compiled.functions["read_file"].budget.clone());
        let err2 = vm2
            .call_entry("read_file", vec![Value::Path(traversal)])
            .expect_err("traversal escape must be denied");
        assert_eq!(err2.code, ErrorCode::CapMissing);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn deepseek_structured_infer_retry_and_deterministic_replay() {
        // Spin up a real local OpenAI-compatible mock server on 127.0.0.1:0.
        // First response is malformed JSON; second response is valid JSON matching `Report`.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr_str = String::from_utf8_lossy(&req_buf[..pos]);
                            for line in hdr_str.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(hend) = header_end {
                        if req_buf.len() >= hend + content_len {
                            break;
                        }
                    }
                }
                let body = if attempt == 0 {
                    r#"{"choices":[{"message":{"content":"not valid json!"}}],"usage":{"total_tokens":50}}"#
                } else {
                    r#"{"choices":[{"message":{"content":"```json\n{\"count\": 2, \"tags\": [\"aule\", \"deepseek\"]}\n```"}}],"usage":{"total_tokens":75}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                let _ = stream.flush();
            }
        });

        let dir = make_temp_dir("replay_docs");
        fs::write(dir.join("a.md"), "# First").unwrap();
        fs::write(dir.join("b.md"), "# Second").unwrap();

        let src = r#"
type Report {
  count: Int,
  tags: List<String>,
}

workflow scan(root: Path) -> Result<Report, String>
  requires [fs.read(root), llm.call("fast")]
  budget   { steps: 50_000, llm_calls: 3, tokens: 10_000, time: 30s }
  ensures  |out| out.count == 2
{
  let files = fs.glob(root, "**/*.md")?;
  let texts = fs.read_many(files, max_bytes: 64KB)?;
  let rep: Report = infer {
    model: "fast",
    system: "Classify docs.",
    prompt: "Count docs and return tags.",
    input: texts,
    output: Report,
    retries: 2,
  }?;
  return Ok(rep);
}
"#;
        let compiled = compile(src);
        let mut policy = CapabilityPolicy::new();
        policy
            .add_grant_str(&format!("fs.read:{}", dir.display()))
            .unwrap();
        policy.add_grant_str("llm.call:fast").unwrap();

        let llm_cfg = LlmConfig {
            base_url: format!("http://{addr}"),
            api_key: Some("test-key".into()),
            fast_model: "deepseek-chat".into(),
            reason_model: "deepseek-reasoner".into(),
            timeout_secs: 10,
        };

        let mut host = RealHost::new(policy, false, llm_cfg);
        let budget = compiled.functions["scan"].budget.clone();
        let entry_args = vec![Value::Path(dir.to_string_lossy().into_owned())];
        let mut vm = Vm::new(&compiled, &mut host, budget.clone());
        let run = vm
            .call_entry("scan", entry_args.clone())
            .expect("scan with retry should succeed");
        server.join().unwrap();

        assert_eq!(run.usage.llm_calls, 1);
        assert_eq!(run.usage.tokens, 125); // 50 + 75 across retry!

        // Save trace and delete the directory to prove replay is 100% offline.
        let trace_path = std::env::temp_dir().join(format!("aule_trace_{}.json", std::process::id()));
        let trace = ExecutionTrace {
            file: "test.aule".into(),
            entry: "scan".into(),
            args: entry_args,
            events: run.journal.clone(),
            final_value: Some(run.value.clone()),
        };
        trace.save(&trace_path).unwrap();
        let _ = fs::remove_dir_all(&dir);

        // Replay strictly offline!
        let loaded = ExecutionTrace::load(&trace_path).unwrap();
        let mut replay_host = ReplayHost::new(loaded.events);
        let mut replay_vm = Vm::new(&compiled, &mut replay_host, budget);
        let replayed = replay_vm
            .call_entry(&loaded.entry, loaded.args)
            .expect("offline replay must succeed");

        assert_eq!(replayed.value, run.value);
        assert_eq!(replayed.usage.tokens, 125);
        assert_eq!(replay_host.remaining_events(), 0);

        let _ = fs::remove_file(&trace_path);
    }
}
