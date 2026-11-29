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
OUR_LIBTIFFXX_A="$DIST_LIB/libtiffxx.a"

for req in "$OUR_LIBTIFF" "$OUR_LIBTIFFXX" "$OUR_LIBTIFF_A" "$OUR_LIBTIFFXX_A" "$DIST_LIB/pkgconfig/libtiff-4.pc"; do
    if [ ! -f "$req" ]; then
        echo "ERROR: Missing required release artifact: $req" >&2
        exit 1
    fi
done

echo "=== Checking SONAME, ELF Hardening, and DT_NEEDED parity ==="
python3 - "$SYS_LIBTIFF" "$OUR_LIBTIFF" "$SYS_LIBTIFFXX" "$OUR_LIBTIFFXX" <<'PY'
import re, subprocess, sys

sys_tiff, our_tiff, sys_xx, our_xx = sys.argv[1:5]

def inspect_elf(path):
    dyn = subprocess.check_output(["readelf", "-d", path], text=True)
    phdr = subprocess.check_output(["readelf", "-lW", path], text=True)

    soname = None
    needed = []
    has_bind_now = False
    for line in dyn.splitlines():
        if "(SONAME)" in line:
            m = re.search(r"\[([^\]]+)\]", line)
            if m:
                soname = m.group(1)
        elif "(NEEDED)" in line:
            m = re.search(r"\[([^\]]+)\]", line)
            if m:
                needed.append(m.group(1))
        elif "(BIND_NOW)" in line or re.search(r"\bBIND_NOW\b", line):
            has_bind_now = True

    has_relro = False
    stack_flags = None
    for line in phdr.splitlines():
        parts = line.split()
        if not parts:
            continue
        if parts[0] == "GNU_RELRO":
            has_relro = True
        elif parts[0] == "GNU_STACK" and len(parts) >= 8:
            stack_flags = " ".join(parts[6:-1])

    return {
        "soname": soname,
        "needed": set(needed),
        "bind_now": has_bind_now,
        "relro": has_relro,
        "stack_flags": stack_flags,
    }

def check_hardening(path, expected_soname, info):
    if info["soname"] != expected_soname:
        print(f"ERROR: {path}: Expected SONAME {expected_soname}, got {info['soname']!r}", file=sys.stderr)
        sys.exit(1)
    if not info["relro"]:
        print(f"ERROR: {path}: Missing GNU_RELRO segment", file=sys.stderr)
        sys.exit(1)
    if not info["bind_now"]:
        print(f"ERROR: {path}: Missing Full RELRO (BIND_NOW)", file=sys.stderr)
        sys.exit(1)
    if info["stack_flags"] is None or "E" in info["stack_flags"]:
        print(f"ERROR: {path}: Missing or executable GNU_STACK (flags={info['stack_flags']!r})", file=sys.stderr)
        sys.exit(1)
    print(f"OK: {path} (SONAME={info['soname']}, GNU_RELRO, BIND_NOW, NX stack={info['stack_flags']!r})")

sys_tiff_info = inspect_elf(sys_tiff)
our_tiff_info = inspect_elf(our_tiff)
sys_xx_info = inspect_elf(sys_xx)
our_xx_info = inspect_elf(our_xx)

check_hardening(our_tiff, "libtiff.so.6", our_tiff_info)
check_hardening(our_xx, "libtiffxx.so.6", our_xx_info)

if any(lib.startswith("libstdc++") for lib in our_tiff_info["needed"]):
    print(f"ERROR: {our_tiff} unexpectedly depends on libstdc++: {sorted(our_tiff_info['needed'])}", file=sys.stderr)
    sys.exit(1)

missing_needed = sorted(sys_tiff_info["needed"] - our_tiff_info["needed"])
if missing_needed:
    print(f"ERROR: {our_tiff} missing DT_NEEDED entries vs system {sys_tiff}: {missing_needed}", file=sys.stderr)
    sys.exit(1)

# Rust std (panic=unwind + TLS) legitimately links libgcc_s and the dynamic loader.
def is_allowed_rust_runtime(lib):
    return lib == "libgcc_s.so.1" or lib.startswith("ld-linux")

