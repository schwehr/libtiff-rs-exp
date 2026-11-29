#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

for cmd in /usr/bin/tiffinfo /usr/bin/tiffcp /usr/bin/tiffdump /usr/bin/python3; do
    if [ ! -x "$cmd" ]; then
        echo "ERROR: Required tool not found: $cmd" >&2
        exit 1
    fi
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_s7.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

echo "=== [tiff_tools] Verifying LD_DEBUG=libs,bindings preload on tiffinfo & tiffcp ==="
LD_INFO_LOG="$WORK/tiffinfo_ld.log"
run_ours_ld_debug "$LD_INFO_LOG" /usr/bin/tiffinfo -h >"$WORK/tiffinfo_h.txt"
assert_loaded_ours "$LD_INFO_LOG"
head -n 1 "$WORK/tiffinfo_h.txt" | grep -q '^LIBTIFF, Version 4\.7\.2' || {
    echo "ERROR: Unexpected tiffinfo version header:" >&2
    head -n 3 "$WORK/tiffinfo_h.txt" >&2
    exit 1
}

echo "=== [tiff_tools] Generating baseline inputs ==="
run_sys /usr/bin/python3 - "$WORK" <<'PY'
import os, sys, numpy as np
from PIL import Image, TiffImagePlugin

TiffImagePlugin.WRITE_LIBTIFF = True
w = sys.argv[1]
yy, xx = np.indices((128, 128))
rgb = np.stack([
    ((xx * 2 + yy) % 256).astype(np.uint8),
    ((xx + yy * 3) % 256).astype(np.uint8),
    ((xx * 5 + yy * 7) % 256).astype(np.uint8),
], axis=-1)
Image.fromarray(rgb, "RGB").save(os.path.join(w, "in_rgb.tif"), format="TIFF", compression="raw")

