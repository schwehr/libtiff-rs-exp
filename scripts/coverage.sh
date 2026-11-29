#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

MIN_COV="${MIN_COV:-98.0}"
LLVM_PROFDATA="${LLVM_PROFDATA:-/usr/lib/llvm-22/bin/llvm-profdata}"
LLVM_COV="${LLVM_COV:-/usr/lib/llvm-22/bin/llvm-cov}"

if [ ! -x "$LLVM_PROFDATA" ] || [ ! -x "$LLVM_COV" ]; then
    echo "ERROR: Missing llvm-profdata ($LLVM_PROFDATA) or llvm-cov ($LLVM_COV)" >&2
    exit 1
fi

COV_DIR="$ROOT/target/coverage"
rm -rf "$COV_DIR"
mkdir -p "$COV_DIR"

PKG_ARGS=()
if [ "$#" -gt 0 ]; then
    PKG_ARGS=("$@")
else
    PKG_ARGS=(--workspace)
fi

echo "=== Running instrumented tests (${PKG_ARGS[*]}) ==="
export RUSTFLAGS="-C instrument-coverage -C debuginfo=2"
export LIBTIFF_RS_C_COVERAGE=1
export LLVM_PROFILE_FILE="$COV_DIR/prof-%p-%m.profraw"

# Discover exact test executables for the current build
BIN_LIST="$COV_DIR/test_bins.txt"
cargo test "${PKG_ARGS[@]}" --no-run --message-format=json \
    | python3 -c '
import json, sys
bins = []
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    if msg.get("reason") == "compiler-artifact" and msg.get("profile", {}).get("test") and msg.get("executable"):
        bins.append(msg["executable"])
for b in sorted(set(bins)):
    print(b)
' > "$BIN_LIST"

if [ ! -s "$BIN_LIST" ]; then
    echo "ERROR: No test binaries discovered." >&2
    exit 1
fi

cargo test "${PKG_ARGS[@]}"

# Optionally also run C ABI tests under instrumentation if built in target/c_abi_cov
if [ -x "$ROOT/tests/c_abi/run_tests.sh" ] && [ -f "$ROOT/dist/lib/libtiff.so.6" ]; then
    echo "=== Running C ABI tests under coverage instrumentation ==="
    LIBTIFF_RS_COV_RUN=1 "$ROOT/tests/c_abi/run_tests.sh" || true
fi

shopt -s nullglob
PROFRAWS=("$COV_DIR"/*.profraw)
shopt -u nullglob
if [ "${#PROFRAWS[@]}" -eq 0 ]; then
    echo "ERROR: No .profraw files generated in $COV_DIR" >&2
    exit 1
fi

PROFDATA="$COV_DIR/merged.profdata"
"$LLVM_PROFDATA" merge -sparse "${PROFRAWS[@]}" -o "$PROFDATA"

OBJ_ARGS=()
FIRST_BIN=""
while IFS= read -r bin; do
    if [ -x "$bin" ]; then
        if [ -z "$FIRST_BIN" ]; then
            FIRST_BIN="$bin"
        else
            OBJ_ARGS+=(--object "$bin")
        fi
    fi
done < "$BIN_LIST"

# Restrict coverage report to workspace library sources and C shims
# (ignoring build scripts and external test harnesses).
SRC_FILTERS=()
while IFS= read -r f; do
    SRC_FILTERS+=("$f")
done < <(find "$ROOT/crates" -path "*/src/*.rs" -o -path "*/src/**/*.rs" | sort)
while IFS= read -r f; do
    SRC_FILTERS+=("$f")
done < <(find "$ROOT/c_shim" -maxdepth 1 \( -name "*.c" -o -name "*.cpp" \) | sort)

echo "=== LLVM Coverage Report ==="
"$LLVM_COV" report "$FIRST_BIN" "${OBJ_ARGS[@]}" \
    --instr-profile="$PROFDATA" \
    --ignore-filename-regex='(.cargo/|/rustc/|build\.rs$|/tests/)' \
    "${SRC_FILTERS[@]}"

SUMMARY_JSON="$COV_DIR/summary.json"
"$LLVM_COV" export "$FIRST_BIN" "${OBJ_ARGS[@]}" \
    --instr-profile="$PROFDATA" \
    --summary-only \
    --ignore-filename-regex='(.cargo/|/rustc/|build\.rs$|/tests/)' \
    "${SRC_FILTERS[@]}" > "$SUMMARY_JSON"

python3 - "$SUMMARY_JSON" "$MIN_COV" "$ROOT" <<'PY'
import json, sys

summary_path, min_cov_str, root = sys.argv[1], sys.argv[2], sys.argv[3]
min_cov = float(min_cov_str)

with open(summary_path) as f:
    data = json.load(f)

files = data["data"][0]["files"]
totals = data["data"][0]["totals"]

def pct(obj):
    cnt = obj["count"]
    cov = obj["covered"]
    return 100.0 if cnt == 0 else (cov * 100.0 / cnt)

# Group by crate / c_shim
groups = {}
for entry in files:
    fn = entry["filename"]
    rel = fn[len(root) + 1:] if fn.startswith(root + "/") else fn
    if rel.startswith("crates/"):
        grp = "/".join(rel.split("/")[:2])
    elif rel.startswith("c_shim/"):
        grp = "c_shim"
    else:
        grp = "other"
    g = groups.setdefault(grp, {"lines_c": 0, "lines_n": 0, "reg_c": 0, "reg_n": 0})
    s = entry["summary"]
    g["lines_c"] += s["lines"]["covered"]
    g["lines_n"] += s["lines"]["count"]
    g["reg_c"] += s["regions"]["covered"]
    g["reg_n"] += s["regions"]["count"]

print("\n=== Per-Component Coverage Summary ===")
failed = False
for grp in sorted(groups):
    g = groups[grp]
    lp = 100.0 if g["lines_n"] == 0 else g["lines_c"] * 100.0 / g["lines_n"]
    rp = 100.0 if g["reg_n"] == 0 else g["reg_c"] * 100.0 / g["reg_n"]
    print(f"  {grp:20s}: lines={lp:6.2f}% ({g['lines_c']}/{g['lines_n']}), regions={rp:6.2f}% ({g['reg_c']}/{g['reg_n']})")
    if lp < min_cov or rp < min_cov:
        print(f"    FAIL: {grp} below {min_cov:.2f}% threshold", file=sys.stderr)
        failed = True

tot_l = pct(totals["lines"])
tot_r = pct(totals["regions"])
print(f"  {'TOTAL':20s}: lines={tot_l:6.2f}% ({totals['lines']['covered']}/{totals['lines']['count']}), regions={tot_r:6.2f}% ({totals['regions']['covered']}/{totals['regions']['count']})")

if tot_l < min_cov or tot_r < min_cov:
    print(f"ERROR: Total coverage ({tot_l:.2f}% lines, {tot_r:.2f}% regions) is below {min_cov:.2f}%!", file=sys.stderr)
    failed = True

if failed:
    sys.exit(1)
print(f"PASS: Coverage meets >= {min_cov:.2f}% across all components.")
PY
