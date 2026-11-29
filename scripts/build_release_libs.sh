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

DEFAULT_CC="clang"
DEFAULT_CXX="clang++"
if [ -x /usr/lib/llvm-22/bin/clang ]; then
    DEFAULT_CC="/usr/lib/llvm-22/bin/clang"
fi
if [ -x /usr/lib/llvm-22/bin/clang++ ]; then
    DEFAULT_CXX="/usr/lib/llvm-22/bin/clang++"
fi

CC="${LIBTIFF_RS_CC:-${CC:-$DEFAULT_CC}}"
CXX="${CXX:-$DEFAULT_CXX}"
export LIBTIFF_RS_CC="$CC"

TARGET_BASE="${CARGO_TARGET_DIR:-$ROOT/target}"
DIST="${DIST_DIR:-$ROOT/dist}"
DIST_LIB="$DIST/lib"
DIST_INC="$DIST/include"
DIST_PC="$DIST_LIB/pkgconfig"
mkdir -p "$DIST_LIB" "$DIST_INC" "$DIST_PC"

echo "=== Building tiff-capi staticlib ($PROFILE) ==="
cargo build -p tiff-capi $CARGO_FLAG

BUILT_A="$TARGET_BASE/$TARGET_SUBDIR/libtiff.a"
if [ ! -f "$BUILT_A" ]; then
    echo "ERROR: Expected $BUILT_A" >&2
    exit 1
fi

cp -f "$BUILT_A" "$DIST_LIB/libtiff.a"

if [ "${LOCALIZE_STATIC:-0}" = "1" ]; then
    echo "=== Localizing non-API symbols in libtiff.a ==="
    TMP_OBJ="$DIST_LIB/libtiff_combined.o"
    ld -r --whole-archive "$BUILT_A" -o "$TMP_OBJ"
    objcopy --keep-global-symbols="$ROOT/c_shim/libtiff_static.syms" "$TMP_OBJ"
    rm -f "$DIST_LIB/libtiff.a"
    ar crs "$DIST_LIB/libtiff.a" "$TMP_OBJ"
    rm -f "$TMP_OBJ"
fi

echo "=== Linking shared library libtiff.so.6.3.0 ==="
UNDEF_VER_FLAG="-Wl,--no-undefined-version"
if [ "${ALLOW_UNDEFINED_VERSION:-0}" = "1" ]; then
    UNDEF_VER_FLAG="-Wl,--undefined-version"
fi

STRIP_FLAG=""
CXX_OPT_FLAGS="-O0 -g"
if [ "$PROFILE" = "release" ]; then
    STRIP_FLAG="-Wl,--strip-debug"
    CXX_OPT_FLAGS="-O3 -D_FORTIFY_SOURCE=2"
fi

COV_LINK_FLAGS=""
CXX_COV_FLAGS=""
if [ "${LIBTIFF_RS_C_COVERAGE:-0}" = "1" ]; then
    CXX_OPT_FLAGS="-O0 -g"
    CXX_COV_FLAGS="-fprofile-instr-generate -fcoverage-mapping"
    COV_LINK_FLAGS="-fprofile-instr-generate"
    STRIP_FLAG=""
fi

# System C codec libraries (linked when Stage 4+ enables them; harmless via --as-needed or explicit)
CODEC_LIBS=()
if [ "${LINK_CODECS:-0}" = "1" ]; then
    CODEC_LIBS=(-lwebp -lzstd -llzma -lLerc -ljbig -ljpeg -ldeflate -lz -lstdc++)
fi

"$CC" -shared -fPIC \
    -Wl,-soname,libtiff.so.6 \
    -Wl,--version-script="$ROOT/c_shim/libtiff.map" \
    $UNDEF_VER_FLAG \
    -Wl,-z,relro,-z,now \
    -Wl,-z,noexecstack \
    -Wl,-z,defs \
    -Wl,--gc-sections \
    $STRIP_FLAG \
    $COV_LINK_FLAGS \
    -Wl,--whole-archive "$BUILT_A" -Wl,--no-whole-archive \
    "${CODEC_LIBS[@]}" \
    -lpthread -ldl -lm \
    -o "$DIST_LIB/libtiff.so.6.3.0"

ln -sf libtiff.so.6.3.0 "$DIST_LIB/libtiff.so.6"
ln -sf libtiff.so.6 "$DIST_LIB/libtiff.so"

echo "=== Building libtiffxx.so.6.3.0 ==="
RPATH_FLAG=""
if [ "${DIST_RPATH:-1}" = "1" ]; then
    RPATH_FLAG="-Wl,-rpath,\$ORIGIN"
fi

"$CXX" -shared -fPIC \
    $CXX_OPT_FLAGS \
    $CXX_COV_FLAGS \
    -Wall -Wextra -Wformat=2 -Werror=format-security \
    -fstack-protector-strong \
    -I"$ROOT/include" \
    "$ROOT/c_shim/tiffxx.cpp" \
    -L"$DIST_LIB" -ltiff \
    -Wl,-soname,libtiffxx.so.6 \
    -Wl,--version-script="$ROOT/c_shim/libtiffxx.map" \
    -Wl,-z,relro,-z,now \
    -Wl,-z,noexecstack \
    -Wl,-z,defs \
    $STRIP_FLAG \
    $RPATH_FLAG \
    -o "$DIST_LIB/libtiffxx.so.6.3.0"

ln -sf libtiffxx.so.6.3.0 "$DIST_LIB/libtiffxx.so.6"
ln -sf libtiffxx.so.6 "$DIST_LIB/libtiffxx.so"

cp -f "$ROOT"/include/*.h "$ROOT"/include/*.hxx "$DIST_INC"/
sed "s|@PREFIX@|$DIST|g" "$ROOT/pkg-config/libtiff-4.pc.in" > "$DIST_PC/libtiff-4.pc"

echo "=== Artifacts ready in $DIST ==="
ls -lh "$DIST_LIB"
