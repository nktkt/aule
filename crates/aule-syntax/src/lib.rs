pub mod ast;
pub mod format;
pub mod lexer;
pub mod parser;

pub use ast::*;
pub use format::format_module;
pub use parser::parse_module;

#[cfg(test)]
mod tests {
    use super::*;
    use aule_diag::ErrorCode;

    #[test]
    fn parse_full_module() {
        let src = r##"
type Summary {
  file_count: Int,
  key_findings: List<String>,
}

enum Severity {
  Low,
  High(String),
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
  let result: Summary = infer {
    model: "fast",
    system: "Summarize.",
    prompt: "Extract key findings.",
    input: texts,
    output: Summary,
    retries: 2,
  }?;
  return Ok(result);
}

test "summarize_docs handles mocked input" {
  mock fs.glob("/docs", "**/*.md") => Ok([Path("/docs/a.md")]);
  mock fs.read_many([Path("/docs/a.md")], max_bytes: 128KB) => Ok(["# Hello"]);
  mock llm.call("fast") => Ok(Summary { file_count: 1, key_findings: ["ok"] });
  let res = summarize_docs(Path("/docs"))?;
  assert(is_non_empty(res));
}
"##;
        let (module, diags) = parse_module("test.aule", src);
        assert!(!diags.has_errors(), "unexpected errors: {:?}", diags.items);
        assert_eq!(module.items.len(), 6);

        // Round-trip format check
        let formatted = format_module(&module);
        let (module2, diags2) = parse_module("test.aule", &formatted);
        assert!(!diags2.has_errors(), "re-parse failed: {:?}", diags2.items);
        assert_eq!(module.items.len(), module2.items.len());
    }

    #[test]
    fn forbids_while_loop_with_helpful_hint() {
        let src = r#"
pure fn bad(x: Int) -> Int {
  while x > 0 {
    return x;
  }
  return 0;
}
"#;
        let (_, diags) = parse_module("bad.aule", src);
        assert!(diags.has_errors());
        assert_eq!(diags.items[0].code, ErrorCode::Parse);
        assert!(diags.items[0].hint.as_deref().unwrap().contains("loop max"));
    }
}
