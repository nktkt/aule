# Aule v0.1 — Compact Language Specification (AI Authoring Reference)

Aule is a strict, capability-safe, resource-bounded language for autonomous AI harnesses and local tools.

## 1. Top-Level Declarations (Only 6 Kinds)
0. `use module_name;` — Import verified declarations (`type`, `enum`, `pure fn`, `tool`, `workflow`) from a sibling `.aule` file or `~/.aule/toolbox/`.
1. `type Name { field: Type, ... }` — Record type (maps 1:1 to JSON Schema for `infer`).
2. `enum Name { UnitVariant, DataVariant(Type), ... }` — Tagged enum.
3. `pure fn name(p: Type, ...) -> RetType { ... }` — Pure deterministic function. NO `requires`, NO `budget`, NO host calls, NO `infer`/`forge`.
4. `tool name(p: Type, ...) -> RetType requires [...] budget { ... } [ensures |out| expr] { ... }` — Capability-scoped local tool. Can call `pure fn`, `tool`, and declared host capabilities. NO `infer`/`forge`.
5. `workflow name(p: Type, ...) -> RetType requires [...] budget { ... } [ensures |out| expr] { ... }` — Autonomous orchestration. Can call `pure fn`, `tool`, `workflow`, `infer`, `forge`.
6. `test "description" { ... }` — Deterministic offline test using `mock` and `assert`.

## 2. Types (No `null`, No Implicit Coercion)
- Primitives: `Int`, `Float`, `Bool`, `String`, `Bytes`, `Path`, `Duration`, `Unit`
- Protected secret: `Secret<String>` — Cannot be logged, serialized, passed to `infer`, written to disk, or converted to `String`. Only accepted by approved sinks (`http.get_auth`).
- Containers: `List<T>`, `Map<String, T>`, `Option<T>` (`Some(v)`, `None`), `Result<T, E>` (`Ok(v)`, `Err(e)`)
- Builtin records:
  - `HttpResponse { status: Int, body: String }`
  - `ForgeArtifact { name: String, passed_tests: Int, capabilities: List<String> }`
- Literals: `42`, `50_000`, `3.14`, `true`, `"text"`, `128KB` / `16MB` / `1GB` (type `Int`), `500ms` / `60s` / `5m` (type `Duration`), `[1, 2]`, `Map { "k": 1 }`, `TypeName { field: val }`, `EnumName::Variant` / `EnumName::Variant(val)`, `Path("/dir")`.

## 3. Control Flow (Unbounded `while` is Forbidden)
- `let x = expr;` / `let mut x: Type = expr;` / `x = expr;`
- `if cond { ... } else if cond2 { ... } else { ... }`
- `for item in list { ... }`
- `loop max N { ... }` (explicit positive integer bound `N` required; supports `break;` / `continue;`)
- `match expr { Pattern => expr, ... }` (**must be exhaustive**; patterns: `_`, `x`, literals, `Some(x)`, `None`, `Ok(v)`, `Err(e)`, `Enum::Variant`, `Enum::Variant(x)`)
- `expr?` (propagates `Err` in functions returning `Result`, or fails the test in `test`)
- `return expr;`

## 4. Capabilities (`requires [...]`)
- `fs.read(scope_path)` — Read files under `scope_path`
- `fs.write(scope_path)` — Write/remove files under `scope_path`
- `http.request(host)` — HTTP calls to `host`
- `llm.call(profile)` — LLM inference (`"fast"` = deepseek-chat, `"reason"` = deepseek-reasoner)
- `forge.compile` — Compile & test dynamically generated `.aule` source
- `forge.promote(namespace)` — Promote verified module to toolbox
- `secret.use(name)` — Read `Secret<String>` by name
- `sys.clock` — Read current timestamp
- `macos.notify` — Send macOS user notification
- `macos.spotlight(root)` — Spotlight search confined to `root`
- `macos.keychain(service)` — Read `Secret<String>` from macOS Keychain
- `macos.clipboard_read` / `macos.clipboard_write` — Read/write macOS clipboard

## 5. Budgets (`budget { ... }` — Mandatory on `tool` and `workflow`)
Keys: `steps` (`Int`), `mem` (`BytesSize`, e.g. `16MB`), `time` (`Duration`, e.g. `60s`), `llm_calls` (`Int`, `workflow` only), `tokens` (`Int`).

## 6. Host & Builtin Functions
- `fs.read(path: Path) -> Result<String, String>`
- `fs.read_many(paths: List<Path>, max_bytes: Int) -> Result<List<String>, String>`
- `fs.glob(root: Path, pattern: String) -> Result<List<Path>, String>`
- `fs.exists(path: Path) -> Result<Bool, String>`
- `fs.write(path: Path, content: String) -> Result<Unit, String>`
- `fs.remove(path: Path) -> Result<Unit, String>`
- `http.get(url: String) -> Result<HttpResponse, String>`
- `http.get_auth(url: String, header: String, secret: Secret<String>) -> Result<HttpResponse, String>`
- `secret.get(name: String) -> Result<Secret<String>, String>`
- `sys.now_ms() -> Int`
- `log.info(msg: String) -> Unit`
- `macos.notify(title: String, body: String) -> Result<Unit, String>`
- `macos.spotlight(root: Path, query: String) -> Result<List<Path>, String>`
- `macos.keychain_get(service: String, account: String) -> Result<Secret<String>, String>`
- `macos.clipboard_read() -> Result<String, String>`
- `macos.clipboard_write(text: String) -> Result<Unit, String>`
- Pure helpers: `int_to_string(Int) -> String`, `string_to_int(String) -> Result<Int, String>`, `json.encode(T) -> String`
- Methods:
  - `String`: `.len()`, `.trim()`, `.to_lower()`, `.to_upper()`, `.contains(s)`, `.starts_with(s)`, `.ends_with(s)`, `.split(sep)`, `.replace(a, b)`
  - `List<T>`: `.len()`, `.is_empty()`, `.push(x)`, `.get(i)`, `.contains(x)`, `.join(sep)` (for `List<String>`)
  - `Map<String, V>`: `.len()`, `.keys()`, `.get(k)`, `.contains_key(k)`, `.set(k, v)`
  - `Path`: `.to_string()`, `.join(seg)`, `.file_name()`, `.extension()`
  - `Option<T>`: `.is_some()`, `.is_none()`, `.unwrap_or(default)`
  - `Result<T, E>`: `.is_ok()`, `.is_err()`, `.unwrap_or(default)`

## 7. `infer` and `forge` (Workflow Only)
```rust
let out: Report = infer {
  model: "fast",              // "fast" | "reason"
  system: "Optional system.",
  prompt: "Instruction.",
  input: data,                // any non-Secret value
  output: Report,             // target Aule type (auto JSON Schema)
  retries: 2,
}?;

let art: ForgeArtifact = forge {
  name: "my_tool",
  source: generated_source,
  grant: [fs.read(root)],     // MUST be subset of parent `requires`
  require_tests: true,
}?;
```

## 8. Built-in Testing
```rust
test "deterministic check" {
  mock fs.glob("/repo", "**/*.md") => Ok([Path("/repo/README.md")]);
  mock llm.call("fast") => Ok(Report { ... });
  let r = my_workflow(Path("/repo"))?;
  assert(r.count > 0, "expected positive count");
}
```
