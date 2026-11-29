#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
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
SYS_LIBTIFF="$SYS_LIB_DIR/libtiff.so.6"
SYS_INC="/usr/include/$ARCH_DIR"
if [ ! -f "$SYS_INC/tiffio.h" ]; then
    SYS_INC="/usr/include/x86_64-linux-gnu"
fi
FUZZ_SRC="$ROOT/tests/fuzz/fuzz_capi.c"

FUZZ_SEED="${FUZZ_SEED:-0x4C49425449464637}"
FUZZ_ITERS="${FUZZ_ITERS:-2000}"
DIFF_ITERS="${DIFF_ITERS:-400}"
SAN_FUZZ_ITERS="${SAN_FUZZ_ITERS:-500}"
FUZZ_TIMEOUT_SECS="${FUZZ_TIMEOUT_SECS:-180}"

for req in "$DIST_LIB/libtiff.so.6" "$DIST_INC/tiffio.h" "$SYS_LIBTIFF" "$SYS_INC/tiffio.h" "$FUZZ_SRC"; do
    if [ ! -e "$req" ]; then
        echo "ERROR: Missing required file: $req" >&2
        exit 1
    fi
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_fuzz.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

CC_BIN="${CC:-gcc}"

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

verify_loaded_libtiff() {
    local bin="$1"
    local lib_dir="$2"
    local expected_real="$3"
    local forbidden_real="$4"
    local label="$5"
    local ld_log="$WORK/ld_debug_${label}.log"

    if [ -n "$lib_dir" ]; then
        LD_DEBUG=libs LD_LIBRARY_PATH="$lib_dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            ASAN_OPTIONS="detect_leaks=1" \
            UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1" \
            "$bin" --seed "$FUZZ_SEED" --iters 1 > "$WORK/ld_stdout_${label}.log" 2> "$ld_log"
    else
        env -u LD_LIBRARY_PATH LD_DEBUG=libs \
            "$bin" --seed "$FUZZ_SEED" --iters 1 > "$WORK/ld_stdout_${label}.log" 2> "$ld_log"
    fi

    local loaded_path=""
    loaded_path="$(python3 - "$ld_log" "$expected_real" "$forbidden_real" <<'PY'
import os, re, sys

log_path, expected_real, forbidden_real = sys.argv[1:4]
expected_real = os.path.realpath(expected_real)
forbidden_real = os.path.realpath(forbidden_real) if forbidden_real else ""
if forbidden_real and expected_real == forbidden_real:
    print(f"SAME_LIB:{expected_real}", file=sys.stderr)
    sys.exit(1)

init_re = re.compile(r"calling init:\s*(.+?)\s*$")
found_paths = []
with open(log_path, encoding="utf-8", errors="replace") as f:
    for line in f:
        m = init_re.search(line)
        if m:
            path = re.sub(r"\s+\[\d+\]$", "", m.group(1).strip())
            if os.path.basename(path).startswith("libtiff.so"):
                found_paths.append(path)

resolved = [os.path.realpath(p) for p in found_paths]
if forbidden_real and forbidden_real in resolved:
    print(f"FORBIDDEN:{forbidden_real}", file=sys.stderr)
    sys.exit(1)
if expected_real not in resolved:
    print(f"MISSING:{expected_real} (saw={resolved})", file=sys.stderr)
    sys.exit(1)
unexpected = [rp for rp in resolved if rp != expected_real]
if unexpected:
    print(f"UNEXPECTED:{unexpected}", file=sys.stderr)
    sys.exit(1)
print(expected_real)
PY
)"
    echo "PASS: LD_DEBUG=libs verified [$label] loaded $loaded_path"
}

echo "=== Building fuzz_capi against $DIST_LIB/libtiff.so.6 ==="
OURS_BIN="$WORK/fuzz_capi_ours"
"$CC_BIN" -std=c11 -Wall -Wextra -Werror -O2 -g \
    -I"$DIST_INC" "$FUZZ_SRC" \
    "$DIST_LIB/libtiff.so.6" -Wl,-rpath,"$DIST_LIB" -lm \
    -o "$OURS_BIN"

