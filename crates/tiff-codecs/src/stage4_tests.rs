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

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tiff_core::alloc::OpenOptions;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_DEFLATE, COMPRESSION_JBIG, COMPRESSION_JPEG,
    COMPRESSION_LERC, COMPRESSION_LZMA, COMPRESSION_LZW, COMPRESSION_NONE, COMPRESSION_OJPEG,
    COMPRESSION_WEBP, COMPRESSION_ZSTD, DEFLATE_SUBCODEC_LIBDEFLATE, DEFLATE_SUBCODEC_ZLIB,
    EXTRASAMPLE_UNASSALPHA, JPEGCOLORMODE_RAW, JPEGCOLORMODE_RGB, JPEGPROC_BASELINE,
    JPEGTABLESMODE_HUFF, JPEGTABLESMODE_QUANT, LERC_ADD_COMPRESSION_DEFLATE,
    LERC_ADD_COMPRESSION_NONE, LERC_ADD_COMPRESSION_ZSTD, LERC_VERSION_2_4, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG,
    PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL, PREDICTOR_NONE,
    SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_COMPRESSION, TIFFTAG_DEFLATE_SUBCODEC, TIFFTAG_EXTRASAMPLES, TIFFTAG_IMAGELENGTH,
    TIFFTAG_IMAGEWIDTH, TIFFTAG_JPEGACTABLES, TIFFTAG_JPEGCOLORMODE, TIFFTAG_JPEGDCTABLES,
    TIFFTAG_JPEGIFBYTECOUNT, TIFFTAG_JPEGIFOFFSET, TIFFTAG_JPEGPROC, TIFFTAG_JPEGQTABLES,
    TIFFTAG_JPEGQUALITY, TIFFTAG_JPEGRESTARTINTERVAL, TIFFTAG_JPEGTABLES, TIFFTAG_JPEGTABLESMODE,
    TIFFTAG_LERC_ADD_COMPRESSION, TIFFTAG_LERC_MAXZERROR, TIFFTAG_LERC_PARAMETERS,
    TIFFTAG_LERC_VERSION, TIFFTAG_LZMAPRESET, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG,
    TIFFTAG_PREDICTOR, TIFFTAG_REFERENCEBLACKWHITE, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT,
    TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SOFTWARE, TIFFTAG_TILELENGTH, TIFFTAG_TILEWIDTH,
    TIFFTAG_WEBP_LEVEL, TIFFTAG_WEBP_LOSSLESS, TIFFTAG_WEBP_LOSSLESS_EXACT,
    TIFFTAG_YCBCRSUBSAMPLING, TIFFTAG_ZIPQUALITY, TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler, TiffIo};
use tiff_io::tag_value::TagValue;

use crate::codec::CompressionBombGuard;
use crate::jpeg_codec::{
    jpeg_bridge_decode, jpeg_bridge_encode_image, ycbcr_packed_layout, JPEG_DECODE_MODE_NATIVE,
    JPEG_DECODE_MODE_RAW_YCBCR, JPEG_ENC_MODE_GRAY, JPEG_ENC_MODE_YCBCR_FROM_RGB,
};
use crate::pipeline::TiffPipeline;
use crate::registry::CodecRegistry;

static S4_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = S4_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "libtiff_rs_stage4_{prefix}_{}_{}",
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&dir).expect("create stage4 temp dir");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct SharedIo {
    buf: Arc<Mutex<Vec<u8>>>,
    writable: bool,
}

impl SharedIo {
    fn new_rw() -> (Self, Arc<Mutex<Vec<u8>>>) {
        let buf = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                buf: Arc::clone(&buf),
                writable: true,
            },
            buf,
        )
    }

    fn read_only(buf: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            buf,
            writable: false,
        }
    }
}

impl TiffIo for SharedIo {
    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> TiffResult<usize> {
        let data = self.buf.lock().expect("shared io lock");
        let off = usize::try_from(offset).unwrap_or(usize::MAX);
        if off >= data.len() {
            return Ok(0);
        }
        let avail = (data.len() - off).min(dst.len());
        dst[..avail].copy_from_slice(&data[off..off + avail]);
        Ok(avail)
    }

    fn write_at(&mut self, offset: u64, src: &[u8]) -> TiffResult<usize> {
        if !self.writable {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: "read-only SharedIo".into(),
            });
        }
        let mut data = self.buf.lock().expect("shared io lock");
        let off = usize::try_from(offset).map_err(|_| TiffError::integer_overflow("SharedIo"))?;
        let end = off
            .checked_add(src.len())
            .ok_or_else(|| TiffError::integer_overflow("SharedIo"))?;
        if end > data.len() {
            data.resize(end, 0);
        }
        data[off..end].copy_from_slice(src);
        Ok(src.len())
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.buf.lock().expect("shared io lock").len() as u64)
    }

    fn flush(&mut self) -> TiffResult<()> {
        Ok(())
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.size()
    }
}

#[allow(clippy::too_many_arguments)]
fn configure_stripped(
    pipe: &mut TiffPipeline,
    w: u32,
    h: u32,
    bps: u16,
    spp: u16,
    photo: u16,
    sf: u16,
    comp: u16,
    rps: u32,
) {
    pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w])).unwrap();
    pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h])).unwrap();
    pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]))
        .unwrap();
    pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
        .unwrap();
    pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![photo]))
        .unwrap();
    pipe.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf]))
        .unwrap();
    pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
        .unwrap();
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![comp]))
        .unwrap();
    pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![rps]))
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn configure_tiled(
    pipe: &mut TiffPipeline,
    w: u32,
    h: u32,
    tw: u32,
    tl: u32,
    bps: u16,
    spp: u16,
    photo: u16,
    comp: u16,
) {
    pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w])).unwrap();
    pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h])).unwrap();
    pipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![tw])).unwrap();
    pipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![tl])).unwrap();
    pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]))
        .unwrap();
    pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
        .unwrap();
    pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![photo]))
        .unwrap();
    pipe.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_UINT]))
        .unwrap();
    pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
        .unwrap();
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![comp]))
        .unwrap();
}

fn gen_rgb_gradient(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for y in 0..h {
        for x in 0..w {
            // Smooth triangle gradients without wrap-around discontinuities for realistic lossy codecs.
            let r = 16 + (((x * 5 + y * 3) % 220) as u8);
            let g = 24 + (((x * 3 + y * 5) % 210) as u8);
            let b = 32 + ((((w - 1 - x) * 4 + y * 4) % 200) as u8);
            out.push(r.min(240));
            out.push(g.min(240));
            out.push(b.min(240));
        }
    }
    out
}

fn gen_rgba_gradient(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for y in 0..h {
        for x in 0..w {
            out.push(((x * 9 + y * 3) & 0xFF) as u8);
            out.push(((x * 5 + y * 7) & 0xFF) as u8);
            out.push((((x * 11) ^ (y * 13)) & 0xFF) as u8);
            out.push(if (x + y) % 5 == 0 { 0 } else { 255 });
        }
    }
    out
}

fn gen_u16_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 3 * 2);
    for i in 0..(w as usize * h as usize * 3) {
        let v = ((i * 257 + 19) & 0xFFFF) as u16;
        out.extend_from_slice(&v.to_ne_bytes());
    }
    out
}

fn gen_f32_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 3 * 4);
    for y in 0..h {
        for x in 0..w {
            let fx = (x as f32) * 0.25 + 1.0;
            let fy = (y as f32) * 0.5 + 0.25;
            out.extend_from_slice(&(fx + fy).to_ne_bytes());
            out.extend_from_slice(&(fx * 1.5 - fy * 0.25).to_ne_bytes());
            out.extend_from_slice(&(fy * 2.0 + 3.125).to_ne_bytes());
        }
    }
    out
}

fn gen_f64_gray(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w as usize) * (h as usize) * 8);
    for i in 0..(w as usize * h as usize) {
        let v = (i as f64) * 0.125 - 4.5;
        out.extend_from_slice(&v.to_ne_bytes());
    }
    out
}

fn read_strips_concat(pipe: &mut TiffPipeline) -> Vec<u8> {
    let n = pipe.number_of_strips().unwrap();
    let max_sz = pipe.strip_size64().unwrap() as usize;
    let mut all = Vec::new();
    for s in 0..n {
        let mut buf = vec![0_u8; max_sz];
        let got = pipe.read_encoded_strip(s, &mut buf).unwrap();
        all.extend_from_slice(&buf[..got]);
    }
    all
}

fn write_all_strips(pipe: &mut TiffPipeline, pixels: &[u8]) {
    let n = pipe.number_of_strips().unwrap();
    let ssz = pipe.strip_size64().unwrap() as usize;
    for s in 0..n {
        let start = (s as usize) * ssz;
        let end = (start + ssz).min(pixels.len());
        pipe.write_encoded_strip(s, &pixels[start..end]).unwrap();
    }
}

fn assert_rmse_bounded(a: &[u8], b: &[u8], max_rmse: f64, label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: buffer size mismatch");
    let mse: f64 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| {
            let d = f64::from(x) - f64::from(y);
            d * d
        })
        .sum::<f64>()
        / (a.len().max(1) as f64);
    let rmse = mse.sqrt();
    assert!(rmse <= max_rmse, "{label}: rmse {rmse:.3} > {max_rmse}");
}

struct JpegParts {
    q_tables: Vec<Vec<u8>>,
    dc_tables: Vec<Vec<u8>>,
    ac_tables: Vec<Vec<u8>>,
    ecs: Vec<u8>,
}

fn split_jpeg_tables_and_ecs(jpeg: &[u8]) -> JpegParts {
    assert!(jpeg.len() >= 4 && jpeg[0] == 0xFF && jpeg[1] == 0xD8);
    let mut q_tables = Vec::new();
    let mut dc_tables = Vec::new();
    let mut ac_tables = Vec::new();
    let mut ecs = Vec::new();
    let mut i = 2_usize;
    while i + 1 < jpeg.len() {
        while i < jpeg.len() && jpeg[i] != 0xFF {
            i += 1;
        }
        while i + 1 < jpeg.len() && jpeg[i + 1] == 0xFF {
            i += 1;
        }
        let m = jpeg[i + 1];
        if m == 0xD9 {
            break;
        }
        let seg_len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        let body = &jpeg[i + 4..i + 2 + seg_len];
        match m {
            0xDB => {
                let mut pos = 0;
                while pos < body.len() {
                    let info = body[pos];
                    let data_sz = if (info >> 4) == 0 { 64 } else { 128 };
                    q_tables.push(body[pos + 1..pos + 1 + data_sz].to_vec());
                    pos += 1 + data_sz;
                }
            }
            0xC4 => {
                let mut pos = 0;
                while pos + 17 <= body.len() {
                    let info = body[pos];
                    let cnt: usize = body[pos + 1..pos + 17].iter().map(|&b| usize::from(b)).sum();
                    let next = pos + 17 + cnt;
                    if (info >> 4) == 0 {
                        dc_tables.push(body[pos + 1..next].to_vec());
                    } else {
                        ac_tables.push(body[pos + 1..next].to_vec());
                    }
                    pos = next;
                }
            }
            0xDA => {
                let start = i + 2 + seg_len;
                let end = jpeg.len().saturating_sub(2);
                ecs = jpeg[start..end].to_vec();
                break;
            }
            _ => {}
        }
        i += 2 + seg_len;
    }
    JpegParts {
        q_tables,
        dc_tables,
        ac_tables,
        ecs,
    }
}

fn open_pipeline_with_bytes(bytes: Vec<u8>) -> TiffPipeline {
    TiffPipeline::open(Box::new(MemoryIo::read_only(bytes, "mem")), "r").unwrap()
}

