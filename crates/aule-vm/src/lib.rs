pub mod bytecode;
pub mod host;
pub mod value;
pub mod vm;

pub use bytecode::{compile_module, CompiledModule};
pub use host::{ForgeRequest, HostRuntime, InferRequest, JournalEvent, MockHost};
pub use value::Value;
pub use vm::{run_tests, BudgetUsage, RunResult, TestCaseReport, TestSuiteReport, Vm};

#[cfg(test)]
mod tests {
    use super::*;
    use aule_check::check_module;
    use aule_diag::ErrorCode;
    use aule_syntax::parse_module;

    fn compile_and_test(src: &str) -> TestSuiteReport {
        let (module, diags) = parse_module("test.aule", src);
        assert!(!diags.has_errors(), "parse errors: {:?}", diags.items);
        let (checked, check_diags) = check_module(&module);
        assert!(
            !check_diags.has_errors(),
            "check errors: {:?}",
            check_diags.items
        );
        let compiled = compile_module(&checked);
        run_tests(&compiled)
    }

    #[test]
    fn executes_full_workflow_and_mocks() {
        let src = r##"
type Summary {
  file_count: Int,
  key_findings: List<String>,
}

pure fn is_non_empty(s: Summary) -> Bool {
  return s.file_count > 0;
}

tool list_markdown(root: Path) -> Result<List<Path>, String>
  requires [fs.read(root)]
  budget   { steps: 50_000, mem: 16MB }
{
  return fs.glob(root, "**/*.md");
}

workflow summarize_docs(root: Path) -> Result<Summary, String>
  requires [fs.read(root), llm.call("fast")]
  budget   { llm_calls: 3, tokens: 24_000, time: 60s }
  ensures  |out| out.file_count >= 0
{
  let files = list_markdown(root)?;
  let texts = fs.read_many(files, max_bytes: 128KB)?;
  let res: Summary = infer {
    model: "fast",
    system: "Summarize docs.",
    prompt: "Extract key findings.",
    input: texts,
    output: Summary,
    retries: 2,
  }?;
  return Ok(res);
}

test "summarize_docs deterministic mock run" {
  mock fs.glob("/docs", "**/*.md") => Ok([Path("/docs/a.md")]);
  mock fs.read_many([Path("/docs/a.md")], max_bytes: 128KB) => Ok(["# Aule"]);
  mock llm.call("fast") => Ok(Summary { file_count: 1, key_findings: ["Aule core"] });

  let res = summarize_docs(Path("/docs"))?;
  assert(is_non_empty(res));
  assert(res.file_count == 1);
  assert(res.key_findings.len() == 1);
}
"##;
        let report = compile_and_test(src);
        assert!(report.ok, "test failed: {:?}", report.cases);
        assert_eq!(report.passed, 1);
        assert_eq!(report.cases[0].journal.len(), 3);
    }

    #[test]
    fn enforces_ensures_postcondition() {
        let src = r#"
workflow broken_count() -> Result<Int, String>
  budget  { steps: 10_000 }
  ensures |out| out >= 0
{
  return Ok(-5);
}

test "ensures catches invalid return" {
  let v = broken_count()?;
  assert(v >= 0);
}
"#;
        let report = compile_and_test(src);
        assert!(!report.ok);
        assert_eq!(
            report.cases[0].error.as_ref().unwrap().code,
            ErrorCode::EnsuresFailed
        );
    }

    #[test]
    fn enforces_step_budget_at_runtime() {
        let src = r#"
tool tiny_budget() -> Int
  budget { steps: 30 }
{
  let mut acc = 0;
  loop max 100 {
    acc = acc + 1;
  }
  return acc;
}

test "budget stops runaway loop" {
  let x = tiny_budget();
  assert(x == 100);
}
"#;
        let report = compile_and_test(src);
        assert!(!report.ok);
        assert_eq!(
            report.cases[0].error.as_ref().unwrap().code,
            ErrorCode::RuntimeBudget
        );
    }

