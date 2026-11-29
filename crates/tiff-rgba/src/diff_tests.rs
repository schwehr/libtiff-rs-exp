/*
 * Copyright (c) 1988-1997 Sam Leffler
 * Copyright (c) 1991-1997 Silicon Graphics, Inc.
 *
 * Permission to use, copy, modify, distribute, and sell this software and
 * its documentation for any purpose is hereby granted without fee, provided
 * that (i) the above copyright notices and this permission notice appear in
 * all copies of the software and related documentation, and (ii) the names of
 * Sam Leffler and Silicon Graphics may not be used in any advertising or
 * publicity relating to the software without the specific, prior written
 * permission of Sam Leffler and Silicon Graphics.
 *
 * THE SOFTWARE IS PROVIDED "AS-IS" AND WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS, IMPLIED OR OTHERWISE, INCLUDING WITHOUT LIMITATION, ANY
 * WARRANTY OF MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.
 *
 * IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE FOR ANY
 * SPECIAL, INCIDENTAL, INDIRECT OR CONSEQUENTIAL DAMAGES OF ANY KIND,
 * OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
 * WHETHER OR NOT ADVISED OF THE POSSIBILITY OF DAMAGE, AND ON ANY THEORY OF
 * LIABILITY, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
 * OF THIS SOFTWARE.
 */

//! Pixel-exact differential verification against system `libtiff.so.6` (4.7.2).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tiff_codecs::TiffPipeline;
use tiff_core::error::TiffResult;
use tiff_core::tags;
use tiff_io::{MemoryIo, TagValue, TiffIo};

use crate::{
    read_rgba_image, read_rgba_image_oriented, read_rgba_strip_ext, read_rgba_tile_ext,
    rgba_image_ok, Orientation, RgbaImage,
};

const LIBTIFF_SO: &str = "/usr/lib/x86_64-linux-gnu/libtiff.so.6";

struct ProbeBin(PathBuf);

