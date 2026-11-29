#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

DRIVER_SRC="$SCRIPT_DIR/libgeotiff_driver.c"
if [ ! -f "$DRIVER_SRC" ]; then
    echo "ERROR: Missing $DRIVER_SRC" >&2
    exit 1
fi
if [ ! -d /usr/include/geotiff ]; then
    echo "ERROR: Missing /usr/include/geotiff headers" >&2
    exit 1
fi

DEFAULT_CLANG="clang"
if [ -x /usr/lib/llvm-22/bin/clang ]; then
    DEFAULT_CLANG="/usr/lib/llvm-22/bin/clang"
fi
GCC_BIN="${GCC:-gcc}"
CLANG_BIN="${CLANG:-$DEFAULT_CLANG}"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_s7.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

SYS_BIN="$WORK/libgeotiff_driver_sys"
"$GCC_BIN" -std=c11 -Wall -Wextra -Werror -O2 -g \
    "$DRIVER_SRC" \
    -I/usr/include/geotiff -I/usr/include/x86_64-linux-gnu \
    -L"$SYS_LIB_DIR" -Wl,-rpath,"$SYS_LIB_DIR" -lgeotiff -ltiff -lm \
    -o "$SYS_BIN"

run_sys "$SYS_BIN" write-utm "$WORK/sys_utm.tif"
run_sys "$SYS_BIN" write-geo "$WORK/sys_geo.tif"
run_sys "$SYS_BIN" verify-utm "$WORK/sys_utm.tif"
run_sys "$SYS_BIN" verify-geo "$WORK/sys_geo.tif"
run_sys "$SYS_BIN" test-mem
echo "PASS: [libgeotiff] Baseline system libtiff.so.6 checks passed."

compile_and_run_ours() {
    local label="$1"
    local cc="$2"
    local bin="$WORK/libgeotiff_driver_${label}"

    echo "=== [libgeotiff] Compiling & testing with $label ($cc) ==="
    "$cc" -std=c11 -Wall -Wextra -Werror -O2 -g \
        "$DRIVER_SRC" \
        -I/usr/include/geotiff -I"$DIST_INC" \
        -L"$DIST_LIB" -Wl,-rpath,"$DIST_LIB" -lgeotiff -ltiff -lm \
        -o "$bin"

    local ld_log="$WORK/ld_debug_${label}.log"
    run_ours_ld_debug "$ld_log" "$bin" write-utm "$WORK/ours_${label}_utm.tif"
    assert_loaded_ours "$ld_log"

    run_ours "$bin" write-geo "$WORK/ours_${label}_geo.tif"
    run_ours "$bin" verify-utm "$WORK/ours_${label}_utm.tif"
    run_ours "$bin" verify-geo "$WORK/ours_${label}_geo.tif"
    run_ours "$bin" test-mem

    # Bidirectional interoperability against system libtiff.so.6:
    # 1) System reads what ours wrote
    run_sys "$SYS_BIN" verify-utm "$WORK/ours_${label}_utm.tif"
    run_sys "$SYS_BIN" verify-geo "$WORK/ours_${label}_geo.tif"
    # 2) Ours reads what system wrote
    run_ours "$bin" verify-utm "$WORK/sys_utm.tif"
    run_ours "$bin" verify-geo "$WORK/sys_geo.tif"

    echo "PASS: [libgeotiff/$label] XTIFFOpen, XTIFFClientOpen, GTIF*, GeoTIFF tags & bidirectional parity verified."
}

compile_and_run_ours "gcc" "$GCC_BIN"
compile_and_run_ours "clang" "$CLANG_BIN"

echo "PASS: All libgeotiff 1.7.4 real downstream checks passed."
