#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

for cmd in /usr/bin/magick; do
    if [ ! -x "$cmd" ]; then
        echo "ERROR: Required tool not found: $cmd" >&2
        exit 1
    fi
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_s7.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

echo "=== [ImageMagick] Verifying library preload & format list ==="
FMT_OUT="$WORK/im_formats.txt"
LD_DEBUG_LOG="$WORK/im_ld_debug.log"
run_ours_ld_debug "$LD_DEBUG_LOG" /usr/bin/magick -list format >"$FMT_OUT"
assert_loaded_ours "$LD_DEBUG_LOG"

grep -Eq 'TIFF\*.*LIBTIFF, Version 4\.7\.2' "$FMT_OUT" || {
    echo "ERROR: magick -list format missing TIFF* (LIBTIFF, Version 4.7.2)" >&2
    grep -i tiff "$FMT_OUT" >&2 || true
    exit 1
}
grep -Eq 'TIFF64\*.*LIBTIFF, Version 4\.7\.2' "$FMT_OUT" || {
    echo "ERROR: magick -list format missing TIFF64* (LIBTIFF, Version 4.7.2)" >&2
    grep -i tiff "$FMT_OUT" >&2 || true
    exit 1
}
grep -Eq 'PTIF\*' "$FMT_OUT" && grep -Eq 'GROUP4\*' "$FMT_OUT" || {
    echo "ERROR: magick -list format missing PTIF* or GROUP4*" >&2
    exit 1
}

COMP_OUT="$WORK/im_compress.txt"
run_ours /usr/bin/magick -list compress >"$COMP_OUT"
for req_comp in None LZW Zip Group4 JPEG Zstd WebP LZMA Fax RLE JBIG1 LERC; do
    grep -Fxq "$req_comp" "$COMP_OUT" || {
        echo "ERROR: magick -list compress missing $req_comp" >&2
        exit 1
    }
done

assert_ae_zero() {
    local img_a="$1"
    local img_b="$2"
    local desc="$3"
    local out rc=0
    out="$(run_sys /usr/bin/magick compare -metric AE "$img_a" "$img_b" null: 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "ERROR: [$desc] AE != 0 (rc=$rc, out='$out')" >&2
        exit 1
    fi
    local ae_val
    ae_val="${out%% *}"
    if [ "$ae_val" != "0" ]; then
        echo "ERROR: [$desc] Expected AE == 0, got '$out'" >&2
        exit 1
    fi
}

assert_rmse_bound() {
    local img_a="$1"
    local img_b="$2"
    local max_norm="$3"
    local desc="$4"
    local out rc=0
    out="$(run_sys /usr/bin/magick compare -metric RMSE "$img_a" "$img_b" null: 2>&1)" || rc=$?
    if [ "$rc" -gt 1 ]; then
        echo "ERROR: [$desc] magick compare failed (rc=$rc, out='$out')" >&2
        exit 1
    fi
    python3 - "$out" "$max_norm" "$desc" <<'PY'
import re, sys
out, max_norm, desc = sys.argv[1], float(sys.argv[2]), sys.argv[3]
m = re.search(r"\(([^)]+)\)", out)
if not m:
    print(f"ERROR: [{desc}] Could not parse normalized RMSE from '{out}'", file=sys.stderr)
    sys.exit(1)
val = float(m.group(1))
if val > max_norm:
    print(f"ERROR: [{desc}] RMSE {val} exceeds limit {max_norm} (raw='{out}')", file=sys.stderr)
    sys.exit(1)
print(f"  OK: {desc} RMSE={val:.6f} <= {max_norm}")
PY
}

# Compare bidirectionally for lossless formats:
# 1) ours writes $ours_tif from $src, sys compares $ours_tif vs $src (AE==0)
# 2) sys writes $sys_tif from $src, ours converts $sys_tif -> $ours_read, sys compares $ours_read vs $src (AE==0)
# 3) ours compares $ours_tif vs $sys_tif (AE==0)
check_lossless_roundtrip() {
    local name="$1"
    local src="$2"
    shift 2
    local extra_args=("$@")

    local ours_tif="$WORK/ours_${name}.tif"
    local sys_tif="$WORK/sys_${name}.tif"
    local ours_read="$WORK/ours_read_${name}.png"
    if [[ "$src" == *.tiff || "$src" == *.tif ]]; then
        ours_read="$WORK/ours_read_${name}.tiff"
    fi

    run_ours /usr/bin/magick "$src" "${extra_args[@]}" "$ours_tif"
    run_sys /usr/bin/magick "$src" "${extra_args[@]}" "$sys_tif"

    # Write ours -> read system
    assert_ae_zero "$ours_tif" "$sys_tif" "${name}: ours->sys vs sys"
    # Write system -> read ours
    run_ours /usr/bin/magick "$sys_tif" "$ours_read"
    assert_ae_zero "$ours_read" "$sys_tif" "${name}: sys->ours roundtrip"
    # Direct ours compare on both files
    local out rc=0
    out="$(run_ours /usr/bin/magick compare -metric AE "$ours_tif" "$sys_tif" null: 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ] || [ "${out%% *}" != "0" ]; then
        echo "ERROR: [${name}] ours compare AE failed (rc=$rc, out='$out')" >&2
        exit 1
    fi
    echo "PASS: [ImageMagick] $name bidirectional lossless AE==0"
}