rgb_smooth = np.stack([
    np.clip((xx * 255) // 127, 0, 255).astype(np.uint8),
    np.clip((yy * 255) // 127, 0, 255).astype(np.uint8),
    np.clip(((xx + yy) * 255) // 254, 0, 255).astype(np.uint8),
], axis=-1)
Image.fromarray(rgb_smooth, "RGB").save(os.path.join(w, "in_rgb_smooth.tif"), format="TIFF", compression="raw")

bi = (((xx // 4 + yy // 4) % 2) * 255).astype(np.uint8)
Image.fromarray(bi, "L").convert("1").save(os.path.join(w, "in_bilevel.tif"), format="TIFF", compression="raw")

yy64, xx64 = np.indices((64, 64))
pal = Image.fromarray(((xx64 * 3 + yy64 * 5) % 256).astype(np.uint8), "L").convert("P")
pal.save(os.path.join(w, "in_palette.tif"), format="TIFF", compression="raw")

flt = (xx64 * 0.25 + yy64 * 0.125).astype(np.float32)
Image.fromarray(flt, "F").save(os.path.join(w, "in_float.tif"), format="TIFF", compression="raw")
PY

LD_CP_LOG="$WORK/tiffcp_ld.log"
run_ours_ld_debug "$LD_CP_LOG" /usr/bin/tiffcp -c lzw "$WORK/in_rgb.tif" "$WORK/ld_probe_lzw.tif"
assert_loaded_ours "$LD_CP_LOG"

normalize_tiffinfo() {
    local in_file="$1"
    local out_file="$2"
    sed -E \
        -e 's/TIFF Directory at offset 0x[0-9a-fA-F]+ \([0-9]+\)/TIFF Directory at offset <OFFSET>/g' \
        -e 's/^(\s*[0-9]+: \[)[[:space:]]*[0-9]+,/\1<OFF>,/' \
        -e 's/[[:space:]]+$//' \
        "$in_file" >"$out_file"
}

diff_nonempty_grep() {
    local pat="$1"
    local file_a="$2"
    local file_b="$3"
    local msg="$4"
    local ga gb
    ga="$(mktemp "$WORK/grep_a.XXXXXX")"
    gb="$(mktemp "$WORK/grep_b.XXXXXX")"
    if ! grep -E "$pat" "$file_a" >"$ga" || [ ! -s "$ga" ]; then
        echo "ERROR: [${msg}] empty grep match for '${pat}' in ${file_a}" >&2
        exit 1
    fi
    if ! grep -E "$pat" "$file_b" >"$gb" || [ ! -s "$gb" ]; then
        echo "ERROR: [${msg}] empty grep match for '${pat}' in ${file_b}" >&2
        exit 1
    fi
    if ! diff -u "$ga" "$gb"; then
        echo "ERROR: [${msg}]" >&2
        exit 1
    fi
}

check_lossless_codec() {
    local label="$1"
    local src="$2"
    shift 2
    local cp_args=("$@")

    local ours_tif="$WORK/ours_${label}.tif"
    local sys_tif="$WORK/sys_${label}.tif"
    local s_from_o="$WORK/s_from_o_${label}.tif"
    local o_from_s="$WORK/o_from_s_${label}.tif"

    run_ours /usr/bin/tiffcp "${cp_args[@]}" "$src" "$ours_tif"
    run_sys /usr/bin/tiffcp "${cp_args[@]}" "$src" "$sys_tif"

    # Cross-copy: ours->sys and sys->ours back to uncompressed
    local dec_flags=(-c none)
    if [[ " ${cp_args[*]} " == *" -t "* ]]; then
        dec_flags=(-s -r 128 -c none)
    fi
    run_sys /usr/bin/tiffcp "${dec_flags[@]}" "$ours_tif" "$s_from_o"
    run_ours /usr/bin/tiffcp "${dec_flags[@]}" "$sys_tif" "$o_from_s"

    # Compare decoded image data (-d) against system baseline
    run_sys /usr/bin/tiffinfo -d "$src" >"$WORK/ref_d_${label}.txt"
    run_sys /usr/bin/tiffinfo -d "$s_from_o" >"$WORK/s_from_o_d_${label}.txt"
    run_ours /usr/bin/tiffinfo -d "$o_from_s" >"$WORK/o_from_s_d_${label}.txt"

    # Verify decoded pixel hex lines match reference 1:1 (asserting non-empty grep)
    diff_nonempty_grep '^ [0-9a-f]' "$WORK/ref_d_${label}.txt" "$WORK/s_from_o_d_${label}.txt" \
        "${label}: ours->sys decoded pixel mismatch"
    diff_nonempty_grep '^ [0-9a-f]' "$WORK/ref_d_${label}.txt" "$WORK/o_from_s_d_${label}.txt" \
        "${label}: sys->ours decoded pixel mismatch"

    # Also verify direct tiffinfo -d parity reading the compressed files themselves
    run_ours /usr/bin/tiffinfo -d "$ours_tif" >"$WORK/ours_direct_d_${label}.txt"
    run_sys /usr/bin/tiffinfo -d "$ours_tif" >"$WORK/sys_direct_d_${label}.txt"
    diff_nonempty_grep '^(Strip|Tile| [0-9a-f])' "$WORK/sys_direct_d_${label}.txt" "$WORK/ours_direct_d_${label}.txt" \
        "${label}: direct tiffinfo -d mismatch on ours_${label}.tif"

    echo "PASS: [tiff_tools] $label bidirectional cross-copy & tiffinfo -d parity verified"
}

echo "=== [tiff_tools] Testing all lossless compressions ==="
check_lossless_codec "none" "$WORK/in_rgb.tif" -c none
check_lossless_codec "packbits" "$WORK/in_rgb.tif" -c packbits
check_lossless_codec "lzw" "$WORK/in_rgb.tif" -c lzw

# Verify per-sample BitsPerSample serialization (SPP=3 -> count 3: 8 8 8) via tiffdump
run_sys /usr/bin/tiffdump "$WORK/ours_lzw.tif" >"$WORK/ours_lzw_dump.txt"
grep -Fq 'BitsPerSample (258) SHORT (3) 3<8 8 8>' "$WORK/ours_lzw_dump.txt" || {
    echo "ERROR: Expected BitsPerSample (258) SHORT (3) 3<8 8 8> in ours_lzw.tif tiffdump:" >&2
    cat "$WORK/ours_lzw_dump.txt" >&2
    exit 1
}
echo "PASS: [tiff_tools] tiffdump verified SPP=3 BitsPerSample serialized with count 3 (8 8 8)"
check_lossless_codec "lzw_p2" "$WORK/in_rgb.tif" -c lzw:2
check_lossless_codec "zip" "$WORK/in_rgb.tif" -c zip
check_lossless_codec "zip_p2" "$WORK/in_rgb.tif" -c zip:2
check_lossless_codec "zip_p3_flt" "$WORK/in_float.tif" -c zip:3
check_lossless_codec "zstd" "$WORK/in_rgb.tif" -c zstd
check_lossless_codec "lzma" "$WORK/in_rgb.tif" -c lzma
check_lossless_codec "lerc" "$WORK/in_rgb.tif" -c lerc
check_lossless_codec "g3" "$WORK/in_bilevel.tif" -c g3
check_lossless_codec "g4" "$WORK/in_bilevel.tif" -c g4
check_lossless_codec "jbig" "$WORK/in_bilevel.tif" -c jbig

echo "=== [tiff_tools] Testing lossy codecs (jpeg, webp) & decode parity ==="
check_lossy_codec() {
    local label="$1"
    local src="$2"
    local check_raw_d="$3"
    shift 3
    local cp_args=("$@")

    local ours_tif="$WORK/ours_${label}.tif"
    local sys_tif="$WORK/sys_${label}.tif"

    run_ours /usr/bin/tiffcp "${cp_args[@]}" "$src" "$ours_tif"
    run_sys /usr/bin/tiffcp "${cp_args[@]}" "$src" "$sys_tif"

    if [ "$check_raw_d" = "1" ]; then
        # Direct tiffinfo -d hex parity (for non-subsampled codecs like jpeg:r and webp)
        run_ours /usr/bin/tiffinfo -d "$ours_tif" >"$WORK/o_read_o_${label}.txt"
        run_sys /usr/bin/tiffinfo -d "$ours_tif" >"$WORK/s_read_o_${label}.txt"
        diff_nonempty_grep '^(Strip|Tile| [0-9a-f])' "$WORK/s_read_o_${label}.txt" "$WORK/o_read_o_${label}.txt" \
            "${label}: decode mismatch between ours and sys on ours_${label}.tif"

        run_ours /usr/bin/tiffinfo -d "$sys_tif" >"$WORK/o_read_s_${label}.txt"
        run_sys /usr/bin/tiffinfo -d "$sys_tif" >"$WORK/s_read_s_${label}.txt"
        diff_nonempty_grep '^(Strip|Tile| [0-9a-f])' "$WORK/s_read_s_${label}.txt" "$WORK/o_read_s_${label}.txt" \
            "${label}: decode mismatch between ours and sys on sys_${label}.tif"
    fi

    # Cross-copy to uncompressed RGB (-s -r 128) with BOTH libs and verify identical RGB pixels & tight RMSE
    run_sys /usr/bin/tiffcp -s -r 128 -c none "$ours_tif" "$WORK/s_from_o_${label}.tif"
    run_ours /usr/bin/tiffcp -s -r 128 -c none "$ours_tif" "$WORK/o_from_o_${label}.tif"
    run_sys /usr/bin/tiffcp -s -r 128 -c none "$sys_tif" "$WORK/s_from_s_${label}.tif"
    run_ours /usr/bin/tiffcp -s -r 128 -c none "$sys_tif" "$WORK/o_from_s_${label}.tif"

    run_sys /usr/bin/tiffinfo -d "$WORK/s_from_o_${label}.tif" >"$WORK/s_dec_o_${label}.txt"
    run_sys /usr/bin/tiffinfo -d "$WORK/o_from_o_${label}.tif" >"$WORK/o_dec_o_${label}.txt"
    diff_nonempty_grep '^(Strip| [0-9a-f])' "$WORK/s_dec_o_${label}.txt" "$WORK/o_dec_o_${label}.txt" \
        "${label}: RGB decode mismatch between ours and sys on ours_${label}.tif"

    run_sys /usr/bin/tiffinfo -d "$WORK/s_from_s_${label}.tif" >"$WORK/s_dec_s_${label}.txt"
    run_sys /usr/bin/tiffinfo -d "$WORK/o_from_s_${label}.tif" >"$WORK/o_dec_s_${label}.txt"
    diff_nonempty_grep '^(Strip| [0-9a-f])' "$WORK/s_dec_s_${label}.txt" "$WORK/o_dec_s_${label}.txt" \
        "${label}: RGB decode mismatch between ours and sys on sys_${label}.tif"

    run_sys /usr/bin/python3 - "$src" "$WORK/s_from_o_${label}.tif" "$WORK/o_from_s_${label}.tif" "$label" <<'PY'
import sys, numpy as np
from PIL import Image
src_arr = np.asarray(Image.open(sys.argv[1]), dtype=np.float64)
for p in sys.argv[2:4]:
    got = np.asarray(Image.open(p), dtype=np.float64)
    rmse = float(np.sqrt(np.mean((src_arr - got) ** 2)))
    assert rmse < 10.0, f"{sys.argv[4]}: RMSE too high ({rmse:.3f}) for {p}"
print(f"PASS: [tiff_tools] {sys.argv[4]} lossy decode parity & RMSE < 10.0 verified")
PY
}

check_lossy_codec "jpeg_rgb" "$WORK/in_rgb_smooth.tif" 1 -r 16 -c jpeg:r
check_lossy_codec "jpeg_strip" "$WORK/in_rgb_smooth.tif" 0 -r 16 -c jpeg
check_lossy_codec "jpeg_tiled" "$WORK/in_rgb_smooth.tif" 0 -t -w 64 -l 64 -c jpeg
check_lossy_codec "webp" "$WORK/in_rgb_smooth.tif" 1 -c webp

echo "=== [tiff_tools] Testing tiled (-t -w 64 -l 64), BigTIFF (-8), and endianness (-B / -L) ==="
check_lossless_codec "tiled_64x64" "$WORK/in_rgb.tif" -t -w 64 -l 64 -c lzw
run_sys /usr/bin/tiffinfo "$WORK/ours_tiled_64x64.tif" | grep -q 'Tile Width: 64 Tile Length: 64' || {
    echo "ERROR: ours_tiled_64x64.tif missing 64x64 tile tags" >&2
    exit 1
}

check_lossless_codec "bigtiff" "$WORK/in_rgb.tif" -8 -c zip
BIG_MAGIC="$(od -An -tx1 -N4 "$WORK/ours_bigtiff.tif" | tr -d ' \n')"
if [ "$BIG_MAGIC" != "49492b00" ] && [ "$BIG_MAGIC" != "4d4d002b" ]; then
    echo "ERROR: Expected BigTIFF magic header, got $BIG_MAGIC" >&2
    exit 1
fi

run_ours /usr/bin/tiffcp -B -c lzw "$WORK/in_rgb.tif" "$WORK/ours_be.tif"
BE_MAGIC="$(od -An -tx1 -N4 "$WORK/ours_be.tif" | tr -d ' \n')"
if [ "$BE_MAGIC" != "4d4d002a" ]; then
    echo "ERROR: Expected Big-Endian magic 4d4d002a, got $BE_MAGIC" >&2
    exit 1
fi
run_ours /usr/bin/tiffcp -L -c lzw "$WORK/ours_be.tif" "$WORK/ours_le.tif"
LE_MAGIC="$(od -An -tx1 -N4 "$WORK/ours_le.tif" | tr -d ' \n')"
if [ "$LE_MAGIC" != "49492a00" ]; then
    echo "ERROR: Expected Little-Endian magic 49492a00, got $LE_MAGIC" >&2
    exit 1
fi
run_sys /usr/bin/tiffcp -s -r 10000 -c none "$WORK/ours_be.tif" "$WORK/sys_from_be.tif"
run_sys /usr/bin/tiffcp -s -r 10000 -c none "$WORK/ours_le.tif" "$WORK/sys_from_le.tif"
run_sys /usr/bin/tiffinfo -d "$WORK/in_rgb.tif" >"$WORK/ref_be.txt"
run_sys /usr/bin/tiffinfo -d "$WORK/sys_from_be.tif" >"$WORK/got_be.txt"
run_sys /usr/bin/tiffinfo -d "$WORK/sys_from_le.tif" >"$WORK/got_le.txt"
diff_nonempty_grep '^(Strip| [0-9a-f])' "$WORK/ref_be.txt" "$WORK/got_be.txt" "ours_be.tif decoded pixel mismatch"
diff_nonempty_grep '^(Strip| [0-9a-f])' "$WORK/ref_be.txt" "$WORK/got_le.txt" "ours_le.tif decoded pixel mismatch"
echo "PASS: [tiff_tools] -B/-L endianness conversion & cross-read (be + le pixels) verified"

echo "=== [tiff_tools] Testing multi-page append (-a) and tiffinfo -d -c -s parity ==="
cp "$WORK/in_rgb.tif" "$WORK/ours_multi.tif"
cp "$WORK/in_rgb.tif" "$WORK/sys_multi.tif"

run_ours /usr/bin/tiffcp -a "$WORK/in_palette.tif" "$WORK/ours_multi.tif"
run_ours /usr/bin/tiffcp -a "$WORK/in_bilevel.tif" "$WORK/ours_multi.tif"

run_sys /usr/bin/tiffcp -a "$WORK/in_palette.tif" "$WORK/sys_multi.tif"
run_sys /usr/bin/tiffcp -a "$WORK/in_bilevel.tif" "$WORK/sys_multi.tif"

run_ours /usr/bin/tiffinfo -d -c -s "$WORK/ours_multi.tif" >"$WORK/ours_multi_info.txt"
run_sys /usr/bin/tiffinfo -d -c -s "$WORK/sys_multi.tif" >"$WORK/sys_multi_info.txt"

normalize_tiffinfo "$WORK/ours_multi_info.txt" "$WORK/ours_multi_norm.txt"
normalize_tiffinfo "$WORK/sys_multi_info.txt" "$WORK/sys_multi_norm.txt"

diff -u "$WORK/sys_multi_norm.txt" "$WORK/ours_multi_norm.txt" || {
    echo "ERROR: tiffinfo -d -c -s parity mismatch on multi-page append" >&2
    exit 1
}

# Cross-read multi-page: sys reads ours_multi, ours reads sys_multi
run_sys /usr/bin/tiffinfo -d -c -s "$WORK/ours_multi.tif" >"$WORK/sys_read_ours_multi.txt"
run_ours /usr/bin/tiffinfo -d -c -s "$WORK/sys_multi.tif" >"$WORK/ours_read_sys_multi.txt"
normalize_tiffinfo "$WORK/sys_read_ours_multi.txt" "$WORK/sro_norm.txt"
normalize_tiffinfo "$WORK/ours_read_sys_multi.txt" "$WORK/ors_norm.txt"
diff -u "$WORK/sys_multi_norm.txt" "$WORK/sro_norm.txt"
diff -u "$WORK/sys_multi_norm.txt" "$WORK/ors_norm.txt"
echo "PASS: [tiff_tools] multi-page -a & tiffinfo -d -c -s exact parity verified"

echo "PASS: All libtiff CLI tools (tiffinfo, tiffcp) real downstream checks passed."
