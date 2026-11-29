#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

MIN_COV="${MIN_COV:-98.0}"

SYSROOT_LLVM_BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | awk '/host:/ {print $2}')/bin"
if [ -x "$SYSROOT_LLVM_BIN/llvm-profdata" ] && [ -x "$SYSROOT_LLVM_BIN/llvm-cov" ]; then
    LLVM_PROFDATA="${LLVM_PROFDATA:-$SYSROOT_LLVM_BIN/llvm-profdata}"
    LLVM_COV="${LLVM_COV:-$SYSROOT_LLVM_BIN/llvm-cov}"
else
    LLVM_PROFDATA="${LLVM_PROFDATA:-/usr/lib/llvm-22/bin/llvm-profdata}"
    LLVM_COV="${LLVM_COV:-/usr/lib/llvm-22/bin/llvm-cov}"
fi

if [ ! -x "$LLVM_PROFDATA" ] || [ ! -x "$LLVM_COV" ]; then
    echo "ERROR: Missing llvm-profdata ($LLVM_PROFDATA) or llvm-cov ($LLVM_COV)" >&2
    exit 1
fi

if [ -x /usr/lib/llvm-22/bin/clang ]; then
    export LIBTIFF_RS_CC="${LIBTIFF_RS_CC:-/usr/lib/llvm-22/bin/clang}"
    export CC="${CC:-/usr/lib/llvm-22/bin/clang}"
fi
if [ -x /usr/lib/llvm-22/bin/clang++ ]; then
    export CXX="${CXX:-/usr/lib/llvm-22/bin/clang++}"
fi

export CARGO_TARGET_DIR="$ROOT/target/coverage-build"
COV_DIR="$ROOT/target/coverage"
rm -rf "$COV_DIR"
mkdir -p "$COV_DIR"

