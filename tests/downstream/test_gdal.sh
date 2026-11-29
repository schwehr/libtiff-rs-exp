#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

for cmd in /usr/bin/gdalinfo /usr/bin/gdal_translate /usr/bin/gdalwarp /usr/bin/python3; do
    if [ ! -x "$cmd" ]; then
        echo "ERROR: Required tool not found: $cmd" >&2
        exit 1
    fi
done

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_s7.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

FAILURES=0
record_fail() {
    echo "FAIL: [GDAL] $1" >&2
    FAILURES=$((FAILURES + 1))
}

echo "=== [GDAL] Verifying LD_DEBUG=libs preload on gdalinfo & osgeo.gdal ==="
LD_CLI_LOG="$WORK/gdal_cli_ld.log"
run_ours_ld_debug "$LD_CLI_LOG" /usr/bin/gdalinfo --version >/dev/null
assert_loaded_ours "$LD_CLI_LOG"

LD_PY_LOG="$WORK/gdal_py_ld.log"
run_ours_ld_debug "$LD_PY_LOG" /usr/bin/python3 -c 'from osgeo import gdal; print(gdal.__version__)' >/dev/null
assert_loaded_ours "$LD_PY_LOG"

echo "=== [GDAL] Generating baseline input via system libtiff ==="
run_sys /usr/bin/python3 - "$WORK/sys_src.tif" "$WORK/unk_tag.tif" <<'PY'
import sys, numpy as np
from osgeo import gdal, osr
from PIL import Image, TiffImagePlugin

gdal.UseExceptions()
yy, xx = np.indices((256, 256))
rgb = np.stack([
    ((xx * 2 + yy) % 256).astype(np.uint8),
    ((xx + yy * 3) % 256).astype(np.uint8),
    ((xx * 5 + yy * 7) % 256).astype(np.uint8),
])
drv = gdal.GetDriverByName("GTiff")
ds = drv.Create(sys.argv[1], 256, 256, 3, gdal.GDT_Byte, options=["COMPRESS=NONE"])
srs = osr.SpatialReference()
srs.ImportFromEPSG(4326)
ds.SetGeoTransform((-122.5, 0.001, 0.0, 38.0, 0.0, -0.001))
ds.SetProjection(srs.ExportToWkt())
for b in range(3):
    ds.GetRasterBand(b + 1).WriteArray(rgb[b])
ds.FlushCache()
ds.Close()

# Also generate a TIFF with an unknown custom tag 65001 to verify GDAL CPLPushErrorHandler suppression
TiffImagePlugin.WRITE_LIBTIFF = True
im = Image.fromarray(rgb[0], "L")
info = TiffImagePlugin.ImageFileDirectory_v2()
info[65001] = 12345
info.tagtype[65001] = 4
im.save(sys.argv[2], format="TIFF", tiffinfo=info)
PY

echo "=== [GDAL] CLI checks (gdal_translate, gdalinfo -checksum, gdalwarp, -of COG) ==="
run_cli_ours_checked() {
    local desc="$1"
    shift
    local err_log="$WORK/cli_err_${RANDOM}.log"
    if ! run_ours "$@" >"$WORK/cli_out.log" 2>"$err_log"; then
        echo "ERROR: [$desc] exited non-zero:" >&2
        cat "$err_log" >&2
        record_fail "$desc (non-zero exit)"
        return 1
    fi
    if grep -Eq '^ERROR [0-9]+:' "$err_log"; then
        echo "ERROR: [$desc] emitted GDAL ERROR on stderr:" >&2
        cat "$err_log" >&2
        record_fail "$desc (stderr GDAL ERROR)"
        return 1
    fi
    return 0
}

run_sys /usr/bin/gdal_translate -of GTiff -co COMPRESS=LZW "$WORK/sys_src.tif" "$WORK/sys_cli_lzw.tif" >/dev/null
run_sys /usr/bin/gdalwarp -t_srs EPSG:3857 -co COMPRESS=DEFLATE "$WORK/sys_cli_lzw.tif" "$WORK/sys_cli_warp.tif" >/dev/null
run_sys /usr/bin/gdal_translate -of COG -co COMPRESS=DEFLATE -co BLOCKSIZE=128 "$WORK/sys_cli_lzw.tif" "$WORK/sys_cli_cog.tif" >/dev/null