fn run_tiffinfo_args(args: &[&str], path: &std::path::Path) -> String {
    let out = Command::new("/usr/bin/tiffinfo")
        .args(args)
        .arg(path)
        .output()
        .expect("run tiffinfo");
    assert!(
        out.status.success(),
        "tiffinfo {:?} failed on {}: {}",
        args,
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_tiffinfo(path: &std::path::Path) -> String {
    run_tiffinfo_args(&[], path)
}

fn parse_tiffinfo_strip0_hex(output: &str) -> Vec<u8> {
    let mut in_strip0 = false;
    let mut bytes = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed == "Strip 0:" {
            in_strip0 = true;
            continue;
        }
        if !in_strip0 {
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.ends_with(':') || trimmed.starts_with("===") {
            break;
        }
        for tok in trimmed.split_whitespace() {
            let b = u8::from_str_radix(tok, 16)
                .unwrap_or_else(|e| panic!("invalid tiffinfo -d hex token {tok:?}: {e}"));
            bytes.push(b);
        }
    }
    assert!(!bytes.is_empty(), "tiffinfo -d missing Strip 0 hex data:\n{output}");
    bytes
}

fn run_tiffcp(args: &[&str], src: &std::path::Path, dst: &std::path::Path) {
    let out = Command::new("/usr/bin/tiffcp")
        .args(args)
        .arg(src)
        .arg(dst)
        .output()
        .expect("run tiffcp");
    assert!(
        out.status.success(),
        "tiffcp {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_stage4_pipeline_deflate_zstd_lzma_strips_tiles_scanlines_predictors() {
    let (w, h) = (32_u32, 24_u32);
    let rgb = gen_rgb_gradient(w, h);
    let u16_rgb = gen_u16_rgb(w, h);
    let f32_rgb = gen_f32_rgb(w, h);
    let f64_gray = gen_f64_gray(w, h);

    for (scheme, extra_tag, extra_val) in [
        (COMPRESSION_ADOBE_DEFLATE, TIFFTAG_ZIPQUALITY, 6_i32),
        (COMPRESSION_DEFLATE, TIFFTAG_DEFLATE_SUBCODEC, DEFLATE_SUBCODEC_ZLIB),
        (COMPRESSION_ADOBE_DEFLATE, TIFFTAG_DEFLATE_SUBCODEC, DEFLATE_SUBCODEC_LIBDEFLATE),
        (COMPRESSION_ZSTD, TIFFTAG_ZSTD_LEVEL, 3_i32),
        (COMPRESSION_LZMA, TIFFTAG_LZMAPRESET, 1_i32),
    ] {
        for mode in ["wl", "wb"] {
            // Predictor 1 & 2 on 8-bit RGB strips + scanlines
            for pred in [PREDICTOR_NONE, PREDICTOR_HORIZONTAL] {
                let (io, buf) = SharedIo::new_rw();
                let mut pipe = TiffPipeline::create(Box::new(io), mode).unwrap();
                configure_stripped(&mut pipe, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, scheme, 8);
                pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![pred]))
                    .unwrap();
                pipe.set_field(extra_tag, TagValue::SLong(vec![extra_val]))
                    .unwrap();
                for row in 0..h {
                    let s = (row as usize) * (w as usize) * 3;
                    pipe.write_scanline(row, 0, &rgb[s..s + (w as usize) * 3])
                        .unwrap();
                }
                pipe.write_directory().unwrap();

                // Second IFD: 16-bit horizontal predictor tiles
                configure_tiled(&mut pipe, w, h, 16, 16, 16, 3, PHOTOMETRIC_RGB, scheme);
                pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
                    .unwrap();
                pipe.set_field(extra_tag, TagValue::SLong(vec![extra_val]))
                    .unwrap();
                let tsz = pipe.tile_size64().unwrap() as usize;
                let ntiles = pipe.number_of_tiles().unwrap();
                let tile_row_bytes = 16 * 3 * 2;
                for ty in 0..2 {
                    for tx in 0..2 {
                        let mut tile = vec![0_u8; tsz];
                        for ry in 0..16_usize {
                            let iy = ty * 16 + ry;
                            if iy < h as usize {
                                let src_off = (iy * (w as usize) + tx * 16) * 3 * 2;
                                let dst_off = ry * tile_row_bytes;
                                tile[dst_off..dst_off + tile_row_bytes]
                                    .copy_from_slice(&u16_rgb[src_off..src_off + tile_row_bytes]);
                            }
                        }
                        pipe.write_encoded_tile((ty * 2 + tx) as u32, &tile).unwrap();
                    }
                }
                pipe.write_directory().unwrap();
                drop(pipe);

                let mut rpipe = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf))), "r").unwrap();
                assert_eq!(read_strips_concat(&mut rpipe), rgb);
                for row in 0..h {
                    let mut row_buf = vec![0_u8; (w as usize) * 3];
                    rpipe.read_scanline(row, 0, &mut row_buf).unwrap();
                    let s = (row as usize) * (w as usize) * 3;
                    assert_eq!(&row_buf, &rgb[s..s + (w as usize) * 3]);
                }

                assert!(rpipe.read_directory().unwrap());
                assert_eq!(rpipe.number_of_tiles().unwrap(), ntiles);
                let mut tbuf = vec![0_u8; tsz];
                rpipe.read_encoded_tile(0, &mut tbuf).unwrap();
                for ry in 0..16_usize {
                    let src_off = ry * (w as usize) * 3 * 2;
                    let tile_off = ry * tile_row_bytes;
                    assert_eq!(
                        &tbuf[tile_off..tile_off + tile_row_bytes],
                        &u16_rgb[src_off..src_off + tile_row_bytes]
                    );
                }

                // Predictor 3 on f32 RGB + f64 grayscale strips
                for (bps, spp, data) in [(32_u16, 3_u16, &f32_rgb), (64_u16, 1_u16, &f64_gray)] {
                    let photo = if spp == 3 {
                        PHOTOMETRIC_RGB
                    } else {
                        PHOTOMETRIC_MINISBLACK
                    };
                    let (io3, buf3) = SharedIo::new_rw();
                    let mut p3 = TiffPipeline::create(Box::new(io3), mode).unwrap();
                    configure_stripped(&mut p3, w, h, bps, spp, photo, SAMPLEFORMAT_IEEEFP, scheme, 12);
                    p3.set_field(
                        TIFFTAG_PREDICTOR,
                        TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]),
                    )
                    .unwrap();
                    write_all_strips(&mut p3, data);
                    p3.flush().unwrap();

                    let mut r3 = TiffPipeline::open(Box::new(SharedIo::read_only(buf3)), "r").unwrap();
                    assert_eq!(&read_strips_concat(&mut r3), data);
                }
            }
        }
    }
}

