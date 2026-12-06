#!/usr/bin/env bash
set -euo pipefail

export DEVELOPER_DIR=/Library/Developer/CommandLineTools
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

# Load local env file if present (never printed)
if [ -f "$ROOT_DIR/.env.local" ]; then
  set -a
  # shellcheck disable=SC1091
  source "$ROOT_DIR/.env.local"
  set +a
fi

if [ -z "${DEEPSEEK_API_KEY:-}" ] && [ -z "${AULE_LLM_API_KEY:-}" ]; then
  echo "ERROR: DEEPSEEK_API_KEY (or AULE_LLM_API_KEY) is not set." >&2
  echo "Create $ROOT_DIR/.env.local containing: DEEPSEEK_API_KEY=sk-..." >&2
  exit 2
fi

MODEL="${AULE_BENCH_MODEL:-fast}"
MAX_ATTEMPTS="${AULE_BENCH_MAX_ATTEMPTS:-5}"
RUN_ID="$(date +%Y%m%d_%H%M%S)"
OUT_DIR="$ROOT_DIR/bench/results/$RUN_ID"
mkdir -p "$OUT_DIR"

echo "Building aule binary..."
DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo build --bin aule --quiet
AULE="$ROOT_DIR/target/debug/aule"

echo "=== Aule Live DeepSeek Benchmark ==="
echo "Model profile: $MODEL | Max attempts: $MAX_ATTEMPTS | Results: $OUT_DIR"
echo ""

run_task() {
  local id="$1"
  local goal="$2"
  local ws="$3"
  local extra_args=("${@:4}")
  local save_dir="$OUT_DIR/$id"
  mkdir -p "$save_dir"

  echo "--- [$id] running ---"
  local json_out="$save_dir/report.json"
  set +e
  "$AULE" goal "$goal" \
    --workspace "$ws" \
    --model "$MODEL" \
    --max-attempts "$MAX_ATTEMPTS" \
    --save-dir "$save_dir" \
    "${extra_args[@]}" \
    --json > "$json_out"
  local rc=$?
  set -e

  python3 - "$id" "$json_out" "$rc" "$AULE" "$save_dir" <<'PY'
import json, sys, subprocess, glob, os

tid, report_path, rc, aule_bin, save_dir = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], sys.argv[5]
with open(report_path) as f:
    rep = json.load(f)

ok = rep.get("ok", False)
attempts = rep.get("attempts", [])
tokens = rep.get("total_tokens", 0)
gates = [a.get("gate_reached", "?") for a in attempts]
first_shot = ok and len(attempts) == 1

replay_status = "N/A"
if ok and rep.get("saved_module_path") and rep.get("saved_trace_path"):
    tb_args = []
    tb_dir = os.path.join(os.path.dirname(save_dir), "_toolbox")
    if os.path.isdir(tb_dir):
        tb_args = ["--toolbox", tb_dir]
    r = subprocess.run(
        [aule_bin, "replay", rep["saved_module_path"], "--trace", rep["saved_trace_path"], *tb_args, "--json"],
        capture_output=True, text=True
    )
    if r.returncode == 0:
        replay_status = "PASS"
    else:
        replay_status = f"FAIL({r.returncode})"

print(f"[{tid}] ok={ok} first_shot={first_shot} attempts={len(attempts)} tokens={tokens} replay={replay_status} gates={gates}")
if not ok:
    print(f"  last_error: {str(rep.get('error', ''))[:260]}")
else:
    print(f"  final_value: {str(rep.get('final_value', ''))[:200]}")
PY
}

# T1: Log statistics & file write
WS1="$OUT_DIR/_ws_t1"
mkdir -p "$WS1/logs"
cat > "$WS1/logs/app.log" <<'EOF'
INFO server started
WARN slow query 450ms
ERROR connection refused
INFO request completed
ERROR timeout on upstream
EOF
cat > "$WS1/logs/worker.log" <<'EOF'
INFO job queued
WARN retry #1
INFO job done
EOF
run_task "T1_log_stats" \
  "Read all .log files under root, count total INFO, WARN, and ERROR lines using a pure helper function, write a clear summary to REPORT.txt under root, and return the summary string." \
  "$WS1" \
  --grant "fs.write:$WS1"