if run_cli_ours_checked "gdal_translate GTiff LZW" \
    /usr/bin/gdal_translate -of GTiff -co COMPRESS=LZW "$WORK/sys_src.tif" "$WORK/ours_cli_lzw.tif"; then
    echo "PASS: [GDAL/CLI] gdal_translate clean"
fi

if run_cli_ours_checked "gdalwarp EPSG:3857 DEFLATE" \
    /usr/bin/gdalwarp -t_srs EPSG:3857 -co COMPRESS=DEFLATE "$WORK/sys_cli_lzw.tif" "$WORK/ours_cli_warp.tif"; then
    echo "PASS: [GDAL/CLI] gdalwarp clean"
fi

if run_cli_ours_checked "gdal_translate -of COG DEFLATE" \
    /usr/bin/gdal_translate -of COG -co COMPRESS=DEFLATE -co BLOCKSIZE=128 "$WORK/sys_cli_lzw.tif" "$WORK/ours_cli_cog.tif"; then
    echo "PASS: [GDAL/CLI] gdal_translate -of COG clean"
fi

# Compare gdalinfo -checksum outputs on readable files (sys-written + ours-written if present)
SYS_INFO="$WORK/sys_info_src.txt"
OURS_INFO="$WORK/ours_info_src.txt"
run_sys /usr/bin/gdalinfo -checksum "$WORK/sys_cli_lzw.tif" >"$SYS_INFO"
if run_cli_ours_checked "gdalinfo -checksum (read sys)" /usr/bin/gdalinfo -checksum "$WORK/sys_cli_lzw.tif"; then
    cp "$WORK/cli_out.log" "$OURS_INFO"
    diff -u <(grep 'Checksum=' "$SYS_INFO") <(grep 'Checksum=' "$OURS_INFO") || record_fail "gdalinfo -checksum mismatch"
    echo "PASS: [GDAL/CLI] gdalinfo -checksum matches system identically"
fi

