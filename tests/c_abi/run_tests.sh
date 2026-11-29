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

run_suite_with_toolchain() {
    local label="$1"
    local cur_dist="$2"
    local cc="$3"
    local cxx="$4"
    local extra_cflags="${5:-}"
    local extra_cxxflags="${6:-}"
    local extra_static_flags="${7:-}"
    local run_static="${8:-1}"
    local run_static_cxx="${9:-0}"
    local cur_lib="$cur_dist/lib"
    local cur_inc="$cur_dist/include"
    local out_sub="$WORK/$label"
    mkdir -p "$out_sub"

    echo "=== Building & running C ABI tests [$label: $cc / $cxx against $cur_dist] ==="
    local c_base=(-std=c11 -Wall -Wextra -Werror -O2 -g -I"$cur_inc")
    local cxx_base=(-std=c++17 -Wall -Wextra -Werror -O2 -g -I"$cur_inc")
    if [ -n "$extra_cflags" ]; then
        # shellcheck disable=SC2206
        c_base+=($extra_cflags)
    fi
    if [ -n "$extra_cxxflags" ]; then
        # shellcheck disable=SC2206
        cxx_base+=($extra_cxxflags)
    fi

    "$cc" "${c_base[@]}" "$TEST_DIR/test_layout.c" \
        -L"$cur_lib" -Wl,-rpath,"$cur_lib" -ltiff \
        -o "$out_sub/test_layout"
    LD_LIBRARY_PATH="$cur_lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$out_sub/test_layout"

    "$cc" "${c_base[@]}" "$TEST_DIR/test_c_api.c" \
        -L"$cur_lib" -Wl,-rpath,"$cur_lib" -ltiff -lpthread -lm \
        -o "$out_sub/test_c_api"
    LD_LIBRARY_PATH="$cur_lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$out_sub/test_c_api" "$WORK"

    "$cxx" "${cxx_base[@]}" "$TEST_DIR/test_tiffxx.cpp" \
        -L"$cur_lib" -Wl,-rpath,"$cur_lib" -ltiffxx -ltiff \
        -o "$out_sub/test_tiffxx"
    LD_LIBRARY_PATH="$cur_lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$out_sub/test_tiffxx"

    if [ "$run_static" = "1" ] || [ "$run_static_cxx" = "1" ]; then
        local -a pc_static_flags=()
        mapfile -t pc_static_flags < <(
            PKG_CONFIG_PATH="$cur_lib/pkgconfig" pkg-config --static --cflags --libs libtiff-4 \
                | tr ' ' '\n' | sed '/^$/d'
        )
        local -a static_c_args=()
        local -a static_cxx_args=()
        local item
        for item in "${pc_static_flags[@]}"; do
            if [ "$item" = "-ltiff" ]; then
                static_c_args+=(-Wl,-Bstatic -ltiff -Wl,-Bdynamic)
                static_cxx_args+=(-Wl,-Bstatic -ltiffxx -ltiff -Wl,-Bdynamic)
            else
                static_c_args+=("$item")
                static_cxx_args+=("$item")
            fi
        done
        if [ -n "$extra_static_flags" ]; then
            # shellcheck disable=SC2206
            static_c_args+=($extra_static_flags)
            # shellcheck disable=SC2206
            static_cxx_args+=($extra_static_flags)
        fi

        if [ "$run_static" = "1" ]; then
            "$cc" -std=c11 -Wall -Wextra -Werror -O2 -g \
                "$TEST_DIR/test_static_api.c" \
                "${static_c_args[@]}" \
                -o "$out_sub/test_static_api"
            if ldd "$out_sub/test_static_api" | grep -q 'libtiff\.so'; then
                echo "ERROR: test_static_api linked libtiff.so dynamically instead of libtiff.a!" >&2
                exit 1
            fi
            "$out_sub/test_static_api" "$WORK"
        fi

        if [ "$run_static_cxx" = "1" ]; then
            "$cxx" -std=c++17 -Wall -Wextra -Werror -O2 -g \
                "$TEST_DIR/test_tiffxx.cpp" \
                "${static_cxx_args[@]}" \
                -o "$out_sub/test_tiffxx_static"
            if ldd "$out_sub/test_tiffxx_static" | grep -qE 'libtiff(xx)?\.so'; then
                echo "ERROR: test_tiffxx_static linked libtiff/libtiffxx dynamically instead of static archives!" >&2
                exit 1
            fi
            "$out_sub/test_tiffxx_static"
        fi
    fi
}

if [ "${LIBTIFF_RS_COV_RUN:-0}" = "1" ]; then
    COV_CC="${CC:-clang}"
    COV_CXX="${CXX:-clang++}"
    run_suite_with_toolchain "cov" "$DIST_DIR" "$COV_CC" "$COV_CXX" "" "" "-fprofile-instr-generate" "1" "0"
    exit 0
fi

DEFAULT_CLANG="clang"
DEFAULT_CLANGXX="clang++"
if [ -x /usr/lib/llvm-22/bin/clang ]; then
    DEFAULT_CLANG="/usr/lib/llvm-22/bin/clang"
fi
if [ -x /usr/lib/llvm-22/bin/clang++ ]; then
    DEFAULT_CLANGXX="/usr/lib/llvm-22/bin/clang++"
fi

GCC_BIN="${GCC:-gcc}"
GXX_BIN="${GXX:-g++}"
CLANG_BIN="${CLANG:-$DEFAULT_CLANG}"
CLANGXX_BIN="${CLANGXX:-$DEFAULT_CLANGXX}"

run_suite_with_toolchain "gcc" "$DIST_DIR" "$GCC_BIN" "$GXX_BIN" "" "" "" "1" "1"
run_suite_with_toolchain "clang" "$DIST_DIR" "$CLANG_BIN" "$CLANGXX_BIN" "" "" "" "1" "1"

echo "=== Building ASan + UBSan instrumented dist in $WORK/dist-san ==="
CC="$CLANG_BIN" \
CXX="$CLANGXX_BIN" \
LIBTIFF_RS_CC="$CLANG_BIN" \
SANITIZE=1 \
DIST_DIR="$WORK/dist-san" \
CARGO_TARGET_DIR="$WORK/target-san" \
DIST_RPATH=1 \
    "$ROOT/scripts/build_release_libs.sh" debug

SAN_FLAGS="-fsanitize=address,undefined -fno-omit-frame-pointer -O1"
echo "=== Running ASan + UBSan suite (detect_leaks=1) against instrumented c_shim/* ==="
ASAN_OPTIONS="detect_leaks=1" \
UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1" \
    run_suite_with_toolchain "clang-asan-ubsan" "$WORK/dist-san" "$CLANG_BIN" "$CLANGXX_BIN" \
        "$SAN_FLAGS" "$SAN_FLAGS" "$SAN_FLAGS" "1" "1"

echo "PASS: All C ABI, static C/C++ archive, C++ tiffxx, and instrumented ASan/UBSan checks passed."