impl ProbeBin {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ProbeBin {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

static PROBE_BIN: Mutex<Weak<ProbeBin>> = Mutex::new(Weak::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempPath {
    path: PathBuf,
}

impl TempPath {
    fn new(ext: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("tiff_rgba_diff_{pid}_{id}.{ext}"));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

const PROBE_C_SRC: &str = r#"
#include <tiffio.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void quiet_handler(const char *mod, const char *fmt, va_list ap) {
    (void)mod;
    (void)fmt;
    (void)ap;
}

static int write_u32_file(const char *path, const uint32_t *buf, size_t count) {
    FILE *f = fopen(path, "wb");
    if (!f) return 0;
    if (count > 0 && fwrite(buf, sizeof(uint32_t), count, f) != count) {
        fclose(f);
        return 0;
    }
    fclose(f);
    return 1;
}

static int cmd_check(const char *tif_path) {
    TIFF *tif = TIFFOpen(tif_path, "r");
    if (!tif) {
        fprintf(stderr, "TIFFOpen failed\n");
        return 2;
    }
    char emsg[1024] = {0};
    int ok = TIFFRGBAImageOK(tif, emsg);
    char bmsg[1024] = {0};
    TIFFRGBAImage img;
    memset(&img, 0, sizeof(img));
    int beg = TIFFRGBAImageBegin(&img, tif, 0, bmsg);
    if (beg) {
        TIFFRGBAImageEnd(&img);
    }
    TIFFClose(tif);
    printf("OK=%d\nBEG=%d\nOK_MSG=%s\nBEG_MSG=%s\n", ok, beg, emsg, bmsg);
    return 0;
}

static int cmd_read_oriented(const char *tif_path, int orient, int stop, const char *out_path) {
    TIFF *tif = TIFFOpen(tif_path, "r");
    if (!tif) return 2;
    uint32_t w = 0, h = 0;
    TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w);
    TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h);
    size_t n = (size_t)w * (size_t)h;
    uint32_t *raster = (uint32_t *)calloc(n ? n : 1, sizeof(uint32_t));
    if (!raster) {
        TIFFClose(tif);
        return 3;
    }
    for (size_t i = 0; i < n; i++) raster[i] = 0xDEAD0001u;
    int ret = (orient == 0)
        ? TIFFReadRGBAImage(tif, w, h, raster, stop)
        : TIFFReadRGBAImageOriented(tif, w, h, raster, orient, stop);
    int w_ok = write_u32_file(out_path, raster, n);
    free(raster);
    TIFFClose(tif);
    printf("RET=%d\n", ret);
    return w_ok ? 0 : 4;
}

static int cmd_read_strip(const char *tif_path, uint32_t row, int stop, const char *out_path) {
    TIFF *tif = TIFFOpen(tif_path, "r");
    if (!tif) return 2;
    uint32_t w = 0, h = 0, rps = 0;
    TIFFGetField(tif, TIFFTAG_IMAGEWIDTH, &w);
    TIFFGetField(tif, TIFFTAG_IMAGELENGTH, &h);
    TIFFGetFieldDefaulted(tif, TIFFTAG_ROWSPERSTRIP, &rps);
    if (rps > h) rps = h;
    uint32_t rows_to_read = (row < h && rps < h - row) ? rps : (row < h ? h - row : 0);
    size_t n = (size_t)w * (size_t)rps;
    uint32_t *raster = (uint32_t *)calloc(n ? n : 1, sizeof(uint32_t));
    for (size_t i = 0; i < n; i++) raster[i] = 0xDEADBEEFu;
    int ret = TIFFReadRGBAStripExt(tif, row, raster, stop);
    (void)rows_to_read;
    int w_ok = write_u32_file(out_path, raster, n);
    free(raster);
    TIFFClose(tif);
    printf("RET=%d\n", ret);
    return w_ok ? 0 : 4;
}

static int cmd_read_tile(const char *tif_path, uint32_t col, uint32_t row, int stop, const char *out_path) {
    TIFF *tif = TIFFOpen(tif_path, "r");
    if (!tif) return 2;
    uint32_t tw = 0, tl = 0;
    TIFFGetField(tif, TIFFTAG_TILEWIDTH, &tw);
    TIFFGetField(tif, TIFFTAG_TILELENGTH, &tl);
    size_t n = (size_t)tw * (size_t)tl;
    uint32_t *raster = (uint32_t *)calloc(n ? n : 1, sizeof(uint32_t));
    for (size_t i = 0; i < n; i++) raster[i] = 0xDEADBEEFu;
    int ret = TIFFReadRGBATileExt(tif, col, row, raster, stop);
    int w_ok = write_u32_file(out_path, raster, n);
    free(raster);
    TIFFClose(tif);
    printf("RET=%d\n", ret);
    return w_ok ? 0 : 4;
}

static int cmd_read_subwindow(
    const char *tif_path, int col_off, int row_off, uint32_t rw, uint32_t rh, int req_orient, const char *out_path
) {
    TIFF *tif = TIFFOpen(tif_path, "r");
    if (!tif) return 2;
    char emsg[1024] = {0};
    TIFFRGBAImage img;
    memset(&img, 0, sizeof(img));
    if (!TIFFRGBAImageBegin(&img, tif, 0, emsg)) {
        TIFFClose(tif);
        return 5;
    }
    img.col_offset = col_off;
    img.row_offset = row_off;
    img.req_orientation = (uint16_t)req_orient;
    size_t n = (size_t)rw * (size_t)rh;
    uint32_t *raster = (uint32_t *)calloc(n ? n : 1, sizeof(uint32_t));
    for (size_t i = 0; i < n; i++) raster[i] = 0x11223344u;
    int ret = TIFFRGBAImageGet(&img, raster, rw, rh);
    TIFFRGBAImageEnd(&img);
    int w_ok = write_u32_file(out_path, raster, n);
    free(raster);
    TIFFClose(tif);
    printf("RET=%d\n", ret);
    return w_ok ? 0 : 4;
}

static int cmd_gen_special(const char *kind, const char *out_tif) {
    TIFF *tif = TIFFOpen(out_tif, "w");
    if (!tif) return 2;
    uint32_t w = 12, h = 10;
    TIFFSetField(tif, TIFFTAG_IMAGEWIDTH, w);
    TIFFSetField(tif, TIFFTAG_IMAGELENGTH, h);
    TIFFSetField(tif, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(tif, TIFFTAG_ORIENTATION, ORIENTATION_TOPLEFT);

    if (strcmp(kind, "logl") == 0) {
        TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 1);
        TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 32);
        TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_LOGL);
        TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_SGILOG);
        TIFFSetField(tif, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
        TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 5);
        float row[12];
        for (uint32_t y = 0; y < h; y++) {
            for (uint32_t x = 0; x < w; x++) {
                row[x] = 0.05f + 0.4f * (float)(y * w + x);
            }
            if (TIFFWriteScanline(tif, row, y, 0) < 0) { TIFFClose(tif); return 6; }
        }
    } else if (strcmp(kind, "logluv") == 0 || strcmp(kind, "logluv24") == 0) {
        uint16_t comp = strcmp(kind, "logluv") == 0 ? COMPRESSION_SGILOG : COMPRESSION_SGILOG24;
        TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 32);
        TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_LOGLUV);
        TIFFSetField(tif, TIFFTAG_COMPRESSION, comp);
        TIFFSetField(tif, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
        TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 5);
        float row[36];
        for (uint32_t y = 0; y < h; y++) {
            for (uint32_t x = 0; x < w; x++) {
                float base = 0.1f + 0.05f * (float)(y * w + x);
                row[x * 3 + 0] = base * 0.95f;
                row[x * 3 + 1] = base;
                row[x * 3 + 2] = base * 1.08f;
            }
            if (TIFFWriteScanline(tif, row, y, 0) < 0) { TIFFClose(tif); return 6; }
        }
    } else if (strcmp(kind, "jpeg_ycbcr") == 0) {
        TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8);
        TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_YCBCR);
        TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_JPEG);
        TIFFSetField(tif, TIFFTAG_YCBCRSUBSAMPLING, 2, 2);
        TIFFSetField(tif, TIFFTAG_JPEGCOLORMODE, JPEGCOLORMODE_RGB);
        TIFFSetField(tif, TIFFTAG_JPEGQUALITY, 95);
        TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 16);
        uint8_t row[36];
        for (uint32_t y = 0; y < h; y++) {
            for (uint32_t x = 0; x < w; x++) {
                row[x * 3 + 0] = (uint8_t)((x * 21 + y * 13) & 0xff);
                row[x * 3 + 1] = (uint8_t)((y * 25 + x * 7) & 0xff);
                row[x * 3 + 2] = (uint8_t)(255 - ((x * 17 + y * 9) & 0xff));
            }
            if (TIFFWriteScanline(tif, row, y, 0) < 0) { TIFFClose(tif); return 6; }
        }
    } else if (strcmp(kind, "jpeg_ycbcr_1row") == 0) {
        TIFFSetField(tif, TIFFTAG_IMAGELENGTH, 1);
        TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8);
        TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_YCBCR);
        TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_JPEG);
        TIFFSetField(tif, TIFFTAG_YCBCRSUBSAMPLING, 2, 2);
        TIFFSetField(tif, TIFFTAG_JPEGCOLORMODE, JPEGCOLORMODE_RGB);
        TIFFSetField(tif, TIFFTAG_JPEGQUALITY, 95);
        TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 16);
        uint8_t row[36];
        for (uint32_t x = 0; x < w; x++) {
            row[x * 3 + 0] = (uint8_t)((x * 23 + 17) & 0xff);
            row[x * 3 + 1] = (uint8_t)((x * 11 + 93) & 0xff);
            row[x * 3 + 2] = (uint8_t)(255 - ((x * 19 + 5) & 0xff));
        }
        if (TIFFWriteScanline(tif, row, 0, 0) < 0) { TIFFClose(tif); return 6; }
    } else if (strcmp(kind, "pixarlog") == 0) {
        TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 8);
        TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
        TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_PIXARLOG);
        TIFFSetField(tif, TIFFTAG_PIXARLOGDATAFMT, PIXARLOGDATAFMT_8BIT);
        TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 5);
        uint8_t row[36];
        for (uint32_t y = 0; y < h; y++) {
            for (uint32_t x = 0; x < w; x++) {
                row[x * 3 + 0] = (uint8_t)((x * 19 + y * 5) & 0xff);
                row[x * 3 + 1] = (uint8_t)((x * 7 + y * 23) & 0xff);
                row[x * 3 + 2] = (uint8_t)((x * 11 + y * 13) & 0xff);
            }
            if (TIFFWriteScanline(tif, row, y, 0) < 0) { TIFFClose(tif); return 6; }
        }
    } else if (strcmp(kind, "pixarlog16") == 0) {
        TIFFSetField(tif, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(tif, TIFFTAG_BITSPERSAMPLE, 16);
        TIFFSetField(tif, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
        TIFFSetField(tif, TIFFTAG_COMPRESSION, COMPRESSION_PIXARLOG);
        TIFFSetField(tif, TIFFTAG_PIXARLOGDATAFMT, PIXARLOGDATAFMT_16BIT);
        TIFFSetField(tif, TIFFTAG_ROWSPERSTRIP, 5);
        uint16_t row[36];
        for (uint32_t y = 0; y < h; y++) {
            for (uint32_t x = 0; x < w; x++) {
                row[x * 3 + 0] = (uint16_t)(((x * 2311 + y * 971) * 17) & 0xffff);
                row[x * 3 + 1] = (uint16_t)(((x * 1301 + y * 3191) * 11) & 0xffff);
                row[x * 3 + 2] = (uint16_t)(((x * 1907 + y * 2707) * 13) & 0xffff);
            }
            if (TIFFWriteScanline(tif, row, y, 0) < 0) { TIFFClose(tif); return 6; }
        }
    } else {
        TIFFClose(tif);
        return 7;
    }

    TIFFClose(tif);
    return 0;
}

int main(int argc, char **argv) {
    TIFFSetErrorHandler(quiet_handler);
    TIFFSetWarningHandler(quiet_handler);
    if (argc < 2) return 1;
    const char *cmd = argv[1];
    if (strcmp(cmd, "check") == 0 && argc >= 3) {
        return cmd_check(argv[2]);
    } else if (strcmp(cmd, "read_oriented") == 0 && argc >= 6) {
        return cmd_read_oriented(argv[2], atoi(argv[3]), atoi(argv[4]), argv[5]);
    } else if (strcmp(cmd, "read_strip") == 0 && argc >= 6) {
        return cmd_read_strip(argv[2], (uint32_t)strtoul(argv[3], NULL, 10), atoi(argv[4]), argv[5]);
    } else if (strcmp(cmd, "read_tile") == 0 && argc >= 7) {
        return cmd_read_tile(argv[2], (uint32_t)strtoul(argv[3], NULL, 10), (uint32_t)strtoul(argv[4], NULL, 10), atoi(argv[5]), argv[6]);
    } else if (strcmp(cmd, "read_subwindow") == 0 && argc >= 9) {
        return cmd_read_subwindow(
            argv[2],
            atoi(argv[3]),
            atoi(argv[4]),
            (uint32_t)strtoul(argv[5], NULL, 10),
            (uint32_t)strtoul(argv[6], NULL, 10),
            atoi(argv[7]),
            argv[8]
        );
    } else if (strcmp(cmd, "gen_special") == 0 && argc >= 4) {
        return cmd_gen_special(argv[2], argv[3]);
    }
    return 1;
}
"#;

fn probe_bin() -> Arc<ProbeBin> {
    let mut guard = PROBE_BIN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.upgrade() {
        return existing;
    }
    let pid = std::process::id();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let src_path = TempPath::new("c");
    let bin_path = std::env::temp_dir().join(format!("tiff_rgba_c_probe_{pid}_{id}"));
    fs::write(src_path.path(), PROBE_C_SRC).expect("write C probe source");
    let cc = std::env::var("LIBTIFF_RS_CC")
        .or_else(|_| std::env::var("CC"))
        .unwrap_or_else(|_| "gcc".to_string());
    let out = Command::new(&cc)
        .args([
            "-O2",
            "-Wall",
            "-Wextra",
            src_path.path().to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
            LIBTIFF_SO,
        ])
        .output()
        .expect("compile C probe");
    assert!(
        out.status.success(),
        "{cc} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bin = Arc::new(ProbeBin(bin_path));
    *guard = Arc::downgrade(&bin);
    bin
}

fn read_u32_le_bin(path: &Path) -> Vec<u32> {
    let bytes = fs::read(path).expect("read C probe u32 output");
    assert_eq!(bytes.len() % 4, 0);
    bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn run_c_check(tif_bytes: &[u8]) -> (bool, bool, String, String) {
    let tif = TempPath::new("tif");
    fs::write(tif.path(), tif_bytes).unwrap();
    let bin = probe_bin();
    let out = Command::new(bin.path())
        .arg("check")
        .arg(tif.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "check probe failed");
    let text = String::from_utf8_lossy(&out.stdout);
    let mut ok = false;
    let mut beg = false;
    let mut ok_msg = String::new();
    let mut beg_msg = String::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("OK=") {
            ok = v == "1";
        } else if let Some(v) = line.strip_prefix("BEG=") {
            beg = v == "1";
        } else if let Some(v) = line.strip_prefix("OK_MSG=") {
            ok_msg = v.to_string();
        } else if let Some(v) = line.strip_prefix("BEG_MSG=") {
            beg_msg = v.to_string();
        }
    }
    (ok, beg, ok_msg, beg_msg)
}

fn c_read_oriented(tif_bytes: &[u8], orient: u16, stop: bool) -> (bool, Vec<u32>) {
    let tif = TempPath::new("tif");
    let out_bin = TempPath::new("bin");
    fs::write(tif.path(), tif_bytes).unwrap();
    let bin = probe_bin();
    let out = Command::new(bin.path())
        .arg("read_oriented")
        .arg(tif.path())
        .arg(orient.to_string())
        .arg(if stop { "1" } else { "0" })
        .arg(out_bin.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "read_oriented probe failed");
    let text = String::from_utf8_lossy(&out.stdout);
    let ret = text.lines().any(|l| l == "RET=1");
    (ret, read_u32_le_bin(out_bin.path()))
}

fn open_mem_pipe(bytes: &[u8]) -> TiffPipeline {
    let io = MemoryIo::read_only(bytes.to_vec(), "diff_test.tif");
    TiffPipeline::open(Box::new(io), "r").unwrap()
}

#[derive(Clone)]
struct SharedMemIo(Arc<Mutex<MemoryIo>>);

impl SharedMemIo {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(MemoryIo::new("diff_build.tif"))))
    }

    fn to_vec(&self) -> Vec<u8> {
        self.0.lock().unwrap().as_slice().to_vec()
    }
}