PKG_ARGS=()
REQUESTED_CRATES=()
if [ "$#" -gt 0 ]; then
    PKG_ARGS=("$@")
    i=1
    while [ $i -le $# ]; do
        arg="${!i}"
        if [ "$arg" = "-p" ] || [ "$arg" = "--package" ]; then
            i=$((i + 1))
            if [ $i -le $# ]; then
                REQUESTED_CRATES+=("${!i}")
            fi
        fi
        i=$((i + 1))
    done
else
    PKG_ARGS=(--workspace)
fi

echo "=== Running instrumented tests (${PKG_ARGS[*]}) ==="
export RUSTFLAGS="-C instrument-coverage -C debuginfo=2"
export LIBTIFF_RS_C_COVERAGE=1
export LLVM_PROFILE_FILE="$COV_DIR/prof-%p-%m.profraw"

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

EXTRA_OBJECTS=()
RUN_CAPI_COV=0
if [ "${#REQUESTED_CRATES[@]}" -eq 0 ]; then
    RUN_CAPI_COV=1
else
    for c in "${REQUESTED_CRATES[@]}"; do
        if [ "$c" = "tiff-capi" ] || [ "$c" = "tiff" ]; then
            RUN_CAPI_COV=1
        fi
    done
fi

if [ "$RUN_CAPI_COV" = "1" ]; then
    COV_DIST="$COV_DIR/dist"
    echo "=== Building instrumented libtiff.so.6 and libtiffxx.so.6 ==="
    DIST_DIR="$COV_DIST" \
    ALLOW_UNDEFINED_VERSION="${ALLOW_UNDEFINED_VERSION:-0}" \
    LINK_CODECS="${LINK_CODECS:-1}" \
        "$ROOT/scripts/build_release_libs.sh" debug

    EXTRA_OBJECTS+=("$COV_DIST/lib/libtiff.so.6.3.0" "$COV_DIST/lib/libtiffxx.so.6.3.0")

    if [ -x "$ROOT/tests/c_abi/run_tests.sh" ]; then
        echo "=== Running C ABI tests under coverage instrumentation ==="
        DIST_DIR="$COV_DIST" LIBTIFF_RS_COV_RUN=1 "$ROOT/tests/c_abi/run_tests.sh"
    else
        echo "=== Running C++ tiffxx smoke test under coverage instrumentation ==="
        SMOKE_CPP="$COV_DIR/smoke_tiffxx.cpp"
        SMOKE_BIN="$COV_DIR/smoke_tiffxx"
        cat > "$SMOKE_CPP" <<'EOF'
#include "tiffio.hxx"
#include <cassert>
#include <cstring>
#include <sstream>

int main() {
    const char *v = TIFFGetVersion();
    assert(v != nullptr && std::strstr(v, "4.7.2") != nullptr);

    std::ostringstream oss;
    std::istringstream iss("data");
    assert(TIFFStreamOpen(nullptr, &oss) == nullptr);
    assert(TIFFStreamOpen("mem", static_cast<std::ostream *>(nullptr)) == nullptr);
    assert(TIFFStreamOpen(nullptr, &iss) == nullptr);
    assert(TIFFStreamOpen("mem", static_cast<std::istream *>(nullptr)) == nullptr);
    assert(TIFFStreamOpen("mem", &oss) == nullptr);
    assert(TIFFStreamOpen("mem", &iss) == nullptr);
    return 0;
}
EOF
        "$CXX" -std=c++17 -O0 -g -I"$ROOT/include" "$SMOKE_CPP" \
            -L"$COV_DIST/lib" -ltiffxx -ltiff \
            -Wl,-rpath,"$COV_DIST/lib" \
            -o "$SMOKE_BIN"
        "$SMOKE_BIN"
    fi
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
for obj in "${EXTRA_OBJECTS[@]}"; do
    if [ -e "$obj" ]; then
        OBJ_ARGS+=(--object "$obj")
    fi
done

# Collect exact production source files in scope (never test files).
SRC_FILTERS=()
if [ "${#REQUESTED_CRATES[@]}" -eq 0 ]; then
    while IFS= read -r f; do
        SRC_FILTERS+=("$f")
    done < <(find "$ROOT/crates" -path "$ROOT/crates/*/src/*" -name "*.rs" ! -name "*_test.rs" ! -name "*_tests.rs" ! -path "*/src/tests/*" | sort)
    while IFS= read -r f; do
        SRC_FILTERS+=("$f")
    done < <(find "$ROOT/c_shim" -maxdepth 1 \( -name "*.c" -o -name "*.cpp" \) | sort)
else
    for c in "${REQUESTED_CRATES[@]}"; do
        crate_dir="$ROOT/crates/$c"
        if [ "$c" = "tiff" ]; then
            crate_dir="$ROOT/crates/tiff-capi"
        fi
        if [ -d "$crate_dir/src" ]; then
            while IFS= read -r f; do
                SRC_FILTERS+=("$f")
            done < <(find "$crate_dir/src" -name "*.rs" ! -name "*_test.rs" ! -name "*_tests.rs" ! -path "*/src/tests/*" | sort)
        fi
        if [ "$c" = "tiff-codecs" ]; then
            SRC_FILTERS+=("$ROOT/c_shim/jpeg_bridge.c")
        elif [ "$c" = "tiff-capi" ] || [ "$c" = "tiff" ]; then
            SRC_FILTERS+=("$ROOT/c_shim/variadic_shim.c" "$ROOT/c_shim/tiffxx.cpp")
        fi
    done
fi

if [ "${#SRC_FILTERS[@]}" -eq 0 ]; then
    echo "ERROR: No production source files matched filter." >&2
    exit 1
fi

IGNORE_RE='(\.cargo/|/rustc/|build\.rs$|_tests?\.rs$|/src/tests/|/tests/)'

echo "=== LLVM Coverage Report ==="
"$LLVM_COV" report "$FIRST_BIN" "${OBJ_ARGS[@]}" \
    --instr-profile="$PROFDATA" \
    --ignore-filename-regex="$IGNORE_RE" \
    "${SRC_FILTERS[@]}"

SUMMARY_JSON="$COV_DIR/summary.json"
"$LLVM_COV" export "$FIRST_BIN" "${OBJ_ARGS[@]}" \
    --instr-profile="$PROFDATA" \
    --summary-only \
    --ignore-filename-regex="$IGNORE_RE" \
    "${SRC_FILTERS[@]}" > "$SUMMARY_JSON"

EXPECTED_LIST="$COV_DIR/expected_files.txt"
printf '%s\n' "${SRC_FILTERS[@]}" > "$EXPECTED_LIST"

python3 - "$SUMMARY_JSON" "$EXPECTED_LIST" "$MIN_COV" "$ROOT" <<'PY'
import json, sys

summary_path, expected_path, min_cov_str, root = sys.argv[1:5]
min_cov = float(min_cov_str)

with open(summary_path) as f:
    data = json.load(f)
with open(expected_path) as f:
    expected = [line.strip() for line in f if line.strip()]

files = data["data"][0]["files"]
totals = data["data"][0]["totals"]

by_file = {entry["filename"]: entry["summary"] for entry in files}

def pct(obj):
    cnt = obj["count"]
    cov = obj["covered"]
    if cnt == 0:
        return None
    return cov * 100.0 / cnt

failed = False
missing = [p for p in expected if p not in by_file]
if missing:
    print("ERROR: Expected production files missing from coverage report:", file=sys.stderr)
    for m in missing:
        print(f"  MISSING: {m}", file=sys.stderr)
    failed = True

groups = {}
c_shim_files = []
for fn in expected:
    s = by_file.get(fn)
    if s is None:
        continue
    rel = fn[len(root) + 1:] if fn.startswith(root + "/") else fn
    fl_p = pct(s["lines"])
    fr_p = pct(s["regions"])
    if s["lines"]["count"] == 0 or s["regions"]["count"] == 0:
        print(f"ERROR: Zero instrumented lines/regions in {rel}", file=sys.stderr)
        failed = True
    elif fl_p < min_cov or fr_p < min_cov:
        print(f"ERROR: File {rel} below {min_cov:.2f}% (lines={fl_p:.2f}%, regions={fr_p:.2f}%)", file=sys.stderr)
        failed = True
    if rel.startswith("c_shim/"):
        c_shim_files.append((rel, s))
    if rel.startswith("crates/"):
        grp = "/".join(rel.split("/")[:2])
    else:
        grp = rel
    g = groups.setdefault(grp, {"lines_c": 0, "lines_n": 0, "reg_c": 0, "reg_n": 0, "fn_c": 0, "fn_n": 0})
    g["lines_c"] += s["lines"]["covered"]
    g["lines_n"] += s["lines"]["count"]
    g["reg_c"] += s["regions"]["covered"]
    g["reg_n"] += s["regions"]["count"]
    g["fn_c"] += s["functions"]["covered"]
    g["fn_n"] += s["functions"]["count"]

print("\n=== Per-Component Coverage Summary (Production Sources Only) ===")
for grp in sorted(groups):
    g = groups[grp]
    lp = 0.0 if g["lines_n"] == 0 else g["lines_c"] * 100.0 / g["lines_n"]
    rp = 0.0 if g["reg_n"] == 0 else g["reg_c"] * 100.0 / g["reg_n"]
    fp = 0.0 if g["fn_n"] == 0 else g["fn_c"] * 100.0 / g["fn_n"]
    print(f"  {grp:24s}: lines={lp:6.2f}% ({g['lines_c']}/{g['lines_n']}), regions={rp:6.2f}% ({g['reg_c']}/{g['reg_n']}), funcs={fp:6.2f}% ({g['fn_c']}/{g['fn_n']})")
    if lp < min_cov or rp < min_cov:
        print(f"    FAIL: {grp} below {min_cov:.2f}% threshold", file=sys.stderr)
        failed = True

tot_l = pct(totals["lines"])
tot_r = pct(totals["regions"])
tot_f = pct(totals["functions"])
if tot_l is None or tot_r is None:
    print("ERROR: Empty coverage totals.", file=sys.stderr)
    sys.exit(1)

print(f"  {'TOTAL':24s}: lines={tot_l:6.2f}% ({totals['lines']['covered']}/{totals['lines']['count']}), regions={tot_r:6.2f}% ({totals['regions']['covered']}/{totals['regions']['count']}), funcs={tot_f:6.2f}% ({totals['functions']['covered']}/{totals['functions']['count']})")

if tot_l < min_cov or tot_r < min_cov:
    print(f"ERROR: Total coverage ({tot_l:.2f}% lines, {tot_r:.2f}% regions) is below {min_cov:.2f}%!", file=sys.stderr)
    failed = True

if failed:
    sys.exit(1)
print(f"PASS: Coverage meets >= {min_cov:.2f}% across all production files and components.")
PY