#[test]
fn test_stage4_pipeline_jpeg_tables_ycbcr_separate_and_tag_ordering() {
    let (w, h) = (32_u32, 32_u32);
    let rgb = gen_rgb_gradient(w, h);
    let gray: Vec<u8> = (0..(w * h)).map(|i| (16 + ((i * 5) % 220)) as u8).collect();

    // 1. Grayscale & RGB strips/tiles/scanlines across II & MM + JPEGTables persisted
    for mode in ["wl", "wb"] {
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), mode).unwrap();
        configure_stripped(&mut pipe, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
        pipe.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![92]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_JPEGTABLESMODE,
            TagValue::SLong(vec![JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF]),
        )
        .unwrap();
        write_all_strips(&mut pipe, &rgb);
        pipe.checkpoint_directory().unwrap();
        assert!(pipe.doc().current_dir().get_field(TIFFTAG_JPEGTABLES).is_some());
        pipe.rewrite_directory().unwrap();
        pipe.write_directory().unwrap();

        let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf))), "r").unwrap();
        assert!(rp.get_field(TIFFTAG_JPEGTABLES).is_some());
        let decoded = read_strips_concat(&mut rp);
        assert_rmse_bounded(&rgb, &decoded, 12.0, "JPEG RGB strips");

        // Second check: grayscale scanline write + read
        let (gio, gbuf) = SharedIo::new_rw();
        let mut gpipe = TiffPipeline::create(Box::new(gio), mode).unwrap();
        configure_stripped(&mut gpipe, w, h, 8, 1, PHOTOMETRIC_MINISBLACK, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
        for row in 0..h {
            let s = (row * w) as usize;
            gpipe.write_scanline(row, 0, &gray[s..s + w as usize]).unwrap();
        }
        gpipe.write_directory().unwrap();
        let mut gr = TiffPipeline::open(Box::new(SharedIo::read_only(gbuf)), "r").unwrap();
        let mut gdec = vec![0_u8; gray.len()];
        for row in 0..h {
            let s = (row * w) as usize;
            gr.read_scanline(row, 0, &mut gdec[s..s + w as usize]).unwrap();
        }
        assert_rmse_bounded(&gray, &gdec, 14.0, "JPEG gray scanlines");
    }

    // 2. YCbCr upsampled (JPEGCOLORMODE_RGB) vs RAW (JPEGCOLORMODE_RAW [2,2]) + strip_size64/tile_size64 fix
    {
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
        configure_stripped(&mut pipe, 32, 32, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
        pipe.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        pipe.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 1]))
            .unwrap();
        pipe.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![90]))
            .unwrap();
        assert_eq!(pipe.strip_size64().unwrap(), 32 * 16 * 3);
        write_all_strips(&mut pipe, &rgb);
        pipe.write_directory().unwrap();

        let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf))), "r").unwrap();
        rp.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        let dec_up = read_strips_concat(&mut rp);
        assert_rmse_bounded(&rgb, &dec_up, 14.0, "JPEG YCbCr upsampled");

        // Re-open in JPEGCOLORMODE_RAW (`[2, 1]`): strip_size64 == ycbcr_packed_layout expected bytes!
        let mut r_raw = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        r_raw
            .set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RAW]))
            .unwrap();
        let (_, expected_raw_strip) = ycbcr_packed_layout(COMPRESSION_JPEG, 32, 16, [2, 1]).unwrap();
        assert_eq!(r_raw.strip_size64().unwrap(), expected_raw_strip as u64);
        let raw_dec = read_strips_concat(&mut r_raw);
        assert_eq!(raw_dec.len(), expected_raw_strip * 2);
    }

    // Vertically subsampled [2, 2] packed YCbCr strip_size64 & tile_size64 on odd row count (rows=3, width=30)
    {
        let (io, buf) = SharedIo::new_rw();
        let mut p_sub = TiffPipeline::create(Box::new(io), "wl").unwrap();
        let (_, exp5) = ycbcr_packed_layout(COMPRESSION_JPEG, 32, 5, [2, 2]).unwrap();
        let (rb5, _) = ycbcr_packed_layout(COMPRESSION_JPEG, 32, 5, [2, 2]).unwrap();
        assert_ne!(rb5 * 5, exp5 as u64);
        configure_stripped(&mut p_sub, 32, 16, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 5);
        p_sub.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        assert_eq!(p_sub.strip_size64().unwrap(), exp5 as u64);

        // Tiled [2, 2] JPEG YCbCr RAW round-trip
        let (tio, tbuf) = SharedIo::new_rw();
        let mut pt = TiffPipeline::create(Box::new(tio), "wl").unwrap();
        configure_tiled(&mut pt, 32, 32, 16, 16, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_JPEG);
        pt.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
            .unwrap();
        pt.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RAW]))
            .unwrap();
        let (_, exp_tile) = ycbcr_packed_layout(COMPRESSION_JPEG, 16, 16, [2, 2]).unwrap();
        assert_eq!(pt.tile_size64().unwrap(), exp_tile as u64);
        let raw_tile_data = vec![128_u8; exp_tile];
        for t in 0..4 {
            pt.write_encoded_tile(t, &raw_tile_data).unwrap();
        }
        pt.write_directory().unwrap();

        let mut rt = TiffPipeline::open(Box::new(SharedIo::read_only(tbuf)), "r").unwrap();
        assert_eq!(rt.tile_size64().unwrap(), exp_tile as u64);
        for t in 0..4 {
            let mut out_t = vec![0_u8; exp_tile];
            assert_eq!(rt.read_encoded_tile(t, &mut out_t).unwrap(), exp_tile);
            assert_rmse_bounded(&raw_tile_data, &out_t, 2.0, "tiled JPEG RAW");
            let max_diff = raw_tile_data
                .iter()
                .zip(out_t.iter())
                .map(|(&a, &b)| a.abs_diff(b))
                .max()
                .unwrap_or(0);
            assert!(max_diff <= 4, "tiled JPEG RAW tile {t} max_diff={max_diff}");
        }
        let _ = buf;
    }

    // 3. PLANARCONFIG_SEPARATE JPEG strips
    {
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
            .unwrap();
        pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
            .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16]))
            .unwrap();
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG]))
            .unwrap();
        let plane: Vec<u8> = (0..256).map(|i| ((i * 5) & 0xFF) as u8).collect();
        for s in 0..3 {
            pipe.write_encoded_strip(s, &plane).unwrap();
        }
        pipe.write_directory().unwrap();

        let mut rpipe = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        for s in 0..3 {
            let mut got = vec![0_u8; 256];
            assert_eq!(rpipe.read_encoded_strip(s, &mut got).unwrap(), 256);
            assert_rmse_bounded(&plane, &got, 8.0, "JPEG separate plane");
        }
    }

    // 4. Tag order & sync fixes:
    // (a) Photometric & YCbCrSubSampling set BEFORE Compression -> default_strip_size / default_tile_size match AFTER!
    let mut p_before = TiffPipeline::create(Box::new(MemoryIo::new("b")), "wl").unwrap();
    p_before.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![48])).unwrap();
    p_before.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![48])).unwrap();
    p_before.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
    p_before.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR])).unwrap();
    p_before.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 1])).unwrap();
    p_before.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG])).unwrap();
    // Pseudo-tag BEFORE BitsPerSample must not overwrite BitsPerSample!
    p_before.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![88])).unwrap();
    p_before.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RAW])).unwrap();
    p_before.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    assert_eq!(p_before.get_field(TIFFTAG_BITSPERSAMPLE).unwrap().as_u16(), Some(8));
    // [2, 1] YCbCr has MCU 16x8 -> default_strip_size(1) rounds to 8 (16 after unset).
    // Note: generic TIFF tile geometry aligns tiles to 16 first, so test [4, 2] (32x16 MCU)
    // for default_tile_size below.
    assert_eq!(p_before.default_strip_size(1).unwrap(), 8);
    assert_eq!(p_before.default_tile_size(17, 1).unwrap(), (32, 16));

    let mut p_after = TiffPipeline::create(Box::new(MemoryIo::new("a")), "wl").unwrap();
    p_after.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![48])).unwrap();
    p_after.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![48])).unwrap();
    p_after.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG])).unwrap();
    p_after.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
    p_after.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR])).unwrap();
    p_after.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 1])).unwrap();
    p_after.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    assert_eq!(p_after.default_strip_size(1).unwrap(), p_before.default_strip_size(1).unwrap());
    assert_eq!(p_after.default_tile_size(17, 1).unwrap(), p_before.default_tile_size(17, 1).unwrap());

    // (b) unset_field cleanup + resync preserves Photometric/SamplesPerPixel/etc., and resets unset subsampling
    assert!(p_before.unset_field(TIFFTAG_JPEGQUALITY));
    assert_eq!(p_before.default_strip_size(1).unwrap(), 8);
    assert!(p_before.unset_field(TIFFTAG_YCBCRSUBSAMPLING));
    // Reverts to default [2, 2] -> 16x16 MCU
    assert_eq!(p_before.default_strip_size(1).unwrap(), 16);

    p_before
        .set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![4, 2]))
        .unwrap();
    assert_eq!(p_before.default_tile_size(1, 1).unwrap(), (32, 16));
    assert!(p_before.unset_field(TIFFTAG_YCBCRSUBSAMPLING));
    assert_eq!(p_before.default_tile_size(1, 1).unwrap(), (16, 16));

    // (c) Multi-directory set_directory sync: Dir 0 LZW, Dir 1 JPEG YCbCr [2, 1]
    let (mio, mbuf) = SharedIo::new_rw();
    let mut mp = TiffPipeline::create(Box::new(mio), "wl").unwrap();
    configure_stripped(&mut mp, 16, 16, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LZW, 16);
    mp.write_encoded_strip(0, &vec![42_u8; 16 * 16 * 3]).unwrap();
    mp.write_directory().unwrap();
    configure_stripped(&mut mp, 32, 16, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
    mp.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 1])).unwrap();
    mp.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB])).unwrap();
    mp.write_encoded_strip(0, &vec![100_u8; 32 * 16 * 3]).unwrap();
    mp.write_directory().unwrap();

    let mut mr = TiffPipeline::open(Box::new(SharedIo::read_only(mbuf)), "r").unwrap();
    assert!(mr.set_directory(1).unwrap());
    assert_eq!(mr.default_strip_size(1).unwrap(), 8);
    assert!(mr.set_directory(0).unwrap());
    let mut lzw_out = vec![0_u8; 16 * 16 * 3];
    mr.read_encoded_strip(0, &mut lzw_out).unwrap();
    assert_eq!(lzw_out, vec![42_u8; 16 * 16 * 3]);
}

#[test]
fn test_stage4_pipeline_ojpeg_multistrip_interchange_and_bigtiff() {
    // 1. Multi-strip synthetic OJPEG with external Q/DC/AC tables & restart markers via TiffPipeline
    let (w, strip_h) = (16_u32, 16_u32);
    let rgb0 = gen_rgb_gradient(w, strip_h);
    let rgb1: Vec<u8> = rgb0.iter().map(|&b| b.wrapping_add(37)).collect();
    let to_ycbcr = |rgb: &[u8]| -> Vec<u8> {
        rgb.chunks_exact(3)
            .flat_map(|p| {
                let (r, g, b) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
                [
                    (0.299 * r + 0.587 * g + 0.114 * b).round().clamp(0.0, 255.0) as u8,
                    (128.0 - 0.168736 * r - 0.331264 * g + 0.5 * b)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                    (128.0 + 0.5 * r - 0.418688 * g - 0.081312 * b)
                        .round()
                        .clamp(0.0, 255.0) as u8,
                ]
            })
            .collect()
    };
    let j0 = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb0,
        w,
        strip_h,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        95,
        0,
        1,
        1,
        2,
        -1,
        0,
    )
    .unwrap();
    let j1 = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb1,
        w,
        strip_h,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        95,
        0,
        1,
        1,
        2,
        -1,
        0,
    )
    .unwrap();
    let p0 = split_jpeg_tables_and_ecs(j0.as_slice());
    let p1 = split_jpeg_tables_and_ecs(j1.as_slice());

    let (io, buf) = SharedIo::new_rw();
    let mut wpipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
    configure_stripped(&mut wpipe, w, strip_h * 2, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_OJPEG, strip_h);
    wpipe.write_raw_strip(0, &p0.ecs).unwrap();
    wpipe.write_raw_strip(1, &p1.ecs).unwrap();
    // Place table payloads cleanly in `buf` after written strips and record offsets before write_directory!
    let mut q_offs = Vec::new();
    let mut dc_offs = Vec::new();
    let mut ac_offs = Vec::new();
    {
        let mut raw = buf.lock().unwrap();
        for q in &p0.q_tables {
            q_offs.push(raw.len() as u32);
            raw.extend_from_slice(q);
        }
        for dc in &p0.dc_tables {
            dc_offs.push(raw.len() as u32);
            raw.extend_from_slice(dc);
        }
        for ac in &p0.ac_tables {
            ac_offs.push(raw.len() as u32);
            raw.extend_from_slice(ac);
        }
    }
    wpipe.set_field(TIFFTAG_JPEGPROC, TagValue::Short(vec![JPEGPROC_BASELINE])).unwrap();
    wpipe.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1])).unwrap();
    wpipe.set_field(TIFFTAG_JPEGRESTARTINTERVAL, TagValue::Short(vec![2])).unwrap();
    wpipe.set_field(TIFFTAG_JPEGQTABLES, TagValue::Long(q_offs)).unwrap();
    wpipe.set_field(TIFFTAG_JPEGDCTABLES, TagValue::Long(dc_offs)).unwrap();
    wpipe.set_field(TIFFTAG_JPEGACTABLES, TagValue::Long(ac_offs)).unwrap();
    wpipe.write_directory().unwrap();

    let mut rpipe = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
    assert_eq!(
        rpipe.get_field(TIFFTAG_PHOTOMETRIC).and_then(|v| v.as_u16()),
        Some(PHOTOMETRIC_YCBCR)
    );
    let dec = read_strips_concat(&mut rpipe);
    let mut expected = to_ycbcr(&rgb0);
    expected.extend_from_slice(&to_ycbcr(&rgb1));
    assert_rmse_bounded(&expected, &dec, 12.0, "OJPEG multi-strip");

    // 2. JPEGInterchangeFormat single-strip + scanline OJPEG + BigTIFF >4GiB sparse table offsets
    let full_jfif = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb0,
        w,
        strip_h,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        94,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .unwrap();
    let jfif_slice = full_jfif.as_slice();
    let (io_if, buf_if) = SharedIo::new_rw();
    let mut p_if = TiffPipeline::create(Box::new(io_if), "wl").unwrap();
    configure_stripped(&mut p_if, w, strip_h, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_OJPEG, strip_h);
    let if_off = {
        let mut raw = buf_if.lock().unwrap();
        if raw.len() < 16 {
            raw.resize(16, 0);
        }
        let off = raw.len() as u32;
        raw.extend_from_slice(jfif_slice);
        off
    };
    p_if.set_field(TIFFTAG_JPEGIFOFFSET, TagValue::Long(vec![if_off])).unwrap();
    p_if.set_field(TIFFTAG_JPEGIFBYTECOUNT, TagValue::Long(vec![jfif_slice.len() as u32]))
        .unwrap();
    let p_if_ecs = split_jpeg_tables_and_ecs(jfif_slice);
    p_if.write_raw_strip(0, &p_if_ecs.ecs).unwrap();
    p_if.write_directory().unwrap();

    let mut r_if = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf_if))), "r").unwrap();
    let (_, raw_if_len) = ycbcr_packed_layout(COMPRESSION_OJPEG, w, strip_h, [2, 2]).unwrap();
    let mut expected_raw_ycbcr = vec![0_u8; raw_if_len];
    assert_eq!(
        jpeg_bridge_decode(
            COMPRESSION_OJPEG,
            None,
            jfif_slice,
            w,
            strip_h,
            3,
            JPEG_DECODE_MODE_RAW_YCBCR,
            false,
            0,
            &mut expected_raw_ycbcr,
        )
        .unwrap(),
        raw_if_len
    );
    let mut expected_native_ycbcr = vec![0_u8; (w as usize) * (strip_h as usize) * 3];
    jpeg_bridge_decode(
        COMPRESSION_OJPEG,
        None,
        jfif_slice,
        w,
        strip_h,
        3,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut expected_native_ycbcr,
    )
    .unwrap();
    assert_rmse_bounded(&to_ycbcr(&rgb0), &expected_native_ycbcr, 12.0, "OJPEG JFIF source");

    let mut line = vec![0_u8; r_if.scanline_size64().unwrap() as usize];
    r_if.read_scanline(0, 0, &mut line).unwrap();
    let scan_check_len = line.len().min(expected_raw_ycbcr.len());
    assert_eq!(line[..scan_check_len], expected_raw_ycbcr[..scan_check_len]);

    let mut r_if_strip = TiffPipeline::open(Box::new(SharedIo::read_only(buf_if)), "r").unwrap();
    let got_if = read_strips_concat(&mut r_if_strip);
    assert_rmse_bounded(&expected_raw_ycbcr, &got_if, 0.0, "OJPEG JPEGInterchangeFormat");

    // BigTIFF >4 GiB YCbCr OJPEG with multi-element Long8 table arrays stored in sparse temp FileIo
    let p_y = split_jpeg_tables_and_ecs(jfif_slice);
    assert!(p_y.q_tables.len() >= 2 && p_y.dc_tables.len() >= 2 && p_y.ac_tables.len() >= 2);
    let tmp = TempDirGuard::new("ojpeg_big");
    let big_path = tmp.path("ojpeg_big.tif");
    {
        let io_b = FileIo::open_str(&big_path, "w8l").unwrap();
        let mut bp = TiffPipeline::create(Box::new(io_b), "w8l").unwrap();
        configure_stripped(&mut bp, w, strip_h, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_OJPEG, strip_h);
        bp.doc_mut().unwrap().set_write_offset(0x1_0001_0000);
        bp.write_raw_strip(0, &p_y.ecs).unwrap();
        // Write multi-table Q/DC/AC blobs > 4GiB via raw FileIo handle
        let mut extra_file = fs::OpenOptions::new().write(true).open(&big_path).unwrap();
        use std::io::{Seek, Write};
        let mut cur = 0x1_0002_0000_u64;
        let mut append_at = |bytes: &[u8]| -> u64 {
            extra_file.seek(io::SeekFrom::Start(cur)).unwrap();
            extra_file.write_all(bytes).unwrap();
            let off = cur;
            cur += bytes.len() as u64;
            off
        };
        let q8: Vec<u64> = p_y.q_tables.iter().map(|t| append_at(t)).collect();
        let dc8: Vec<u64> = p_y.dc_tables.iter().map(|t| append_at(t)).collect();
        let ac8: Vec<u64> = p_y.ac_tables.iter().map(|t| append_at(t)).collect();
        assert!(q8.len() >= 2 && q8[0] > u64::from(u32::MAX));
        bp.set_field(TIFFTAG_JPEGPROC, TagValue::Short(vec![JPEGPROC_BASELINE])).unwrap();
        assert!(bp
            .set_field(TIFFTAG_JPEGQTABLES, TagValue::Long8(vec![0, 0]))
            .is_err());
        bp.set_field(TIFFTAG_JPEGQTABLES, TagValue::Long8(q8)).unwrap();
        bp.set_field(TIFFTAG_JPEGDCTABLES, TagValue::Long8(dc8)).unwrap();
        bp.set_field(TIFFTAG_JPEGACTABLES, TagValue::Long8(ac8)).unwrap();
        bp.write_directory().unwrap();
    }
    let io_br = FileIo::open_str(&big_path, "r").unwrap();
    let mut r_big = TiffPipeline::open(Box::new(io_br), "r").unwrap();
    let got_big = read_strips_concat(&mut r_big);
    assert_rmse_bounded(&expected_raw_ycbcr, &got_big, 0.0, "OJPEG BigTIFF >4GiB");
    let big_max_diff = expected_raw_ycbcr
        .iter()
        .zip(got_big.iter())
        .map(|(&a, &b)| a.abs_diff(b))
        .max()
        .unwrap_or(0);
    assert_eq!(big_max_diff, 0);
}

