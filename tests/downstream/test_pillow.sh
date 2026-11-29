#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/common.sh"

if [ ! -x /usr/bin/python3 ]; then
    echo "ERROR: /usr/bin/python3 not found" >&2
    exit 1
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/libtiff_rs_s7.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

echo "=== [Pillow] Verifying LD_DEBUG=libs preload & version strings ==="
LD_LOG="$WORK/pillow_ld.log"
run_ours_ld_debug "$LD_LOG" /usr/bin/python3 - <<'PY'
import PIL
from PIL import Image, features

assert features.check("libtiff"), "PIL.features.check('libtiff') is False"
ver = features.version("libtiff")
core_ver = Image.core.libtiff_version
assert ver == "4.7.2", f"Expected PIL.features.version('libtiff') == '4.7.2', got {ver!r}"
expected_core_ver = (
    "LIBTIFF, Version 4.7.2\n"
    "Copyright (c) 1988-1996 Sam Leffler\n"
    "Copyright (c) 1991-1996 Silicon Graphics, Inc."
)
assert core_ver == expected_core_ver, f"Unexpected Image.core.libtiff_version: {core_ver!r}"
print(f"OK: Pillow {PIL.__version__}, libtiff={ver}, core={core_ver.splitlines()[0]!r}")
PY
assert_loaded_ours "$LD_LOG"