echo "=== [ImageMagick] Generating rich deterministic test inputs ==="
run_sys /usr/bin/magick -size 128x96 plasma:fractal -depth 8 -type TrueColor "$WORK/in_rgb8.png"
run_sys /usr/bin/magick -size 128x96 gradient:red-blue -alpha set -channel A -evaluate set 60% -depth 8 -type TrueColorAlpha "$WORK/in_rgba8.png"
run_sys /usr/bin/magick -size 128x96 gradient:yellow-cyan -alpha set -channel A -evaluate set 70% -depth 16 -type TrueColorAlpha "$WORK/in_rgba16.png"
run_sys /usr/bin/magick -size 128x96 gradient:black-white -colorspace Gray -depth 8 -type Grayscale "$WORK/in_gray8.png"
run_sys /usr/bin/magick -size 128x96 gradient:black-white -colorspace Gray -depth 16 -type Grayscale "$WORK/in_gray16.png"
run_sys /usr/bin/magick -size 128x96 pattern:checkerboard -threshold 50% -monochrome -type Bilevel "$WORK/in_bilevel.png"
run_sys /usr/bin/magick -size 128x96 plasma:fractal -colorspace CMYK -depth 8 "$WORK/in_cmyk.tiff"
run_sys /usr/bin/magick -size 128x96 plasma:fractal -colors 64 -type Palette "$WORK/in_palette.png"

echo "=== [ImageMagick] Pixel formats & structures ==="
check_lossless_roundtrip "rgb8" "$WORK/in_rgb8.png"
check_lossless_roundtrip "rgba8" "$WORK/in_rgba8.png"
check_lossless_roundtrip "rgba16" "$WORK/in_rgba16.png"
check_lossless_roundtrip "gray8" "$WORK/in_gray8.png"
check_lossless_roundtrip "gray16" "$WORK/in_gray16.png"
check_lossless_roundtrip "bilevel_group4" "$WORK/in_bilevel.png" -compress Group4
check_lossless_roundtrip "cmyk" "$WORK/in_cmyk.tiff"
check_lossless_roundtrip "palette" "$WORK/in_palette.png" -type Palette
check_lossless_roundtrip "tiled_64x64" "$WORK/in_rgb8.png" -define tiff:tile-geometry=64x64

# Verify tile geometry was actually applied in tiled_64x64
if command -v tiffinfo >/dev/null 2>&1; then
    run_sys tiffinfo "$WORK/ours_tiled_64x64.tif" | grep -q 'Tile Width: 64 Tile Length: 64' || {
        echo "ERROR: ours_tiled_64x64.tif is not 64x64 tiled!" >&2
        exit 1
    }
fi

echo "=== [ImageMagick] Multi-page TIFF ==="
run_ours /usr/bin/magick "$WORK/in_rgb8.png" "$WORK/in_gray8.png" "$WORK/in_palette.png" "$WORK/ours_multi.tif"
run_sys /usr/bin/magick "$WORK/in_rgb8.png" "$WORK/in_gray8.png" "$WORK/in_palette.png" "$WORK/sys_multi.tif"
PAGE_COUNT="$(run_sys /usr/bin/magick identify "$WORK/ours_multi.tif" | wc -l)"
if [ "$PAGE_COUNT" -ne 3 ]; then
    echo "ERROR: Expected 3 pages in ours_multi.tif, got $PAGE_COUNT" >&2
    exit 1
fi
for idx in 0 1 2; do
    assert_ae_zero "$WORK/ours_multi.tif[$idx]" "$WORK/sys_multi.tif[$idx]" "multi-page[$idx] ours->sys"
    run_ours /usr/bin/magick "$WORK/sys_multi.tif[$idx]" "$WORK/ours_read_multi_${idx}.png"
    assert_ae_zero "$WORK/ours_read_multi_${idx}.png" "$WORK/sys_multi.tif[$idx]" "multi-page[$idx] sys->ours"
done
echo "PASS: [ImageMagick] multi-page 3-IFD bidirectional AE==0"

echo "=== [ImageMagick] BigTIFF (TIFF64:) ==="
run_ours /usr/bin/magick "$WORK/in_rgb8.png" "TIFF64:$WORK/ours_big.tif"
run_sys /usr/bin/magick "$WORK/in_rgb8.png" "TIFF64:$WORK/sys_big.tif"
MAGIC_HEX="$(od -An -tx1 -N4 "$WORK/ours_big.tif" | tr -d ' \n')"
if [ "$MAGIC_HEX" != "49492b00" ] && [ "$MAGIC_HEX" != "4d4d002b" ]; then
    echo "ERROR: Expected BigTIFF magic header, got $MAGIC_HEX" >&2
    exit 1