impl TiffIo for SharedMemIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.0.lock().unwrap().read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.0.lock().unwrap().write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.0.lock().unwrap().size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.0.lock().unwrap().flush()
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.0.lock().unwrap().seek_end()
    }
}

fn build_tiff_bytes<F>(mode: &str, build: F) -> Vec<u8>
where
    F: FnOnce(&mut TiffPipeline),
{
    let shared = SharedMemIo::new();
    {
        let mut pipe = TiffPipeline::create(Box::new(shared.clone()), mode).unwrap();
        build(&mut pipe);
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
    }
    shared.to_vec()
}

#[allow(clippy::too_many_arguments)]
fn setup_stripped_base(
    pipe: &mut TiffPipeline,
    w: u32,
    h: u32,
    bps: u16,
    spp: u16,
    photometric: u16,
    planar: u16,
    rps: u32,
) {
    pipe.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![photometric]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![planar]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![rps]))
        .unwrap();
    pipe.set_field(
        tags::TIFFTAG_ORIENTATION,
        TagValue::Short(vec![tags::ORIENTATION_TOPLEFT]),
    )
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn setup_tiled_base(
    pipe: &mut TiffPipeline,
    w: u32,
    h: u32,
    tw: u32,
    tl: u32,
    bps: u16,
    spp: u16,
    photometric: u16,
    planar: u16,
) {
    pipe.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![tw]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![tl]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![photometric]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![planar]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_NONE]))
        .unwrap();
    pipe.set_field(
        tags::TIFFTAG_ORIENTATION,
        TagValue::Short(vec![tags::ORIENTATION_TOPLEFT]),
    )
    .unwrap();
}

fn write_all_strips(pipe: &mut TiffPipeline, strip_data: &[Vec<u8>]) {
    for (i, data) in strip_data.iter().enumerate() {
        pipe.write_encoded_strip(i as u32, data).unwrap();
    }
}

fn write_all_tiles(pipe: &mut TiffPipeline, tile_data: &[Vec<u8>]) {
    for (i, data) in tile_data.iter().enumerate() {
        pipe.write_encoded_tile(i as u32, data).unwrap();
    }
}

fn assert_rust_eq_c_full(bytes: &[u8], w: u32, h: u32, label: &str) {
    let (c_ret, c_pixels) = c_read_oriented(bytes, 0, true);
    assert!(c_ret, "{label}: C TIFFReadRGBAImage returned false");
    let mut pipe = open_mem_pipe(bytes);
    let mut rust_pixels = vec![0xDEAD_0001u32; (w * h) as usize];
    let r_ret = read_rgba_image(&mut pipe, w, h, &mut rust_pixels, true).unwrap();
    assert!(r_ret, "{label}: Rust read_rgba_image returned false");
    assert_eq!(rust_pixels, c_pixels, "{label}: pixel mismatch vs libtiff.so.6");
}

#[test]
fn diff_gray_bit_depths_and_endianness() {
    for photo in [tags::PHOTOMETRIC_MINISWHITE, tags::PHOTOMETRIC_MINISBLACK] {
        // 1, 2, 4, 8 bit sub-byte and 8-bit stripped with odd width=13, height=7, rps=3
        for bps in [1u16, 2, 4, 8] {
            let (w, h, rps) = (13u32, 7u32, 3u32);
            let bytes = build_tiff_bytes("wl", |p| {
                setup_stripped_base(p, w, h, bps, 1, photo, tags::PLANARCONFIG_CONTIG, rps);
                let row_bytes = (w as usize * bps as usize).div_ceil(8);
                let mut strips = Vec::new();
                for s in 0..h.div_ceil(rps) {
                    let nrow = (h - s * rps).min(rps) as usize;
                    let mut buf = vec![0u8; nrow * row_bytes];
                    for (i, b) in buf.iter_mut().enumerate() {
                        *b = ((s as usize * 37 + i * 53 + bps as usize * 11) & 0xff) as u8;
                    }
                    strips.push(buf);
                }
                write_all_strips(p, &strips);
            });
            assert_rust_eq_c_full(&bytes, w, h, &format!("gray photo={photo} bps={bps}"));
        }

        // 16-bit LE and BE including exact rounding boundary values (32767 vs 32768)
        for mode in ["wl", "wb"] {
            let (w, h) = (7u32, 5u32);
            let bytes = build_tiff_bytes(mode, |p| {
                setup_stripped_base(p, w, h, 16, 1, photo, tags::PLANARCONFIG_CONTIG, 3);
                let vals: Vec<u16> = (0..(w * h) as usize)
                    .map(|i| match i {
                        0 => 0,
                        1 => 128,
                        2 => 32767,
                        3 => 32768,
                        4 => 65535,
                        _ => ((i * 2117) & 0xffff) as u16,
                    })
                    .collect();
                let mut strip0 = Vec::new();
                let mut strip1 = Vec::new();
                for (row, chunk) in vals.chunks(w as usize).enumerate() {
                    let target = if row < 3 { &mut strip0 } else { &mut strip1 };
                    for &v in chunk {
                        target.extend_from_slice(&v.to_ne_bytes());
                    }
                }
                write_all_strips(p, &[strip0, strip1]);
            });
            assert_rust_eq_c_full(&bytes, w, h, &format!("gray16 photo={photo} mode={mode}"));
        }
    }
}

#[test]
fn diff_gray_alpha_variants() {
    let _probe = probe_bin();
    for extra in [
        tags::EXTRASAMPLE_UNSPECIFIED,
        tags::EXTRASAMPLE_ASSOCALPHA,
        tags::EXTRASAMPLE_UNASSALPHA,
    ] {
        for planar in [tags::PLANARCONFIG_CONTIG, tags::PLANARCONFIG_SEPARATE] {
            // 8-bit Gray + Alpha
            let (w, h) = (9u32, 5u32);
            let bytes8 = build_tiff_bytes("wl", |p| {
                setup_stripped_base(p, w, h, 8, 2, tags::PHOTOMETRIC_MINISBLACK, planar, 3);
                p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![extra]))
                    .unwrap();
                if planar == tags::PLANARCONFIG_CONTIG {
                    let mut s0 = Vec::new();
                    let mut s1 = Vec::new();
                    for y in 0..h {
                        let dst = if y < 3 { &mut s0 } else { &mut s1 };
                        for x in 0..w {
                            dst.push(((x * 29 + y * 41) & 0xff) as u8);
                            dst.push(((x * 51 + y * 17) & 0xff) as u8);
                        }
                    }
                    write_all_strips(p, &[s0, s1]);
                } else {
                    let mut g0 = Vec::new();
                    let mut g1 = Vec::new();
                    let mut a0 = Vec::new();
                    let mut a1 = Vec::new();
                    for y in 0..h {
                        let (gd, ad) = if y < 3 {
                            (&mut g0, &mut a0)
                        } else {
                            (&mut g1, &mut a1)
                        };
                        for x in 0..w {
                            gd.push(((x * 29 + y * 41) & 0xff) as u8);
                            ad.push(((x * 51 + y * 17) & 0xff) as u8);
                        }
                    }
                    write_all_strips(p, &[g0, g1, a0, a1]);
                }
            });
            assert_rust_eq_c_full(&bytes8, w, h, &format!("gray8+alpha extra={extra} planar={planar}"));

            // 16-bit Gray + Alpha
            let bytes16 = build_tiff_bytes("wl", |p| {
                setup_stripped_base(p, w, h, 16, 2, tags::PHOTOMETRIC_MINISBLACK, planar, 5);
                p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![extra]))
                    .unwrap();
                if planar == tags::PLANARCONFIG_CONTIG {
                    let mut s0 = Vec::new();
                    for i in 0..(w * h) {
                        let g = ((i * 1999) & 0xffff) as u16;
                        let a = if i == 0 { 0 } else { ((i * 2311) & 0xffff) as u16 };
                        s0.extend_from_slice(&g.to_ne_bytes());
                        s0.extend_from_slice(&a.to_ne_bytes());
                    }
                    write_all_strips(p, &[s0]);
                } else {
                    let mut gp = Vec::new();
                    let mut ap = Vec::new();
                    for i in 0..(w * h) {
                        let g = ((i * 1999) & 0xffff) as u16;
                        let a = if i == 0 { 0 } else { ((i * 2311) & 0xffff) as u16 };
                        gp.extend_from_slice(&g.to_ne_bytes());
                        ap.extend_from_slice(&a.to_ne_bytes());
                    }
                    write_all_strips(p, &[gp, ap]);
                }
            });
            assert_rust_eq_c_full(&bytes16, w, h, &format!("gray16+alpha extra={extra} planar={planar}"));
        }
    }

    // MINISWHITE separate+alpha (8 & 16-bit, LE/BE, with ASSOC/UNASS and missing ExtraSamples)
    // and Contig gray+alpha spp=3 parity
    for mode in ["wl", "wb"] {
        for bps in [8u16, 16] {
            for extra_opt in [
                None,
                Some(tags::EXTRASAMPLE_ASSOCALPHA),
                Some(tags::EXTRASAMPLE_UNASSALPHA),
            ] {
                let (w, h) = (7u32, 4u32);
                let bytes = build_tiff_bytes(mode, |p| {
                    setup_stripped_base(
                        p,
                        w,
                        h,
                        bps,
                        2,
                        tags::PHOTOMETRIC_MINISWHITE,
                        tags::PLANARCONFIG_SEPARATE,
                        4,
                    );
                    if let Some(ex) = extra_opt {
                        p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![ex]))
                            .unwrap();
                    }
                    let mut gp = Vec::new();
                    let mut ap = Vec::new();
                    for i in 0..(w * h) {
                        if bps == 8 {
                            gp.push(((i * 31 + 10) & 0xff) as u8);
                            ap.push(((i * 57 + 20) & 0xff) as u8);
                        } else {
                            let gv = ((i * 2131) & 0xffff) as u16;
                            let av = ((i * 1709) & 0xffff) as u16;
                            gp.extend_from_slice(&gv.to_ne_bytes());
                            ap.extend_from_slice(&av.to_ne_bytes());
                        }
                    }
                    write_all_strips(p, &[gp, ap]);
                });
                assert_rust_eq_c_full(
                    &bytes,
                    w,
                    h,
                    &format!("miniswhite sep mode={mode} bps={bps} extra={extra_opt:?}"),
                );
            }
        }
    }

    let contig_spp3 = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 2, 8, 3, tags::PHOTOMETRIC_MINISBLACK, tags::PLANARCONFIG_CONTIG, 2);
        p.set_field(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA, tags::EXTRASAMPLE_UNSPECIFIED]),
        )
        .unwrap();
        let data: Vec<u8> = (0..(4 * 2 * 3)).map(|i| ((i * 19 + 7) & 0xff) as u8).collect();
        write_all_strips(p, &[data]);
    });
    assert_rust_eq_c_full(&contig_spp3, 4, 2, "contig gray8 spp=3");
}

