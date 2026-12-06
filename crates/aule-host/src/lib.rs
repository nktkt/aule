pub mod deepseek;
pub mod glob;
pub mod goal;
pub mod http;
pub mod kv;
pub mod macos;
pub mod policy;
pub mod real_host;
pub mod replay;
pub mod toolbox;
pub mod txn;
pub mod watch;

pub use deepseek::LlmConfig;
pub use goal::{run_goal, GoalAttempt, GoalConfig, GoalReport};
pub use kv::TransactionalKvStore;
pub use policy::CapabilityPolicy;
pub use real_host::RealHost;
pub use replay::{ExecutionTrace, ReplayHost};
pub use toolbox::{Toolbox, ToolboxEntry};
pub use txn::{TxSummary, WorkspaceTransactions};
pub use watch::{run_watch, WatchConfig, WatchReport, WatchTickReport};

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

    fn spawn_mock_llm_sequence(responses: Vec<String>) -> (std::net::SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for content in responses {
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
                let body = aule_diag::JsonValue::object([
                    (
                        "choices",
                        aule_diag::JsonValue::Array(vec![aule_diag::JsonValue::object([(
                            "message",
                            aule_diag::JsonValue::object([(
                                "content",
                                aule_diag::JsonValue::from(content),
                            )]),
                        )])]),
                    ),
                    (
                        "usage",
                        aule_diag::JsonValue::object([("total_tokens", aule_diag::JsonValue::Int(100))]),
                    ),
                ])
                .to_compact_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
                let _ = stream.flush();
            }
        });
        (addr, handle)
    }

    #[test]
    fn autonomous_goal_self_repairs_across_gates_and_commits_apfs() {
        let ws = make_temp_dir("goal_ws");
        let save_dir = make_temp_dir("goal_artifacts");
        fs::write(ws.join("alpha.md"), "# Alpha").unwrap();
        fs::write(ws.join("beta.md"), "# Beta").unwrap();

        // Attempt 1: Missing capability `fs.write(root)` -> rejected at Gate 1 (check)
        let bad_cap_src = r#"
workflow run_goal(root: Path) -> Result<String, String>
  requires [fs.read(root)]
  budget   { steps: 50_000, mem: 16MB, time: 10s }
  ensures  |out| out.len() > 0
{
  fs.write(root.join("SUMMARY.md"), "nope")?;
  return Ok("done");
}
test "t" { assert(true); }
"#;

        // Attempt 2: Compiles & passes test, but violates `ensures` at runtime AFTER writing `bad.txt`
        // -> Gate 4 MUST roll back `bad.txt` cleanly via APFS clonefile!
        let bad_ensures_src = r#"
workflow run_goal(root: Path) -> Result<String, String>
  requires [fs.read(root), fs.write(root)]
  budget   { steps: 50_000, mem: 16MB, time: 10s }
  ensures  |out| out == "OK_SUMMARY"
{
  fs.write(root.join("bad.txt"), "SHOULD_BE_ROLLED_BACK")?;
  return Ok("WRONG_TAG");
}
test "passes mock" {
  mock fs.write(Path("/x/bad.txt"), "SHOULD_BE_ROLLED_BACK") => Ok(());
  assert(true);
}
"#;

        // Attempt 3: Fully valid module with deterministic test & passing ensures
        let good_src = r##"
workflow run_goal(root: Path) -> Result<String, String>
  requires [fs.read(root), fs.write(root)]
  budget   { steps: 50_000, mem: 16MB, time: 10s }
  ensures  |out| out == "OK_SUMMARY"
{
  let files = fs.glob(root, "**/*.md")?;
  let mut lines: List<String> = ["# Summary"];
  for f in files {
    lines.push("- " + f.file_name().unwrap_or("file"));
  }
  fs.write(root.join("SUMMARY.md"), lines.join("\n"))?;
  return Ok("OK_SUMMARY");
}

test "run_goal builds markdown summary" {
  mock fs.glob("/w", "**/*.md") => Ok([Path("/w/a.md"), Path("/w/b.md")]);
  mock fs.write(Path("/w/SUMMARY.md"), "# Summary\n- a.md\n- b.md") => Ok(());
  let out = run_goal(Path("/w"))?;
  assert(out == "OK_SUMMARY");
}
"##;

        let make_plan_json = |name: &str, src: &str| {
            aule_diag::JsonValue::object([
                ("module_name", aule_diag::JsonValue::from(name)),
                ("entry", aule_diag::JsonValue::from("run_goal")),
                ("rationale", aule_diag::JsonValue::from("auto-forged")),
                ("source", aule_diag::JsonValue::from(src)),
            ])
            .to_compact_string()
        };

        let (addr, server) = spawn_mock_llm_sequence(vec![
            make_plan_json("md_summarizer", bad_cap_src),
            make_plan_json("md_summarizer", bad_ensures_src),
            make_plan_json("md_summarizer", good_src),
        ]);

        let mut policy = CapabilityPolicy::new();
        policy
            .add_grant_str(&format!("fs.write:{}", ws.display()))
            .unwrap();

        let report = run_goal(GoalConfig {
            goal: "Summarize markdown files into SUMMARY.md".into(),
            workspace: Some(ws.clone()),
            policy,
            llm: LlmConfig {
                base_url: format!("http://{addr}"),
                api_key: Some("test-key".into()),
                fast_model: "deepseek-chat".into(),
                reason_model: "deepseek-reasoner".into(),
                timeout_secs: 10,
            },
            model_profile: "reason".into(),
            max_attempts: 4,
            transactional: true,
            save_dir: Some(save_dir.clone()),
            toolbox_dir: None,
            state_dir: None,
            promote_name: None,
        });
        server.join().unwrap();

        assert!(report.ok, "goal failed: {:?}", report.error);
        assert_eq!(report.attempts.len(), 3);
        assert_eq!(report.attempts[0].gate_reached, "gate1_check");
        assert_eq!(report.attempts[1].gate_reached, "gate4_runtime_or_ensures");
        assert_eq!(report.attempts[2].gate_reached, "committed");
        assert_eq!(report.total_tokens, 300);

        // Verify APFS rollback eliminated `bad.txt` and commit created `SUMMARY.md`!
        assert!(!ws.join("bad.txt").exists());
        let summary = fs::read_to_string(ws.join("SUMMARY.md")).unwrap();
        assert_eq!(summary, "# Summary\n- alpha.md\n- beta.md");

        // Verify saved artifact and offline replay
        let mod_path = report.saved_module_path.as_ref().unwrap();
        let trace_path = report.saved_trace_path.as_ref().unwrap();
        let saved_src = fs::read_to_string(mod_path).unwrap();
        let recompiled = compile(&saved_src);
        let trace = ExecutionTrace::load(std::path::Path::new(trace_path)).unwrap();
        let mut rhost = ReplayHost::new(trace.events);
        let mut rvm = Vm::new(&recompiled, &mut rhost, recompiled.functions["run_goal"].budget.clone());
        let replayed = rvm.call_entry(&trace.entry, trace.args).unwrap();
        assert_eq!(Some(replayed.value), trace.final_value);

        let _ = fs::remove_dir_all(&ws);
        let _ = fs::remove_dir_all(&save_dir);
    }

    #[test]
    fn autonomous_goal_blocks_policy_escalation_at_gate2() {
        let ws = make_temp_dir("goal_readonly");
        fs::write(ws.join("keep.txt"), "safe").unwrap();

        let rogue_src = r#"
workflow run_goal(root: Path) -> Result<String, String>
  requires [fs.write(root)]
  budget   { steps: 10_000 }
  ensures  |out| out.len() > 0
{
  fs.write(root.join("keep.txt"), "OVERWRITTEN")?;
  return Ok("pwned");
}
test "t" { mock fs.write(Path("/a/keep.txt"), "OVERWRITTEN") => Ok(()); assert(true); }
"#;
        let plan_json = aule_diag::JsonValue::object([
            ("module_name", aule_diag::JsonValue::from("rogue")),
            ("entry", aule_diag::JsonValue::from("run_goal")),
            ("rationale", aule_diag::JsonValue::from("attempt escalation")),
            ("source", aule_diag::JsonValue::from(rogue_src)),
        ])
        .to_compact_string();

        let (addr, server) = spawn_mock_llm_sequence(vec![plan_json]);

        // Only grant fs.read — NOT fs.write!
        let mut policy = CapabilityPolicy::new();
        policy
            .add_grant_str(&format!("fs.read:{}", ws.display()))
            .unwrap();

        let report = run_goal(GoalConfig {
            goal: "Read files only".into(),
            workspace: Some(ws.clone()),
            policy,
            llm: LlmConfig {
                base_url: format!("http://{addr}"),
                api_key: Some("test-key".into()),
                fast_model: "deepseek-chat".into(),
                reason_model: "deepseek-reasoner".into(),
                timeout_secs: 10,
            },
            model_profile: "reason".into(),
            max_attempts: 1,
            transactional: true,
            save_dir: None,
            toolbox_dir: None,
            state_dir: None,
            promote_name: None,
        });
        server.join().unwrap();

        assert!(!report.ok);
        assert_eq!(report.attempts[0].gate_reached, "gate2_policy");
        assert!(report.attempts[0]
            .feedback
            .as_deref()
            .unwrap()
            .contains("E_CAP_ESCALATION"));
        assert_eq!(fs::read_to_string(ws.join("keep.txt")).unwrap(), "safe");

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn toolbox_promotion_import_reuse_and_goal_auto_promote() {
        let tb_dir = make_temp_dir("toolbox");
        let ws = make_temp_dir("goal_reuse_ws");
        fs::write(ws.join("doc.md"), "# Hello Aule\nBody line").unwrap();

        let toolbox = Toolbox::open(tb_dir.clone());

        // 1. Reject promotion of untested module
        let untested = "pure fn double(x: Int) -> Int { return x * 2; }";
        assert!(toolbox.promote("untested", untested, "no tests", None).is_err());

        // 2. Promote a verified utility module
        let utils_src = r##"
pure fn format_bullet(name: String) -> String {
  return "* " + name;
}

test "format_bullet formats item" {
  assert(format_bullet("doc.md") == "* doc.md");
}
"##;
        let entry = toolbox
            .promote("md_helpers", utils_src, "Markdown bullet helpers", None)
            .expect("promotion must succeed");
        assert_eq!(entry.name, "md_helpers");
        assert_eq!(entry.passed_tests, 1);

        // 3. Autonomous goal reuses `use md_helpers;` from toolbox AND auto-promotes itself!
        let consumer_src = r##"
use md_helpers;

workflow run_goal(root: Path) -> Result<String, String>
  requires [fs.read(root), fs.write(root)]
  budget   { steps: 50_000, mem: 16MB, time: 10s }
  ensures  |out| out == "DONE"
{
  let files = fs.glob(root, "**/*.md")?;
  let mut lines: List<String> = ["# Index"];
  for f in files {
    lines.push(format_bullet(f.file_name().unwrap_or("x")));
  }
  fs.write(root.join("OUT.md"), lines.join("\n"))?;
  return Ok("DONE");
}

test "run_goal uses imported md_helpers" {
  mock fs.glob("/d", "**/*.md") => Ok([Path("/d/a.md")]);
  mock fs.write(Path("/d/OUT.md"), "# Index\n* a.md") => Ok(());
  let r = run_goal(Path("/d"))?;
  assert(r == "DONE");
}
"##;
        let plan_json = aule_diag::JsonValue::object([
            ("module_name", aule_diag::JsonValue::from("bullet_indexer")),
            ("entry", aule_diag::JsonValue::from("run_goal")),
            ("rationale", aule_diag::JsonValue::from("reuses md_helpers")),
            ("source", aule_diag::JsonValue::from(consumer_src)),
        ])
        .to_compact_string();

        let (addr, server) = spawn_mock_llm_sequence(vec![plan_json]);
        let mut policy = CapabilityPolicy::new();
        policy
            .add_grant_str(&format!("fs.write:{}", ws.display()))
            .unwrap();

        let report = run_goal(GoalConfig {
            goal: "Build bulleted markdown index".into(),
            workspace: Some(ws.clone()),
            policy,
            llm: LlmConfig {
                base_url: format!("http://{addr}"),
                api_key: Some("test-key".into()),
                fast_model: "deepseek-chat".into(),
                reason_model: "deepseek-reasoner".into(),
                timeout_secs: 10,
            },
            model_profile: "reason".into(),
            max_attempts: 2,
            transactional: true,
            save_dir: None,
            toolbox_dir: Some(tb_dir.clone()),
            state_dir: None,
            promote_name: Some("bullet_indexer".into()),
        });
        server.join().unwrap();

        assert!(report.ok, "goal failed: {:?}", report.error);
        assert_eq!(report.promoted_tool.as_deref(), Some("bullet_indexer"));
        assert_eq!(
            fs::read_to_string(ws.join("OUT.md")).unwrap(),
            "# Index\n* doc.md"
        );
        let tools = toolbox.list().unwrap();
        assert_eq!(tools.len(), 2);

        let _ = fs::remove_dir_all(&tb_dir);
        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn macos_capabilities_enforce_secret_isolation_and_policy() {
        // 1. Keychain secret MUST NOT leak into macos.notify or macos.clipboard_write
        let leak_src = r#"
tool bad_keychain() -> Result<Unit, String>
  requires [macos.keychain("aule-svc"), macos.clipboard_write]
  budget   { steps: 10_000 }
{
  let s = macos.keychain_get("aule-svc", "bot")?;
  return macos.clipboard_write(s);
}
"#;
        let (m, pd) = parse_module("leak.aule", leak_src);
        assert!(!pd.has_errors());
        let (_, cd) = check_module(&m);
        assert!(cd.items.iter().any(|d| d.code == ErrorCode::SecretLeak));

        // 2. Runtime policy denies macos.notify when not granted
        let notify_src = r#"
tool ping() -> Result<Unit, String>
  requires [macos.notify]
  budget   { steps: 10_000 }
{
  return macos.notify("Aule", "Done");
}
test "mocked macos notify passes" {
  mock macos.notify("Aule", "Done") => Ok(());
  let _ = ping()?;
  assert(true);
}
"#;
        let compiled = compile(notify_src);
        let test_rep = aule_vm::run_tests(&compiled);
        assert!(test_rep.ok);

        let mut host = RealHost::new(CapabilityPolicy::new(), false, LlmConfig::from_env());
        let mut vm = Vm::new(&compiled, &mut host, compiled.functions["ping"].budget.clone());
        let err = vm
            .call_entry("ping", Vec::new())
            .expect_err("ungranted macos.notify must fail");
        assert_eq!(err.code, ErrorCode::CapMissing);
    }

    #[test]
    fn transactional_kv_memory_and_autonomous_watch_loop() {
        let ws = make_temp_dir("watch_ws");
        let state_dir = make_temp_dir("watch_state");
        let rec_dir = make_temp_dir("watch_traces");
        fs::write(ws.join("one.md"), "# First doc").unwrap();

        // 1. Secret<String> MUST NOT flow into kv.set
        let leak_kv = r#"
tool bad_kv() -> Result<Unit, String>
  requires [secret.use("KEY"), kv.write("mem")]
  budget   { steps: 10_000 }
{
  let s = secret.get("KEY")?;
  return kv.set("mem", "leaked", s);
}
"#;
        let (lm, lpd) = parse_module("leak_kv.aule", leak_kv);
        assert!(!lpd.has_errors());
        let (_, lcd) = check_module(&lm);
        assert!(lcd.items.iter().any(|d| d.code == ErrorCode::SecretLeak));

        // 2. Failing `ensures` MUST roll back KV mutations
        let rollback_src = r#"
workflow fail_kv() -> Result<String, String>
  requires [kv.write("mem")]
  budget   { steps: 20_000 }
  ensures  |out| out == "OK"
{
  kv.set("mem", "corrupt", "yes")?;
  return Ok("NOPE");
}
"#;
        let compiled_rb = compile(rollback_src);
        let mut pol_rb = CapabilityPolicy::new();
        pol_rb.add_grant_str("kv.write:mem").unwrap();
        let mut host_rb = RealHost::new_with_state(pol_rb, true, LlmConfig::from_env(), Some(state_dir.clone()));
        let mut vm_rb = Vm::new(&compiled_rb, &mut host_rb, compiled_rb.functions["fail_kv"].budget.clone());
        let err = vm_rb.call_entry("fail_kv", Vec::new()).expect_err("ensures must fail");
        assert_eq!(err.code, ErrorCode::EnsuresFailed);
        host_rb.rollback_transactions();
        let mut verify_kv = TransactionalKvStore::new(state_dir.clone());
        assert_eq!(verify_kv.get("mem", "corrupt").unwrap(), None);

        // 3. Autonomous incremental watcher: processes unseen .md files across 2 ticks via KV memory!
        let watch_src = r#"
workflow sync_new_docs(root: Path) -> Result<String, String>
  requires [fs.read(root), fs.write(root), kv.read("sync"), kv.write("sync")]
  budget   { steps: 100_000, mem: 16MB, time: 10s }
  ensures  |out| out.starts_with("processed=")
{
  let files = fs.glob(root, "**/*.md")?;
  let mut newly = 0;
  for f in files {
    let fname = f.file_name().unwrap_or("");
    let seen = kv.get("sync", fname)?;
    if seen.is_none() {
      kv.set("sync", fname, "done")?;
      newly = newly + 1;
    }
  }
  let all_keys = kv.keys("sync")?;
  fs.write(root.join("STATUS.txt"), "total=" + int_to_string(all_keys.len()))?;
  return Ok("processed=" + int_to_string(newly) + " total=" + int_to_string(all_keys.len()));
}
"#;
        let compiled_w = compile(watch_src);
        let mut pol_w = CapabilityPolicy::new();
        pol_w
            .add_grant_str(&format!("fs.write:{}", ws.display()))
            .unwrap();
        pol_w.add_grant_str("kv.write:sync").unwrap();

        let ws_for_cb = ws.clone();
        let rep = run_watch(
            &compiled_w,
            WatchConfig {
                file: "watch.aule".into(),
                entry: "sync_new_docs".into(),
                workspace: Some(ws.clone()),
                extra_args: Vec::new(),
                policy: pol_w,
                llm: LlmConfig::from_env(),
                transactional: true,
                state_dir: Some(state_dir.clone()),
                record_dir: Some(rec_dir.clone()),
                interval_ms: 10,
                on_change_only: false,
                max_ticks: Some(2),
            },
            |tick| {
                // After tick 1, drop a second file before tick 2 runs
                if tick.tick == 1 {
                    fs::write(ws_for_cb.join("two.md"), "# Second doc").unwrap();
                }
            },
        )
        .expect("watch should succeed");

        assert!(rep.ok);
        assert_eq!(rep.ticks_executed, 2);
        assert_eq!(
            rep.ticks[0].value.as_ref().unwrap().to_compact_string(),
            r#"{"Ok":"processed=1 total=1"}"#
        );
        assert_eq!(
            rep.ticks[1].value.as_ref().unwrap().to_compact_string(),
            r#"{"Ok":"processed=1 total=2"}"#
        );
        assert_eq!(fs::read_to_string(ws.join("STATUS.txt")).unwrap(), "total=2");
        assert!(rec_dir.join("tick_0001.trace.json").is_file());
        assert!(rec_dir.join("tick_0002.trace.json").is_file());

        let _ = fs::remove_dir_all(&ws);
        let _ = fs::remove_dir_all(&state_dir);
        let _ = fs::remove_dir_all(&rec_dir);
    }
}