fi
assert_ae_zero "$WORK/ours_big.tif" "$WORK/sys_big.tif" "BigTIFF ours->sys"
run_ours /usr/bin/magick "$WORK/sys_big.tif" "$WORK/ours_read_big.png"
assert_ae_zero "$WORK/ours_read_big.png" "$WORK/sys_big.tif" "BigTIFF sys->ours"
echo "PASS: [ImageMagick] BigTIFF (TIFF64) bidirectional AE==0"

echo "=== [ImageMagick] Pyramid TIFF (PTIF:) ==="
run_sys /usr/bin/magick -size 256x256 plasma:fractal -depth 8 -type TrueColor "$WORK/in_ptif.png"
run_ours /usr/bin/magick "$WORK/in_ptif.png" "PTIF:$WORK/ours_ptif.tif"
run_sys /usr/bin/magick "$WORK/in_ptif.png" "PTIF:$WORK/sys_ptif.tif"
PTIF_PAGES="$(run_sys /usr/bin/magick identify "$WORK/ours_ptif.tif" | wc -l)"
SYS_PTIF_PAGES="$(run_sys /usr/bin/magick identify "$WORK/sys_ptif.tif" | wc -l)"
if [ "$PTIF_PAGES" -lt 2 ] || [ "$PTIF_PAGES" -ne "$SYS_PTIF_PAGES" ]; then
    echo "ERROR: PTIF page count mismatch ours=$PTIF_PAGES sys=$SYS_PTIF_PAGES" >&2
    exit 1
fi
for ((i = 0; i < PTIF_PAGES; i++)); do
    assert_ae_zero "$WORK/ours_ptif.tif[$i]" "$WORK/sys_ptif.tif[$i]" "PTIF[$i] ours->sys"
    run_ours /usr/bin/magick "$WORK/sys_ptif.tif[$i]" "$WORK/ours_read_ptif_${i}.png"
    assert_ae_zero "$WORK/ours_read_ptif_${i}.png" "$WORK/sys_ptif.tif[$i]" "PTIF[$i] sys->ours"
done
echo "PASS: [ImageMagick] Pyramid TIFF ($PTIF_PAGES levels) bidirectional AE==0"

echo "=== [ImageMagick] Compression codecs ==="
check_lossless_roundtrip "comp_none" "$WORK/in_rgb8.png" -compress None
check_lossless_roundtrip "comp_lzw" "$WORK/in_rgb8.png" -compress LZW
check_lossless_roundtrip "comp_zip" "$WORK/in_rgb8.png" -compress Zip
check_lossless_roundtrip "comp_lzma" "$WORK/in_rgb8.png" -compress LZMA
check_lossless_roundtrip "comp_zstd" "$WORK/in_rgb8.png" -compress Zstd
check_lossless_roundtrip "comp_lerc" "$WORK/in_rgb8.png" -compress LERC
check_lossless_roundtrip "comp_rle" "$WORK/in_rgb8.png" -compress RLE
check_lossless_roundtrip "comp_fax" "$WORK/in_bilevel.png" -compress Fax
check_lossless_roundtrip "comp_group4" "$WORK/in_bilevel.png" -compress Group4

for lossy in JPEG WebP; do
    ours_tif="$WORK/ours_lossy_${lossy}.tif"
    sys_tif="$WORK/sys_lossy_${lossy}.tif"
    ours_read="$WORK/ours_read_lossy_${lossy}.png"
    sys_read="$WORK/sys_read_lossy_${lossy}.png"

    run_ours /usr/bin/magick "$WORK/in_rgb8.png" -compress "$lossy" -quality 90 "$ours_tif"
    run_sys /usr/bin/magick "$WORK/in_rgb8.png" -compress "$lossy" -quality 90 "$sys_tif"

    # Cross-decode accuracy vs source (tight RMSE <= 0.035)
    run_sys /usr/bin/magick "$ours_tif" "$sys_read"
    assert_rmse_bound "$sys_read" "$WORK/in_rgb8.png" 0.035 "${lossy}: ours->sys vs source"

    run_ours /usr/bin/magick "$sys_tif" "$ours_read"
    assert_rmse_bound "$ours_read" "$WORK/in_rgb8.png" 0.035 "${lossy}: sys->ours vs source"

    # Also verify ours and sys decode the exact same lossy TIFF identically (AE == 0)
    run_ours /usr/bin/magick "$ours_tif" "$WORK/ours_self_${lossy}.png"
    assert_ae_zero "$WORK/ours_self_${lossy}.png" "$sys_read" "${lossy}: identical decode of ours file"
    run_sys /usr/bin/magick "$sys_tif" "$WORK/sys_self_${lossy}.png"
    assert_ae_zero "$ours_read" "$WORK/sys_self_${lossy}.png" "${lossy}: identical decode of sys file"
    echo "PASS: [ImageMagick] $lossy bidirectional RMSE & decode parity verified"
done

echo "PASS: All ImageMagick 7.1.2 real downstream checks passed."
