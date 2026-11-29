#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HARNESS_DIR="$ROOT/tests/downstream"
DIST_DIR="${DIST_DIR:-$ROOT/dist}"
DIST_LIB="$DIST_DIR/lib"
DIST_INC="$DIST_DIR/include"

ARCH_DIR="$(dpkg-architecture -qDEB_HOST_MULTIARCH 2>/dev/null || echo "$(uname -m)-linux-gnu")"
SYS_LIB_DIR="/usr/lib/$ARCH_DIR"
if [ ! -f "$SYS_LIB_DIR/libtiff.so.6" ] && command -v pkg-config >/dev/null 2>&1; then
    PC_LIBDIR="$(env -u PKG_CONFIG_PATH pkg-config --variable=libdir libtiff-4 2>/dev/null || true)"
    if [ -n "$PC_LIBDIR" ] && [ -f "$PC_LIBDIR/libtiff.so.6" ]; then
        SYS_LIB_DIR="$PC_LIBDIR"
    fi
fi
if [ ! -f "$SYS_LIB_DIR/libtiff.so.6" ]; then
    SYS_LIB_DIR="/usr/lib/x86_64-linux-gnu"
fi
SYS_INC_DIR="/usr/include/$ARCH_DIR"
if [ ! -f "$SYS_INC_DIR/tiffio.h" ]; then
    SYS_INC_DIR="/usr/include/x86_64-linux-gnu"
fi

for req in \
    "$DIST_LIB/libtiff.so.6" \
    "$DIST_LIB/libtiffxx.so.6" \
    "$DIST_INC/tiff.h" \
    "$DIST_INC/tiffio.h" \
    "$DIST_INC/tiffio.hxx" \
    "$SYS_LIB_DIR/libtiff.so.6" \
    "$SYS_LIB_DIR/libtiffxx.so.6" \
    "$SYS_INC_DIR/tiffio.h"
do
    if [ ! -f "$req" ]; then
        echo "ERROR: Missing required artifact or header: $req" >&2
        exit 1
    fi
done

REAL_DIST_LIB="$(cd "$DIST_LIB" && pwd -P)"
REAL_SYS_LIB_DIR="$(cd "$SYS_LIB_DIR" && pwd -P)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_s7_harness.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

GCC_BIN="${GCC:-gcc}"
GXX_BIN="${GXX:-g++}"

DEFAULT_CLANG="clang"
DEFAULT_CLANGXX="clang++"
if [ -x /usr/lib/llvm-22/bin/clang ]; then
    DEFAULT_CLANG="/usr/lib/llvm-22/bin/clang"
fi
if [ -x /usr/lib/llvm-22/bin/clang++ ]; then
    DEFAULT_CLANGXX="/usr/lib/llvm-22/bin/clang++"
fi
CLANG_BIN="${CLANG:-$DEFAULT_CLANG}"
CLANGXX_BIN="${CLANGXX:-$DEFAULT_CLANGXX}"

verify_ld_debug_libs() {
    local name="$1"
    local ld_log="$2"
    local need_xx="$3"

    if [ "$REAL_DIST_LIB" = "$REAL_SYS_LIB_DIR" ]; then
        echo "ERROR: [$name] REAL_DIST_LIB ($REAL_DIST_LIB) equals SYS_LIB_DIR ($REAL_SYS_LIB_DIR); refusing false positive" >&2
        return 1
    fi

    if ! grep -Fq "calling init: $DIST_LIB/libtiff.so.6" "$ld_log" \
        && ! grep -Fq "calling init: $REAL_DIST_LIB/libtiff.so.6" "$ld_log"; then
        echo "ERROR: [$name] LD_DEBUG=libs did not observe init of $DIST_LIB/libtiff.so.6" >&2
        grep -E 'libtiff|calling init:' "$ld_log" >&2 || true
        return 1
    fi
    if grep -Fq "$SYS_LIB_DIR/libtiff" "$ld_log"; then
        echo "ERROR: [$name] LD_DEBUG=libs unexpectedly referenced system $SYS_LIB_DIR/libtiff*" >&2
        grep -F "$SYS_LIB_DIR/libtiff" "$ld_log" >&2 || true
        return 1
    fi
    if [ "$need_xx" = "1" ]; then
        if ! grep -Fq "calling init: $DIST_LIB/libtiffxx.so.6" "$ld_log" \
            && ! grep -Fq "calling init: $REAL_DIST_LIB/libtiffxx.so.6" "$ld_log"; then
            echo "ERROR: [$name] LD_DEBUG=libs did not observe init of $DIST_LIB/libtiffxx.so.6" >&2
            grep -E 'libtiff|calling init:' "$ld_log" >&2 || true
            return 1
        fi
    fi
    echo "OK: [$name] LD_DEBUG=libs verified $DIST_LIB/libtiff.so.6$([ "$need_xx" = "1" ] && echo " + libtiffxx.so.6")"
}

FAILED=0

