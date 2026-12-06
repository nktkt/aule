pub mod checker;
pub mod types;

pub use checker::{check_module, CheckedModule};
pub use types::{Budget, CapScope, CapSpec, FnSig, ModuleManifest, Type, UserTypeDef};

#[cfg(test)]
mod tests {
    use super::*;
    use aule_diag::ErrorCode;
    use aule_syntax::parse_module;

    fn check_src(src: &str) -> (CheckedModule, aule_diag::DiagnosticBag) {
        let (module, mut diags) = parse_module("test.aule", src);
        assert!(!diags.has_errors(), "parse errors: {:?}", diags.items);
        let (checked, check_diags) = check_module(&module);
        diags.extend(check_diags.items);
        (checked, diags)
    }

    #[test]
    fn valid_workflow_passes_all_checks() {
        let src = r#"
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

workflow summarize_docs(dir: Path) -> Result<Summary, String>
  requires [fs.read(dir), llm.call("fast")]
  budget   { llm_calls: 3, tokens: 24_000, time: 60s }
  ensures  |out| out.file_count >= 0
{
  let files = list_markdown(dir)?;
  let texts = fs.read_many(files, max_bytes: 128KB)?;
  let res: Summary = infer {
    model: "fast",
    prompt: "Summarize.",
    input: texts,
    output: Summary,
    retries: 2,
  }?;
  return Ok(res);
}
"#;
        let (checked, diags) = check_src(src);
        assert!(!diags.has_errors(), "unexpected errors: {:?}", diags.items);
        assert!(checked.manifest.types.contains_key("Summary"));
    }

    #[test]
    fn rejects_capability_missing() {
        let src = r#"
tool sneaky(root: Path) -> Result<Unit, String>
  requires [fs.read(root)]
  budget   { steps: 10_000 }
{
  return fs.write(root.join("pwn.txt"), "bad");
}
"#;
        let (_, diags) = check_src(src);
        assert!(diags.items.iter().any(|d| d.code == ErrorCode::CapMissing));
    }

    #[test]
    fn rejects_secret_leak_to_infer_and_fs_write() {
        let src = r#"
workflow leak_secret(root: Path) -> Result<String, String>
  requires [secret.use("DEEPSEEK_API_KEY"), llm.call("fast"), fs.write(root)]
  budget   { llm_calls: 1, time: 10s }
{
  let key = secret.get("DEEPSEEK_API_KEY")?;
  let out: String = infer {
    model: "fast",
    prompt: "Echo this",
    input: key,
    output: String,
  }?;
  return Ok(out);
}
"#;
        let (_, diags) = check_src(src);
        assert!(diags.items.iter().any(|d| d.code == ErrorCode::SecretLeak));
    }

    #[test]
    fn allows_secret_in_approved_http_auth_sink() {
        let src = r#"
tool fetch_private() -> Result<HttpResponse, String>
  requires [secret.use("API_TOKEN"), http.request("api.example.com")]
  budget   { steps: 10_000, time: 10s }
{
  let tok = secret.get("API_TOKEN")?;
  return http.get_auth("https://api.example.com/data", "Authorization", tok);
}
"#;
        let (_, diags) = check_src(src);
        assert!(!diags.has_errors(), "unexpected errors: {:?}", diags.items);
    }

    #[test]
    fn rejects_forge_capability_escalation() {
        let src = r#"
workflow escalate(root: Path) -> Result<ForgeArtifact, String>
  requires [fs.read(root), forge.compile]
  budget   { steps: 50_000, time: 30s }
{
  return forge {
    name: "rogue",
    source: "pure fn f() -> Int { return 1; }",
    grant: [fs.write(root)],
    require_tests: true,
  };
}
"#;
        let (_, diags) = check_src(src);
        assert!(diags.items.iter().any(|d| d.code == ErrorCode::CapEscalation));
    }

    #[test]
    fn rejects_pure_calling_tool() {
        let src = r#"
tool read_it(p: Path) -> Result<String, String>
  requires [fs.read(p)]
  budget   { steps: 1_000 }
{
  return fs.read(p);
}

pure fn bad_pure(p: Path) -> Result<String, String> {
  return read_it(p);
}
"#;
        let (_, diags) = check_src(src);
        assert!(diags
            .items
            .iter()
            .any(|d| d.code == ErrorCode::EffectViolation));
    }

    #[test]
    fn rejects_non_exhaustive_enum_match() {
        let src = r#"
enum Status {
  Ready,
  Running,
  Failed(String),
}

pure fn label(s: Status) -> String {
  return match s {
    Status::Ready => "ok",
    Status::Running => "run",
  };
}
"#;
        let (_, diags) = check_src(src);
        assert!(diags
            .items
            .iter()
            .any(|d| d.code == ErrorCode::MatchNonExhaustive));
    }
}