extra_needed = sorted(
    lib for lib in (our_tiff_info["needed"] - sys_tiff_info["needed"])
    if not is_allowed_rust_runtime(lib)
)
if extra_needed:
    print(f"ERROR: {our_tiff} has unexpected extra DT_NEEDED entries vs {sys_tiff}: {extra_needed}", file=sys.stderr)
    sys.exit(1)

print(f"PASS: libtiff.so.6 DT_NEEDED parity verified (no libstdc++; extras={sorted(our_tiff_info['needed'] - sys_tiff_info['needed'])})")

missing_xx_needed = sorted(sys_xx_info["needed"] - our_xx_info["needed"])
if missing_xx_needed:
    print(f"ERROR: {our_xx} missing DT_NEEDED entries vs {sys_xx}: {missing_xx_needed}", file=sys.stderr)
    sys.exit(1)
extra_xx_needed = sorted(
    lib for lib in (our_xx_info["needed"] - sys_xx_info["needed"])
    if not is_allowed_rust_runtime(lib) and lib != "libm.so.6"
)
if extra_xx_needed:
    print(f"ERROR: {our_xx} has unexpected extra DT_NEEDED entries vs {sys_xx}: {extra_xx_needed}", file=sys.stderr)
    sys.exit(1)
print(f"PASS: libtiffxx.so.6 DT_NEEDED parity verified ({sorted(our_xx_info['needed'])})")
PY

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
if not sys_syms:
    print("ERROR: Failed to read symbols from system libtiff.so.6", file=sys.stderr)
    sys.exit(1)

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
print(f"PASS: Exact 1:1 parity across all {len(sys_syms)} versioned libtiff.so.6 symbols.")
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

echo "=== Checking static archive symbol localization & map superset ==="
python3 - "$OUR_LIBTIFF_A" "$OUR_LIBTIFFXX_A" "$ROOT/c_shim/libtiff_static.syms" "$ROOT/c_shim/libtiff.map" <<'PY'
import re, subprocess, sys

lib_a, libxx_a, syms_path, map_path = sys.argv[1:5]

with open(syms_path, encoding="utf-8") as f:
    expected_static = {line.strip() for line in f if line.strip()}
if not expected_static:
    print(f"ERROR: {syms_path} is empty", file=sys.stderr)
    sys.exit(1)

with open(map_path, encoding="utf-8") as f:
    map_text = re.sub(r"/\*.*?\*/", "", f.read(), flags=re.S)

map_syms = set()
in_global = False
for raw_line in map_text.splitlines():
    line = raw_line.strip()
    if not line:
        continue
    if line == "global:":
        in_global = True
        continue
    if line == "local:" or line.startswith("}"):
        in_global = False
        continue
    if in_global and line.endswith(";"):
        map_syms.add(line[:-1].strip())

if not map_syms:
    print(f"ERROR: Failed to parse global symbols from {map_path}", file=sys.stderr)
    sys.exit(1)

missing_from_syms = sorted(map_syms - expected_static)
if missing_from_syms:
    print(f"ERROR: libtiff_static.syms is NOT a superset of libtiff.map; missing: {missing_from_syms}", file=sys.stderr)
    sys.exit(1)

out = subprocess.check_output(["nm", "--defined-only", "-g", "--format=posix", lib_a], text=True)
actual_static = {
    line.split()[0]
    for line in out.splitlines()
    if line and not line.endswith(":") and len(line.split()) >= 2
}

missing_a = sorted(expected_static - actual_static)
extra_a = sorted(actual_static - expected_static)
if missing_a or extra_a:
    print(f"ERROR: {lib_a} symbol mismatch (got={len(actual_static)}, expected={len(expected_static)})", file=sys.stderr)
    if missing_a:
        print(f"  missing: {missing_a}", file=sys.stderr)
    if extra_a:
        print(f"  extra: {extra_a}", file=sys.stderr)
    sys.exit(1)

