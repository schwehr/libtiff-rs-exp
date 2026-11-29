#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_LIB="${1:-$ROOT/dist/lib}"
SYS_LIBTIFF="/usr/lib/x86_64-linux-gnu/libtiff.so.6"
SYS_LIBTIFFXX="/usr/lib/x86_64-linux-gnu/libtiffxx.so.6"
OUR_LIBTIFF="$DIST_LIB/libtiff.so.6"
OUR_LIBTIFFXX="$DIST_LIB/libtiffxx.so.6"

if [ ! -f "$OUR_LIBTIFF" ]; then
    echo "ERROR: $OUR_LIBTIFF not found. Run scripts/build_release_libs.sh first." >&2
    exit 1
fi

echo "=== Checking SONAME of $OUR_LIBTIFF ==="
SONAME=$(readelf -d "$OUR_LIBTIFF" | awk -F'[][]' '/SONAME/ {print $2}')
if [ "$SONAME" != "libtiff.so.6" ]; then
    echo "ERROR: Expected SONAME libtiff.so.6, got '$SONAME'" >&2
    exit 1
fi
echo "OK: SONAME = $SONAME"

echo "=== Comparing exported versioned symbols vs $SYS_LIBTIFF ==="
python3 - "$SYS_LIBTIFF" "$OUR_LIBTIFF" <<'PY'
import subprocess, sys

def get_syms(path):
    out = subprocess.check_output(["nm", "-D", "--defined-only", path], text=True)
    syms = set()
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[1] in ("T", "W", "B", "D", "V", "R"):
            syms.add(parts[2])
    return syms

sys_syms = get_syms(sys.argv[1])
our_syms = get_syms(sys.argv[2])

missing = sorted(sys_syms - our_syms)
extra = sorted(our_syms - sys_syms)

print(f"System symbols : {len(sys_syms)}")
print(f"Our symbols    : {len(our_syms)}")
if extra:
    print(f"Extra header-public symbols ({len(extra)}): {', '.join(extra)}")
if missing:
    print(f"ERROR: Missing {len(missing)} system symbols:", file=sys.stderr)
    for m in missing:
        print(f"  MISSING: {m}", file=sys.stderr)
    sys.exit(1)
print("PASS: 100% of system libtiff.so.6 symbols and version tags present.")
PY

echo "=== Checking version definitions ==="
readelf -V "$OUR_LIBTIFF" | grep -E 'Name: LIBTIFF_4\.' || true

if [ -f "$OUR_LIBTIFFXX" ] && [ -f "$SYS_LIBTIFFXX" ]; then
    echo "=== Checking SONAME & symbols of $OUR_LIBTIFFXX ==="
    XX_SONAME=$(readelf -d "$OUR_LIBTIFFXX" | awk -F'[][]' '/SONAME/ {print $2}')
    if [ "$XX_SONAME" != "libtiffxx.so.6" ]; then
        echo "ERROR: Expected SONAME libtiffxx.so.6, got '$XX_SONAME'" >&2
        exit 1
    fi
    python3 - "$SYS_LIBTIFFXX" "$OUR_LIBTIFFXX" <<'PY'
import subprocess, sys

def get_syms(path):
    out = subprocess.check_output(["nm", "-D", "--defined-only", path], text=True)
    return {line.split()[2] for line in out.splitlines() if len(line.split()) >= 3 and line.split()[1] in ("T", "W")}

sys_syms = get_syms(sys.argv[1])
our_syms = get_syms(sys.argv[2])
missing = sorted(sys_syms - our_syms)
if missing:
    print(f"ERROR: Missing libtiffxx symbols: {missing}", file=sys.stderr)
    sys.exit(1)
print(f"PASS: libtiffxx.so.6 exports all {len(sys_syms)} C++ stream symbols.")
PY
fi