#[test]
fn test_stage4_pipeline_webp_lerc_and_jbig() {
    let (w, h) = (24_u32, 24_u32);
    let rgb = gen_rgb_gradient(w, h);
    let rgba = gen_rgba_gradient(w, h);
    let f32_rgb = gen_f32_rgb(w, h);
    let u16_rgb = gen_u16_rgb(w, h);

    // 1. WebP RGB/RGBA lossy + lossless exact across II/MM, strips, tiles, scanlines
    for mode in ["wl", "wb"] {
        // Lossless exact RGBA tiles
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), mode).unwrap();
        configure_tiled(&mut pipe, w, h, 24, 24, 8, 4, PHOTOMETRIC_RGB, COMPRESSION_WEBP);
        pipe.set_field(TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]))
            .unwrap();
        pipe.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1])).unwrap();
        pipe.set_field(TIFFTAG_WEBP_LOSSLESS_EXACT, TagValue::SLong(vec![1]))
            .unwrap();
        pipe.set_field(TIFFTAG_WEBP_LEVEL, TagValue::SLong(vec![100])).unwrap();
        pipe.write_encoded_tile(0, &rgba).unwrap();
        pipe.write_directory().unwrap();

        let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        let mut got = vec![0_u8; rgba.len()];
        rp.read_encoded_tile(0, &mut got).unwrap();
        assert_eq!(got, rgba);

        // Lossy RGB scanlines
        let (io_l, buf_l) = SharedIo::new_rw();
        let mut pl = TiffPipeline::create(Box::new(io_l), mode).unwrap();
        configure_stripped(&mut pl, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_WEBP, h);
        pl.set_field(TIFFTAG_WEBP_LEVEL, TagValue::SLong(vec![90])).unwrap();
        for r in 0..h {
            let s = (r * w * 3) as usize;
            pl.write_scanline(r, 0, &rgb[s..s + (w as usize) * 3]).unwrap();
        }
        pl.write_directory().unwrap();
        let mut rl = TiffPipeline::open(Box::new(SharedIo::read_only(buf_l)), "r").unwrap();
        let dec = read_strips_concat(&mut rl);
        assert_rmse_bounded(&rgb, &dec, 24.0, "WebP lossy RGB");
    }

    // 2. LERC None/Deflate/Zstd + persistence of TIFFTAG_LERC_PARAMETERS across write/checkpoint/rewrite/flush
    for (add_comp, label) in [
        (LERC_ADD_COMPRESSION_NONE, "none"),
        (LERC_ADD_COMPRESSION_DEFLATE, "deflate"),
        (LERC_ADD_COMPRESSION_ZSTD, "zstd"),
    ] {
        for mode in ["wl", "wb"] {
            let (io, buf) = SharedIo::new_rw();
            let mut pipe = TiffPipeline::create(Box::new(io), mode).unwrap();
            configure_stripped(&mut pipe, w, h, 32, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_IEEEFP, COMPRESSION_LERC, 12);
            pipe.set_field(TIFFTAG_LERC_VERSION, TagValue::Long(vec![LERC_VERSION_2_4 as u32]))
                .unwrap();
            pipe.set_field(TIFFTAG_LERC_ADD_COMPRESSION, TagValue::Long(vec![add_comp as u32]))
                .unwrap();
            write_all_strips(&mut pipe, &f32_rgb);

            match label {
                "none" => {
                    pipe.checkpoint_directory().unwrap();
                    pipe.rewrite_directory().unwrap();
                    pipe.flush().unwrap();
                }
                "deflate" => pipe.write_directory().unwrap(),
                _ => pipe.flush().unwrap(),
            }

            let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
            let lp = rp.get_field(TIFFTAG_LERC_PARAMETERS).expect("LERC_PARAMETERS persisted");
            assert_eq!(lp.as_u32_slice(), Some(&[4_u32, add_comp as u32][..]));
            assert_eq!(read_strips_concat(&mut rp), f32_rgb);
        }
    }

    // Default LERC without explicit pseudo-tags persists [4, 0], plus u16/i16/f64 & lossy max_z_error & r+ behavior
    {
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
        configure_stripped(&mut pipe, w, h, 16, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LERC, h);
        write_all_strips(&mut pipe, &u16_rgb);
        pipe.write_directory().unwrap();
        let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf))), "r").unwrap();
        assert_eq!(
            rp.get_field(TIFFTAG_LERC_PARAMETERS).unwrap().as_u32_slice(),
            Some(&[4_u32, 0_u32][..])
        );
        assert_eq!(read_strips_concat(&mut rp), u16_rgb);

        // Clean r+ checkpoint is a no-op (file bytes unchanged & !is_dirty); updating
        // LERC_ADD_COMPRESSION updates LERC_PARAMETERS.
        let mut rplus = TiffPipeline::open(
            Box::new(SharedIo {
                buf: Arc::clone(&buf),
                writable: true,
            }),
            "r+",
        )
        .unwrap();
        let clean_bytes_before = buf.lock().unwrap().clone();
        rplus.checkpoint_directory().unwrap();
        assert!(!rplus.doc().current_dir().is_dirty());
        assert_eq!(*buf.lock().unwrap(), clean_bytes_before);
        rplus
            .set_field(
                TIFFTAG_LERC_ADD_COMPRESSION,
                TagValue::Long(vec![LERC_ADD_COMPRESSION_ZSTD as u32]),
            )
            .unwrap();
        rplus.checkpoint_directory().unwrap();
        assert_eq!(
            rplus
                .doc()
                .current_dir()
                .get_field(TIFFTAG_LERC_PARAMETERS)
                .unwrap()
                .as_u32_slice(),
            Some(&[4_u32, 2_u32][..])
        );
    }

    // Lossy f32 LERC with max_z_error
    {
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
        configure_stripped(&mut pipe, w, h, 32, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_IEEEFP, COMPRESSION_LERC, h);
        pipe.set_field(TIFFTAG_LERC_MAXZERROR, TagValue::Double(vec![0.25]))
            .unwrap();
        write_all_strips(&mut pipe, &f32_rgb);
        pipe.write_directory().unwrap();

        let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        let got_bytes = read_strips_concat(&mut rp);
        for (a, b) in f32_rgb.chunks_exact(4).zip(got_bytes.chunks_exact(4)) {
            let fa = f32::from_ne_bytes([a[0], a[1], a[2], a[3]]);
            let fb = f32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
            assert!((fa - fb).abs() <= 0.251, "LERC max_z_error exceeded: {fa} vs {fb}");
        }
    }

    // 3. Signed 16-bit integer LERC + read-only / lazy-open / empty LERC dir persist_lerc_parameters edges
    {
        let i16_data: Vec<u8> = (0..(w * h))
            .flat_map(|i| ((i as i16).wrapping_sub(200)).to_ne_bytes())
            .collect();
        let (io_i, buf_i) = SharedIo::new_rw();
        let mut pi = TiffPipeline::create(Box::new(io_i), "wl").unwrap();
        configure_stripped(&mut pi, w, h, 16, 1, PHOTOMETRIC_MINISBLACK, SAMPLEFORMAT_INT, COMPRESSION_LERC, h);
        write_all_strips(&mut pi, &i16_data);
        pi.flush().unwrap();
        let mut ri = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf_i))), "r").unwrap();
        ri.flush().unwrap();
        assert_eq!(read_strips_concat(&mut ri), i16_data);

        // Lazy "r+D" clean flush/checkpoint hits `!encode_dirty && !dir.is_dirty() && !has_pseudo`
        let mut r_lazy = TiffPipeline::open(
            Box::new(SharedIo {
                buf: Arc::clone(&buf_i),
                writable: true,
            }),
            "r+D",
        )
        .unwrap();
        r_lazy.checkpoint_directory().unwrap();
        r_lazy.flush().unwrap();
    }

    // 4. JBIG (default enabled vs --no-default-features unconfigured)
    #[cfg(feature = "jbig")]
    {
        use tiff_core::tags::FILLORDER_LSB2MSB;
        let bw: Vec<u8> = (0..(4 * h as usize)).map(|i| ((i * 19 + 7) & 0xFF) as u8).collect();
        for (fill, mode) in [(1_u16, "wl"), (FILLORDER_LSB2MSB, "wb")] {
            let (io, buf) = SharedIo::new_rw();
            let mut pipe = TiffPipeline::create(Box::new(io), mode).unwrap();
            configure_stripped(&mut pipe, 32, h, 1, 1, PHOTOMETRIC_MINISWHITE, SAMPLEFORMAT_UINT, COMPRESSION_JBIG, h);
            pipe.set_field(tiff_core::tags::TIFFTAG_FILLORDER, TagValue::Short(vec![fill]))
                .unwrap();
            write_all_strips(&mut pipe, &bw);
            pipe.write_directory().unwrap();

            let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
            assert_eq!(read_strips_concat(&mut rp), bw);
        }
    }
    #[cfg(not(feature = "jbig"))]
    {
        let (io, buf) = SharedIo::new_rw();
        let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
        configure_stripped(&mut pipe, 32, h, 1, 1, PHOTOMETRIC_MINISWHITE, SAMPLEFORMAT_UINT, COMPRESSION_JBIG, h);
        let mut zero_bw = vec![0_u8; (4 * h) as usize];
        let err = pipe.write_encoded_strip(0, &zero_bw).unwrap_err();
        assert!(
            matches!(err, TiffError::Unsupported(ref m) if m == "ISO JBIG compression support is not configured"),
            "{err}"
        );
        // Reading a JBIG-compressed TIFF when JBIG is disabled also fails with Unsupported.
        pipe.write_raw_strip(0, &[0_u8; 8]).unwrap();
        pipe.write_directory().unwrap();
        let mut rp = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        let rerr = rp.read_encoded_strip(0, &mut zero_bw).unwrap_err();
        assert!(
            matches!(rerr, TiffError::Unsupported(ref m) if m == "ISO JBIG compression support is not configured"),
            "{rerr}"
        );
    }
}