#[test]
fn diff_rgb_contig_separate_alpha_and_16bit() {
    for mode in ["wl", "wb"] {
        for bps in [8u16, 16] {
            for planar in [tags::PLANARCONFIG_CONTIG, tags::PLANARCONFIG_SEPARATE] {
                for (spp, extra) in [
                    (3u16, None),
                    (4, Some(vec![])),
                    (4, Some(vec![tags::EXTRASAMPLE_UNSPECIFIED])),
                    (4, Some(vec![tags::EXTRASAMPLE_ASSOCALPHA])),
                    (4, Some(vec![tags::EXTRASAMPLE_UNASSALPHA])),
                    (5, Some(vec![tags::EXTRASAMPLE_UNASSALPHA, tags::EXTRASAMPLE_UNSPECIFIED])),
                ] {
                    let (w, h, rps) = (11u32, 6u32, 4u32);
                    let bytes = build_tiff_bytes(mode, |p| {
                        setup_stripped_base(p, w, h, bps, spp, tags::PHOTOMETRIC_RGB, planar, rps);
                        if let Some(ex) = &extra {
                            if !ex.is_empty() {
                                p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(ex.clone()))
                                    .unwrap();
                            }
                        }
                        if planar == tags::PLANARCONFIG_CONTIG {
                            let mut s0 = Vec::new();
                            let mut s1 = Vec::new();
                            for y in 0..h {
                                let dst = if y < rps { &mut s0 } else { &mut s1 };
                                for x in 0..w {
                                    for c in 0..spp {
                                        if bps == 8 {
                                            let val = ((x * 23 + y * 31 + c as u32 * 53) & 0xff) as u8;
                                            dst.push(if c == 3 && x == 0 && y == 0 { 0 } else { val });
                                        } else {
                                            let val = ((x * 571 + y * 997 + c as u32 * 1301) & 0xffff) as u16;
                                            let val = if c == 0 && x == 1 { 32768 } else if c == 1 && x == 2 { 32767 } else { val };
                                            dst.extend_from_slice(&val.to_ne_bytes());
                                        }
                                    }
                                }
                            }
                            write_all_strips(p, &[s0, s1]);
                        } else {
                            let mut strips = Vec::new();
                            for c in 0..spp {
                                for strip_row in 0..2u32 {
                                    let r0 = strip_row * rps;
                                    let r1 = (r0 + rps).min(h);
                                    let mut buf = Vec::new();
                                    for y in r0..r1 {
                                        for x in 0..w {
                                            if bps == 8 {
                                                let val = ((x * 23 + y * 31 + c as u32 * 53) & 0xff) as u8;
                                                buf.push(if c == 3 && x == 0 && y == 0 { 0 } else { val });
                                            } else {
                                                let val = ((x * 571 + y * 997 + c as u32 * 1301) & 0xffff) as u16;
                                                buf.extend_from_slice(&val.to_ne_bytes());
                                            }
                                        }
                                    }
                                    strips.push(buf);
                                }
                            }
                            write_all_strips(p, &strips);
                        }
                    });
                    assert_rust_eq_c_full(
                        &bytes,
                        w,
                        h,
                        &format!("rgb mode={mode} bps={bps} planar={planar} spp={spp} extra={extra:?}"),
                    );
                }
            }
        }
    }
}

#[test]
fn diff_palette_and_missing_colormap() {
    for bps in [1u16, 2, 4, 8] {
        let (w, h, rps) = (15u32, 7u32, 4u32);
        let n_entries = 1usize << bps;
        let mut cmap = vec![0u16; n_entries * 3];
        for i in 0..n_entries {
            cmap[i] = match i {
                0 => 255,
                1 => 256,
                _ => ((i * 65535 / (n_entries - 1)) ^ 0x135) as u16,
            };
            cmap[n_entries + i] = ((i * 511 + 32767) & 0xffff) as u16;
            cmap[n_entries * 2 + i] = ((n_entries - 1 - i) * 65535 / (n_entries - 1)) as u16;
        }
        let bytes = build_tiff_bytes("wl", |p| {
            setup_stripped_base(p, w, h, bps, 1, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_CONTIG, rps);
            p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap.clone()))
                .unwrap();
            let row_bytes = (w as usize * bps as usize).div_ceil(8);
            let mut s0 = vec![0u8; (rps as usize) * row_bytes];
            let mut s1 = vec![0u8; ((h - rps) as usize) * row_bytes];
            for (i, b) in s0.iter_mut().enumerate() {
                *b = ((i * 43 + bps as usize) & 0xff) as u8;
            }
            for (i, b) in s1.iter_mut().enumerate() {
                *b = ((i * 71 + 9) & 0xff) as u8;
            }
            write_all_strips(p, &[s0, s1]);
        });
        assert_rust_eq_c_full(&bytes, w, h, &format!("palette bps={bps}"));
    }

    // 8-bit PALETTE with spp=2 UNASSALPHA & ASSOCALPHA (matches libtiff.so.6 alpha=255)
    for extra in [tags::EXTRASAMPLE_ASSOCALPHA, tags::EXTRASAMPLE_UNASSALPHA] {
        let pal_spp2 = build_tiff_bytes("wl", |p| {
            setup_stripped_base(p, 4, 2, 8, 2, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_CONTIG, 2);
            let cmap: Vec<u16> = (0..(256 * 3)).map(|i| ((i * 257) & 0xffff) as u16).collect();
            p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap)).unwrap();
            p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![extra]))
                .unwrap();
            p.write_encoded_strip(0, &(0..16u8).map(|i| i * 9).collect::<Vec<_>>())
                .unwrap();
        });
        assert_rust_eq_c_full(&pal_spp2, 4, 2, &format!("palette 8-bit spp=2 extra={extra}"));
    }

    // Old-style 8-bit checkcmap (all entries < 256)
    let cmap8_old = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 8, 2, 8, 1, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_CONTIG, 2);
        let cmap: Vec<u16> = (0..(256 * 3)).map(|i| ((i * 13) & 0xff) as u16).collect();
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap)).unwrap();
        let px: Vec<u8> = (0..16u8).map(|i| i * 15).collect();
        write_all_strips(p, &[px]);
    });
    assert_rust_eq_c_full(&cmap8_old, 8, 2, "palette checkcmap 8-bit entries < 256");

    // Missing ColorMap in 1/4-bit PALETTE -> rejected in C (TIFFOpen error exit 2) and Rust Begin
    for bps in [1u16, 4] {
        let missing = build_tiff_bytes("wl", |p| {
            setup_stripped_base(p, 8, 2, bps, 1, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_CONTIG, 2);
            write_all_strips(p, &[vec![0u8; 2 * (8 * bps as usize).div_ceil(8)]]);
        });
        let tif = TempPath::new("tif");
        fs::write(tif.path(), &missing).unwrap();
        let bin = probe_bin();
        let out = Command::new(bin.path()).arg("check").arg(tif.path()).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(RgbaImage::begin(&mut open_mem_pipe(&missing), false).is_err());
    }
}

