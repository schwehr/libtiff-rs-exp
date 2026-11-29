#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DIST_DIR="${DIST_DIR:-$ROOT/dist}"
if [ -d "$DIST_DIR" ]; then
    DIST_DIR="$(cd "$DIST_DIR" && pwd -P)"
fi
DIST_LIB="$DIST_DIR/lib"
DIST_INC="$DIST_DIR/include"

if [ ! -f "$DIST_LIB/libtiff.so.6" ]; then
    echo "ERROR: Missing $DIST_LIB/libtiff.so.6 (run ./scripts/build_release_libs.sh release or set DIST_DIR)" >&2
    exit 1
fi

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
SYS_LIBTIFF="$SYS_LIB_DIR/libtiff.so.6"

# assert_loaded_ours <ld_debug_log>
# Verifies that LD_DEBUG=libs,bindings initialized $DIST_LIB/libtiff.so.6 (resolved via
# realpath), did NOT initialize system libtiff.so.6, and bound at least one consumer
# libtiff symbol directly to $DIST_LIB/libtiff.so.6.
assert_loaded_ours() {
    local log_file="${1:-}"
    if [ -z "$log_file" ] || [ ! -s "$log_file" ]; then
        echo "ERROR: assert_loaded_ours requires a non-empty LD_DEBUG=libs,bindings log file (got: '$log_file')" >&2
        return 1
    fi

    python3 - "$log_file" "$DIST_LIB/libtiff.so.6" "$SYS_LIBTIFF" <<'PY'
import os
import re
import sys

log_path, our_lib, sys_lib = sys.argv[1:4]
our_real = os.path.realpath(our_lib)
sys_real = os.path.realpath(sys_lib)
sys_x86_real = os.path.realpath("/usr/lib/x86_64-linux-gnu/libtiff.so.6")

if not os.path.isfile(our_real):
    print(f"ERROR: Expected our library does not exist: {our_lib} -> {our_real}", file=sys.stderr)
    sys.exit(1)

if our_real == sys_real or our_real == sys_x86_real:
    print(f"ERROR: DIST_LIB resolves to system libtiff ({our_real}); refusing false positive", file=sys.stderr)
    sys.exit(1)

init_re = re.compile(r"calling init:\s*(.+?)\s*$")
file_re = re.compile(r"file=(libtiff\.so[^\s;]*)\s+\[\d+\];\s+generating link map")
trying_re = re.compile(r"trying file=(.+?)\s*$")
bind_re = re.compile(
    r"binding file\s+(.+?)\s*(?:\[\d+\])?\s+to\s+(.+?)\s*(?:\[\d+\])?:\s+normal symbol\s+`([^']+)'"
)

def is_libtiff_sym(sym):
    return sym.startswith(("TIFF", "_TIFF", "LogL", "uv_", "XYZtoRGB"))

init_libtiffs = []
file_libtiffs = []
trying_libtiffs = []
our_bindings = []
sys_bindings = []

with open(log_path, "r", encoding="utf-8", errors="replace") as f:
    for raw_line in f:
        line = raw_line.rstrip("\r\n")
        m = init_re.search(line)
        if m:
            path = m.group(1).strip()
            # Guard against optional trailing tags like "[0]" if ever emitted.
            path = re.sub(r"\s+\[\d+\]$", "", path)
            base = os.path.basename(path)
            if base.startswith("libtiff.so"):
                init_libtiffs.append((path, os.path.realpath(path)))
            continue
        m_bind = bind_re.search(line)
        if m_bind:
            src_path = m_bind.group(1).strip()
            dst_path = m_bind.group(2).strip()
            sym = m_bind.group(3).strip()
            src_base = os.path.basename(src_path)
            dst_base = os.path.basename(dst_path)
            if dst_base.startswith("libtiff.so") and not src_base.startswith("libtiff.so") and is_libtiff_sym(sym):
                dst_real = os.path.realpath(dst_path)
                if dst_real == our_real:
                    our_bindings.append((src_base, sym))
                elif dst_real in (sys_real, sys_x86_real) or dst_path.startswith("/usr/lib/") or dst_real.startswith("/usr/lib/"):
                    sys_bindings.append((src_base, sym, dst_real))
                else:
                    sys_bindings.append((src_base, sym, dst_real))
            continue
        m_file = file_re.search(line)
        if m_file:
            file_libtiffs.append(m_file.group(1))
            continue
        m_try = trying_re.search(line)
        if m_try:
            path = m_try.group(1).strip()
            if os.path.basename(path).startswith("libtiff.so"):
                trying_libtiffs.append((path, os.path.realpath(path)))

saw_ours = any(rp == our_real for _, rp in init_libtiffs)
saw_sys = [
    (p, rp)
    for p, rp in init_libtiffs
    if rp in (sys_real, sys_x86_real) or p.startswith("/usr/lib/") or rp.startswith("/usr/lib/")
]
saw_unexpected = [(p, rp) for p, rp in init_libtiffs if rp != our_real]

if not saw_ours or saw_sys or saw_unexpected or not our_bindings or sys_bindings:
    print(f"ERROR: LD_DEBUG=libs,bindings verification failed for {log_path}:", file=sys.stderr)
    print(f"  expected realpath : {our_real}", file=sys.stderr)
    print(f"  system realpath   : {sys_real}", file=sys.stderr)
    print(f"  initialized       : {init_libtiffs}", file=sys.stderr)
    print(f"  our_bindings      : {len(our_bindings)} ({our_bindings[:5]})", file=sys.stderr)
    if sys_bindings:
        print(f"  sys_bindings      : {sys_bindings[:5]}", file=sys.stderr)
    if file_libtiffs:
        print(f"  file=libtiff      : {file_libtiffs}", file=sys.stderr)
    if trying_libtiffs:
        print(f"  trying file=      : {trying_libtiffs}", file=sys.stderr)
    sys.exit(1)

sample_syms = ", ".join(f"{src}:{sym}" for src, sym in our_bindings[:3])
print(
    f"OK: LD_DEBUG=libs,bindings confirmed {our_real} initialized and bound "
    f"({len(our_bindings)} consumer symbol bindings, e.g. {sample_syms})"
)
PY
}

run_ours() {
    LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    LD_PRELOAD="$DIST_LIB/libtiff.so.6" \
    "$@"
}

run_ours_ld_debug() {
    local log_file="$1"
    shift
    if ! LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
         LD_PRELOAD="$DIST_LIB/libtiff.so.6" \
         LD_DEBUG=libs,bindings \
         "$@" 2>"$log_file"; then
        echo "ERROR: Command failed under LD_DEBUG=libs,bindings: $*" >&2
        tail -n 40 "$log_file" >&2 || true
        return 1
    fi
}

run_sys() {
    env -u LD_LIBRARY_PATH LD_PRELOAD="$SYS_LIBTIFF" "$@"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
    echo "OK: common.sh verified DIST_LIB=$DIST_LIB (libtiff.so.6 -> $(readlink -f "$DIST_LIB/libtiff.so.6"))"
fi
