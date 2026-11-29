#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT/dist}"
DIST_LIB="$DIST_DIR/lib"
DIST_INC="$DIST_DIR/include"
TEST_DIR="$ROOT/tests/c_abi"

for req in "$DIST_LIB/libtiff.so.6" "$DIST_LIB/libtiffxx.so.6" "$DIST_LIB/libtiff.a" "$DIST_LIB/pkgconfig/libtiff-4.pc"; do
    if [ ! -f "$req" ]; then
        echo "ERROR: Missing artifact $req" >&2
        exit 1
    fi
done

echo "=== Verifying libtiff.a localized symbols match c_shim/libtiff_static.syms ==="
python3 - "$DIST_LIB/libtiff.a" "$ROOT/c_shim/libtiff_static.syms" <<'PY'
import subprocess, sys

lib_a, syms_file = sys.argv[1], sys.argv[2]
out = subprocess.check_output(["nm", "--defined-only", "-g", "--format=posix", lib_a], text=True)
actual = sorted({
    line.split()[0]
    for line in out.splitlines()
    if line and not line.endswith(":") and len(line.split()) >= 2
})
with open(syms_file, encoding="utf-8") as f:
    expected = sorted({line.strip() for line in f if line.strip()})

missing = sorted(set(expected) - set(actual))
extra = sorted(set(actual) - set(expected))
if missing or extra or len(actual) != 216:
    print(f"ERROR: libtiff.a symbol mismatch (got={len(actual)}, expected={len(expected)})", file=sys.stderr)
    if missing:
        print(f"  missing: {missing}", file=sys.stderr)
    if extra:
        print(f"  extra: {extra}", file=sys.stderr)
    sys.exit(1)
print(f"PASS: libtiff.a localized global symbols match c_shim/libtiff_static.syms 1:1 ({len(actual)} symbols).")
PY

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_c_abi_test.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
export TEST_WORK_DIR="$WORK"

mapfile -t PC_STATIC_FLAGS < <(
    PKG_CONFIG_PATH="$DIST_LIB/pkgconfig" pkg-config --static --cflags --libs libtiff-4 \
        | tr ' ' '\n' | sed '/^$/d'
)
STATIC_LINK_ARGS=()
for item in "${PC_STATIC_FLAGS[@]}"; do
    if [ "$item" = "-ltiff" ]; then
        STATIC_LINK_ARGS+=(-Wl,-Bstatic -ltiff -Wl,-Bdynamic)
    else
        STATIC_LINK_ARGS+=("$item")
    fi
done

run_suite_with_toolchain() {
    local label="$1"
    local cc="$2"
    local cxx="$3"
    local extra_cflags="${4:-}"
    local extra_cxxflags="${5:-}"
    local extra_static_flags="${6:-}"
    local run_static="${7:-1}"
    local out_sub="$WORK/$label"
    mkdir -p "$out_sub"

    echo "=== Building & running C ABI tests [$label: $cc / $cxx] ==="
    local c_base=(-std=c11 -Wall -Wextra -Werror -O2 -g -I"$DIST_INC")
    local cxx_base=(-std=c++17 -Wall -Wextra -Werror -O2 -g -I"$DIST_INC")
    if [ -n "$extra_cflags" ]; then
        # shellcheck disable=SC2206
        c_base+=($extra_cflags)
    fi
    if [ -n "$extra_cxxflags" ]; then
        # shellcheck disable=SC2206
        cxx_base+=($extra_cxxflags)
    fi

    "$cc" "${c_base[@]}" "$TEST_DIR/test_layout.c" \
        -L"$DIST_LIB" -Wl,-rpath,"$DIST_LIB" -ltiff \
        -o "$out_sub/test_layout"
    "$out_sub/test_layout"

    "$cc" "${c_base[@]}" "$TEST_DIR/test_c_api.c" \
        -L"$DIST_LIB" -Wl,-rpath,"$DIST_LIB" -ltiff -lpthread -lm \
        -o "$out_sub/test_c_api"
    "$out_sub/test_c_api" "$WORK"

    "$cxx" "${cxx_base[@]}" "$TEST_DIR/test_tiffxx.cpp" \
        -L"$DIST_LIB" -Wl,-rpath,"$DIST_LIB" -ltiffxx -ltiff \
        -o "$out_sub/test_tiffxx"
    "$out_sub/test_tiffxx"

    if [ "$run_static" = "1" ]; then
        local static_args=("${STATIC_LINK_ARGS[@]}")
        if [ -n "$extra_static_flags" ]; then
            # shellcheck disable=SC2206
            static_args+=($extra_static_flags)
        fi
        "$cc" -std=c11 -Wall -Wextra -Werror -O2 -g \
            "$TEST_DIR/test_static_api.c" \
            "${static_args[@]}" \
            -o "$out_sub/test_static_api"
        if ldd "$out_sub/test_static_api" | grep -q 'libtiff\.so'; then
            echo "ERROR: test_static_api linked libtiff.so dynamically instead of libtiff.a!" >&2
            exit 1
        fi
        "$out_sub/test_static_api" "$WORK"
    fi
}

if [ "${LIBTIFF_RS_COV_RUN:-0}" = "1" ]; then
    COV_CC="${CC:-clang}"
    COV_CXX="${CXX:-clang++}"
    run_suite_with_toolchain "cov" "$COV_CC" "$COV_CXX" "" "" "-fprofile-instr-generate" "1"
    exit 0
fi

GCC_BIN="${GCC:-gcc}"
GXX_BIN="${GXX:-g++}"
CLANG_BIN="${CLANG:-clang}"
CLANGXX_BIN="${CLANGXX:-clang++}"

run_suite_with_toolchain "gcc" "$GCC_BIN" "$GXX_BIN" "" "" "" "1"
run_suite_with_toolchain "clang" "$CLANG_BIN" "$CLANGXX_BIN" "" "" "" "1"

SAN_FLAGS="-fsanitize=address,undefined -fno-omit-frame-pointer"
echo "=== Running ASan + UBSan suite (detect_leaks=1) ==="
ASAN_OPTIONS="detect_leaks=1" \
UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1" \
    run_suite_with_toolchain "clang-asan-ubsan" "$CLANG_BIN" "$CLANGXX_BIN" "$SAN_FLAGS" "$SAN_FLAGS" "" "0"

echo "PASS: All C ABI, static archive, C++ tiffxx, and ASan/UBSan checks passed."