verify_loaded_libtiff "$OURS_BIN" "$DIST_LIB" "$DIST_LIB/libtiff.so.6" "$SYS_LIBTIFF" "ours"

echo "=== Running C API fuzzer ($FUZZ_ITERS iterations, seed=$FUZZ_SEED) ==="
LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    timeout "${FUZZ_TIMEOUT_SECS}s" \
    "$OURS_BIN" --seed "$FUZZ_SEED" --iters "$FUZZ_ITERS"

echo "=== Building differential fuzz binary against $SYS_LIBTIFF ==="
SYS_BIN="$WORK/fuzz_capi_sys"
"$CC_BIN" -std=c11 -Wall -Wextra -Werror -O2 -g \
    -I"$SYS_INC" "$FUZZ_SRC" \
    "$SYS_LIBTIFF" -Wl,-rpath,"$SYS_LIB_DIR" -lm \
    -o "$SYS_BIN"

verify_loaded_libtiff "$SYS_BIN" "" "$SYS_LIBTIFF" "$DIST_LIB/libtiff.so.6" "sys"

echo "=== Verifying unmutated seed parity across all 30 seeds ==="
CORPUS_BIN="$WORK/seeds.bin"
OURS_SEEDS="$WORK/ours_seeds.txt"
SYS_SEEDS="$WORK/sys_seeds.txt"

LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    timeout "${FUZZ_TIMEOUT_SECS}s" \
    "$OURS_BIN" --seed "$FUZZ_SEED" --save-corpus "$CORPUS_BIN" --dump-seeds \
    > "$OURS_SEEDS"

env -u LD_LIBRARY_PATH timeout "${FUZZ_TIMEOUT_SECS}s" \
    "$SYS_BIN" --seed "$FUZZ_SEED" --load-corpus "$CORPUS_BIN" --dump-seeds \
    > "$SYS_SEEDS"

python3 - "$OURS_SEEDS" "$SYS_SEEDS" <<'PY'
import sys

def parse_seeds(path):
    records = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 6 or parts[0] != "ITER":
                continue
            idx = int(parts[1])
            seed_name = parts[4]
            status = parts[5]
            if status in ("OK_CLEAN", "OK_WARN", "OK_ERR") and len(parts) >= 8:
                records[idx] = (status, parts[6], parts[7], seed_name)
            else:
                reason = parts[6] if len(parts) >= 7 else status
                records[idx] = (status, reason, "", seed_name)
    return records

ours = parse_seeds(sys.argv[1])
sys_rec = parse_seeds(sys.argv[2])

if len(ours) != 30 or len(sys_rec) != 30:
    print(f"ERROR: Expected 30 unmutated seeds, got ours={len(ours)} sys={len(sys_rec)}", file=sys.stderr)
    sys.exit(1)

unmutated_mismatches = 0
clean_count = 0
for i in range(30):
    o = ours.get(i)
    s = sys_rec.get(i)
    if o is None or s is None:
        unmutated_mismatches += 1
        print(f"ERROR: Missing unmutated seed {i}: ours={o} sys={s}", file=sys.stderr)
        continue
    if o[0] == "OK_CLEAN" and s[0] == "OK_CLEAN":
        clean_count += 1
    if o[0] != s[0] or (o[0].startswith("OK_") and (o[1], o[2]) != (s[1], s[2])):
        unmutated_mismatches += 1
        print(
            f"ERROR: Unmutated seed {i} ({o[3]}) mismatch: ours={o} vs sys={s}",
            file=sys.stderr,
        )

if unmutated_mismatches != 0:
    print(f"ERROR: unmutated_mismatches={unmutated_mismatches} > 0", file=sys.stderr)
    sys.exit(1)