#[test]
fn test_stage4_bigtiff_over_4gib_and_alloc_bomb_limits() {
    let tmp = TempDirGuard::new("big4g");
    let (w, h) = (32_u32, 32_u32);
    let rgb = gen_rgb_gradient(w, h);
    let bw_4g: Vec<u8> = (0..(4 * h as usize)).map(|i| ((i * 19 + 5) & 0xFF) as u8).collect();

    // 1. BigTIFF > 4 GiB strile offsets across Stage 4 codecs (little-endian + big-endian)
    let mut big_schemes = vec![
        COMPRESSION_ADOBE_DEFLATE,
        COMPRESSION_ZSTD,
        COMPRESSION_LZMA,
        COMPRESSION_JPEG,
        COMPRESSION_WEBP,
        COMPRESSION_LERC,
    ];
    if cfg!(feature = "jbig") {
        big_schemes.push(COMPRESSION_JBIG);
    }
    for mode in ["w8l", "w8b"] {
        for &scheme in &big_schemes {
            let is_jbig = scheme == COMPRESSION_JBIG;
            let p = tmp.path(&format!("big_{mode}_{scheme}.tif"));
            {
                let io = FileIo::open_str(&p, mode).unwrap();
                let mut pipe = TiffPipeline::create(Box::new(io), mode).unwrap();
                if is_jbig {
                    configure_stripped(
                        &mut pipe,
                        w,
                        h,
                        1,
                        1,
                        PHOTOMETRIC_MINISWHITE,
                        SAMPLEFORMAT_UINT,
                        scheme,
                        h,
                    );
                } else {
                    configure_stripped(
                        &mut pipe,
                        w,
                        h,
                        8,
                        3,
                        PHOTOMETRIC_RGB,
                        SAMPLEFORMAT_UINT,
                        scheme,
                        16,
                    );
                }
                if scheme == COMPRESSION_WEBP {
                    pipe.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1]))
                        .unwrap();
                }
                pipe.doc_mut().unwrap().set_write_offset(0x1_0001_0000);
                write_all_strips(&mut pipe, if is_jbig { &bw_4g } else { &rgb });
                pipe.write_directory().unwrap();
            }
            let io_r = FileIo::open_str(&p, "r").unwrap();
            let mut rp = TiffPipeline::open(Box::new(io_r), "r").unwrap();
            let off0 = rp.doc_mut().unwrap().get_strile_offset_with_err(0).unwrap();
            assert!(
                off0 >= 0x1_0000_0000,
                "mode {mode} scheme {scheme} offset {off0:#x} <= 4GiB"
            );
            let got = read_strips_concat(&mut rp);
            if scheme == COMPRESSION_JPEG {
                assert_rmse_bounded(&rgb, &got, 14.0, "BigTIFF JPEG");
            } else if is_jbig {
                assert_eq!(got, bw_4g, "BigTIFF {mode} JBIG mismatch");
            } else {
                assert_eq!(got, rgb, "BigTIFF {mode} scheme {scheme} mismatch");
            }
        }
    }

    // 2. AllocTracker (`max_single_mem_alloc`, `max_cumulated_mem_alloc`) + `CompressionBombGuard` (`max_ratio`)
    let mut enc_codecs = vec![
        COMPRESSION_ADOBE_DEFLATE,
        COMPRESSION_ZSTD,
        COMPRESSION_LZMA,
        COMPRESSION_JPEG,
        COMPRESSION_WEBP,
        COMPRESSION_LERC,
    ];
    if cfg!(feature = "jbig") {
        enc_codecs.push(COMPRESSION_JBIG);
    }

    for scheme in enc_codecs {
        let is_jbig = scheme == COMPRESSION_JBIG;
        let (cw, ch, spp, bps, photo) = if is_jbig {
            (128_u32, 64_u32, 1_u16, 1_u16, PHOTOMETRIC_MINISWHITE)
        } else {
            (64_u32, 64_u32, 3_u16, 8_u16, PHOTOMETRIC_RGB)
        };
        let uniform_len = if is_jbig {
            ((cw / 8) * ch) as usize
        } else {
            (cw * ch * u32::from(spp)) as usize
        };
        let uniform = vec![0x42_u8; uniform_len];
        let (io, buf) = SharedIo::new_rw();
        let mut wp = TiffPipeline::create(Box::new(io), "wl").unwrap();
        configure_stripped(&mut wp, cw, ch, bps, spp, photo, SAMPLEFORMAT_UINT, scheme, ch);
        wp.write_encoded_strip(0, &uniform).unwrap();
        wp.write_directory().unwrap();
        let raw_bytes = buf.lock().unwrap().clone();

        // max_single_mem_alloc larger than IFD tables (<= 768 / 4096) yet smaller than decoded chunk -> rejected
        let single_cap = if is_jbig { 768 } else { 4096 };
        let single_opts = OpenOptions::default().with_max_single_mem_alloc(single_cap);
        let mut p_single = TiffPipeline::open_with_options(
            Box::new(MemoryIo::read_only(raw_bytes.clone(), "single")),
            "r",
            single_opts.clone(),
            Arc::new(NoopDiagnosticHandler),
            CodecRegistry::default_registry().clone(),
        )
        .unwrap();
        let mut out = vec![0_u8; uniform_len];
        assert!(
            matches!(
                p_single.read_encoded_strip(0, &mut out),
                Err(TiffError::AllocationLimitExceeded { .. } | TiffError::CompressionBomb { .. })
            ),
            "scheme {scheme} failed single_mem limit"
        );
        // Disable pipeline pre-guard so OpenOptions::max_single_mem_alloc rejects inside codec itself
        p_single.set_bomb_guard(CompressionBombGuard::new(0, 0));
        assert!(
            matches!(
                p_single.read_encoded_strip(0, &mut out),
                Err(TiffError::AllocationLimitExceeded { .. } | TiffError::CompressionBomb { .. })
            ),
            "scheme {scheme} failed inner tracker single_mem limit"
        );

        // max_cumulated_mem_alloc strictly smaller than decoded chunk -> rejected cleanly
        let cum_opts = OpenOptions::default().with_max_cumulated_mem_alloc(uniform_len - 1);
        let mut p_cum = TiffPipeline::open_with_options(
            Box::new(MemoryIo::read_only(raw_bytes.clone(), "cum")),
            "r",
            cum_opts,
            Arc::new(NoopDiagnosticHandler),
            CodecRegistry::default_registry().clone(),
        )
        .unwrap();
        let cum_err = p_cum.read_encoded_strip(0, &mut out).unwrap_err();
        assert!(
            matches!(
                cum_err,
                TiffError::AllocationLimitExceeded { .. } | TiffError::CompressionBomb { .. }
            ),
            "scheme {scheme} cumulated error: {cum_err}"
        );
        p_cum.set_bomb_guard(CompressionBombGuard::new(0, 0));
        let inner_cum_err = p_cum.read_encoded_strip(0, &mut out).unwrap_err();
        assert!(
            matches!(
                inner_cum_err,
                TiffError::AllocationLimitExceeded { .. } | TiffError::CompressionBomb { .. }
            ),
            "scheme {scheme} inner cumulated error: {inner_cum_err}"
        );

        // CompressionBombGuard tight max_ratio -> rejected
        let mut p_bomb = open_pipeline_with_bytes(raw_bytes);
        p_bomb.set_bomb_guard(CompressionBombGuard::new(2, 0));
        let bomb_err = p_bomb.read_encoded_strip(0, &mut out).unwrap_err();
        assert!(
            matches!(bomb_err, TiffError::CompressionBomb { .. }),
            "scheme {scheme} bomb error: {bomb_err}"
        );
    }
}