#[test]
fn diff_cmyk_separated() {
    let _probe = probe_bin();
    for planar in [tags::PLANARCONFIG_CONTIG, tags::PLANARCONFIG_SEPARATE] {
        for (dot_range, spp, extra) in [
            (None, 5u16, Some(tags::EXTRASAMPLE_ASSOCALPHA)),
            (None, 4, None),
            (Some(vec![10u16, 240u16]), 4, None),
        ] {
            if planar == tags::PLANARCONFIG_SEPARATE && spp > 4 {
                continue;
            }
            let (w, h, rps) = (8u32, 5u32, 3u32);
            let bytes = build_tiff_bytes("wl", |p| {
                setup_stripped_base(p, w, h, 8, spp, tags::PHOTOMETRIC_SEPARATED, planar, rps);
                p.set_field(tags::TIFFTAG_INKSET, TagValue::Short(vec![tags::INKSET_CMYK]))
                    .unwrap();
                if let Some(ex) = extra {
                    p.set_field(tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![ex]))
                        .unwrap();
                }
                if let Some(dr) = &dot_range {
                    p.set_field(tags::TIFFTAG_DOTRANGE, TagValue::Short(dr.clone()))
                        .unwrap();
                }
                if planar == tags::PLANARCONFIG_CONTIG {
                    let mut s0 = Vec::new();
                    let mut s1 = Vec::new();
                    for y in 0..h {
                        let dst = if y < rps { &mut s0 } else { &mut s1 };
                        for x in 0..w {
                            for c in 0..spp {
                                dst.push(((x * 29 + y * 43 + c as u32 * 50) & 0xff) as u8);
                            }
                        }
                    }
                    write_all_strips(p, &[s0, s1]);
                } else {
                    let mut strips = Vec::new();
                    for c in 0..4u32 {
                        for sr in 0..2u32 {
                            let r0 = sr * rps;
                            let r1 = (r0 + rps).min(h);
                            let mut buf = Vec::new();
                            for y in r0..r1 {
                                for x in 0..w {
                                    buf.push(((x * 29 + y * 43 + c * 50) & 0xff) as u8);
                                }
                            }
                            strips.push(buf);
                        }
                    }
                    write_all_strips(p, &strips);
                }
            });
            assert_rust_eq_c_full(&bytes, w, h, &format!("cmyk planar={planar} dr={dot_range:?}"));
        }
    }
}

#[test]
fn diff_ycbcr_all_subsamplings_strips_tiles_and_custom_tags() {
    for [hs, vs] in [[1u16, 1], [1, 2], [2, 1], [2, 2], [4, 1], [4, 2], [4, 4]] {
        // Odd image dimensions not aligned to [h, v]; align height to vs for raw strip encoder check,
        // AND test odd unaligned dimensions via raw strips / tiles.
        let (w, h, rps) = (13u32, 9u32, 4u32);
        let bytes = build_tiff_bytes("wl", |p| {
            setup_stripped_base(p, w, h, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, rps);
            p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![hs, vs]))
                .unwrap();
            let mcu_bytes = (hs as usize) * (vs as usize) + 2;
            let mcus_x = (w as usize).div_ceil(hs as usize);
            for sr in 0..h.div_ceil(rps) {
                let nrow = (h - sr * rps).min(rps) as usize;
                let bands = nrow.div_ceil(vs as usize);
                let mut buf = vec![0u8; bands * mcus_x * mcu_bytes];
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = ((i * 37 + sr as usize * 19 + 40) & 0xff) as u8;
                }
                p.write_raw_strip(sr, &buf).unwrap();
            }
        });
        assert_rust_eq_c_full(&bytes, w, h, &format!("ycbcr stripped sub=[{hs},{vs}]"));
    }

    // Separate [1, 1] YCbCr with custom YCbCrCoefficients & ReferenceBlackWhite
    let (w, h) = (9u32, 7u32);
    let sep = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, w, h, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_SEPARATE, h);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1]))
            .unwrap();
        p.set_field(
            tags::TIFFTAG_YCBCRCOEFFICIENTS,
            TagValue::Rational(vec![(2126, 10000), (7152, 10000), (722, 10000)]),
        )
        .unwrap();
        p.set_field(
            tags::TIFFTAG_REFERENCEBLACKWHITE,
            TagValue::Rational(vec![(16, 1), (235, 1), (128, 1), (240, 1), (128, 1), (240, 1)]),
        )
        .unwrap();
        let mut s_y = Vec::new();
        let mut s_cb = Vec::new();
        let mut s_cr = Vec::new();
        for i in 0..(w * h) {
            s_y.push(((i * 17 + 16) & 0xff) as u8);
            s_cb.push(((i * 7 + 90) & 0xff) as u8);
            s_cr.push(((i * 11 + 110) & 0xff) as u8);
        }
        write_all_strips(p, &[s_y, s_cb, s_cr]);
    });
    assert_rust_eq_c_full(&sep, w, h, "ycbcr separate custom coeffs/refbw");

    // Tiled edge-clipped YCbCr [2, 2]
    let (tw_img, th_img, tw, tl) = (21u32, 19u32, 16u32, 16u32);
    let tiled = build_tiff_bytes("wl", |p| {
        setup_tiled_base(
            p,
            tw_img,
            th_img,
            tw,
            tl,
            8,
            3,
            tags::PHOTOMETRIC_YCBCR,
            tags::PLANARCONFIG_CONTIG,
        );
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        let mcu_bytes = 6usize;
        let mcus_per_band = (tw as usize) / 2;
        let tile_bytes = (tl as usize / 2) * mcus_per_band * mcu_bytes;
        for t in 0..4u32 {
            let mut buf = vec![0u8; tile_bytes];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((i * 29 + t as usize * 67 + 20) & 0xff) as u8;
            }
            p.write_raw_tile(t, &buf).unwrap();
        }
    });
    assert_rust_eq_c_full(&tiled, tw_img, th_img, "ycbcr tiled 21x19 [2,2]");

    // MCU-aligned subwindow (col_offset=2, row_offset=2) on YCbCr [2, 2] contig
    let ycbcr_sub = build_tiff_bytes("wl", |p| {
        setup_stripped_base(
            p,
            8,
            6,
            8,
            3,
            tags::PHOTOMETRIC_YCBCR,
            tags::PLANARCONFIG_CONTIG,
            6,
        );
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        let mut raw = vec![0u8; (8 / 2) * (6 / 2) * 6];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = ((i * 23 + 30) & 0xff) as u8;
        }
        p.write_raw_strip(0, &raw).unwrap();
    });
    let tif = TempPath::new("tif");
    let out_bin = TempPath::new("bin");
    fs::write(tif.path(), &ycbcr_sub).unwrap();
    let bin = probe_bin();
    let out = Command::new(bin.path())
        .args([
            "read_subwindow",
            tif.path().to_str().unwrap(),
            "2",
            "2",
            "5",
            "3",
            "1",
            out_bin.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let c_sub = read_u32_le_bin(out_bin.path());
    let mut pipe_sub = open_mem_pipe(&ycbcr_sub);
    let mut img_sub = RgbaImage::begin(&mut pipe_sub, true).unwrap();
    img_sub.set_col_offset(2);
    img_sub.set_row_offset(2);
    img_sub.set_req_orientation(Orientation::TopLeft);
    let mut r_sub = vec![0xDEAD_0001u32; 5 * 3];
    assert!(img_sub.get(&mut pipe_sub, &mut r_sub, 5, 3).unwrap());
    img_sub.end(&mut pipe_sub);
    assert_eq!(r_sub, c_sub, "ycbcr [2,2] subwindow (col_offset=2, row_offset=2)");
}

#[test]
fn diff_cielab_and_whitepoint() {
    let _probe = probe_bin();
    for wp in [None, Some(vec![(3127, 10000), (3290, 10000)])] {
        for bps in [8u16, 16] {
            let (w, h) = (8u32, 4u32);
            let bytes = build_tiff_bytes("wl", |p| {
                setup_stripped_base(p, w, h, bps, 3, tags::PHOTOMETRIC_CIELAB, tags::PLANARCONFIG_CONTIG, 4);
                if let Some(wpt) = &wp {
                    p.set_field(tags::TIFFTAG_WHITEPOINT, TagValue::Rational(wpt.clone()))
                        .unwrap();
                }
                let mut buf = Vec::new();
                for i in 0..(w * h) {
                    if bps == 8 {
                        let l = ((i * 8) & 0xff) as u8;
                        let a = ((i as i32 * 7 - 60) as i8) as u8;
                        let b = ((i as i32 * -5 + 40) as i8) as u8;
                        buf.extend_from_slice(&[l, a, b]);
                    } else {
                        let l = ((i * 2048) & 0xffff) as u16;
                        let a = ((i as i32 * 500 - 4000) as i16) as u16;
                        let b = ((i as i32 * -350 + 3000) as i16) as u16;
                        buf.extend_from_slice(&l.to_ne_bytes());
                        buf.extend_from_slice(&a.to_ne_bytes());
                        buf.extend_from_slice(&b.to_ne_bytes());
                    }
                }
                write_all_strips(p, &[buf]);
            });
            let (ok, beg, _, _) = run_c_check(&bytes);
            assert!(ok && beg, "CIELAB bps={bps} wp={wp:?} must pass C check");
            assert_rust_eq_c_full(&bytes, w, h, &format!("cielab bps={bps} wp={wp:?}"));
        }
    }
}

#[test]
fn diff_special_codecs_sgilog_pixarlog_jpeg_ycbcr() {
    let _probe = probe_bin();
    for (kind, w, h) in [
        ("logl", 12u32, 10u32),
        ("logluv", 12, 10),
        ("logluv24", 12, 10),
        ("jpeg_ycbcr", 12, 10),
        ("jpeg_ycbcr_1row", 12, 1),
        ("pixarlog", 12, 10),
        ("pixarlog16", 12, 10),
    ] {
        let tmp = TempPath::new("tif");
        let bin = probe_bin();
        let out = Command::new(bin.path())
            .arg("gen_special")
            .arg(kind)
            .arg(tmp.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "gen_special({kind}) failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let bytes = fs::read(tmp.path()).unwrap();
        assert_rust_eq_c_full(&bytes, w, h, &format!("special codec {kind}"));
    }

    // Compressed LZW / Deflate / PackBits + Predictor=2 RGBA & multi-strip separate YCbCr [1,1]
    for (comp, pred) in [
        (tags::COMPRESSION_LZW, tags::PREDICTOR_HORIZONTAL),
        (tags::COMPRESSION_DEFLATE, tags::PREDICTOR_HORIZONTAL),
        (tags::COMPRESSION_PACKBITS, tags::PREDICTOR_NONE),
    ] {
        let (w, h, rps) = (10u32, 6u32, 3u32);
        let bytes = build_tiff_bytes("wl", |p| {
            setup_stripped_base(p, w, h, 8, 4, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG, rps);
            p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![comp]))
                .unwrap();
            p.set_field(
                tags::TIFFTAG_EXTRASAMPLES,
                TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA]),
            )
            .unwrap();
            if pred != tags::PREDICTOR_NONE {
                p.set_field(tags::TIFFTAG_PREDICTOR, TagValue::Short(vec![pred]))
                    .unwrap();
            }
            for s in 0..2u32 {
                let mut buf = Vec::new();
                for y in 0..rps {
                    for x in 0..w {
                        buf.push(((x * 23 + s * 37 + y * 13) & 0xff) as u8);
                        buf.push(((x * 11 + s * 17 + y * 29) & 0xff) as u8);
                        buf.push(((x * 7 + s * 53 + y * 19) & 0xff) as u8);
                        buf.push((((x + y) * 31 + 10) & 0xff) as u8);
                    }
                }
                p.write_encoded_strip(s, &buf).unwrap();
            }
        });
        assert_rust_eq_c_full(&bytes, w, h, &format!("compressed rgba comp={comp} pred={pred}"));
    }

    // Multi-strip separate YCbCr [1, 1]
    let (w, h, rps) = (8u32, 6u32, 2u32);
    let ycbcr_sep_multi = build_tiff_bytes("wl", |p| {
        setup_stripped_base(
            p,
            w,
            h,
            8,
            3,
            tags::PHOTOMETRIC_YCBCR,
            tags::PLANARCONFIG_SEPARATE,
            rps,
        );
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1]))
            .unwrap();
        let mut strips = Vec::new();
        for plane in 0..3u32 {
            for s in 0..3u32 {
                let mut buf = Vec::new();
                for y in 0..rps {
                    for x in 0..w {
                        let v = match plane {
                            0 => (16 + ((x * 23 + (s * rps + y) * 19) % 219)) as u8,
                            1 => (96 + ((x * 13 + s * 17) & 63)) as u8,
                            _ => (96 + ((y * 29 + s * 11) & 63)) as u8,
                        };
                        buf.push(v);
                    }
                }
                strips.push(buf);
            }
        }
        write_all_strips(p, &strips);
    });
    assert_rust_eq_c_full(&ycbcr_sep_multi, w, h, "multi-strip separate ycbcr [1,1]");
}

