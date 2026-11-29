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
LD="${LD:-ld}"
AR="${AR:-ar}"
OBJCOPY="${OBJCOPY:-objcopy}"
export LIBTIFF_RS_CC="$CC"

TARGET_BASE="${CARGO_TARGET_DIR:-$ROOT/target}"
DIST="${DIST_DIR:-$ROOT/dist}"
DIST_LIB="$DIST/lib"
DIST_INC="$DIST/include"
DIST_PC="$DIST_LIB/pkgconfig"
mkdir -p "$DIST_LIB" "$DIST_INC" "$DIST_PC"

TMP_BUILD_DIR="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_build.XXXXXX")"
trap 'rm -rf "$TMP_BUILD_DIR"' EXIT

SANITIZE="${SANITIZE:-0}"
SHARED_ASAN="${SHARED_ASAN:-0}"
LINK_JBIG="${LINK_JBIG:-1}"
LINK_CODECS="${LINK_CODECS:-1}"
DIST_RPATH="${DIST_RPATH:-0}"

is_clang_compiler() {
    "$1" --version 2>/dev/null | grep -qi 'clang'
}

EXTRA_LDFLAGS=()
if [ -n "${LDFLAGS:-}" ]; then
    read -r -a EXTRA_LDFLAGS <<< "$LDFLAGS"
fi

EXTRA_CXXFLAGS=()
if [ -n "${CXXFLAGS:-}" ]; then
    read -r -a EXTRA_CXXFLAGS <<< "$CXXFLAGS"
fi

STRIP_FLAGS=()
CXX_OPT_FLAGS=(-O0 -g)
if [ "$PROFILE" = "release" ]; then
    STRIP_FLAGS=(-Wl,--strip-debug)
    CXX_OPT_FLAGS=(-O3 -U_FORTIFY_SOURCE -D_FORTIFY_SOURCE=2)
fi

COV_LINK_FLAGS=()
CXX_COV_FLAGS=()
if [ "${LIBTIFF_RS_C_COVERAGE:-0}" = "1" ]; then
    CXX_OPT_FLAGS=(-O0 -g)
    CXX_COV_FLAGS=(-fprofile-instr-generate -fcoverage-mapping)
    COV_LINK_FLAGS=(-fprofile-instr-generate)
    STRIP_FLAGS=()
fi

SAN_LINK_FLAGS=()
CXX_SAN_COMPILE_FLAGS=()
CXX_SAN_LINK_FLAGS=()
CC_Z_DEFS_FLAGS=(-Wl,-z,defs)
CXX_Z_DEFS_FLAGS=(-Wl,-z,defs)

if [ "$SANITIZE" = "1" ]; then
    export CFLAGS="${CFLAGS:+$CFLAGS }-fsanitize=address,undefined -fno-omit-frame-pointer -O1 -g"
    CXX_OPT_FLAGS=(-O1 -g)
    STRIP_FLAGS=()
    SAN_LINK_FLAGS=(-fsanitize=address,undefined -fno-omit-frame-pointer)
    CXX_SAN_COMPILE_FLAGS=(-fsanitize=address,undefined -fno-omit-frame-pointer -O1 -g)
    CXX_SAN_LINK_FLAGS=(-fsanitize=address,undefined -fno-omit-frame-pointer)

    HAS_SHARED_ASAN_LDFLAG=0
    for f in ${EXTRA_LDFLAGS[@]+"${EXTRA_LDFLAGS[@]}"}; do
        if [ "$f" = "-shared-libasan" ]; then
            HAS_SHARED_ASAN_LDFLAG=1
            break
        fi
    done

    if is_clang_compiler "$CC"; then
        if [ "$SHARED_ASAN" = "1" ] || [ "$HAS_SHARED_ASAN_LDFLAG" = "1" ]; then
            if [ "$HAS_SHARED_ASAN_LDFLAG" = "0" ]; then
                SAN_LINK_FLAGS+=(-shared-libasan)
            fi
        else
            # Clang static ASan expects the sanitized host binary to supply __asan_*/__ubsan_*.
            CC_Z_DEFS_FLAGS=()
        fi
    fi

    if is_clang_compiler "$CXX"; then
        if [ "$SHARED_ASAN" = "1" ] || [ "$HAS_SHARED_ASAN_LDFLAG" = "1" ]; then
            if [ "$HAS_SHARED_ASAN_LDFLAG" = "0" ]; then
                CXX_SAN_LINK_FLAGS+=(-shared-libasan)
            fi
        else
            CXX_Z_DEFS_FLAGS=()
        fi
    fi