#[test]
fn test_stage4_differential_tiffcp_tiffinfo() {
    let tmp = TempDirGuard::new("diff");
    let (w, h) = (32_u32, 32_u32);
    let rgb = gen_rgb_gradient(w, h);
    let rgba = gen_rgba_gradient(w, h);
    let f32_rgb = gen_f32_rgb(w, h);

    // Base uncompressed RGB & f32 TIFFs via Rust
    let base_rgb = tmp.path("base_rgb.tif");
    {
        let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&base_rgb, "wl").unwrap()), "wl").unwrap();
        configure_stripped(&mut p, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_NONE, h);
        write_all_strips(&mut p, &rgb);
        p.write_directory().unwrap();
    }
    let base_rgba = tmp.path("base_rgba.tif");
    {
        let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&base_rgba, "wl").unwrap()), "wl").unwrap();
        configure_stripped(&mut p, w, h, 8, 4, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_NONE, h);
        p.set_field(TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]))
            .unwrap();
        write_all_strips(&mut p, &rgba);
        p.write_directory().unwrap();
    }
    let base_f32 = tmp.path("base_f32.tif");
    {
        let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&base_f32, "wl").unwrap()), "wl").unwrap();
        configure_stripped(&mut p, w, h, 32, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_IEEEFP, COMPRESSION_NONE, h);
        write_all_strips(&mut p, &f32_rgb);
        p.write_directory().unwrap();
    }

    // 1. Deflate, Zstd, LZMA bidirectional strips + tiles + Predictor 2 & 3 + BE/BigTIFF
    for (scheme, c_opt, c_info, pred, is_f32) in [
        (COMPRESSION_ADOBE_DEFLATE, "zip", "AdobeDeflate", PREDICTOR_NONE, false),
        (COMPRESSION_ADOBE_DEFLATE, "zip:2:p9", "AdobeDeflate", PREDICTOR_HORIZONTAL, false),
        (COMPRESSION_ADOBE_DEFLATE, "zip:s0", "AdobeDeflate", PREDICTOR_NONE, false),
        (COMPRESSION_ADOBE_DEFLATE, "zip:3", "AdobeDeflate", PREDICTOR_FLOATINGPOINT, true),
        (COMPRESSION_ZSTD, "zstd", "ZSTD", PREDICTOR_NONE, false),
        (COMPRESSION_ZSTD, "zstd:2:p3", "ZSTD", PREDICTOR_HORIZONTAL, false),
        (COMPRESSION_ZSTD, "zstd:3", "ZSTD", PREDICTOR_FLOATINGPOINT, true),
        (COMPRESSION_LZMA, "lzma", "LZMA", PREDICTOR_NONE, false),
        (COMPRESSION_LZMA, "lzma:2:p1", "LZMA", PREDICTOR_HORIZONTAL, false),
        (COMPRESSION_LZMA, "lzma:3", "LZMA", PREDICTOR_FLOATINGPOINT, true),
    ] {
        let tag = c_opt.replace(':', "_");
        let rust_p = tmp.path(&format!("rust_{tag}.tif"));
        let dec_c = tmp.path(&format!("dec_c_{tag}.tif"));
        let (bps, sf, src_pix) = if is_f32 {
            (32_u16, SAMPLEFORMAT_IEEEFP, &f32_rgb)
        } else {
            (8_u16, SAMPLEFORMAT_UINT, &rgb)
        };
        {
            let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&rust_p, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut p, w, h, bps, 3, PHOTOMETRIC_RGB, sf, scheme, 16);
            if c_opt == "zip:s0" {
                p.set_field(
                    TIFFTAG_DEFLATE_SUBCODEC,
                    TagValue::SLong(vec![DEFLATE_SUBCODEC_ZLIB]),
                )
                .unwrap();
            }
            if pred != PREDICTOR_NONE {
                p.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![pred])).unwrap();
            }
            write_all_strips(&mut p, src_pix);
            p.write_directory().unwrap();
        }
        let info = run_tiffinfo(&rust_p);
        assert!(info.contains(c_info), "tiffinfo missing {c_info}: {info}");
        run_tiffcp(&["-c", "none"], &rust_p, &dec_c);
        let mut r_from_c = TiffPipeline::open(Box::new(FileIo::open_str(&dec_c, "r").unwrap()), "r").unwrap();
        assert_eq!(&read_strips_concat(&mut r_from_c), src_pix);

        // C tiffcp -> Rust (strips + BigTIFF big-endian)
        let c_src = if is_f32 { &base_f32 } else { &base_rgb };
        let c_p = tmp.path(&format!("c_{tag}.tif"));
        run_tiffcp(&["-8", "-B", "-c", c_opt, "-r", "16"], c_src, &c_p);
        let mut rr = TiffPipeline::open(Box::new(FileIo::open_str(&c_p, "r").unwrap()), "r").unwrap();
        assert_eq!(&read_strips_concat(&mut rr), src_pix);
    }
    // Legacy COMPRESSION_DEFLATE (32946) differential check
    {
        let leg_p = tmp.path("rust_legacy_deflate.tif");
        {
            let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&leg_p, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut p, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_DEFLATE, 16);
            write_all_strips(&mut p, &rgb);
            p.write_directory().unwrap();
        }
        let linfo = run_tiffinfo(&leg_p);
        assert!(linfo.contains("Compression Scheme: Deflate"), "missing legacy Deflate: {linfo}");
        let leg_dec = tmp.path("c_dec_legacy_deflate.tif");
        run_tiffcp(&["-c", "none"], &leg_p, &leg_dec);
        let mut rl = TiffPipeline::open(Box::new(FileIo::open_str(&leg_dec, "r").unwrap()), "r").unwrap();
        assert_eq!(read_strips_concat(&mut rl), rgb);
    }

    // 2. JPEG bidirectional (Rust YCbCr & RGB -> tiffinfo/tiffcp, tiffcp JPEG strips & tiles -> Rust, BigTIFF+BE)
    {
        let r_jpg = tmp.path("rust_jpg_rgb.tif");
        {
            let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&r_jpg, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut p, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
            p.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![92])).unwrap();
            write_all_strips(&mut p, &rgb);
            p.write_directory().unwrap();
        }
        let jinfo = run_tiffinfo(&r_jpg);
        assert!(jinfo.contains("JPEG"), "tiffinfo missing JPEG: {jinfo}");
        let r_jpg_dec = tmp.path("c_dec_jpg_rgb.tif");
        run_tiffcp(&["-c", "none"], &r_jpg, &r_jpg_dec);
        let mut r_chk = TiffPipeline::open(Box::new(FileIo::open_str(&r_jpg_dec, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut r_chk), 14.0, "Rust JPEG -> tiffcp");

        // Rust YCbCr [2,2] JPEG -> tiffinfo (JPEG Tables + Reference Black/White) + tiffcp -c none
        let r_jpg_y = tmp.path("rust_jpg_ycbcr.tif");
        {
            let mut py = TiffPipeline::create(Box::new(FileIo::open_str(&r_jpg_y, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut py, w, h, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
            py.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                .unwrap();
            py.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![90])).unwrap();
            write_all_strips(&mut py, &rgb);
            py.write_directory().unwrap();
        }
        let yinfo = run_tiffinfo(&r_jpg_y);
        assert!(yinfo.contains("JPEG Tables:"), "tiffinfo missing JPEG Tables: {yinfo}");
        assert!(
            yinfo.contains("Reference Black/White:"),
            "tiffinfo missing Reference Black/White: {yinfo}"
        );
        let r_jpg_y_dec = tmp.path("c_dec_jpg_ycbcr.tif");
        run_tiffcp(&["-c", "none"], &r_jpg_y, &r_jpg_y_dec);
        let mut ry_chk =
            TiffPipeline::open(Box::new(FileIo::open_str(&r_jpg_y_dec, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut ry_chk), 24.0, "Rust YCbCr JPEG -> tiffcp");

        // C tiffcp JPEG YCbCr strips & tiles + BigTIFF BE (-8 -B) -> Rust
        let c_jpg_y = tmp.path("c_jpg_ycbcr.tif");
        run_tiffcp(&["-c", "jpeg:90", "-r", "16"], &base_rgb, &c_jpg_y);
        let mut ry = TiffPipeline::open(Box::new(FileIo::open_str(&c_jpg_y, "r").unwrap()), "r").unwrap();
        ry.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut ry), 24.0, "tiffcp YCbCr JPEG -> Rust");

        let c_jpg_t = tmp.path("c_jpg_tiles.tif");
        run_tiffcp(&["-c", "jpeg:r:90", "-t", "-w", "16", "-l", "16"], &base_rgb, &c_jpg_t);
        let mut rt = TiffPipeline::open(Box::new(FileIo::open_str(&c_jpg_t, "r").unwrap()), "r").unwrap();
        rt.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        let tsz = rt.tile_size64().unwrap() as usize;
        assert_eq!(tsz, 16 * 16 * 3);
        for tile_idx in 0..4_u32 {
            let mut t_got = vec![0_u8; tsz];
            assert_eq!(rt.read_encoded_tile(tile_idx, &mut t_got).unwrap(), tsz);
            let tx = (tile_idx % 2) as usize * 16;
            let ty = (tile_idx / 2) as usize * 16;
            let mut t_exp = Vec::with_capacity(tsz);
            for row in 0..16_usize {
                let start = ((ty + row) * (w as usize) + tx) * 3;
                t_exp.extend_from_slice(&rgb[start..start + 16 * 3]);
            }
            assert_rmse_bounded(&t_exp, &t_got, 24.0, "tiffcp JPEG tile -> Rust");
        }

        // BigTIFF+BE JPEG (-8 -B) bidirectional
        let r_jpg_8b = tmp.path("rust_jpg_8b.tif");
        {
            let mut p8 = TiffPipeline::create(Box::new(FileIo::open_str(&r_jpg_8b, "w8b").unwrap()), "w8b").unwrap();
            configure_stripped(&mut p8, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
            p8.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![90])).unwrap();
            write_all_strips(&mut p8, &rgb);
            p8.write_directory().unwrap();
        }
        let dec_8b = tmp.path("c_dec_jpg_8b.tif");
        run_tiffcp(&["-c", "none"], &r_jpg_8b, &dec_8b);
        let mut r8b = TiffPipeline::open(Box::new(FileIo::open_str(&dec_8b, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut r8b), 16.0, "Rust w8b JPEG -> tiffcp");

        let c_jpg_8b = tmp.path("c_jpg_8b.tif");
        run_tiffcp(&["-8", "-B", "-c", "jpeg:r:88", "-r", "16"], &base_rgb, &c_jpg_8b);
        let mut rc8b = TiffPipeline::open(Box::new(FileIo::open_str(&c_jpg_8b, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut rc8b), 24.0, "tiffcp -8 -B JPEG -> Rust");
    }

    // 3. WebP bidirectional (Rust RGBA lossless + RGB lossy -> tiffinfo/tiffcp, tiffcp webp + BigTIFF+BE -> Rust)
    {
        let r_webp = tmp.path("rust_webp.tif");
        {
            let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&r_webp, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut p, w, h, 8, 4, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_WEBP, h);
            p.set_field(TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]))
                .unwrap();
            p.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1])).unwrap();
            write_all_strips(&mut p, &rgba);
            p.write_directory().unwrap();
        }
        let winfo = run_tiffinfo(&r_webp);
        assert!(winfo.contains("WEBP"), "tiffinfo missing WEBP: {winfo}");
        let r_webp_dec = tmp.path("c_dec_webp.tif");
        run_tiffcp(&["-c", "none"], &r_webp, &r_webp_dec);
        let mut rw = TiffPipeline::open(Box::new(FileIo::open_str(&r_webp_dec, "r").unwrap()), "r").unwrap();
        assert_eq!(read_strips_concat(&mut rw), rgba);

        // Rust lossy WebP -> tiffcp -c none
        let r_webp_lossy = tmp.path("rust_webp_lossy.tif");
        {
            let mut pl = TiffPipeline::create(Box::new(FileIo::open_str(&r_webp_lossy, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut pl, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_WEBP, h);
            pl.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![0])).unwrap();
            pl.set_field(TIFFTAG_WEBP_LEVEL, TagValue::SLong(vec![80])).unwrap();
            write_all_strips(&mut pl, &rgb);
            pl.write_directory().unwrap();
        }
        let r_webp_lossy_dec = tmp.path("c_dec_webp_lossy.tif");
        run_tiffcp(&["-c", "none"], &r_webp_lossy, &r_webp_lossy_dec);
        let mut rwl =
            TiffPipeline::open(Box::new(FileIo::open_str(&r_webp_lossy_dec, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut rwl), 24.0, "Rust WebP lossy -> tiffcp");

        let c_webp = tmp.path("c_webp.tif");
        run_tiffcp(&["-c", "webp:p90"], &base_rgb, &c_webp);
        let mut r_cw = TiffPipeline::open(Box::new(FileIo::open_str(&c_webp, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut r_cw), 24.0, "tiffcp webp:p90 -> Rust");

        let c_webp_100 = tmp.path("c_webp_p100.tif");
        run_tiffcp(&["-8", "-B", "-c", "webp:p100"], &base_rgb, &c_webp_100);
        let mut r_cw100 = TiffPipeline::open(Box::new(FileIo::open_str(&c_webp_100, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut r_cw100), 6.0, "tiffcp -8 -B webp:p100 -> Rust");

        let r_webp_8b = tmp.path("rust_webp_8b.tif");
        {
            let mut p8 = TiffPipeline::create(Box::new(FileIo::open_str(&r_webp_8b, "w8b").unwrap()), "w8b").unwrap();
            configure_stripped(&mut p8, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_WEBP, h);
            p8.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1])).unwrap();
            write_all_strips(&mut p8, &rgb);
            p8.write_directory().unwrap();
        }
        let c_dec_webp_8b = tmp.path("c_dec_webp_8b.tif");
        run_tiffcp(&["-c", "none"], &r_webp_8b, &c_dec_webp_8b);
        let mut rw8b = TiffPipeline::open(Box::new(FileIo::open_str(&c_dec_webp_8b, "r").unwrap()), "r").unwrap();
        assert_eq!(read_strips_concat(&mut rw8b), rgb);
    }

    // 4. LERC bidirectional (None/Deflate/Zstd + BigTIFF+BE -> tiffinfo shows LERC Parameters & tiffcp decodes cleanly)
    for (add_c, c_opt, is_f32) in [
        (LERC_ADD_COMPRESSION_NONE, "lerc:0:s0", false),
        (LERC_ADD_COMPRESSION_DEFLATE, "lerc:0:s1", false),
        (LERC_ADD_COMPRESSION_ZSTD, "lerc:0:s2", true),
    ] {
        let tag = c_opt.replace(':', "_");
        let r_lerc = tmp.path(&format!("rust_{tag}.tif"));
        let (bps, sf, src) = if is_f32 {
            (32_u16, SAMPLEFORMAT_IEEEFP, &f32_rgb)
        } else {
            (8_u16, SAMPLEFORMAT_UINT, &rgb)
        };
        {
            let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&r_lerc, "wl").unwrap()), "wl").unwrap();
            configure_stripped(&mut p, w, h, bps, 3, PHOTOMETRIC_RGB, sf, COMPRESSION_LERC, 16);
            p.set_field(TIFFTAG_LERC_ADD_COMPRESSION, TagValue::Long(vec![add_c as u32]))
                .unwrap();
            write_all_strips(&mut p, src);
            p.write_directory().unwrap();
        }
        let linfo = run_tiffinfo(&r_lerc);
        assert!(linfo.contains("LERC"), "tiffinfo missing LERC: {linfo}");
        assert!(
            linfo.contains("LercParameters"),
            "tiffinfo missing LercParameters: {linfo}"
        );
        let r_lerc_dec = tmp.path(&format!("c_dec_{tag}.tif"));
        run_tiffcp(&["-c", "none"], &r_lerc, &r_lerc_dec);
        let mut r_ld = TiffPipeline::open(Box::new(FileIo::open_str(&r_lerc_dec, "r").unwrap()), "r").unwrap();
        assert_eq!(&read_strips_concat(&mut r_ld), src);

        let c_src = if is_f32 { &base_f32 } else { &base_rgb };
        let c_lerc = tmp.path(&format!("c_{tag}.tif"));
        run_tiffcp(&["-8", "-B", "-c", c_opt, "-r", "16"], c_src, &c_lerc);
        let mut r_cl = TiffPipeline::open(Box::new(FileIo::open_str(&c_lerc, "r").unwrap()), "r").unwrap();
        assert_eq!(&read_strips_concat(&mut r_cl), src);
    }

    // 5. JBIG bidirectional (classic + BigTIFF+BE) under feature `jbig`
    #[cfg(feature = "jbig")]
    {
        let bw: Vec<u8> = (0..(4 * h as usize)).map(|i| ((i * 29 + 3) & 0xFF) as u8).collect();
        for (mode, cp_args) in [("wl", &["-c", "jbig"][..]), ("w8b", &["-8", "-B", "-c", "jbig"][..])] {
            let r_jbig = tmp.path(&format!("rust_jbig_{mode}.tif"));
            {
                let mut p = TiffPipeline::create(Box::new(FileIo::open_str(&r_jbig, mode).unwrap()), mode).unwrap();
                configure_stripped(&mut p, w, h, 1, 1, PHOTOMETRIC_MINISWHITE, SAMPLEFORMAT_UINT, COMPRESSION_JBIG, h);
                write_all_strips(&mut p, &bw);
                p.write_directory().unwrap();
            }
            let jinfo = run_tiffinfo(&r_jbig);
            assert!(jinfo.contains("ISO JBIG"), "tiffinfo missing ISO JBIG ({mode}): {jinfo}");
            let c_dec = tmp.path(&format!("c_dec_jbig_{mode}.tif"));
            run_tiffcp(&["-c", "none"], &r_jbig, &c_dec);
            let mut rd = TiffPipeline::open(Box::new(FileIo::open_str(&c_dec, "r").unwrap()), "r").unwrap();
            assert_eq!(read_strips_concat(&mut rd), bw);

            let c_jbig = tmp.path(&format!("c_jbig_{mode}.tif"));
            run_tiffcp(cp_args, &c_dec, &c_jbig);
            let mut rj = TiffPipeline::open(Box::new(FileIo::open_str(&c_jbig, "r").unwrap()), "r").unwrap();
            assert_eq!(read_strips_concat(&mut rj), bw);
        }
    }

    // 6. OJPEG differential:
    //    (a) YCbCr [2, 2] OJPEG vs `/usr/bin/tiffinfo -d` decoded raw strip hex bytes
    //    (b) Grayscale (MINISBLACK, spp=1, non-subsampled) OJPEG vs `/usr/bin/tiffcp -c none`
    {
        let (ow, oh) = (16_u32, 16_u32);
        let rgb_o = gen_rgb_gradient(ow, oh);
        let j_y = jpeg_bridge_encode_image(
            COMPRESSION_OJPEG,
            &rgb_o,
            ow,
            oh,
            3,
            JPEG_ENC_MODE_YCBCR_FROM_RGB,
            92,
            0,
            2,
            2,
            0,
            -1,
            0,
        )
        .unwrap();
        let py = split_jpeg_tables_and_ecs(j_y.as_slice());
        let (io_oy, buf_oy) = SharedIo::new_rw();
        {
            let mut wpy = TiffPipeline::create(Box::new(io_oy), "wl").unwrap();
            configure_stripped(&mut wpy, ow, oh, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_OJPEG, oh);
            wpy.write_raw_strip(0, &py.ecs).unwrap();
            let (mut q_o, mut dc_o, mut ac_o) = (Vec::new(), Vec::new(), Vec::new());
            {
                let mut raw = buf_oy.lock().unwrap();
                for q in &py.q_tables {
                    q_o.push(raw.len() as u32);
                    raw.extend_from_slice(q);
                }
                for d in &py.dc_tables {
                    dc_o.push(raw.len() as u32);
                    raw.extend_from_slice(d);
                }
                for a in &py.ac_tables {
                    ac_o.push(raw.len() as u32);
                    raw.extend_from_slice(a);
                }
            }
            wpy.set_field(TIFFTAG_JPEGPROC, TagValue::Short(vec![JPEGPROC_BASELINE])).unwrap();
            wpy.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])).unwrap();
            wpy.set_field(TIFFTAG_JPEGQTABLES, TagValue::Long(q_o)).unwrap();
            wpy.set_field(TIFFTAG_JPEGDCTABLES, TagValue::Long(dc_o)).unwrap();
            wpy.set_field(TIFFTAG_JPEGACTABLES, TagValue::Long(ac_o)).unwrap();
            wpy.write_directory().unwrap();
        }
        let oy_path = tmp.path("diff_ojpeg_ycbcr.tif");
        fs::write(&oy_path, &*buf_oy.lock().unwrap()).unwrap();
        let mut r_oy = TiffPipeline::open(Box::new(SharedIo::read_only(buf_oy)), "r").unwrap();
        let rust_oy = read_strips_concat(&mut r_oy);
        let tiffinfo_d = run_tiffinfo_args(&["-d"], &oy_path);
        let c_oy = parse_tiffinfo_strip0_hex(&tiffinfo_d);
        assert_eq!(c_oy, rust_oy, "OJPEG [2,2] raw YCbCr strip vs tiffinfo -d:\n{tiffinfo_d}");

        // (b) Grayscale MINISBLACK non-subsampled OJPEG -> `/usr/bin/tiffcp -c none`
        let gray_o: Vec<u8> = (0..(ow * oh)).map(|i| ((i * 7 + 23) % 240) as u8).collect();
        let j_g = jpeg_bridge_encode_image(
            COMPRESSION_OJPEG,
            &gray_o,
            ow,
            oh,
            1,
            JPEG_ENC_MODE_GRAY,
            95,
            0,
            1,
            1,
            0,
            -1,
            0,
        )
        .unwrap();
        let pg = split_jpeg_tables_and_ecs(j_g.as_slice());
        let (io_og, buf_og) = SharedIo::new_rw();
        {
            let mut wpg = TiffPipeline::create(Box::new(io_og), "wl").unwrap();
            configure_stripped(&mut wpg, ow, oh, 8, 1, PHOTOMETRIC_MINISBLACK, SAMPLEFORMAT_UINT, COMPRESSION_OJPEG, oh);
            wpg.write_raw_strip(0, &pg.ecs).unwrap();
            let (mut q_o, mut dc_o, mut ac_o) = (Vec::new(), Vec::new(), Vec::new());
            {
                let mut raw = buf_og.lock().unwrap();
                for q in &pg.q_tables {
                    q_o.push(raw.len() as u32);
                    raw.extend_from_slice(q);
                }
                for d in &pg.dc_tables {
                    dc_o.push(raw.len() as u32);
                    raw.extend_from_slice(d);
                }
                for a in &pg.ac_tables {
                    ac_o.push(raw.len() as u32);
                    raw.extend_from_slice(a);
                }
            }
            wpg.set_field(TIFFTAG_JPEGPROC, TagValue::Short(vec![JPEGPROC_BASELINE])).unwrap();
            wpg.set_field(TIFFTAG_JPEGQTABLES, TagValue::Long(q_o)).unwrap();
            wpg.set_field(TIFFTAG_JPEGDCTABLES, TagValue::Long(dc_o)).unwrap();
            wpg.set_field(TIFFTAG_JPEGACTABLES, TagValue::Long(ac_o)).unwrap();
            wpg.write_directory().unwrap();
        }
        let og_path = tmp.path("diff_ojpeg_gray.tif");
        fs::write(&og_path, &*buf_og.lock().unwrap()).unwrap();
        let og_dec = tmp.path("c_dec_ojpeg_gray.tif");
        run_tiffcp(&["-c", "none"], &og_path, &og_dec);
        let mut r_og = TiffPipeline::open(Box::new(SharedIo::read_only(buf_og)), "r").unwrap();
        let rust_og = read_strips_concat(&mut r_og);
        let mut c_og_r = TiffPipeline::open(Box::new(FileIo::open_str(&og_dec, "r").unwrap()), "r").unwrap();
        let c_og = read_strips_concat(&mut c_og_r);
        assert_eq!(c_og, rust_og, "OJPEG gray decode vs tiffcp -c none");
        assert_rmse_bounded(&gray_o, &rust_og, 10.0, "OJPEG gray vs source");
    }
}