run_pillow_side() {
    local side="$1"
    local action="$2"
    local runner="run_sys"
    if [ "$side" = "ours" ]; then
        runner="run_ours"
    fi
    $runner /usr/bin/python3 - "$WORK" "$side" "$action" <<'PY'
import io
import json
import os
import sys
import numpy as np
from PIL import Image, TiffImagePlugin

# Force ALL TIFF reads/writes (including 'raw') through libtiff C ABI
TiffImagePlugin.READ_LIBTIFF = True
TiffImagePlugin.WRITE_LIBTIFF = True

w, side, action = sys.argv[1:4]
other_side = "sys" if side == "ours" else "ours"

def make_images():
    yy, xx = np.indices((64, 64))
    u16 = (xx * 511 + yy * 17).astype(np.uint16)
    flt = (xx * 0.25 + yy * 0.125).astype(np.float32)
    rgb = np.stack([
        ((xx * 3 + yy) % 256).astype(np.uint8),
        ((xx + yy * 5) % 256).astype(np.uint8),
        ((xx * 7 + yy * 2) % 256).astype(np.uint8),
    ], axis=-1)
    rgb_smooth = np.stack([
        np.clip((xx * 255) // 63, 0, 255).astype(np.uint8),
        np.clip((yy * 255) // 63, 0, 255).astype(np.uint8),
        np.clip(((xx + yy) * 255) // 126, 0, 255).astype(np.uint8),
    ], axis=-1)
    rgba = np.dstack([rgb, ((xx ^ yy) * 4 % 256).astype(np.uint8)])
    cmyk = np.dstack([rgb, ((xx + yy) * 2 % 256).astype(np.uint8)])
    bi = (((xx // 4 + yy // 4) % 2) * 255).astype(np.uint8)
    l_arr = ((xx * 4 + yy) % 256).astype(np.uint8)
    a_arr = ((xx * 2 + yy * 3) % 256).astype(np.uint8)
    p_im = Image.fromarray(((xx * 3 + yy * 7) % 64).astype(np.uint8), mode="L").convert("P")
    return {
        "1": Image.fromarray(bi, mode="L").convert("1"),
        "L": Image.fromarray(l_arr, mode="L"),
        "LA": Image.merge("LA", [Image.fromarray(l_arr), Image.fromarray(a_arr)]),
        "P": p_im,
        "RGB": Image.fromarray(rgb, mode="RGB"),
        "RGB_SMOOTH": Image.fromarray(rgb_smooth, mode="RGB"),
        "RGBA": Image.fromarray(rgba, mode="RGBA"),
        "CMYK": Image.fromarray(cmyk, mode="CMYK"),
        "I;16": Image.frombuffer("I;16", (64, 64), u16.tobytes(), "raw", "I;16", 0, 1),
        "F": Image.fromarray(flt, mode="F"),
    }

imgs = make_images()

def assert_roundtrip_same(im_orig, im_got, label, lossy=False):
    assert im_got.size == im_orig.size, f"{label}: size {im_got.size} != {im_orig.size}"
    assert im_got.mode == im_orig.mode, f"{label}: mode {im_got.mode} != {im_orig.mode}"
    if not lossy:
        assert im_got.tobytes() == im_orig.tobytes(), f"{label}: pixel bytes mismatch"
    else:
        a = np.frombuffer(im_orig.tobytes(), dtype=np.uint8).astype(np.float64)
        b = np.frombuffer(im_got.tobytes(), dtype=np.uint8).astype(np.float64)
        rmse = float(np.sqrt(np.mean((a - b) ** 2)))
        assert rmse < 12.0, f"{label}: lossy RMSE too high ({rmse:.3f})"

if action == "write_and_self_check":
    manifest = []
    # 1) All modes on BOTH filesystem path (TIFFFdOpen) and io.BytesIO (TIFFClientOpen)
    for mode in ["1", "L", "LA", "P", "RGB", "RGBA", "CMYK", "I;16", "F"]:
        im = imgs[mode]
        comp = "group4" if mode == "1" else "tiff_lzw"

        # Filesystem path
        fpath = os.path.join(w, f"{side}_mode_{mode.replace(';', '_')}.tif")
        im.save(fpath, format="TIFF", compression=comp)
        with Image.open(fpath) as im2:
            im2.load()
            assert_roundtrip_same(im, im2, f"{side} fs mode={mode}")
        manifest.append({"name": f"mode_{mode}", "path": fpath, "mode": mode, "lossy": False})

        # BytesIO (TIFFClientOpen)
        bio = io.BytesIO()
        im.save(bio, format="TIFF", compression=comp)
        bpath = os.path.join(w, f"{side}_bio_mode_{mode.replace(';', '_')}.tif")
        with open(bpath, "wb") as bf:
            bf.write(bio.getvalue())
        bio.seek(0)
        with Image.open(bio) as im3:
            im3.load()
            assert_roundtrip_same(im, im3, f"{side} BytesIO mode={mode}")
        manifest.append({"name": f"bio_mode_{mode}", "path": bpath, "mode": mode, "lossy": False})

    # 2) All supported compressions on BOTH filesystem path and io.BytesIO
    compressions = [
        ("raw", "RGB", False, {}),
        ("packbits", "RGB", False, {}),
        ("tiff_lzw", "RGB", False, {}),
        ("tiff_adobe_deflate", "RGB", False, {}),
        ("group3", "1", False, {}),
        ("group4", "1", False, {}),
        ("tiff_jpeg", "RGB_SMOOTH", True, {"quality": 90}),
        ("webp", "RGB_SMOOTH", True, {}),
        ("zstd", "RGB", False, {}),
        ("lzma", "RGB", False, {}),
    ]
    for comp, mode_key, lossy, kwargs in compressions:
        im = imgs[mode_key]
        fpath = os.path.join(w, f"{side}_comp_{comp}.tif")
        im.save(fpath, format="TIFF", compression=comp, **kwargs)
        with Image.open(fpath) as im2:
            im2.load()
            assert_roundtrip_same(im, im2, f"{side} fs comp={comp}", lossy=lossy)
        manifest.append({"name": f"comp_{comp}", "path": fpath, "mode": mode_key, "lossy": lossy})

        bio = io.BytesIO()
        im.save(bio, format="TIFF", compression=comp, **kwargs)
        bio.seek(0)
        with Image.open(bio) as im3:
            im3.load()
            assert_roundtrip_same(im, im3, f"{side} BytesIO comp={comp}", lossy=lossy)

    # 3) Multi-frame save_all + seek (filesystem + BytesIO)
    frames = [imgs["RGB"], imgs["L"], imgs["RGBA"]]
    mpath = os.path.join(w, f"{side}_multiframe.tif")
    frames[0].save(mpath, format="TIFF", save_all=True, append_images=frames[1:], compression="tiff_lzw")
    with Image.open(mpath) as mim:
        assert mim.n_frames == 3, f"Expected 3 frames, got {mim.n_frames}"
        for idx, exp in enumerate(frames):
            mim.seek(idx)
            mim.load()
            assert_roundtrip_same(exp, mim, f"{side} fs multiframe[{idx}]")

    mbio = io.BytesIO()
    frames[0].save(mbio, format="TIFF", save_all=True, append_images=frames[1:], compression="tiff_lzw")
    mbio.seek(0)
    with Image.open(mbio) as mim2:
        assert mim2.n_frames == 3
        for idx, exp in enumerate(frames):
            mim2.seek(idx)
            mim2.load()
            assert_roundtrip_same(exp, mim2, f"{side} BytesIO multiframe[{idx}]")

    # 4) Custom tiffinfo tags round-trip
    tpath = os.path.join(w, f"{side}_tiffinfo.tif")
    info = TiffImagePlugin.ImageFileDirectory_v2()
    info[270] = "libtiff-rs Pillow test description"
    info[305] = "libtiff-rs-test-software"
    info[282] = 300.0
    info[283] = 300.0
    info[296] = 2
    info[65001] = 424242
    info.tagtype[65001] = TiffImagePlugin.TiffTags.LONG
    info[65002] = "custom-ascii-tag"
    info.tagtype[65002] = TiffImagePlugin.TiffTags.ASCII
    imgs["RGB"].save(tpath, format="TIFF", compression="tiff_lzw", tiffinfo=info)
    with Image.open(tpath) as tim:
        tim.load()
        assert tim.tag_v2[270] == "libtiff-rs Pillow test description"
        assert tim.tag_v2[305] == "libtiff-rs-test-software"
        assert float(tim.tag_v2[282]) == 300.0
        assert float(tim.tag_v2[283]) == 300.0
        assert tim.tag_v2[296] == 2
        assert tim.tag_v2[65001] == 424242
        assert tim.tag_v2[65002] == "custom-ascii-tag"
        assert_roundtrip_same(imgs["RGB"], tim, f"{side} tiffinfo")

    with open(os.path.join(w, f"{side}_manifest.json"), "w", encoding="utf-8") as mf:
        json.dump(manifest, mf)
    print(f"PASS: [Pillow/{side}] {len(manifest)} fs+BytesIO files, multiframe, and tiffinfo verified.")

elif action == "cross_verify":
    with open(os.path.join(w, f"{other_side}_manifest.json"), encoding="utf-8") as mf:
        manifest = json.load(mf)
    for item in manifest:
        orig = imgs[item["mode"]]
        with Image.open(item["path"]) as got:
            got.load()
            assert_roundtrip_same(orig, got, f"{side} reading {other_side} {item['name']}", lossy=item["lossy"])
            # Also verify BytesIO read of file bytes
            with open(item["path"], "rb") as f:
                raw_bytes = f.read()
            with Image.open(io.BytesIO(raw_bytes)) as got_bio:
                got_bio.load()
                assert got_bio.tobytes() == got.tobytes(), f"{side} BytesIO vs fs read mismatch on {item['name']}"

    # Cross-check multiframe written by other side
    frames = [imgs["RGB"], imgs["L"], imgs["RGBA"]]
    mpath = os.path.join(w, f"{other_side}_multiframe.tif")
    with Image.open(mpath) as mim:
        assert mim.n_frames == 3
        for idx, exp in enumerate(frames):
            mim.seek(idx)
            mim.load()
            assert_roundtrip_same(exp, mim, f"{side} reading {other_side} multiframe[{idx}]")

    # Cross-check tiffinfo tags written by other side
    tpath = os.path.join(w, f"{other_side}_tiffinfo.tif")
    with Image.open(tpath) as tim:
        tim.load()
        assert tim.tag_v2[270] == "libtiff-rs Pillow test description"
        assert tim.tag_v2[65001] == 424242
        assert tim.tag_v2[65002] == "custom-ascii-tag"

    # Also verify exact decoded pixel parity on lossy files (tiff_jpeg, webp) when read by ours vs sys
    if side == "ours":
        for comp in ["tiff_jpeg", "webp"]:
            for writer in ["sys", "ours"]:
                p = os.path.join(w, f"{writer}_comp_{comp}.tif")
                with Image.open(p) as im_o:
                    im_o.load()
                    with open(os.path.join(w, f"ours_dec_{writer}_{comp}.raw"), "wb") as df:
                        df.write(im_o.tobytes())
    print(f"PASS: [Pillow/{side}] Cross-verified all {other_side} files (fs + BytesIO + multiframe + tiffinfo).")
PY
}

run_pillow_side sys write_and_self_check
run_pillow_side ours write_and_self_check
run_pillow_side sys cross_verify
run_pillow_side ours cross_verify

# Verify ours and sys decoded identical pixel bytes for lossy tiff_jpeg & webp
run_sys /usr/bin/python3 - "$WORK" <<'PY'
import os, sys
from PIL import Image, TiffImagePlugin
TiffImagePlugin.READ_LIBTIFF = True
w = sys.argv[1]
for comp in ["tiff_jpeg", "webp"]:
    for writer in ["sys", "ours"]:
        p = os.path.join(w, f"{writer}_comp_{comp}.tif")
        with Image.open(p) as im_s:
            im_s.load()
            sys_bytes = im_s.tobytes()
        with open(os.path.join(w, f"ours_dec_{writer}_{comp}.raw"), "rb") as df:
            ours_bytes = df.read()
        assert ours_bytes == sys_bytes, f"Decoded pixel mismatch between ours and sys for {writer}_{comp}"
print("PASS: [Pillow] Lossy tiff_jpeg & webp decoded pixel bytes identical between ours and system libtiff.so.6.")
PY

echo "PASS: All Pillow 13.0.0 real downstream checks passed."