#[test]
fn diff_all_orientations_stripped_and_tiled() {
    let _probe = probe_bin();
    let all_orients = [1u16, 2, 3, 4, 5, 6, 7, 8];
    // Asymmetric 13x9 RGB stripped and 21x17 RGB tiled (16x16 tiles)
    for is_tiled in [false, true] {
        let (w, h) = if is_tiled { (21u32, 17u32) } else { (13u32, 9u32) };
        for &src_orient in &all_orients {
            let bytes = build_tiff_bytes("wl", |p| {
                if is_tiled {
                    setup_tiled_base(
                        p,
                        w,
                        h,
                        16,
                        16,
                        8,
                        3,
                        tags::PHOTOMETRIC_RGB,
                        tags::PLANARCONFIG_CONTIG,
                    );
                    p.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![src_orient]))
                        .unwrap();
                    let mut tiles = Vec::new();
                    for ty in 0..2u32 {
                        for tx in 0..2u32 {
                            let mut buf = Vec::with_capacity(16 * 16 * 3);
                            for r in 0..16u32 {
                                for c in 0..16u32 {
                                    let gx = tx * 16 + c;
                                    let gy = ty * 16 + r;
                                    buf.push(((gx * 11 + 3) & 0xff) as u8);
                                    buf.push(((gy * 13 + 7) & 0xff) as u8);
                                    buf.push((((gx ^ gy) * 19 + 1) & 0xff) as u8);
                                }
                            }
                            tiles.push(buf);
                        }
                    }
                    write_all_tiles(p, &tiles);
                } else {
                    setup_stripped_base(
                        p,
                        w,
                        h,
                        8,
                        3,
                        tags::PHOTOMETRIC_RGB,
                        tags::PLANARCONFIG_CONTIG,
                        4,
                    );
                    p.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![src_orient]))
                        .unwrap();
                    let mut strips = Vec::new();
                    for sr in 0..3u32 {
                        let r0 = sr * 4;
                        let r1 = (r0 + 4).min(h);
                        let mut buf = Vec::new();
                        for y in r0..r1 {
                            for x in 0..w {
                                buf.push(((x * 17 + 5) & 0xff) as u8);
                                buf.push(((y * 23 + 11) & 0xff) as u8);
                                buf.push(((x + y * 31) & 0xff) as u8);
                            }
                        }
                        strips.push(buf);
                    }
                    write_all_strips(p, &strips);
                }
            });

            for &req_orient in &all_orients {
                let (c_ret, c_pixels) = c_read_oriented(&bytes, req_orient, true);
                assert!(c_ret);
                let mut pipe = open_mem_pipe(&bytes);
                let mut rust_pixels = vec![0xDEAD_0001u32; (w * h) as usize];
                let orient_enum = Orientation::from_u16(req_orient).unwrap();
                let r_ret =
                    read_rgba_image_oriented(&mut pipe, w, h, &mut rust_pixels, orient_enum, true)
                        .unwrap();
                assert!(r_ret);
                assert_eq!(
                    rust_pixels, c_pixels,
                    "orient diff tiled={is_tiled} src={src_orient} req={req_orient}"
                );
            }
        }
    }
}