#[test]
fn test_stage4_bug_057_058_rplus_and_into_document_regressions() {
    let tmp = TempDirGuard::new("bug057_058");
    let (w, h) = (32_u32, 32_u32);
    let rgb = gen_rgb_gradient(w, h);

    // BUG-057(a): "r+" q=20 JPEG open/rewrite preserves original q=20 JPEGTables & pixels.
    {
        let (io, buf) = SharedIo::new_rw();
        {
            let mut p = TiffPipeline::create(Box::new(io), "wl").unwrap();
            configure_stripped(&mut p, w, h, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
            p.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                .unwrap();
            p.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![20])).unwrap();
            p.set_field(
                TIFFTAG_JPEGTABLESMODE,
                TagValue::SLong(vec![JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF]),
            )
            .unwrap();
            write_all_strips(&mut p, &rgb);
            p.write_directory().unwrap();
        }
        let orig_tables = {
            let r = TiffPipeline::open(Box::new(SharedIo::read_only(Arc::clone(&buf))), "r").unwrap();
            r.get_field(TIFFTAG_JPEGTABLES)
                .expect("q=20 JPEG must persist JPEGTables")
                .into_owned()
        };
        assert!(!orig_tables.as_bytes().unwrap_or(&[]).is_empty());

        let mut rp = TiffPipeline::open(
            Box::new(SharedIo {
                buf: Arc::clone(&buf),
                writable: true,
            }),
            "r+",
        )
        .unwrap();
        rp.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        let half = rgb.len() / 2;
        let mut s0 = vec![0_u8; half];
        rp.read_encoded_strip(0, &mut s0).unwrap();
        assert_rmse_bounded(&rgb[..half], &s0, 32.0, "BUG-057 r+ JPEG read strip 0");
        rp.set_field(TIFFTAG_SOFTWARE, TagValue::Ascii("bug057-rewrite".into()))
            .unwrap();
        rp.checkpoint_directory().unwrap();

        let mut r2 = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        assert_eq!(r2.get_field(TIFFTAG_JPEGTABLES).as_deref(), Some(&orig_tables));
        r2.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut r2), 32.0, "BUG-057 r+ rewritten JPEG");
    }

    // BUG-057(b): "r+" OJPEG open succeeds and preserves existing metadata/strip decodes.
    {
        let (ow, oh) = (16_u32, 16_u32);
        let rgb_o = gen_rgb_gradient(ow, oh);
        let j = jpeg_bridge_encode_image(
            COMPRESSION_OJPEG,
            &rgb_o,
            ow,
            oh,
            3,
            JPEG_ENC_MODE_YCBCR_FROM_RGB,
            92,
            0,
            1,
            1,
            0,
            -1,
            0,
        )
        .unwrap();
        let p_o = split_jpeg_tables_and_ecs(j.as_slice());
        let (io, buf) = SharedIo::new_rw();
        {
            let mut wp = TiffPipeline::create(Box::new(io), "wl").unwrap();
            configure_stripped(&mut wp, ow, oh, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_OJPEG, oh);
            wp.write_raw_strip(0, &p_o.ecs).unwrap();
            let (mut qo, mut dco, mut aco) = (Vec::new(), Vec::new(), Vec::new());
            {
                let mut raw = buf.lock().unwrap();
                for q in &p_o.q_tables {
                    qo.push(raw.len() as u32);
                    raw.extend_from_slice(q);
                }
                for d in &p_o.dc_tables {
                    dco.push(raw.len() as u32);
                    raw.extend_from_slice(d);
                }
                for a in &p_o.ac_tables {
                    aco.push(raw.len() as u32);
                    raw.extend_from_slice(a);
                }
            }
            wp.set_field(TIFFTAG_JPEGPROC, TagValue::Short(vec![JPEGPROC_BASELINE])).unwrap();
            wp.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![1, 1])).unwrap();
            wp.set_field(TIFFTAG_JPEGQTABLES, TagValue::Long(qo)).unwrap();
            wp.set_field(TIFFTAG_JPEGDCTABLES, TagValue::Long(dco)).unwrap();
            wp.set_field(TIFFTAG_JPEGACTABLES, TagValue::Long(aco)).unwrap();
            wp.write_directory().unwrap();
        }
        let mut rp = TiffPipeline::open(
            Box::new(SharedIo {
                buf: Arc::clone(&buf),
                writable: true,
            }),
            "r+",
        )
        .unwrap();
        let got_before = read_strips_concat(&mut rp);
        assert_eq!(got_before.len(), (ow * oh * 3) as usize);
        assert!(rp.write_encoded_strip(0, &got_before).is_err());
        rp.set_field(TIFFTAG_SOFTWARE, TagValue::Ascii("ojpeg-rplus".into()))
            .unwrap();
        rp.checkpoint_directory().unwrap();
        let mut r2 = TiffPipeline::open(Box::new(SharedIo::read_only(buf)), "r").unwrap();
        assert_eq!(read_strips_concat(&mut r2), got_before);
    }

    // BUG-058(a): into_document() -> doc.write_directory() persists JPEG q=20 JPEGTables & ReferenceBlackWhite.
    {
        let bug58_jpg = tmp.path("bug58_jpeg_q20.tif");
        {
            let io = FileIo::open_str(&bug58_jpg, "wl").unwrap();
            let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
            configure_stripped(&mut pipe, w, h, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
            pipe.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                .unwrap();
            pipe.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![20])).unwrap();
            pipe.set_field(
                TIFFTAG_JPEGTABLESMODE,
                TagValue::SLong(vec![JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF]),
            )
            .unwrap();
            write_all_strips(&mut pipe, &rgb);
            let mut doc = pipe.into_document().unwrap();
            doc.write_directory().unwrap();
        }
        let info = run_tiffinfo(&bug58_jpg);
        assert!(info.contains("JPEG Tables:"), "BUG-058 missing JPEG Tables: {info}");
        assert!(
            info.contains("Reference Black/White:"),
            "BUG-058 missing Reference Black/White: {info}"
        );
        let dec = tmp.path("bug58_jpeg_q20_dec.tif");
        run_tiffcp(&["-c", "none"], &bug58_jpg, &dec);
        let mut r_dec = TiffPipeline::open(Box::new(FileIo::open_str(&dec, "r").unwrap()), "r").unwrap();
        assert_rmse_bounded(&rgb, &read_strips_concat(&mut r_dec), 32.0, "BUG-058 q=20 JPEG");

        let r_jpg = TiffPipeline::open(Box::new(FileIo::open_str(&bug58_jpg, "r").unwrap()), "r").unwrap();
        assert!(!r_jpg
            .get_field(TIFFTAG_JPEGTABLES)
            .unwrap()
            .as_bytes()
            .unwrap()
            .is_empty());
        assert_eq!(
            r_jpg.get_field(TIFFTAG_REFERENCEBLACKWHITE).as_deref(),
            Some(&TagValue::Rational(vec![
                (0, 1),
                (255, 1),
                (128, 1),
                (255, 1),
                (128, 1),
                (255, 1),
            ]))
        );
    }

    // BUG-058(b): into_document() -> doc.write_directory() persists LERC+ZSTD LERC_PARAMETERS.
    {
        let bug58_lerc = tmp.path("bug58_lerc_zstd.tif");
        {
            let io = FileIo::open_str(&bug58_lerc, "wl").unwrap();
            let mut pipe = TiffPipeline::create(Box::new(io), "wl").unwrap();
            configure_stripped(&mut pipe, w, h, 8, 3, PHOTOMETRIC_RGB, SAMPLEFORMAT_UINT, COMPRESSION_LERC, 16);
            pipe.set_field(
                TIFFTAG_LERC_ADD_COMPRESSION,
                TagValue::Long(vec![LERC_ADD_COMPRESSION_ZSTD as u32]),
            )
            .unwrap();
            write_all_strips(&mut pipe, &rgb);
            let mut doc = pipe.into_document().unwrap();
            doc.write_directory().unwrap();
        }
        let linfo = run_tiffinfo(&bug58_lerc);
        assert!(linfo.contains("LercParameters"), "BUG-058 missing LercParameters: {linfo}");
        let dec = tmp.path("bug58_lerc_dec.tif");
        run_tiffcp(&["-c", "none"], &bug58_lerc, &dec);
        let mut r_dec = TiffPipeline::open(Box::new(FileIo::open_str(&dec, "r").unwrap()), "r").unwrap();
        assert_eq!(read_strips_concat(&mut r_dec), rgb);

        let r_lerc = TiffPipeline::open(Box::new(FileIo::open_str(&bug58_lerc, "r").unwrap()), "r").unwrap();
        assert_eq!(
            r_lerc
                .doc()
                .current_dir()
                .get_field(TIFFTAG_LERC_PARAMETERS)
                .unwrap()
                .as_u32_slice(),
            Some(&[LERC_VERSION_2_4 as u32, LERC_ADD_COMPRESSION_ZSTD as u32][..])
        );
    }

    // JPEG COG workflow: explicit JPEGTables + defer striles -> write dir 0 -> write overview dir 1 ->
    // set_directory(0) (triggers read-mode JpegCodec::fixup_tags with io.strile_count() == 0!) ->
    // write tile -> force striles -> reopen & decode cleanly.
    {
        let cog_src = tmp.path("cog_src_jpeg.tif");
        let tile_rgb = vec![120_u8; 16 * 16 * 3];
        let shared_jtables = {
            let io = FileIo::open_str(&cog_src, "w").unwrap();
            let mut pipe = TiffPipeline::create(Box::new(io), "w").unwrap();
            configure_stripped(&mut pipe, 16, 16, 8, 3, PHOTOMETRIC_YCBCR, SAMPLEFORMAT_UINT, COMPRESSION_JPEG, 16);
            pipe.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                .unwrap();
            pipe.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![85])).unwrap();
            pipe.write_encoded_strip(0, &tile_rgb).unwrap();
            pipe.checkpoint_directory().unwrap();
            pipe.doc()
                .current_dir()
                .get_field(TIFFTAG_JPEGTABLES)
                .unwrap()
                .as_bytes()
                .unwrap()
                .to_vec()
        };

        let cog_jpg = tmp.path("cog_deferred_jpeg.tif");
        {
            let io = FileIo::open_str(&cog_jpg, "w+").unwrap();
            let mut pipe = TiffPipeline::create(Box::new(io), "w+").unwrap();
            let set_jpg_tile_tags = |p: &mut TiffPipeline| {
                p.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
                p.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
                p.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR]))
                    .unwrap();
                p.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
                    .unwrap();
                p.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG]))
                    .unwrap();
                p.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
                p.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                    .unwrap();
                p.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![85])).unwrap();
                p.set_field(TIFFTAG_JPEGTABLES, TagValue::Undefined(shared_jtables.clone()))
                    .unwrap();
            };

            set_jpg_tile_tags(&mut pipe);
            pipe.defer_strile_array_writing().unwrap();
            pipe.write_directory().unwrap();

            // Write overview directory #1 while IFD #0 still has deferred zero-count striles.
            set_jpg_tile_tags(&mut pipe);
            pipe.defer_strile_array_writing().unwrap();
            pipe.write_directory().unwrap();

            // Switch back to IFD #0 (reloads with io.strile_count() == 0) then encode tile 0 & force striles.
            assert!(pipe.set_directory(0).unwrap());
            pipe.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                .unwrap();
            pipe.write_encoded_tile(0, &tile_rgb).unwrap();
            pipe.force_strile_array_writing().unwrap();

            assert!(pipe.set_directory(1).unwrap());
            pipe.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
                .unwrap();
            pipe.write_encoded_tile(0, &tile_rgb).unwrap();
            pipe.force_strile_array_writing().unwrap();
        }

        let mut rp = TiffPipeline::open(Box::new(FileIo::open_str(&cog_jpg, "r").unwrap()), "r").unwrap();
        assert_eq!(rp.doc_mut().unwrap().number_of_directories().unwrap(), 2);
        rp.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        let tsz = rp.tile_size64().unwrap() as usize;
        assert_eq!(tsz, 16 * 16 * 3);
        let mut tile_got = vec![0_u8; tsz];
        assert_eq!(rp.read_encoded_tile(0, &mut tile_got).unwrap(), tsz);
        assert!(
            tile_got.iter().all(|&b| b.abs_diff(120) <= 4),
            "IFD #0 decoded tile deviated > 4 from 120"
        );

        assert!(rp.set_directory(1).unwrap());
        rp.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RGB]))
            .unwrap();
        let ovr_tsz = rp.tile_size64().unwrap() as usize;
        assert_eq!(ovr_tsz, 16 * 16 * 3);
        let mut ovr_got = vec![0_u8; ovr_tsz];
        assert_eq!(rp.read_encoded_tile(0, &mut ovr_got).unwrap(), ovr_tsz);
        assert!(
            ovr_got.iter().all(|&b| b.abs_diff(120) <= 4),
            "IFD #1 decoded tile deviated > 4 from 120"
        );
    }
}