run_parity_case() {
    local name="$1"
    local lang="$2"
    local src="$3"
    local need_xx="$4"

    local build_dir="$WORK/build/$name"
    local run_ours="$WORK/run-ours/$name"
    local run_sys="$WORK/run-sys/$name"
    mkdir -p "$build_dir" "$run_ours" "$run_sys"

    local -a libs_ours=(-ltiff)
    local -a libs_sys=(-ltiff)
    if [ "$need_xx" = "1" ]; then
        libs_ours=(-ltiffxx -ltiff)
        libs_sys=(-ltiffxx -ltiff)
    fi
    if [ "$lang" = "c" ]; then
        libs_ours+=(-lm)
        libs_sys+=(-lm)
    fi

    echo "=== Building $name (ours=$DIST_DIR vs system=$SYS_LIB_DIR) ==="
    if [ "$lang" = "c" ]; then
        "$GCC_BIN" -std=c11 -Wall -Wextra -Werror -O2 -g \
            "$src" -I"$DIST_INC" -L"$DIST_LIB" -Wl,-rpath,"$DIST_LIB" \
            "${libs_ours[@]}" -o "$build_dir/${name}_ours"
        "$GCC_BIN" -std=c11 -Wall -Wextra -Werror -O2 -g \
            "$src" -I"$SYS_INC_DIR" -L"$SYS_LIB_DIR" -Wl,-rpath,"$SYS_LIB_DIR" \
            "${libs_sys[@]}" -o "$build_dir/${name}_sys"
    else
        "$GXX_BIN" -std=c++17 -fexceptions -Wall -Wextra -Werror -O2 -g \
            "$src" -I"$DIST_INC" -L"$DIST_LIB" -Wl,-rpath,"$DIST_LIB" \
            "${libs_ours[@]}" -o "$build_dir/${name}_ours"
        "$GXX_BIN" -std=c++17 -fexceptions -Wall -Wextra -Werror -O2 -g \
            "$src" -I"$SYS_INC_DIR" -L"$SYS_LIB_DIR" -Wl,-rpath,"$SYS_LIB_DIR" \
            "${libs_sys[@]}" -o "$build_dir/${name}_sys"
    fi

    env -u LD_LIBRARY_PATH "$build_dir/${name}_sys" "$run_sys" > "$build_dir/sys.out"
    LD_DEBUG=libs LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        "$build_dir/${name}_ours" "$run_ours" > "$build_dir/ours.out" 2> "$build_dir/ld_debug.log"

    if ! verify_ld_debug_libs "$name" "$build_dir/ld_debug.log" "$need_xx"; then
        FAILED=1
    fi

    if [[ ! -s "$build_dir/ours.out" ]]; then
        echo "ERROR: [$name] harness produced empty output ($build_dir/ours.out)" >&2
        FAILED=1
    elif diff -u "$build_dir/sys.out" "$build_dir/ours.out"; then
        local count
        count="$(wc -l < "$build_dir/ours.out")"
        echo "PASS: [$name] Exact 1:1 raster & tag hash parity across $count harness checks."
    else
        echo "ERROR: [$name] Hash divergence between system libtiff.so.6 and $DIST_LIB/libtiff.so.6!" >&2
        FAILED=1
    fi
}

run_parity_case "opencv" "cxx" "$HARNESS_DIR/opencv_harness.cpp" "0"
run_parity_case "leptonica" "c" "$HARNESS_DIR/leptonica_harness.c" "0"
run_parity_case "vw" "cxx" "$HARNESS_DIR/vw_harness.cpp" "1"

echo "=== Building isolated ASan + UBSan dist in $WORK/dist-san ==="
CC="$CLANG_BIN" \
CXX="$CLANGXX_BIN" \
LIBTIFF_RS_CC="$CLANG_BIN" \
SANITIZE=1 \
DIST_DIR="$WORK/dist-san" \
CARGO_TARGET_DIR="$WORK/target-san" \
DIST_RPATH=1 \
    "$ROOT/scripts/build_release_libs.sh" debug

SAN_DIST="$WORK/dist-san"
SAN_LIB="$SAN_DIST/lib"
SAN_INC="$SAN_DIST/include"
SAN_BUILD="$WORK/build-san"
mkdir -p "$SAN_BUILD"

echo "=== Compiling all 3 harnesses under Clang ASan + UBSan ==="
SAN_FLAGS=(-fsanitize=address,undefined -fno-omit-frame-pointer -O1 -g -Wall -Wextra -Werror)

"$CLANGXX_BIN" -std=c++17 -fexceptions "${SAN_FLAGS[@]}" \
    "$HARNESS_DIR/opencv_harness.cpp" -I"$SAN_INC" -L"$SAN_LIB" -Wl,-rpath,"$SAN_LIB" \
    -ltiff -o "$SAN_BUILD/opencv_san"

"$CLANG_BIN" -std=c11 "${SAN_FLAGS[@]}" \
    "$HARNESS_DIR/leptonica_harness.c" -I"$SAN_INC" -L"$SAN_LIB" -Wl,-rpath,"$SAN_LIB" \
    -ltiff -lm -o "$SAN_BUILD/leptonica_san"

"$CLANGXX_BIN" -std=c++17 -fexceptions "${SAN_FLAGS[@]}" \
    "$HARNESS_DIR/vw_harness.cpp" -I"$SAN_INC" -L"$SAN_LIB" -Wl,-rpath,"$SAN_LIB" \
    -ltiffxx -ltiff -o "$SAN_BUILD/vw_san"

for hname in opencv leptonica vw; do
    mkdir -p "$WORK/run-san/$hname"
    echo "=== Running $hname under ASan (detect_leaks=1) + UBSan ==="
    if ASAN_OPTIONS="detect_leaks=1" \
       UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1" \
       LD_LIBRARY_PATH="$SAN_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
       "$SAN_BUILD/${hname}_san" "$WORK/run-san/$hname" > "$SAN_BUILD/${hname}_san.out"; then
        echo "PASS: [$hname] ASan + UBSan clean ($(wc -l < "$SAN_BUILD/${hname}_san.out") checks)."
    else
        echo "ERROR: [$hname] failed under ASan + UBSan!" >&2
        FAILED=1
    fi
done

if [ "$FAILED" != "0" ]; then
    echo "FAIL: One or more downstream harness checks failed (see errors above)." >&2
    exit 1
fi

echo "PASS: All downstream consumer harnesses (OpenCV, Leptonica, VisionWorkbench) matched system libtiff 1:1 and passed ASan + UBSan."