#[test]
fn diff_strip_tile_ext_and_subwindows() {
    let _probe = probe_bin();
    // 1. Stripped 11x7 with rps=3 -> strip row=0, 3, and partial last strip row=6 (BOTLEFT + orientations 5..=8)
    let (w, h, rps) = (11u32, 7u32, 3u32);
    let stripped = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, w, h, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG, rps);
        let mut strips = Vec::new();
        for sr in 0..3u32 {
            let r0 = sr * rps;
            let r1 = (r0 + rps).min(h);
            let mut buf = Vec::new();
            for y in r0..r1 {
                for x in 0..w {
                    buf.push(((x * 19 + y) & 0xff) as u8);
                    buf.push(((y * 37 + x) & 0xff) as u8);
                    buf.push(((x * 7 + y * 13) & 0xff) as u8);
                }
            }
            strips.push(buf);
        }
        write_all_strips(p, &strips);
    });

    for row in [0u32, 3, 6] {
        let tif = TempPath::new("tif");
        let out_bin = TempPath::new("bin");
        fs::write(tif.path(), &stripped).unwrap();
        let bin = probe_bin();
        let out = Command::new(bin.path())
            .args([
                "read_strip",
                tif.path().to_str().unwrap(),
                &row.to_string(),
                "1",
                out_bin.path().to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        let c_pixels = read_u32_le_bin(out_bin.path());
        let mut pipe = open_mem_pipe(&stripped);
        let mut rust_pixels = vec![0xDEAD_BEEFu32; (w * rps) as usize];
        assert!(read_rgba_strip_ext(&mut pipe, row, &mut rust_pixels, true).unwrap());
        assert_eq!(rust_pixels, c_pixels, "strip row={row}");
    }

    // 2. Non-square 32x16 tiles (SEPARATE and CONTIG) across BOTLEFT / 5..=8 / TOPRIGHT
    for (orient, planar, tw, tl, iw, ih) in [
        (tags::ORIENTATION_TOPLEFT, tags::PLANARCONFIG_CONTIG, 16u32, 16u32, 21u32, 17u32),
        (tags::ORIENTATION_TOPRIGHT, tags::PLANARCONFIG_CONTIG, 16, 16, 21, 17),
        (tags::ORIENTATION_BOTLEFT, tags::PLANARCONFIG_CONTIG, 32, 16, 40, 20),
        (tags::ORIENTATION_LEFTTOP, tags::PLANARCONFIG_SEPARATE, 32, 16, 40, 20),
        (tags::ORIENTATION_RIGHTBOT, tags::PLANARCONFIG_CONTIG, 32, 16, 40, 20),
        (tags::ORIENTATION_LEFTBOT, tags::PLANARCONFIG_SEPARATE, 32, 16, 40, 20),
    ] {
        let tiled = build_tiff_bytes("wl", |p| {
            setup_tiled_base(
                p,
                iw,
                ih,
                tw,
                tl,
                8,
                3,
                tags::PHOTOMETRIC_RGB,
                planar,
            );
            p.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![orient]))
                .unwrap();
            let tiles_per_plane = iw.div_ceil(tw) * ih.div_ceil(tl);
            let mut tiles = Vec::new();
            if planar == tags::PLANARCONFIG_CONTIG {
                for t in 0..tiles_per_plane {
                    let mut buf = vec![0u8; (tw * tl * 3) as usize];
                    for (i, b) in buf.iter_mut().enumerate() {
                        *b = ((i * 17 + t as usize * 53 + 1) & 0xff) as u8;
                    }
                    tiles.push(buf);
                }
            } else {
                for plane in 0..3u32 {
                    for t in 0..tiles_per_plane {
                        let mut buf = vec![0u8; (tw * tl) as usize];
                        for (i, b) in buf.iter_mut().enumerate() {
                            *b = ((i * 11 + t as usize * 37 + plane as usize * 61) & 0xff) as u8;
                        }
                        tiles.push(buf);
                    }
                }
            }
            write_all_tiles(p, &tiles);
        });
        for (col, row) in [(0u32, 0u32), (tw, 0), (0, tl), (tw, tl)] {
            let tif = TempPath::new("tif");
            let out_bin = TempPath::new("bin");
            fs::write(tif.path(), &tiled).unwrap();
            let bin = probe_bin();
            let out = Command::new(bin.path())
                .args([
                    "read_tile",
                    tif.path().to_str().unwrap(),
                    &col.to_string(),
                    &row.to_string(),
                    "1",
                    out_bin.path().to_str().unwrap(),
                ])
                .output()
                .unwrap();
            assert!(out.status.success());
            let c_pixels = read_u32_le_bin(out_bin.path());
            let mut pipe = open_mem_pipe(&tiled);
            let mut rust_pixels = vec![0xDEAD_BEEFu32; (tw * tl) as usize];
            assert!(read_rgba_tile_ext(&mut pipe, col, row, &mut rust_pixels, true).unwrap());
            assert_eq!(rust_pixels, c_pixels, "tile orient={orient} planar={planar} ({col},{row})");
        }
    }

    // 3. Subwindows (CONTIG + SEPARATE, TOPLEFT/BOTLEFT/5..=8, oversized raster_h, negative offset Err)
    let stripped_sep = build_tiff_bytes("wl", |p| {
        setup_stripped_base(
            p,
            w,
            h,
            8,
            3,
            tags::PHOTOMETRIC_RGB,
            tags::PLANARCONFIG_SEPARATE,
            rps,
        );
        let mut strips = Vec::new();
        for plane in 0..3u32 {
            for sr in 0..3u32 {
                let r0 = sr * rps;
                let r1 = (r0 + rps).min(h);
                let mut buf = Vec::new();
                for y in r0..r1 {
                    for x in 0..w {
                        buf.push(((x * 13 + y * 29 + plane * 43) & 0xff) as u8);
                    }
                }
                strips.push(buf);
            }
        }
        write_all_strips(p, &strips);
    });
    for doc_bytes in [&stripped, &stripped_sep] {
        for req_o in [
            tags::ORIENTATION_TOPLEFT,
            tags::ORIENTATION_BOTLEFT,
            tags::ORIENTATION_RIGHTTOP,
            tags::ORIENTATION_LEFTBOT,
        ] {
            let tif = TempPath::new("tif");
            let out_bin = TempPath::new("bin");
            fs::write(tif.path(), doc_bytes).unwrap();
            let (col_off, row_off, rw, rh) = (3i32, 2i32, 6u32, 8u32);
            let bin = probe_bin();
            let out = Command::new(bin.path())
                .args([
                    "read_subwindow",
                    tif.path().to_str().unwrap(),
                    &col_off.to_string(),
                    &row_off.to_string(),
                    &rw.to_string(),
                    &rh.to_string(),
                    &req_o.to_string(),
                    out_bin.path().to_str().unwrap(),
                ])
                .output()
                .unwrap();
            assert!(out.status.success());
            let c_pixels = read_u32_le_bin(out_bin.path());
            let mut pipe = open_mem_pipe(doc_bytes);
            let mut img = RgbaImage::begin(&mut pipe, false).unwrap();
            img.set_col_offset(col_off);
            img.set_row_offset(row_off);
            img.set_req_orientation(Orientation::from_u16(req_o).unwrap());
            let mut rust_pixels = vec![0x1122_3344u32; (rw * rh) as usize];
            assert!(img.get(&mut pipe, &mut rust_pixels, rw, rh).unwrap());
            img.end(&mut pipe);
            assert_eq!(rust_pixels, c_pixels, "subwindow req_o={req_o}");
        }
    }

    // Negative / OOB col_offset & row_offset parity (both C and Rust return error/false)
    for (col_off, row_off) in [(-1i32, 0i32), (0, -1), (w as i32, 0), (0, h as i32)] {
        let tif = TempPath::new("tif");
        let out_bin = TempPath::new("bin");
        fs::write(tif.path(), &stripped).unwrap();
        let bin = probe_bin();
        let out = Command::new(bin.path())
            .args([
                "read_subwindow",
                tif.path().to_str().unwrap(),
                &col_off.to_string(),
                &row_off.to_string(),
                "4",
                "4",
                "1",
                out_bin.path().to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stdout).lines().any(|l| l == "RET=0"),
            "C must return RET=0 for ({col_off}, {row_off})"
        );
        let mut pipe = open_mem_pipe(&stripped);
        let mut img = RgbaImage::begin(&mut pipe, true).unwrap();
        img.set_col_offset(col_off);
        img.set_row_offset(row_off);
        let mut rp = vec![0u32; 16];
        assert!(img.get(&mut pipe, &mut rp, 4, 4).is_err());
        img.end(&mut pipe);
    }
}

#[test]
fn diff_validation_parity_with_libtiff() {
    let _probe = probe_bin();
    // 32-bit uint -> both reject
    let u32_tiff = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 32, 1, tags::PHOTOMETRIC_MINISBLACK, tags::PLANARCONFIG_CONTIG, 4);
        let buf = vec![0u8; 4 * 4 * 4];
        write_all_strips(p, &[buf]);
    });
    assert!(!run_c_check(&u32_tiff).0);
    assert!(rgba_image_ok(&open_mem_pipe(&u32_tiff)).is_err());

    // IEEEFP 16-bit -> both reject in standard LibTiff mode
    let fp_tiff = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 16, 1, tags::PHOTOMETRIC_MINISBLACK, tags::PLANARCONFIG_CONTIG, 4);
        p.set_field(tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![tags::SAMPLEFORMAT_IEEEFP]))
            .unwrap();
        write_all_strips(p, &[vec![0u8; 4 * 4 * 2]]);
    });
    assert!(!run_c_check(&fp_tiff).0);
    assert!(rgba_image_ok(&open_mem_pipe(&fp_tiff)).is_err());

    // ICCLAB, MASK, CFA -> both reject
    for photo in [tags::PHOTOMETRIC_ICCLAB, tags::PHOTOMETRIC_ITULAB, tags::PHOTOMETRIC_MASK, tags::PHOTOMETRIC_CFA] {
        let bytes = build_tiff_bytes("wl", |p| {
            setup_stripped_base(p, 4, 4, 8, 3, photo, tags::PLANARCONFIG_CONTIG, 4);
            write_all_strips(p, &[vec![0u8; 4 * 4 * 3]]);
        });
        assert!(!run_c_check(&bytes).0);
        assert!(rgba_image_ok(&open_mem_pipe(&bytes)).is_err());
    }

    // All 6 Begin rejections:
    // 1. 16-bit Palette (with ColorMap)
    let pal16 = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 16, 1, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_CONTIG, 4);
        let cmap = vec![0u16; 65536 * 3];
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap))
            .unwrap();
        write_all_strips(p, &[vec![0u8; 4 * 4 * 2]]);
    });
    // 2. Separate Palette (spp=2 so planarconfig != single-plane contig coercion)
    let pal_sep = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 8, 2, tags::PHOTOMETRIC_PALETTE, tags::PLANARCONFIG_SEPARATE, 4);
        let cmap = vec![0u16; 256 * 3];
        p.set_field(tags::TIFFTAG_COLORMAP, TagValue::Short(cmap))
            .unwrap();
        write_all_strips(p, &[vec![0u8; 16], vec![0u8; 16]]);
    });
    // 3. 16-bit CMYK
    let cmyk16 = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 16, 4, tags::PHOTOMETRIC_SEPARATED, tags::PLANARCONFIG_CONTIG, 4);
        write_all_strips(p, &[vec![0u8; 4 * 4 * 4 * 2]]);
    });
    // 4. Separate CIELab
    let lab_sep = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 8, 3, tags::PHOTOMETRIC_CIELAB, tags::PLANARCONFIG_SEPARATE, 4);
        write_all_strips(p, &[vec![0u8; 16], vec![0u8; 16], vec![0u8; 16]]);
    });
    // 5. Separate subsampled YCbCr [2, 2]
    let ycbcr_sep_sub = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 4, 4, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_SEPARATE, 4);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        write_all_strips(p, &[vec![128u8; 16], vec![128u8; 4], vec![128u8; 4]]);
    });
    // 6. YCbCr [1, 4]
    let ycbcr_14 = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, 8, 8, 8, 3, tags::PHOTOMETRIC_YCBCR, tags::PLANARCONFIG_CONTIG, 8);
        p.set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 4]))
            .unwrap();
        p.write_raw_strip(0, &[128u8; 8 * 2 * 6]).unwrap();
    });
    for (idx, doc) in [pal16, pal_sep, cmyk16, lab_sep, ycbcr_sep_sub, ycbcr_14]
        .into_iter()
        .enumerate()
    {
        assert!(!run_c_check(&doc).1, "Begin parity case {idx} must fail in C");
        assert!(
            RgbaImage::begin(&mut open_mem_pipe(&doc), false).is_err(),
            "Begin parity case {idx} must fail in Rust"
        );
    }
}

