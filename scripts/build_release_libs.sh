#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

PROFILE="${1:-release}"
if [ "$PROFILE" = "release" ]; then
    CARGO_FLAG="--release"
    TARGET_SUBDIR="release"
elif [ "$PROFILE" = "debug" ]; then
    CARGO_FLAG=""
    TARGET_SUBDIR="debug"
else
    echo "Usage: $0 [release|debug]" >&2
    exit 1
fi

echo "=== Building tiff-capi staticlib ($PROFILE) ==="
cargo build -p tiff-capi $CARGO_FLAG

DIST="$ROOT/dist"
DIST_LIB="$DIST/lib"
DIST_INC="$DIST/include"
DIST_PC="$DIST_LIB/pkgconfig"
mkdir -p "$DIST_LIB" "$DIST_INC" "$DIST_PC"

BUILT_A="$ROOT/target/$TARGET_SUBDIR/libtiff.a"
if [ ! -f "$BUILT_A" ]; then
    echo "ERROR: Expected $BUILT_A" >&2
    exit 1
fi

cp -f "$BUILT_A" "$DIST_LIB/libtiff.a"

echo "=== Linking shared library libtiff.so.6.3.0 ==="
CC="${LIBTIFF_RS_CC:-clang}"
UNDEF_VER_FLAG=""
if [ "${ALLOW_UNDEFINED_VERSION:-0}" = "1" ]; then
    UNDEF_VER_FLAG="-Wl,--undefined-version"
fi

"$CC" -shared -fPIC \
    -Wl,-soname,libtiff.so.6 \
    -Wl,--version-script="$ROOT/c_shim/libtiff.map" \
    $UNDEF_VER_FLAG \
    -Wl,--gc-sections \
    -Wl,--whole-archive "$BUILT_A" -Wl,--no-whole-archive \
    -lpthread -ldl -lm \
    -o "$DIST_LIB/libtiff.so.6.3.0"

ln -sf libtiff.so.6.3.0 "$DIST_LIB/libtiff.so.6"
ln -sf libtiff.so.6 "$DIST_LIB/libtiff.so"

echo "=== Building libtiffxx.so.6.3.0 ==="
CXX="${CXX:-clang++}"
"$CXX" -shared -fPIC -O2 -Wall -Wextra \
    -I"$ROOT/include" \
    "$ROOT/c_shim/tiffxx.cpp" \
    -L"$DIST_LIB" -ltiff \
    -Wl,-soname,libtiffxx.so.6 \
    -Wl,--version-script="$ROOT/c_shim/libtiffxx.map" \
    -Wl,-rpath,'$ORIGIN' \
    -o "$DIST_LIB/libtiffxx.so.6.3.0"

ln -sf libtiffxx.so.6.3.0 "$DIST_LIB/libtiffxx.so.6"
ln -sf libtiffxx.so.6 "$DIST_LIB/libtiffxx.so"

cp -f "$ROOT"/include/*.h "$ROOT"/include/*.hxx "$DIST_INC"/
sed "s|@PREFIX@|$DIST|g" "$ROOT/pkg-config/libtiff-4.pc.in" > "$DIST_PC/libtiff-4.pc"

echo "=== Release artifacts ready in $DIST ==="
ls -lh "$DIST_LIB"