out_xx = subprocess.check_output(["nm", "--defined-only", "-g", "--format=posix", libxx_a], text=True)
actual_xx = {
    line.split()[0]
    for line in out_xx.splitlines()
    if line and not line.endswith(":") and len(line.split()) >= 2
}
expected_xx = {"_Z14TIFFStreamOpenPKcPSi", "_Z14TIFFStreamOpenPKcPSo"}
missing_xx = sorted(expected_xx - actual_xx)
if missing_xx:
    print(f"ERROR: {libxx_a} missing TIFFStreamOpen symbols: {missing_xx}", file=sys.stderr)
    sys.exit(1)

print(f"PASS: libtiff.a matches libtiff_static.syms 1:1 ({len(actual_static)} symbols, superset of {len(map_syms)} map symbols); libtiffxx.a exports TIFFStreamOpen.")
PY

echo "=== Checking symbols of $OUR_LIBTIFFXX ==="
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
import glob, os, subprocess, sys

our_lib, sys_lib_dir = sys.argv[1], sys.argv[2]
our_out = subprocess.check_output(["nm", "-D", "--defined-only", our_lib], text=True)
our_ver_syms = set()
our_base_syms = set()
for line in our_out.splitlines():
    parts = line.split()
    if len(parts) >= 3 and parts[1] in ("T", "W", "B", "D", "V", "R"):
        sym = parts[2]
        our_ver_syms.add(sym.replace("@@", "@"))
        our_base_syms.add(sym.split("@@", 1)[0])

patterns = [
    f"{sys_lib_dir}/libgeotiff.so*",
    f"{sys_lib_dir}/libgdal.so*",
    f"{sys_lib_dir}/libopencv_imgcodecs*.so*",
    "/usr/lib/libopencv_imgcodecs*.so*",
    "/usr/local/lib/libopencv_imgcodecs*.so*",
    f"{sys_lib_dir}/libleptonica*.so*",
    "/usr/lib/libleptonica*.so*",
    "/usr/local/lib/libleptonica*.so*",
    f"{sys_lib_dir}/libvwFileIO*.so*",
    f"{sys_lib_dir}/ImageMagick*/modules-*/coders/tiff.so",
    "/usr/lib/python3*/dist-packages/PIL/_imaging*.so",
    "/usr/bin/tiffinfo",
    "/usr/bin/tiffcp",
]

candidates = []
seen_real = set()
for pat in patterns:
    matches = sorted(glob.glob(pat)) if any(ch in pat for ch in "*?[") else [pat]
    for path in matches:
        try:
            real = os.path.realpath(path)
            os.stat(real)
        except FileNotFoundError:
            continue
        if not os.path.isfile(real) or real in seen_real:
            continue
        seen_real.add(real)
        candidates.append(path)

checked_count = 0
for path in candidates:
    try:
        os.stat(path)
    except FileNotFoundError:
        continue
    out = subprocess.check_output(["nm", "-D", "-u", path], text=True)
    ver_imports = set()
    unver_imports = set()
    for line in out.splitlines():
        parts = line.split()
        if not parts:
            continue
        sym = parts[-1]
        if "@LIBTIFF_" in sym:
            ver_imports.add(sym)
        elif "@" not in sym and (sym.startswith("TIFF") or sym.startswith("_TIFF")):
            unver_imports.add(sym)

    if not ver_imports and not unver_imports:
        continue

    missing_ver = sorted(ver_imports - our_ver_syms)
    missing_unver = sorted(unver_imports - our_base_syms)
    if missing_ver or missing_unver:
        print(
            f"ERROR: {path} missing imports in our libtiff.so.6: "
            f"versioned={missing_ver} unversioned={missing_unver}",
            file=sys.stderr,
        )
        sys.exit(1)
    checked_count += 1
    print(f"  OK: {path} ({len(ver_imports)} versioned, {len(unver_imports)} unversioned libtiff imports satisfied)")

if checked_count == 0:
    if os.environ.get("ALLOW_NO_CONSUMERS", "0") == "1":
        print("WARN: 0 downstream consumer binaries found (allowed via ALLOW_NO_CONSUMERS=1).")
    else:
        print("ERROR: 0 downstream consumer binaries were checked (set ALLOW_NO_CONSUMERS=1 to allow).", file=sys.stderr)
        sys.exit(1)
else:
    print(f"PASS: Verified import closure across {checked_count} downstream consumer binary/libraries.")
PY