fi

CARGO_ARGS=(-p tiff-capi)
if [ -n "$CARGO_FLAG" ]; then
    CARGO_ARGS+=("$CARGO_FLAG")
fi
if [ "$LINK_JBIG" != "1" ]; then
    CARGO_ARGS+=(--no-default-features)
fi

echo "=== Building tiff-capi staticlib ($PROFILE) ==="
cargo build "${CARGO_ARGS[@]}"

BUILT_A="$TARGET_BASE/$TARGET_SUBDIR/libtiff.a"
if [ ! -f "$BUILT_A" ]; then
    echo "ERROR: Expected $BUILT_A" >&2
    exit 1
fi

cp -f "$BUILT_A" "$DIST_LIB/libtiff.a"

if [ "${LOCALIZE_STATIC:-1}" = "1" ]; then
    echo "=== Localizing non-API symbols in libtiff.a ==="
    TMP_OBJ="$TMP_BUILD_DIR/libtiff_combined.o"
    "$LD" -r --whole-archive "$BUILT_A" -o "$TMP_OBJ"
    "$OBJCOPY" --keep-global-symbols="$ROOT/c_shim/libtiff_static.syms" "$TMP_OBJ"
    rm -f "$DIST_LIB/libtiff.a"
    "$AR" crs "$DIST_LIB/libtiff.a" "$TMP_OBJ"
fi

echo "=== Linking shared library libtiff.so.6.3.0 ==="
UNDEF_VER_FLAG="-Wl,--no-undefined-version"
if [ "${ALLOW_UNDEFINED_VERSION:-0}" = "1" ]; then
    UNDEF_VER_FLAG="-Wl,--undefined-version"
fi

# System C codec libraries (linked via --as-needed; jbig gated on LINK_JBIG).
CODEC_LIBS=()
if [ "$LINK_CODECS" = "1" ]; then
    CODEC_LIBS=(-lwebp -lzstd -llzma -lLerc)
    if [ "$LINK_JBIG" = "1" ]; then
        CODEC_LIBS+=(-ljbig)
    fi
    CODEC_LIBS+=(-ljpeg -ldeflate -lz)
fi

"$CC" -shared -fPIC \
    -Wl,-soname,libtiff.so.6 \
    -Wl,--version-script="$ROOT/c_shim/libtiff.map" \
    "$UNDEF_VER_FLAG" \
    -Wl,-z,relro,-z,now \
    -Wl,-z,noexecstack \
    ${CC_Z_DEFS_FLAGS[@]+"${CC_Z_DEFS_FLAGS[@]}"} \
    -Wl,--gc-sections \
    ${STRIP_FLAGS[@]+"${STRIP_FLAGS[@]}"} \
    ${COV_LINK_FLAGS[@]+"${COV_LINK_FLAGS[@]}"} \
    ${SAN_LINK_FLAGS[@]+"${SAN_LINK_FLAGS[@]}"} \
    -Wl,--whole-archive "$BUILT_A" -Wl,--no-whole-archive \
    -Wl,--as-needed \
    ${CODEC_LIBS[@]+"${CODEC_LIBS[@]}"} \
    -lpthread -ldl -lm \
    ${EXTRA_LDFLAGS[@]+"${EXTRA_LDFLAGS[@]}"} \
    -o "$DIST_LIB/libtiff.so.6.3.0"