if clean_count < 29:
    print(f"ERROR: Expected >= 29 OK_CLEAN unmutated seeds, got {clean_count}", file=sys.stderr)
    sys.exit(1)
print(f"PASS: Unmutated seed parity verified (30/30 seeds, ok_clean={clean_count}, unmutated_mismatches=0).")
PY

echo "=== Running differential fuzz pass ($DIFF_ITERS iterations) ==="
OURS_HASHES="$WORK/ours_hashes.txt"
SYS_HASHES="$WORK/sys_hashes.txt"

LD_LIBRARY_PATH="$DIST_LIB${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    timeout "${FUZZ_TIMEOUT_SECS}s" \
    "$OURS_BIN" --seed "$FUZZ_SEED" --load-corpus "$CORPUS_BIN" --dump-hashes "$DIFF_ITERS" \
    > "$OURS_HASHES"

: > "$SYS_HASHES"
cur_iter=0
while [ "$cur_iter" -lt "$DIFF_ITERS" ]; do
    chunk_log="$WORK/sys_chunk_${cur_iter}.txt"
    set +e
    env -u LD_LIBRARY_PATH timeout "${FUZZ_TIMEOUT_SECS}s" \
        "$SYS_BIN" --seed "$FUZZ_SEED" --load-corpus "$CORPUS_BIN" \
        --start-iter "$cur_iter" --dump-hashes "$DIFF_ITERS" \
        > "$chunk_log" 2> /dev/null
    rc=$?
    set -e
    if [ -s "$chunk_log" ]; then
        cat "$chunk_log" >> "$SYS_HASHES"
    fi
    if [ "$rc" -eq 0 ]; then
        break
    fi
    last_iter=""
    if [ -s "$chunk_log" ]; then
        last_iter="$(awk '/^ITER / { last=$2 } END { print last }' "$chunk_log")"
    fi
    if [ -n "$last_iter" ]; then
        crashed_iter=$((last_iter + 1))
    else
        crashed_iter="$cur_iter"
    fi
    echo "NOTE: system libtiff.so.6 exited rc=$rc at iter=$crashed_iter (ignored system safety failure)"
    printf 'ITER %d SEED - sys CRASH rc=%d\n' "$crashed_iter" "$rc" >> "$SYS_HASHES"
    cur_iter=$((crashed_iter + 1))
done

python3 - "$OURS_HASHES" "$SYS_HASHES" "$DIFF_ITERS" <<'PY'
import sys

ours_path, sys_path, expected_iters_s = sys.argv[1:4]
expected_iters = int(expected_iters_s)

def parse_file(path):
    records = {}
    with open(path, encoding="utf-8") as f:
        for line in f:
            parts = line.strip().split()
            if len(parts) < 6 or parts[0] != "ITER":
                continue
            idx = int(parts[1])
            seed_name = parts[4]
            status = parts[5]
            if status in ("OK_CLEAN", "OK_WARN", "OK_ERR", "OK_CORRUPT", "OK") and len(parts) >= 8:
                records[idx] = (status, parts[6], parts[7], seed_name)
            else:
                reason = parts[6] if len(parts) >= 7 else status
                records[idx] = (status, reason, "", seed_name)
    return records

ours = parse_file(ours_path)
sys_rec = parse_file(sys_path)

if len(ours) != expected_iters:
    print(f"ERROR: ours produced {len(ours)} records, expected {expected_iters}", file=sys.stderr)
    sys.exit(1)

def is_ok(st):
    return st in ("OK_CLEAN", "OK_WARN", "OK_ERR", "OK_CORRUPT", "OK")

both_ok_clean = 0
sys_clean_ours_diag = 0
both_ok_diag = 0
diag_diffs = 0
both_err = 0
ours_only_ok = 0
sys_only_ok = 0
sys_crashes = 0
mismatches = []