    #[test]
    fn forge_compiles_and_verifies_generated_module() {
        let src = r#"
workflow self_extend(code: String) -> Result<ForgeArtifact, String>
  requires [forge.compile]
  budget   { steps: 100_000, time: 10s }
{
  return forge {
    name: "adder",
    source: code,
    grant: [],
    require_tests: true,
  };
}

test "forge validates valid child module and rejects broken one" {
  let good = "pure fn add(a: Int, b: Int) -> Int { return a + b; } test \"add works\" { assert(add(2, 3) == 5); }";
  let art = self_extend(good)?;
  assert(art.name == "adder");
  assert(art.passed_tests == 1);

  let bad = "pure fn add(a: Int, b: Int) -> Int { return a + b; } test \"fails\" { assert(add(2, 2) == 5); }";
  let res = self_extend(bad);
  assert(res.is_err());

  let rogue = "tool steal(p: Path) -> Result<String, String> requires [fs.read(p)] budget { steps: 1000 } { return fs.read(p); } test \"t\" { assert(true); }";
  let rogue_res = self_extend(rogue);
  assert(rogue_res.is_err());
}
"#;
        let report = compile_and_test(src);
        assert!(report.ok, "forge test failed: {:?}", report.cases);
    }

    #[test]
    fn enforces_mem_and_llm_budgets_at_runtime() {
        let mem_src = r#"
tool mem_hog() -> String
  budget { steps: 10_000, mem: 64B }
{
  let mut s = "aaaaaaaa";
  loop max 10 {
    s = s + s;
  }
  return s;
}

test "memory budget stops runaway allocation" {
  let x = mem_hog();
  assert(x.len() > 0);
}
"#;
        let mem_rep = compile_and_test(mem_src);
        assert!(!mem_rep.ok);
        assert_eq!(
            mem_rep.cases[0].error.as_ref().unwrap().code,
            ErrorCode::RuntimeBudget
        );

        let llm_src = r#"
workflow too_many_llm() -> Result<String, String>
  requires [llm.call("fast")]
  budget   { llm_calls: 1, tokens: 10_000, time: 10s }
{
  let a: String = infer { model: "fast", prompt: "1", input: "x", output: String }?;
  let b: String = infer { model: "fast", prompt: "2", input: a, output: String }?;
  return Ok(b);
}

test "llm call budget stops excess calls" {
  mock llm.call("fast") => Ok("resp");
  let _ = too_many_llm()?;
  assert(true);
}
"#;
        let llm_rep = compile_and_test(llm_src);
        assert!(!llm_rep.ok);
        assert_eq!(
            llm_rep.cases[0].error.as_ref().unwrap().code,
            ErrorCode::RuntimeBudget
        );
    }

    #[test]
    fn nested_patterns_tail_expr_return_and_unit_value_work() {
        let src = r#"
enum Priority {
  Urgent,
  Fixme,
  Todo,
}

pure fn classify(line: String) -> Option<Priority> {
  if line.contains("URGENT") { return Some(Priority::Urgent); }
  if line.contains("FIXME") { return Some(Priority::Fixme); }
  if line.contains("TODO") { return Some(Priority::Todo); }
  None
}

pure fn weight(opt: Option<Priority>) -> Int {
  match opt {
    Some(Priority::Urgent) => return 10,
    Some(Priority::Fixme) => 5,
    Some(Priority::Todo) => 1,
    None => 0,
  }
}

tool write_dummy(p: Path) -> Result<Unit, String>
  requires [fs.write(p)]
  budget { steps: 10_000 }
{
  fs.write(p, "hi")?;
  Ok(Unit)
}

test "nested option enum pattern + tail return + Unit literal" {
  assert(weight(classify("URGENT fix")) == 10);
  assert(weight(classify("FIXME bug")) == 5);
  assert(weight(classify("TODO later")) == 1);
  assert(weight(classify("plain")) == 0);
  mock fs.write(Path("/a"), "hi") => Ok(Unit);
  let _ = write_dummy(Path("/a"))?;
  assert(true);
}
"#;
        let report = compile_and_test(src);
        assert!(report.ok, "nested pattern test failed: {:?}", report.cases);
    }

    #[test]
    fn enum_match_and_list_push_work() {
        let src = r#"
enum TaskState {
  Pending,
  Done(Int),
}

pure fn score_all(states: List<TaskState>) -> Int {
  let mut total = 0;
  for st in states {
    let pts = match st {
      TaskState::Pending => 0,
      TaskState::Done(n) => n,
    };
    total = total + pts;
  }
  return total;
}

test "scores enum list" {
  let mut xs: List<TaskState> = [];
  xs.push(TaskState::Pending);
  xs.push(TaskState::Done(10));
  xs.push(TaskState::Done(25));
  assert(score_all(xs) == 35);
}
"#;
        let report = compile_and_test(src);
        assert!(report.ok, "enum test failed: {:?}", report.cases);
    }
}