ln -sf libtiff.so.6.3.0 "$DIST_LIB/libtiff.so.6"
ln -sf libtiff.so.6 "$DIST_LIB/libtiff.so"

echo "=== Building libtiffxx.a and libtiffxx.so.6.3.0 ==="
RPATH_FLAGS=()
if [ "$DIST_RPATH" = "1" ]; then
    RPATH_FLAGS=(-Wl,-rpath,\$ORIGIN)
fi

TIFFXX_OBJ="$TMP_BUILD_DIR/tiffxx.o"
"$CXX" -c -fPIC \
    ${CXX_OPT_FLAGS[@]+"${CXX_OPT_FLAGS[@]}"} \
    ${CXX_COV_FLAGS[@]+"${CXX_COV_FLAGS[@]}"} \
    ${EXTRA_CXXFLAGS[@]+"${EXTRA_CXXFLAGS[@]}"} \
    ${CXX_SAN_COMPILE_FLAGS[@]+"${CXX_SAN_COMPILE_FLAGS[@]}"} \
    -Wall -Wextra -Wformat=2 -Werror=format-security \
    -fstack-protector-strong \
    -I"$ROOT/include" \
    "$ROOT/c_shim/tiffxx.cpp" \
    -o "$TIFFXX_OBJ"

rm -f "$DIST_LIB/libtiffxx.a"
"$AR" crs "$DIST_LIB/libtiffxx.a" "$TIFFXX_OBJ"

"$CXX" -shared -fPIC \
    "$TIFFXX_OBJ" \
    -L"$DIST_LIB" -ltiff \
    -Wl,-soname,libtiffxx.so.6 \
    -Wl,--version-script="$ROOT/c_shim/libtiffxx.map" \
    -Wl,-z,relro,-z,now \
    -Wl,-z,noexecstack \
    ${CXX_Z_DEFS_FLAGS[@]+"${CXX_Z_DEFS_FLAGS[@]}"} \
    ${STRIP_FLAGS[@]+"${STRIP_FLAGS[@]}"} \
    ${RPATH_FLAGS[@]+"${RPATH_FLAGS[@]}"} \
    ${COV_LINK_FLAGS[@]+"${COV_LINK_FLAGS[@]}"} \
    ${CXX_SAN_LINK_FLAGS[@]+"${CXX_SAN_LINK_FLAGS[@]}"} \
    ${EXTRA_LDFLAGS[@]+"${EXTRA_LDFLAGS[@]}"} \
    -o "$DIST_LIB/libtiffxx.so.6.3.0"

ln -sf libtiffxx.so.6.3.0 "$DIST_LIB/libtiffxx.so.6"
ln -sf libtiffxx.so.6 "$DIST_LIB/libtiffxx.so"

cp -f "$ROOT"/include/*.h "$ROOT"/include/*.hxx "$DIST_INC"/
if [ "$LINK_JBIG" = "1" ] && [ "$LINK_CODECS" = "1" ]; then
    cp -f "$ROOT/pkg-config/libtiff-4.pc.in" "$DIST_PC/libtiff-4.pc"
else
    python3 - "$ROOT/pkg-config/libtiff-4.pc.in" "$DIST_PC/libtiff-4.pc" "$LINK_CODECS" "$LINK_JBIG" <<'PY'
import sys

src, dst, link_codecs, link_jbig = sys.argv[1:5]
with open(src, encoding="utf-8") as f:
    text = f.read()
if link_codecs != "1":
    out_lines = []
    for line in text.splitlines(keepends=True):
        if line.startswith("Libs.private:"):
            out_lines.append("Libs.private: -lgcc_s -lm -lpthread -ldl\n")
        elif line.startswith("Requires.private:"):
            continue
        else:
            out_lines.append(line)
    text = "".join(out_lines)
elif link_jbig != "1":
    text = text.replace(" -ljbig", "")
with open(dst, "w", encoding="utf-8") as f:
    f.write(text)
PY
fi

echo "=== Artifacts ready in $DIST ==="
ls -lh "$DIST_LIB"