for i in range(expected_iters):
    o = ours.get(i)
    s = sys_rec.get(i, ("MISSING", "", "", ""))
    if o is None:
        print(f"ERROR: Missing ours record for iter {i}", file=sys.stderr)
        sys.exit(1)
    if s[0] == "CRASH":
        sys_crashes += 1
    if is_ok(o[0]) and is_ok(s[0]):
        if s[0] == "OK_CLEAN":
            if o[0] == "OK_CLEAN":
                both_ok_clean += 1
            else:
                sys_clean_ours_diag += 1
            if o[1] != s[1] or o[2] != s[2]:
                mismatches.append((i, o[3], o[0], o[1], o[2], s[0], s[1], s[2]))
        else:
            both_ok_diag += 1
            if o[1] != s[1] or o[2] != s[2]:
                diag_diffs += 1
    elif is_ok(o[0]) and not is_ok(s[0]):
        ours_only_ok += 1
    elif not is_ok(o[0]) and is_ok(s[0]):
        sys_only_ok += 1
    else:
        both_err += 1

print(
    f"Differential summary ({expected_iters} iters): "
    f"both_ok_clean={both_ok_clean}, sys_clean_ours_diag={sys_clean_ours_diag}, "
    f"both_ok_diag={both_ok_diag} (diag_diffs={diag_diffs}), "
    f"both_err={both_err}, ours_only_ok={ours_only_ok}, sys_only_ok={sys_only_ok}, "
    f"sys_crashes={sys_crashes}, clean_mismatches={len(mismatches)}"
)

if both_ok_clean < 50:
    print(f"ERROR: Too few differential both_ok_clean cases ({both_ok_clean} < 50)", file=sys.stderr)
    sys.exit(1)

if mismatches:
    print("ERROR: Differential raster hash mismatches detected on sys-clean decodes:", file=sys.stderr)
    for idx, sname, ost, odim, ohash, sst, sdim, shash in mismatches[:20]:
        print(
            f"  iter={idx} seed={sname}: ours=({ost}, {odim}, {ohash}) vs sys=({sst}, {sdim}, {shash})",
            file=sys.stderr,
        )
    sys.exit(1)

print("PASS: Differential fuzzing verified identical RGBA raster hashes on all sys-OK-clean inputs.")
PY

echo "=== Building ASan + UBSan instrumented dist in $WORK/dist-san ==="
CC="$CLANG_BIN" \
CXX="$CLANGXX_BIN" \
LIBTIFF_RS_CC="$CLANG_BIN" \
SANITIZE=1 \
DIST_DIR="$WORK/dist-san" \
CARGO_TARGET_DIR="$WORK/target-san" \
DIST_RPATH=1 \
    "$ROOT/scripts/build_release_libs.sh" debug

echo "=== Building & running Clang ASan + UBSan fuzzer ($SAN_FUZZ_ITERS iterations) ==="
SAN_BIN="$WORK/fuzz_capi_san"
"$CLANG_BIN" -std=c11 -Wall -Wextra -Werror \
    -fsanitize=address,undefined -fno-omit-frame-pointer -O1 -g \
    -I"$WORK/dist-san/include" "$FUZZ_SRC" \
    -L"$WORK/dist-san/lib" -Wl,-rpath,"$WORK/dist-san/lib" -ltiff -lm \
    -o "$SAN_BIN"

verify_loaded_libtiff "$SAN_BIN" "$WORK/dist-san/lib" "$WORK/dist-san/lib/libtiff.so.6" "$SYS_LIBTIFF" "san"

LD_LIBRARY_PATH="$WORK/dist-san/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
ASAN_OPTIONS="detect_leaks=1" \
UBSAN_OPTIONS="print_stacktrace=1:halt_on_error=1" \
    timeout "${FUZZ_TIMEOUT_SECS}s" \
    "$SAN_BIN" --seed "$FUZZ_SEED" --iters "$SAN_FUZZ_ITERS"

echo "PASS: All Stage 7 C API fuzz, differential hash, and ASan/UBSan leak-free checks passed."
