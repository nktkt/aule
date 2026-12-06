# Aule

**Aule** is an AI-native, capability-safe, resource-bounded programming language and autonomous harness runtime built in Rust (zero external crate dependencies) for macOS.

It is designed for **zero-human-intervention autonomous workflows**: AI agents author both **workflows (harnesses)** and **local tools** in `.aule`, and the compiler + bounded bytecode VM enforce strict capability attenuation, secret isolation, resource budgets, and verification-gated self-extension (`forge`).

---

## Core Design Principles

1. **Zero Ambient Authority**: No global filesystem, network, or shell access. Every effect must be declared via `requires [...]` and can only be delegated as a subset (**least-privilege attenuation**).
2. **Bounded Everything**: Mandatory `budget { steps, mem, time, llm_calls, tokens }` on every `tool` and `workflow`. Unbounded `while` loops are forbidden in the grammar (`for` and `loop max N` only).
3. **3-Tier Effect Separation**:
   - `pure fn` — deterministic, side-effect free
   - `tool` — capability-scoped local operations (no `infer` / `forge`)
   - `workflow` — orchestration with `infer` (structured LLM calls), `forge` (self-extension), and `ensures` postconditions
4. **`Secret<String>` Isolation**: Secret values cannot flow into LLM prompts/inputs, logs, files, JSON serialization, or string coercion — enforced statically even when nested inside user-defined types.
5. **Verification-Gated Self-Extension (`forge`)**: Dynamically generated `.aule` modules are parsed, type/capability/secret-checked, double-lock verified against granted capabilities, and run through their built-in `test` suites before promotion.
6. **AI-First Diagnostics**: All CLI commands emit structured JSON diagnostics (`code`, `span`, `expected`, `available`, `hint`) optimized for 1-turn autonomous repair.

---

## Quick Start

```bash
# Run workspace tests
cargo test --workspace

# Check a module (JSON diagnostics by default, or --pretty)
cargo run --bin aule -- check examples/summarize_docs.aule --pretty

# Run built-in deterministic mock tests
cargo run --bin aule -- test examples/summarize_docs.aule --pretty
cargo run --bin aule -- test examples/self_forge.aule --pretty

# Inspect capabilities, budgets, bytecode counts, and auto-generated JSON Schemas
cargo run --bin aule -- inspect examples/summarize_docs.aule --json

# See static security checks in action (E_CAP_MISSING, E_SECRET_LEAK, E_CAP_ESCALATION, E_MATCH_NON_EXHAUSTIVE)
cargo run --bin aule -- check examples/security_violations.aule --json

# Canonical formatter
cargo run --bin aule -- fmt --check examples/summarize_docs.aule

# Execute with real sandboxed FS + macOS APFS clonefile(2) transaction & trace recording
cargo run --bin aule -- run examples/local_workspace_tx.aule \
  --entry build_markdown_index \
  --arg /tmp/my_docs \
  --grant fs.write:/tmp/my_docs \
  --record /tmp/trace.json \
  --pretty

# Deterministically replay a recorded trace 100% offline (zero FS/LLM calls)
cargo run --bin aule -- replay examples/local_workspace_tx.aule --trace /tmp/trace.json --pretty

# Autonomous zero-human-intervention goal execution (DeepSeek forges -> checks -> tests -> APFS executes -> promotes to toolbox)
export DEEPSEEK_API_KEY="sk-..."
cargo run --bin aule -- goal "Scan all markdown files and write SUMMARY.md" \
  --workspace /tmp/my_docs \
  --grant fs.write:/tmp/my_docs \
  --save-dir /tmp/forged_out \
  --promote md_summarizer \
  --pretty

# Manage the verified persistent toolbox (~/.aule/toolbox)
cargo run --bin aule -- toolbox promote examples/macos_toolbox_demo.aule --name macos_demo --desc "Spotlight + Notify helper" --pretty
cargo run --bin aule -- toolbox list --pretty

# Run an autonomous incremental watcher with transactional KV memory + APFS transactions
cargo run --bin aule -- watch examples/incremental_kv_watcher.aule \
  --workspace /tmp/my_docs \
  --grant fs.write:/tmp/my_docs \
  --grant kv.write:doc_sync \
  --on-change \
  --interval 2s \
  --pretty
```

---

## Workspace Structure

```text
crates/
├── aule-diag/     # Spans, error codes, structured JSON diagnostics, built-in RFC 8259 JSON engine
├── aule-syntax/   # Lexer, recursive-descent parser (`use`, nested patterns, 3-tier fns), AST, canonical formatter
├── aule-check/    # Bidirectional type checker, 3-tier effects, capability subsumption, Secret<T> isolation, JSON Schema
├── aule-vm/       # Bytecode compiler, budget-bounded stack VM, ensures verification, MockHost, offline forge verifier
├── aule-host/     # CapabilityPolicy, APFS clonefile(2), TransactionalKV, DeepSeek client, ReplayHost, GoalRunner, Watch, Toolbox, macOS native
└── aule-cli/      # Unified `aule` CLI (`check`, `test`, `inspect`, `fmt`, `run`, `replay`, `watch`, `goal`, `toolbox`)
docs/
└── SPEC_COMPACT.md  # Compact specification embedded into the binary for DeepSeek prompt injection
std/
└── goal.aule        # Bootstrap self-forging harness written in Aule itself
bench/
└── run_deepseek_bench.sh  # 5-task live DeepSeek benchmark suite (pass rate, first-shot, tokens, replay)
examples/
├── summarize_docs.aule
├── self_forge.aule
├── local_workspace_tx.aule
├── macos_toolbox_demo.aule
├── incremental_kv_watcher.aule
└── security_violations.aule
```

## Roadmap

- [x] **Phase 1**: Zero-dependency language core, static capability/secret/effect/budget checker, bounded bytecode VM, built-in `test`/`mock`, offline `forge` verifier, `aule` CLI
- [x] **Phase 2**: `aule-host` — sandboxed FS (symlink/traversal confinement), macOS APFS `clonefile(2)` copy-on-write transactions & auto-rollback, DeepSeek OpenAI-compatible provider (`fast` / `reason`, schema-validated auto-retry), `aule run` & deterministic offline `aule replay`
- [x] **Phase 3**: Full autonomous `aule goal` 4-gate self-forging & self-repairing harness loop (`check` → policy double-lock → built-in `test` → APFS transactional execution & rollback → artifact + replay trace persistence)
- [x] **Phase 4**: Verified persistent toolbox registry (`~/.aule/toolbox/`, `aule toolbox`, `use <mod>;` import resolution, automatic toolbox reuse & `--promote` in `aule goal`) + capability-gated macOS native integrations (`macos.notify`, `macos.spotlight`, `macos.keychain_get` → `Secret<String>`, `macos.clipboard_read` / `macos.clipboard_write`)
- [x] **v0.2**: Transactional persistent KV memory (`kv.read`/`kv.write` with atomic commit & rollback), autonomous `aule watch` daemon (change detection + anti-self-trigger guard), nested variant patterns, and live DeepSeek benchmark tuning (**100% pass, 80% first-shot, -68.5% tokens**)