echo "=== [GDAL] Python osgeo.gdal matrix (codecs, dtypes, GA_Update, overviews, COG, FlushCache) ==="
run_gdal_py_suite() {
    local side="$1"
    local out_json="$WORK/gdal_py_${side}.json"
    local runner="run_sys"
    if [ "$side" = "ours" ]; then
        runner="run_ours"
    fi
    $runner /usr/bin/python3 - "$WORK" "$side" "$out_json" "$WORK/unk_tag.tif" <<'PY'
import json
import math
import sys
import numpy as np
from osgeo import gdal, osr
from osgeo_utils.samples import validate_cloud_optimized_geotiff as vcog

gdal.UseExceptions()
w, side, out_json, unk_path = sys.argv[1:5]
drv = gdal.GetDriverByName("GTiff")
cog_drv = gdal.GetDriverByName("COG")
srs_utm = osr.SpatialReference()
srs_utm.ImportFromEPSG(32610)

yy, xx = np.indices((128, 128))
rgb = np.stack([
    ((xx * 2 + yy) % 256).astype(np.uint8),
    ((xx + yy * 3) % 256).astype(np.uint8),
    ((xx * 5 + yy * 7) % 256).astype(np.uint8),
])
# Smooth gradient pattern for lossy JPEG / WebP RMSE checks
rgb_smooth = np.stack([
    np.clip((xx * 255) // 127, 0, 255).astype(np.uint8),
    np.clip((yy * 255) // 127, 0, 255).astype(np.uint8),
    np.clip(((xx + yy) * 255) // 254, 0, 255).astype(np.uint8),
])
rgba = np.vstack([rgb, [((xx + yy) % 256).astype(np.uint8)]])
u16 = (xx * 300 + yy * 17).astype(np.uint16)[None, :, :]
i16 = ((xx - 64) * 300 + yy).astype(np.int16)[None, :, :]
u32 = (xx * 100000 + yy * 123).astype(np.uint32)[None, :, :]
flt = (xx * 0.25 + yy * 0.125).astype(np.float32)[None, :, :]
f64 = (xx * 0.25 + yy * 0.125).astype(np.float64)[None, :, :]
bit1 = ((xx // 4 + yy // 4) % 2).astype(np.uint8)[None, :, :]

results = {"cases": {}, "errors": []}

def run_case(name, fn):
    try:
        results["cases"][name] = fn()
        print(f"  OK [{side}]: {name}")
    except Exception as e:
        msg = f"{name}: {type(e).__name__}: {e}"
        results["errors"].append(msg)
        print(f"  FAIL [{side}]: {msg}", file=sys.stderr)

# 1) Create + FlushCache + Close test (explicit FlushCache before Close matches standard GDAL apps)
def test_flush_before_close():
    p = f"{w}/{side}_flush_close.tif"
    ds = drv.Create(p, 128, 128, 3, gdal.GDT_Byte, options=["COMPRESS=LZW"])
    ds.SetGeoTransform((500000.0, 10.0, 0.0, 4200000.0, 0.0, -10.0))
    ds.SetProjection(srs_utm.ExportToWkt())
    for b in range(3):
        ds.GetRasterBand(b + 1).WriteArray(rgb[b])
    ds.FlushCache()
    ds.Close()
    rds = gdal.Open(p)
    cs = [rds.GetRasterBand(b + 1).Checksum() for b in range(3)]
    rds = None
    return {"checksums": cs}

run_case("Create_FlushCache_Close", test_flush_before_close)

# 2) All dtypes, interleaves, BigTIFF, stripped/tiled, codecs & predictors
matrix_cases = [
    ("Byte_NONE", gdal.GDT_Byte, rgb, ["COMPRESS=NONE"]),
    ("Byte_RGB_TILED", gdal.GDT_Byte, rgb, ["TILED=YES", "BLOCKXSIZE=64", "BLOCKYSIZE=64", "COMPRESS=LZW"]),
    ("Byte_RGBA_PIXEL", gdal.GDT_Byte, rgba, ["COMPRESS=LZW", "INTERLEAVE=PIXEL", "ALPHA=YES"]),
    ("Byte_RGBA_BAND", gdal.GDT_Byte, rgba, ["COMPRESS=LZW", "INTERLEAVE=BAND", "ALPHA=YES"]),
    ("UInt16_LZW_P2", gdal.GDT_UInt16, u16, ["TILED=YES", "BLOCKXSIZE=64", "BLOCKYSIZE=64", "COMPRESS=LZW", "PREDICTOR=2"]),
    ("Int16_DEF_P2", gdal.GDT_Int16, i16, ["COMPRESS=DEFLATE", "PREDICTOR=2"]),
    ("UInt32_BIGTIFF_ZSTD2", gdal.GDT_UInt32, u32, ["COMPRESS=ZSTD", "PREDICTOR=2", "BIGTIFF=YES"]),
    ("Float32_DEF_P3", gdal.GDT_Float32, flt, ["COMPRESS=DEFLATE", "PREDICTOR=3"]),
    ("Float64_ZSTD_P3", gdal.GDT_Float64, f64, ["COMPRESS=ZSTD", "PREDICTOR=3"]),
    ("LZW_P1", gdal.GDT_Byte, rgb, ["COMPRESS=LZW", "PREDICTOR=1"]),
    ("LZW_P2", gdal.GDT_Byte, rgb, ["COMPRESS=LZW", "PREDICTOR=2"]),
    ("DEFLATE_P1", gdal.GDT_Byte, rgb, ["COMPRESS=DEFLATE", "PREDICTOR=1"]),
    ("DEFLATE_P2", gdal.GDT_Byte, rgb, ["COMPRESS=DEFLATE", "PREDICTOR=2"]),
    ("ZSTD_P2", gdal.GDT_Byte, rgb, ["COMPRESS=ZSTD", "PREDICTOR=2"]),
    ("LZMA", gdal.GDT_Byte, rgb, ["COMPRESS=LZMA"]),
    ("WEBP_LOSSLESS", gdal.GDT_Byte, rgb, ["COMPRESS=WEBP", "WEBP_LOSSLESS=YES"]),
    ("WEBP_LOSSY", gdal.GDT_Byte, rgb_smooth, ["COMPRESS=WEBP", "WEBP_LEVEL=85"]),
    ("LERC", gdal.GDT_Float32, flt, ["COMPRESS=LERC"]),
    ("LERC_DEFLATE", gdal.GDT_Float32, flt, ["COMPRESS=LERC_DEFLATE"]),
    ("LERC_ZSTD", gdal.GDT_Float32, flt, ["COMPRESS=LERC_ZSTD"]),
    ("JPEG_YCBCR", gdal.GDT_Byte, rgb_smooth, ["COMPRESS=JPEG", "PHOTOMETRIC=YCBCR", "TILED=YES", "BLOCKXSIZE=64", "BLOCKYSIZE=64"]),
    ("PACKBITS", gdal.GDT_Byte, rgb, ["COMPRESS=PACKBITS"]),
    ("CCITTFAX4_NBITS1", gdal.GDT_Byte, bit1, ["COMPRESS=CCITTFAX4", "NBITS=1"]),
]

rpc_md = {
    "LINE_OFF": "64.0", "SAMP_OFF": "64.0", "LAT_OFF": "37.8", "LONG_OFF": "-122.4", "HEIGHT_OFF": "10.0",
    "LINE_SCALE": "64.0", "SAMP_SCALE": "64.0", "LAT_SCALE": "0.1", "LONG_SCALE": "0.1", "HEIGHT_SCALE": "100.0",
    "LINE_NUM_COEFF": " ".join(["0.0"] * 20),
    "LINE_DEN_COEFF": "1.0 " + " ".join(["0.0"] * 19),
    "SAMP_NUM_COEFF": " ".join(["0.0"] * 20),
    "SAMP_DEN_COEFF": "1.0 " + " ".join(["0.0"] * 19),
}

for name, dt, arr, opts in matrix_cases:
    def do_matrix(n=name, d=dt, a=arr, o=opts):
        p = f"{w}/{side}_{n}.tif"
        ds = drv.Create(p, 128, 128, a.shape[0], d, options=o)
        ds.SetGeoTransform((500000.0, 10.0, 0.0, 4200000.0, 0.0, -10.0))
        ds.SetProjection(srs_utm.ExportToWkt())
        ds.SetMetadataItem("GDAL_TEST_TAG", f"val_{n}")
        ds.SetMetadata(rpc_md, "RPC")
        nodata = -9999.0 if d in (gdal.GDT_Int16, gdal.GDT_Float32, gdal.GDT_Float64) else 0.0
        if "CCITTFAX4" not in n and "JPEG" not in n and "WEBP" not in n:
            ds.GetRasterBand(1).SetNoDataValue(nodata)
        for b in range(a.shape[0]):
            ds.GetRasterBand(b + 1).WriteArray(a[b])
        ds.Close()

        rds = gdal.Open(p, gdal.GA_ReadOnly)
        cs = [rds.GetRasterBand(b + 1).Checksum() for b in range(a.shape[0])]
        meta = rds.GetMetadataItem("GDAL_TEST_TAG")
        rpc = rds.GetMetadata("RPC")
        gt = list(rds.GetGeoTransform())
        nd = rds.GetRasterBand(1).GetNoDataValue()
        out_arr = np.stack([rds.GetRasterBand(b + 1).ReadAsArray() for b in range(a.shape[0])])
        rds = None

        assert meta == f"val_{n}", f"metadata mismatch: {meta}"
        assert len(rpc) == 16, f"RPC count mismatch: {len(rpc)}"
        assert gt == [500000.0, 10.0, 0.0, 4200000.0, 0.0, -10.0], f"GeoTransform mismatch: {gt}"
        if "CCITTFAX4" not in n and "JPEG" not in n and "WEBP" not in n:
            assert nd == nodata, f"NoData mismatch: {nd} != {nodata}"
        if "LOSSY" not in n and "JPEG" not in n:
            assert np.array_equal(out_arr, a), f"lossless pixel mismatch for {n}"
        else:
            rmse = float(np.sqrt(np.mean((out_arr.astype(np.float64) - a.astype(np.float64)) ** 2)))
            assert rmse < 15.0, f"lossy RMSE too high ({rmse}) for {n}"
        return {"path": p, "checksums": cs, "gt": gt}
    run_case(name, do_matrix)

# 3) GA_Update ("r+") in-place update + BuildOverviews pyramid IFDs
def test_ga_update_and_overviews():
    p = f"{w}/{side}_ga_update.tif"
    ds = drv.Create(p, 256, 256, 3, gdal.GDT_Byte, options=["TILED=YES", "BLOCKXSIZE=64", "BLOCKYSIZE=64", "COMPRESS=LZW"])
    yy2, xx2 = np.indices((256, 256))
    for b in range(3):
        ds.GetRasterBand(b + 1).WriteArray(((xx2 + yy2 + b * 20) % 256).astype(np.uint8))
    ds.Close()

    uds = gdal.Open(p, gdal.GA_Update)
    uds.GetRasterBand(1).WriteArray(np.full((64, 64), 177, dtype=np.uint8), 64, 64)
    uds.SetMetadataItem("UPDATED_IN_PLACE", "true")
    uds.BuildOverviews("NEAREST", [2, 4])
    uds.FlushCache()
    uds.Close()

    rds = gdal.Open(p, gdal.GA_ReadOnly)
    meta_val = rds.GetMetadataItem("UPDATED_IN_PLACE")
    assert meta_val == "true", f"Expected UPDATED_IN_PLACE=='true', got {meta_val!r}"
    ovr_count = rds.GetRasterBand(1).GetOverviewCount()
    assert ovr_count == 2, f"Expected 2 overview IFDs, got {ovr_count}"
    cs = [rds.GetRasterBand(b + 1).Checksum() for b in range(3)]
    ovr_cs = [rds.GetRasterBand(1).GetOverview(i).Checksum() for i in range(2)]
    rds = None
    return {"path": p, "checksums": cs, "ovr_checksums": ovr_cs}

run_case("GA_Update_BuildOverviews", test_ga_update_and_overviews)

# 4) COG driver across codecs + validate_cloud_optimized_geotiff
yy2, xx2 = np.indices((256, 256))
rgb256 = np.stack([
    ((xx2 * 2 + yy2) % 256).astype(np.uint8),
    ((xx2 + yy2 * 3) % 256).astype(np.uint8),
    ((xx2 * 5 + yy2 * 7) % 256).astype(np.uint8),
])
cog_src = drv.Create(f"{w}/{side}_cog_src.tif", 256, 256, 3, gdal.GDT_Byte)
cog_src.SetGeoTransform((500000.0, 10.0, 0.0, 4200000.0, 0.0, -10.0))
cog_src.SetProjection(srs_utm.ExportToWkt())
for b in range(3):
    cog_src.GetRasterBand(b + 1).WriteArray(rgb256[b])

for comp in ["NONE", "LZW", "DEFLATE", "ZSTD", "WEBP", "JPEG"]:
    def do_cog(c=comp):
        cp = f"{w}/{side}_cog_{c}.tif"
        cds = cog_drv.CreateCopy(cp, cog_src, options=[f"COMPRESS={c}", "BLOCKSIZE=128"])
        cds.Close()
        errs, warns, _ = vcog.validate(cp, full_check=True)
        assert not errs, f"COG validation errors: {errs}"
        rds = gdal.Open(cp)
        cs = [rds.GetRasterBand(b + 1).Checksum() for b in range(3)]
        ovr = rds.GetRasterBand(1).GetOverviewCount()
        rds = None
        return {"path": cp, "checksums": cs, "overviews": ovr}
    run_case(f"COG_{comp}", do_cog)

cog_src = None

# 5) Unknown-tag warning suppression via CPLPushErrorHandler
def test_unknown_tag_suppression():
    captured = []
    def handler(err_class, err_num, err_msg):
        captured.append((int(err_class), int(err_num), str(err_msg)))
    gdal.PushErrorHandler(handler)
    try:
        ds = gdal.Open(unk_path, gdal.GA_ReadOnly)
        assert ds is not None
        cs = ds.GetRasterBand(1).Checksum()
        ds = None
    finally:
        gdal.PopErrorHandler()
    assert captured == [], f"Unexpected warning/error on unknown tag 65001: {captured}"
    return {"checksum": cs}

run_case("CPLPushErrorHandler_UnknownTagSuppression", test_unknown_tag_suppression)

with open(out_json, "w", encoding="utf-8") as f:
    json.dump(results, f, indent=2)
PY
}

echo "--- Running GDAL Python suite under system libtiff.so.6 ---"
run_gdal_py_suite sys
echo "--- Running GDAL Python suite under our libtiff.so.6 ---"
run_gdal_py_suite ours

echo "=== [GDAL] Comparing system vs ours checksums & cross-reading ==="
if ! /usr/bin/python3 - "$WORK/gdal_py_sys.json" "$WORK/gdal_py_ours.json" <<'PY'
import json, sys

with open(sys.argv[1], encoding="utf-8") as f:
    sys_res = json.load(f)
with open(sys.argv[2], encoding="utf-8") as f:
    ours_res = json.load(f)

if sys_res["errors"]:
    print("ERROR: System GDAL baseline had unexpected errors:", sys_res["errors"], file=sys.stderr)
    sys.exit(1)

mismatch = False
for name, sys_data in sys_res["cases"].items():
    if name not in ours_res["cases"]:
        print(f"MISSING CASE on ours: {name}", file=sys.stderr)
        mismatch = True
        continue
    our_data = ours_res["cases"][name]
    if "LOSSY" not in name and "JPEG" not in name and "WEBP_LOSSY" not in name:
        if sys_data.get("checksums") != our_data.get("checksums"):
            print(f"CHECKSUM MISMATCH on {name}: sys={sys_data.get('checksums')} ours={our_data.get('checksums')}", file=sys.stderr)
            mismatch = True
        if sys_data.get("ovr_checksums") != our_data.get("ovr_checksums"):
            print(f"OVERVIEW CHECKSUM MISMATCH on {name}: sys={sys_data.get('ovr_checksums')} ours={our_data.get('ovr_checksums')}", file=sys.stderr)
            mismatch = True

if ours_res["errors"]:
    print(f"\nERROR: Ours GDAL suite exposed {len(ours_res['errors'])} consumer failure(s):", file=sys.stderr)
    for err in ours_res["errors"]:
        print(f"  - {err}", file=sys.stderr)
    mismatch = True

if mismatch:
    sys.exit(1)
print(f"OK: All {len(sys_res['cases'])} GDAL Python cases matched system checksums identically.")
PY
then
    record_fail "GDAL Python parity / consumer checks failed"
fi

# Bidirectional cross-read for all successfully created files
if ! run_sys /usr/bin/python3 - "$WORK/gdal_py_sys.json" "$WORK/gdal_py_ours.json" <<'PY'
import json, sys
from osgeo import gdal
gdal.UseExceptions()
with open(sys.argv[1], encoding="utf-8") as f:
    sys_res = json.load(f)
with open(sys.argv[2], encoding="utf-8") as f:
    ours_res = json.load(f)
checked = 0
for name, our_data in ours_res["cases"].items():
    p = our_data.get("path")
    if not p:
        continue
    ds = gdal.Open(p, gdal.GA_ReadOnly)
    cs = [ds.GetRasterBand(b + 1).Checksum() for b in range(ds.RasterCount)]
    ds = None
    assert cs == our_data["checksums"], f"sys read of ours {name} checksum {cs} != {our_data['checksums']}"
    checked += 1
print(f"OK: System libtiff.so.6 cleanly read & checksum-verified {checked} GDAL files written by ours.")
PY
then
    record_fail "System cross-read of ours GDAL files failed"
fi

if ! run_ours /usr/bin/python3 - "$WORK/gdal_py_sys.json" <<'PY'
import json, sys
from osgeo import gdal
gdal.UseExceptions()
with open(sys.argv[1], encoding="utf-8") as f:
    sys_res = json.load(f)
checked = 0
for name, sys_data in sys_res["cases"].items():
    p = sys_data.get("path")
    if not p:
        continue
    ds = gdal.Open(p, gdal.GA_ReadOnly)
    cs = [ds.GetRasterBand(b + 1).Checksum() for b in range(ds.RasterCount)]
    ds = None
    assert cs == sys_data["checksums"], f"ours read of sys {name} checksum {cs} != {sys_data['checksums']}"
    checked += 1
print(f"OK: Ours libtiff.so.6 cleanly read & checksum-verified {checked} GDAL files written by system.")
PY
then
    record_fail "Ours cross-read of system GDAL files failed"
fi

if [ "$FAILURES" -ne 0 ]; then
    echo "FAIL: test_gdal.sh recorded $FAILURES failure(s) due to genuine libtiff-rs bugs!" >&2
    exit 1
fi

echo "PASS: All GDAL 3.13.2 real downstream checks passed."