#[test]
fn diff_stop_on_error_corrupt_strip() {
    let _probe = probe_bin();
    // Build a 3-strip LZW TIFF and corrupt strip 1 payload cleanly.
    let (w, h, rps) = (8u32, 6u32, 2u32);
    let mut bytes = build_tiff_bytes("wl", |p| {
        setup_stripped_base(p, w, h, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG, rps);
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_LZW]))
            .unwrap();
        p.set_field(
            tags::TIFFTAG_ORIENTATION,
            TagValue::Short(vec![tags::ORIENTATION_TOPRIGHT]),
        )
        .unwrap();
        for s in 0..3u32 {
            let mut buf = Vec::new();
            for y in 0..rps {
                for x in 0..w {
                    buf.push(((x * 23 + s * 41 + y * 13) & 0xff) as u8);
                    buf.push(((x * 11 + s * 7 + y * 29) & 0xff) as u8);
                    buf.push(((x * 3 + s * 59 + y * 17) & 0xff) as u8);
                }
            }
            p.write_encoded_strip(s, &buf).unwrap();
        }
    });

    // Read strip 1 offset & byte count using TiffPipeline, then corrupt bytes in strip 1 inside `bytes`.
    let (off1, cnt1) = {
        let pipe = open_mem_pipe(&bytes);
        let offs = pipe.get_field(tags::TIFFTAG_STRIPOFFSETS).unwrap();
        let cnts = pipe.get_field(tags::TIFFTAG_STRIPBYTECOUNTS).unwrap();
        let o = match offs.as_ref() {
            TagValue::Long(v) => v[1] as usize,
            _ => panic!("expected Long StripOffsets"),
        };
        let c = match cnts.as_ref() {
            TagValue::Long(v) => v[1] as usize,
            _ => panic!("expected Long StripByteCounts"),
        };
        (o, c)
    };
    assert!(cnt1 >= 4);
    for b in &mut bytes[off1..off1 + cnt1] {
        *b = 0xff;
    }

    // stop_on_error = true must return Err in Rust and 0 in C.
    let (c_stop_ret, _) = c_read_oriented(&bytes, 0, true);
    assert!(!c_stop_ret);
    let mut pipe_stop = open_mem_pipe(&bytes);
    let mut r_stop = vec![0u32; (w * h) as usize];
    assert!(read_rgba_image(&mut pipe_stop, w, h, &mut r_stop, true).is_err());

    // stop_on_error = false returns true (1) matching upstream, sets had_nonfatal_error(),
    // flips intact strips horizontally, and overwrites failed strip instead of leaving sentinel.
    let (c_cont_ret, c_cont) = c_read_oriented(&bytes, 0, false);
    assert!(c_cont_ret);
    let mut pipe_cont = open_mem_pipe(&bytes);
    let mut img_cont = RgbaImage::begin(&mut pipe_cont, false).unwrap();
    let mut r_cont = vec![0xDEAD_0001u32; (w * h) as usize];
    let r_ret = img_cont.get(&mut pipe_cont, &mut r_cont, w, h).unwrap();
    assert_eq!(r_ret, c_cont_ret);
    assert!(img_cont.had_nonfatal_error());
    img_cont.end(&mut pipe_cont);
    // Strip 2 -> BOTLEFT rows 0..2; Strip 0 -> BOTLEFT rows 4..6 (both horizontally flipped)
    assert_eq!(r_cont[0..(2 * w as usize)], c_cont[0..(2 * w as usize)]);
    assert_eq!(
        r_cont[(4 * w as usize)..(6 * w as usize)],
        c_cont[(4 * w as usize)..(6 * w as usize)]
    );
    assert!(!r_cont.contains(&0xDEAD_0001u32));
}

#[test]
fn diff_tiled_separate_and_corrupt_tile_stop_on_error() {
    let _probe = probe_bin();
    let (w, h, tw, tl) = (20u32, 18u32, 16u32, 16u32);
    // 1. Tiled separate RGB + unassociated alpha
    let tiled_sep = build_tiff_bytes("wl", |p| {
        setup_tiled_base(p, w, h, tw, tl, 8, 4, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_SEPARATE);
        p.set_field(
            tags::TIFFTAG_EXTRASAMPLES,
            TagValue::Short(vec![tags::EXTRASAMPLE_UNASSALPHA]),
        )
        .unwrap();
        let mut tiles = Vec::new();
        for plane in 0..4u32 {
            for ty in 0..2u32 {
                for tx in 0..2u32 {
                    let mut buf = Vec::with_capacity((tw * tl) as usize);
                    for r in 0..tl {
                        for c in 0..tw {
                            buf.push(((tx * 7 + ty * 13 + r * 3 + c * 5 + plane * 41) & 0xff) as u8);
                        }
                    }
                    tiles.push(buf);
                }
            }
        }
        write_all_tiles(p, &tiles);
    });
    assert_rust_eq_c_full(&tiled_sep, w, h, "tiled separate RGBA");

    // 2. Corrupt tile 1 in LZW tiled contig -> verify stop_on_error=true/false
    let mut lzw_tiled = build_tiff_bytes("wl", |p| {
        setup_tiled_base(p, w, h, tw, tl, 8, 3, tags::PHOTOMETRIC_RGB, tags::PLANARCONFIG_CONTIG);
        p.set_field(tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![tags::COMPRESSION_LZW]))
            .unwrap();
        for t in 0..4u32 {
            let mut buf = vec![0u8; (tw * tl * 3) as usize];
            for (i, b) in buf.iter_mut().enumerate() {
                *b = ((i * 19 + t as usize * 37) & 0xff) as u8;
            }
            p.write_encoded_tile(t, &buf).unwrap();
        }
    });
    let (off1, cnt1) = {
        let pipe = open_mem_pipe(&lzw_tiled);
        let offs = pipe.get_field(tags::TIFFTAG_TILEOFFSETS).unwrap();
        let cnts = pipe.get_field(tags::TIFFTAG_TILEBYTECOUNTS).unwrap();
        let o = match offs.as_ref() {
            TagValue::Long(v) => v[1] as usize,
            _ => panic!("expected Long TileOffsets"),
        };
        let c = match cnts.as_ref() {
            TagValue::Long(v) => v[1] as usize,
            _ => panic!("expected Long TileByteCounts"),
        };
        (o, c)
    };
    for b in &mut lzw_tiled[off1..off1 + cnt1] {
        *b = 0xff;
    }

    assert!(!c_read_oriented(&lzw_tiled, 0, true).0);
    let mut r_stop = vec![0u32; (w * h) as usize];
    assert!(read_rgba_image(&mut open_mem_pipe(&lzw_tiled), w, h, &mut r_stop, true).is_err());

    let (c_cont_ret, c_cont) = c_read_oriented(&lzw_tiled, 0, false);
    assert!(c_cont_ret);
    let mut pipe_cont = open_mem_pipe(&lzw_tiled);
    let mut img_cont = RgbaImage::begin(&mut pipe_cont, false).unwrap();
    let mut r_cont = vec![0xDEAD_0001u32; (w * h) as usize];
    let r_ret = img_cont.get(&mut pipe_cont, &mut r_cont, w, h).unwrap();
    assert_eq!(r_ret, c_cont_ret);
    assert!(img_cont.had_nonfatal_error());
    img_cont.end(&mut pipe_cont);
    // Bottom two visual rows (tiles 2 & 3) and intact left tile 0 (cols 0..16, rows 2..18 in BOTLEFT) match C.
    assert_eq!(r_cont[0..(2 * w as usize)], c_cont[0..(2 * w as usize)]);
    for row in 2..h as usize {
        let row_base = row * w as usize;
        assert_eq!(
            r_cont[row_base..row_base + tw as usize],
            c_cont[row_base..row_base + tw as usize],
            "intact tile 0 row={row}"
        );
    }
    assert!(!r_cont.contains(&0xDEAD_0001u32));
}
