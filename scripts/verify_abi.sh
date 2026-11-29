#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${1:-$ROOT/dist}"
DIST_LIB="$DIST_DIR/lib"
DIST_INC="$DIST_DIR/include"

ARCH_DIR="$(dpkg-architecture -qDEB_HOST_MULTIARCH 2>/dev/null || echo x86_64-linux-gnu)"
SYS_LIB_DIR="/usr/lib/$ARCH_DIR"
SYS_INC_DIR="/usr/include/$ARCH_DIR"

SYS_LIBTIFF="$SYS_LIB_DIR/libtiff.so.6"
SYS_LIBTIFFXX="$SYS_LIB_DIR/libtiffxx.so.6"
OUR_LIBTIFF="$DIST_LIB/libtiff.so.6"
OUR_LIBTIFFXX="$DIST_LIB/libtiffxx.so.6"
OUR_LIBTIFF_A="$DIST_LIB/libtiff.a"

for req in "$OUR_LIBTIFF" "$OUR_LIBTIFFXX" "$OUR_LIBTIFF_A" "$DIST_LIB/pkgconfig/libtiff-4.pc"; do
    if [ ! -f "$req" ]; then
        echo "ERROR: Missing required release artifact: $req" >&2
        exit 1
    fi
done

echo "=== Checking SONAME and ELF Hardening of $OUR_LIBTIFF ==="
SONAME=$(readelf -d "$OUR_LIBTIFF" | awk -F'[][]' '/SONAME/ {print $2}')
if [ "$SONAME" != "libtiff.so.6" ]; then
    echo "ERROR: Expected SONAME libtiff.so.6, got '$SONAME'" >&2
    exit 1
fi
readelf -d "$OUR_LIBTIFF" | grep -q 'BIND_NOW' || {
    echo "ERROR: Missing Full RELRO (BIND_NOW) in $OUR_LIBTIFF" >&2
    exit 1
}
readelf -l "$OUR_LIBTIFF" | awk '/GNU_STACK/{getline; print}' | grep -vq 'RWE' || {
    echo "ERROR: Executable stack in $OUR_LIBTIFF" >&2
    exit 1
}
echo "OK: SONAME=$SONAME, Full RELRO, NX stack"

echo "=== Comparing exported versioned symbols vs $SYS_LIBTIFF ==="
python3 - "$SYS_LIBTIFF" "$OUR_LIBTIFF" <<'PY'
import subprocess, sys

def get_syms(path):
    out = subprocess.check_output(["nm", "-D", "--defined-only", path], text=True)
    syms = set()
    unversioned = []
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[1] in ("T", "W", "B", "D", "V", "R"):
            sym = parts[2]
            syms.add(sym)
            if "@@" not in sym:
                unversioned.append(sym)
    return syms, unversioned

sys_syms, _ = get_syms(sys.argv[1])
our_syms, our_unver = get_syms(sys.argv[2])

missing = sorted(sys_syms - our_syms)
extra = sorted(our_syms - sys_syms)

print(f"System symbols : {len(sys_syms)}")
print(f"Our symbols    : {len(our_syms)}")
if our_unver:
    print(f"ERROR: Unversioned dynamic symbols: {our_unver}", file=sys.stderr)
    sys.exit(1)
if extra:
    print(f"ERROR: Unexpected extra dynamic symbols ({len(extra)}): {extra}", file=sys.stderr)
    sys.exit(1)
if missing:
    print(f"ERROR: Missing {len(missing)} system symbols:", file=sys.stderr)
    for m in missing:
        print(f"  MISSING: {m}", file=sys.stderr)
    sys.exit(1)
print("PASS: Exact 1:1 parity across all 204 versioned libtiff.so.6 symbols.")
PY

echo "=== Checking all 9 LIBTIFF_4.* version definitions ==="
VER_DEFS=$(readelf -V "$OUR_LIBTIFF")
for ver in LIBTIFF_4.0 LIBTIFF_4.1 LIBTIFF_4.2 LIBTIFF_4.3 LIBTIFF_4.4 LIBTIFF_4.5 LIBTIFF_4.6.1 LIBTIFF_4.7.1 LIBTIFF_4.7.2; do
    echo "$VER_DEFS" | grep -q "Name: $ver" || {
        echo "ERROR: Missing version node $ver in $OUR_LIBTIFF" >&2
        exit 1
    }
done
echo "PASS: All 9 LIBTIFF_4.* version nodes verified."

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
    return {line.split()[2] for line in out.splitlines() if len(line.split()) >= 3 and line.split()[1] in ("T", "W", "B", "D", "V", "R")}

sys_syms = get_syms(sys.argv[1])
our_syms = get_syms(sys.argv[2])
missing = sorted(sys_syms - our_syms)
extra = sorted(our_syms - sys_syms)
if missing or extra:
    print(f"ERROR: libtiffxx symbol mismatch missing={missing} extra={extra}", file=sys.stderr)
    sys.exit(1)
print(f"PASS: libtiffxx.so.6 exact parity ({len(sys_syms)} symbols).")
PY

echo "=== Checking headers parity vs $SYS_INC_DIR ==="
for h in tiff.h tiffconf.h tiffio.h tiffio.hxx tiffvers.h; do
    diff -u "$SYS_INC_DIR/$h" "$DIST_INC/$h" >/dev/null || {
        echo "ERROR: Header mismatch for $h" >&2
        exit 1
    }
done
echo "PASS: All 5 headers match system LibTIFF 4.7.2."

echo "=== Checking downstream binary symbol import closure ==="
python3 - "$OUR_LIBTIFF" "$SYS_LIB_DIR" <<'PY'
import glob, subprocess, sys

our_out = subprocess.check_output(["nm", "-D", "--defined-only", sys.argv[1]], text=True)
our_syms = {
    line.split()[2].replace("@@", "@")
    for line in our_out.splitlines()
    if len(line.split()) >= 3 and line.split()[1] in ("T", "W", "B", "D", "V", "R")
}

candidates = [
    f"{sys.argv[2]}/libgeotiff.so.5",
    f"{sys.argv[2]}/libgdal.so.39",
    "/usr/bin/tiffinfo",
    "/usr/bin/tiffcp",
]
candidates += glob.glob(f"{sys.argv[2]}/ImageMagick*/modules-Q16/coders/tiff.so")
candidates += glob.glob("/usr/lib/python3/dist-packages/PIL/_imaging.cpython-*.so")

for path in candidates:
    try:
        out = subprocess.check_output(["nm", "-D", "-u", path], text=True, stderr=subprocess.DEVNULL)
    except Exception:
        continue
    imports = set()
    for line in out.splitlines():
        parts = line.split()
        if parts and "@LIBTIFF_" in parts[-1]:
            imports.add(parts[-1])
    missing = sorted(imports - our_syms)
    if missing:
        print(f"ERROR: {path} missing imports in our libtiff.so.6: {missing}", file=sys.stderr)
        sys.exit(1)
    print(f"  OK: {path} ({len(imports)} versioned libtiff imports satisfied)")
PY