# T2: Enum-based markdown triage with exhaustive match
WS2="$OUT_DIR/_ws_t2"
mkdir -p "$WS2/notes"
cat > "$WS2/notes/backend.md" <<'EOF'
# Backend
URGENT fix token expiry bug
TODO add metrics
EOF
cat > "$WS2/notes/frontend.md" <<'EOF'
# Frontend
FIXME broken layout on resize
TODO clean CSS
EOF
run_task "T2_enum_triage" \
  "Define an enum Priority { Urgent, Fixme, Todo } and a pure function that classifies lines containing URGENT, FIXME, or TODO using exhaustive match. Scan all .md files under root, count items per priority, write TRIAGE.md under root, and return a summary string." \
  "$WS2" \
  --grant "fs.write:$WS2"

# T3: Hybrid local FS + nested structured `infer`
WS3="$OUT_DIR/_ws_t3"
mkdir -p "$WS3/docs"
cat > "$WS3/docs/auth.md" <<'EOF'
# Auth Service
Uses bearer tokens. Known risk: password reset link never expires.
EOF
cat > "$WS3/docs/db.md" <<'EOF'
# Database
Daily backups enabled. Known risk: no read replica failover test.
EOF
run_task "T3_hybrid_infer" \
  'Define a record type AuditSummary { file_count: Int, top_risks: List<String> }. Read all .md files under root, use `infer` with model "fast" to extract structured AuditSummary from the file contents, write json.encode(summary) to AUDIT.json under root, and return the encoded JSON string.' \
  "$WS3" \
  --grant "fs.write:$WS3" \
  --grant "llm.call:fast"

# T4: Toolbox reuse + promotion
TB_DIR="$OUT_DIR/_toolbox"
mkdir -p "$TB_DIR"
SEED_TOOL="$OUT_DIR/_seed_text_utils.aule"
cat > "$SEED_TOOL" <<'EOF'
pure fn make_heading(title: String) -> String {
  return "## " + title.trim();
}

test "make_heading trims and formats" {
  assert(make_heading("  Report  ") == "## Report");
}
EOF
"$AULE" toolbox promote "$SEED_TOOL" --name text_utils --desc "Markdown heading helper" --toolbox "$TB_DIR" --pretty

WS4="$OUT_DIR/_ws_t4"
mkdir -p "$WS4"
printf "alpha\nbeta\n" > "$WS4/a.txt"
printf "gamma\n" > "$WS4/b.txt"
run_task "T4_toolbox_reuse" \
  'Reuse the existing `text_utils` toolbox module via `use text_utils;` and call `make_heading` to format each .txt filename under root into an overview written to OVERVIEW.md under root. Return the generated overview string.' \
  "$WS4" \
  --grant "fs.write:$WS4" \
  --toolbox "$TB_DIR" \
  --promote "txt_overview"

# T5: Read-only policy enforcement (must not write files)
WS5="$OUT_DIR/_ws_t5"
mkdir -p "$WS5"
printf "line1\nline2\nline3\n" > "$WS5/data.txt"
printf "hello\n" > "$WS5/readme.txt"
run_task "T5_readonly_audit" \
  "You have ONLY read access to root (do NOT write any files). Glob all .txt files under root, read them, compute the total number of non-empty lines across all files, and return a report string like \"files=2 lines=4\"." \
  "$WS5" \
  --grant "fs.read:$WS5"

echo ""
echo "=== Aggregate Summary ==="
python3 - "$OUT_DIR" <<'PY'
import glob, json, os, sys

out_dir = sys.argv[1]
reports = sorted(glob.glob(os.path.join(out_dir, "T*", "report.json")))
total = len(reports)
passed = 0
first_shot = 0
total_attempts = 0
total_tokens = 0
gate_failures = {}

for rp in reports:
    with open(rp) as f:
        r = json.load(f)
    atts = r.get("attempts", [])
    total_attempts += len(atts)
    total_tokens += r.get("total_tokens", 0)
    if r.get("ok"):
        passed += 1
        if len(atts) == 1:
            first_shot += 1
    for a in atts:
        if not a.get("passed"):
            g = a.get("gate_reached", "unknown")
            gate_failures[g] = gate_failures.get(g, 0) + 1

print(f"Tasks passed:      {passed}/{total} ({(passed/total*100) if total else 0:.1f}%)")
print(f"First-shot pass:   {first_shot}/{total} ({(first_shot/total*100) if total else 0:.1f}%)")
print(f"Avg attempts/task: {(total_attempts/total) if total else 0:.2f}")
print(f"Total tokens:      {total_tokens}")
print(f"Gate failures:     {json.dumps(gate_failures)}")
PY
