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

use std::ffi::c_char;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_JPEG, FILLORDER_LSB2MSB, JPEGCOLORMODE_RAW, JPEGCOLORMODE_RGB,
    JPEGTABLESMODE_HUFF, JPEGTABLESMODE_QUANT, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_MINISWHITE,
    PHOTOMETRIC_RGB, PHOTOMETRIC_SEPARATED, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG,
    PLANARCONFIG_SEPARATE, SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION,
    TIFFTAG_FILLORDER, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_JPEGCOLORMODE,
    TIFFTAG_JPEGQUALITY, TIFFTAG_JPEGTABLES, TIFFTAG_JPEGTABLESMODE, TIFFTAG_PHOTOMETRIC,
    TIFFTAG_PLANARCONFIG, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_TILELENGTH,
    TIFFTAG_TILEWIDTH, TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext, NoopCodecIoContext};
use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler, OpenAccess};
use tiff_io::tag_value::TagValue;

use super::*;
use crate::pipeline::TiffPipeline;
use crate::registry::CodecRegistry;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "libtiff_rs_jpeg_{prefix}_{}_{}",
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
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

fn pipeline_bytes(pipe: TiffPipeline) -> Vec<u8> {
    let mut doc = pipe.into_document().expect("into_document");
    let len = doc.io_size().expect("io_size") as usize;
    let mut buf = vec![0_u8; len];
    if len > 0 {
        doc.read_raw_at(0, &mut buf).expect("read_raw_at");
    }
    buf
}

fn default_dir(width: u32, length: u32, spp: u16, photometric: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        width,
        length,
        rows_per_strip: length,
        bits_per_sample: 8,
        samples_per_pixel: spp,
        sample_format: SAMPLEFORMAT_UINT,
        planar_config: PLANARCONFIG_CONTIG,
        photometric,
        compression: COMPRESSION_JPEG,
        ycbcr_subsampling: [2, 2],
        ..Default::default()
    }
}

fn make_chunk(width: u32, rows: u32, spp: u16, photometric: u16, planar: u16) -> ChunkInfo {
    ChunkInfo {
        index: 0,
        width,
        rows,
        bits_per_sample: 8,
        samples_per_pixel: spp,
        sample_format: SAMPLEFORMAT_UINT,
        planar_config: planar,
        photometric,
        ..ChunkInfo::default()
    }
}

fn assert_max_diff(a: &[u8], b: &[u8], max_tol: u8) {
    assert_eq!(a.len(), b.len(), "buffer length mismatch");
    let worst = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0);
    assert!(
        worst <= max_tol,
        "max pixel error {worst} exceeded tolerance {max_tol}"
    );
}

struct MockCodecIo {
    offset_res: TiffResult<u64>,
    count_res: TiffResult<u64>,
    payload: Vec<u8>,
    tracker: AllocTracker,
    diags: Mutex<Vec<Diagnostic>>,
}

impl MockCodecIo {
    fn new(payload: Vec<u8>) -> Self {
        let len = payload.len() as u64;
        Self {
            offset_res: Ok(64),
            count_res: Ok(len),
            payload,
            tracker: AllocTracker::default(),
            diags: Mutex::new(Vec::new()),
        }
    }
}

impl CodecIoContext for MockCodecIo {
    fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        if offset != 64 {
            return Ok(0);
        }
        let n = buf.len().min(self.payload.len());
        buf[..n].copy_from_slice(&self.payload[..n]);
        Ok(n)
    }

    fn strile_count(&self) -> u64 {
        1
    }

    fn strile_offset(&mut self, index: u64) -> TiffResult<u64> {
        assert_eq!(index, 0);
        self.offset_res.clone()
    }

    fn strile_byte_count(&mut self, index: u64) -> TiffResult<u64> {
        assert_eq!(index, 0);
        self.count_res.clone()
    }

    fn emit_diagnostic(&self, diag: &Diagnostic) {
        self.diags.lock().expect("lock diags").push(diag.clone());
    }

    fn tracker(&mut self) -> &mut AllocTracker {
        &mut self.tracker
    }
}

fn jpeg_registry() -> CodecRegistry {
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(JpegCodec::new()));
    reg
}

fn find_marker(jpeg: &[u8], marker_lo: u8) -> Option<usize> {
    let mut i = 0;
    while i + 1 < jpeg.len() {
        if jpeg[i] == 0xFF {
            let m = jpeg[i + 1];
            if m == marker_lo {
                return Some(i);
            }
            if m == 0xD8 || m == 0xD9 || m == 0x00 || (0xD0..=0xD7).contains(&m) {
                i += 2;
                continue;
            }
            if i + 3 < jpeg.len() {
                let seg_len = u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]) as usize;
                i = i.saturating_add(2 + seg_len);
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Builds a synthetic progressive (`SOF2`) JPEG stream from a baseline encode so
/// `libjpeg-turbo`'s virtual-array `max_memory_to_use` cap can be tested deterministically.
fn build_progressive_jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            rgb.push(((x * 13 + y * 7) % 256) as u8);
            rgb.push(((x * 5 + y * 19) % 256) as u8);
            rgb.push(((x * 23 + y * 3) % 256) as u8);
        }
    }
    let baseline = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb,
        width,
        height,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        75,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .expect("encode baseline");
    let src = baseline.as_slice();
    let sof_pos = find_marker(src, 0xC0).expect("SOF0");
    let sos_pos = find_marker(src, 0xDA).expect("SOS");
    let mut prog = Vec::with_capacity(src.len() + 4);
    prog.extend_from_slice(&src[..sos_pos]);
    prog[sof_pos + 1] = 0xC2;
    let sos_len = u16::from_be_bytes([src[sos_pos + 2], src[sos_pos + 3]]) as usize;
    prog.extend_from_slice(&src[sos_pos..sos_pos + 2 + sos_len - 3]);
    prog.extend_from_slice(&[0x00, 0x00, 0x00]);
    prog.extend_from_slice(&src[sos_pos + 2 + sos_len..]);
    prog
}

#[test]
fn test_jpeg_codec_basics_and_pseudo_tags() {
    let mut codec = JpegCodec::default();
    assert_eq!(codec.scheme(), COMPRESSION_JPEG);
    assert_eq!(codec.name(), "JPEG");
    assert!(codec.can_decode());
    assert!(codec.can_encode());
    assert_eq!(codec.quality(), 75);
    assert_eq!(codec.color_mode(), JPEGCOLORMODE_RAW);
    assert_eq!(
        codec.tables_mode(),
        JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF
    );
    assert_eq!(codec.ycbcr_subsampling(), [2, 2]);
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGTABLES));
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGQUALITY));
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGCOLORMODE));
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGTABLESMODE));

    // Directory mirror tags return Ok(false) so TiffDocument still owns them.
    assert!(!codec
        .vset_field(TIFFTAG_PHOTOMETRIC, CodecFieldVal::U16(PHOTOMETRIC_YCBCR))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_SAMPLESPERPIXEL, CodecFieldVal::U16(3))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_PLANARCONFIG, CodecFieldVal::U16(PLANARCONFIG_CONTIG))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_BITSPERSAMPLE, CodecFieldVal::U16(8))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![2, 1]))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![4]))
        .unwrap());
    assert_eq!(codec.ycbcr_subsampling(), [2, 1]);
    assert!(!codec
        .vset_field(TIFFTAG_IMAGELENGTH, CodecFieldVal::U32(64))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_COMPRESSION, CodecFieldVal::U16(7))
        .unwrap());

    // Quality updates + type flexibility + invalid quality errors
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::U16(90))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGQUALITY),
        Some(CodecFieldVal::I32(90))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::U32(55))
        .unwrap());
    assert_eq!(codec.quality(), 55);
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(0))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(101))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::U32(u32::MAX))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::Bytes(vec![1]))
        .is_err());

    // Color mode updates
    assert!(codec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RGB))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGCOLORMODE),
        Some(CodecFieldVal::I32(JPEGCOLORMODE_RGB))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(2))
        .is_err());

    // Tables mode updates & cache invalidation
    let dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    codec.setup_encode(&dir).unwrap();
    assert!(codec.vget_field(TIFFTAG_JPEGTABLES).is_some());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(80))
        .unwrap());
    assert!(codec.vget_field(TIFFTAG_JPEGTABLES).is_none());
    codec.setup_encode(&dir).unwrap();
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(JPEGTABLESMODE_QUANT))
        .unwrap());
    assert!(codec.vget_field(TIFFTAG_JPEGTABLES).is_none());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGTABLESMODE),
        Some(CodecFieldVal::I32(JPEGTABLESMODE_QUANT))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(0))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(4))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(-1))
        .is_err());

    // Explicit JPEGTables overrides auto regeneration
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLES, CodecFieldVal::Bytes(vec![0xFF, 0xD8, 0xFF, 0xD9]))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLES, CodecFieldVal::Bytes(vec![]))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLES, CodecFieldVal::I32(1))
        .is_err());
    let _ = codec.vset_field(TIFFTAG_PHOTOMETRIC, CodecFieldVal::U16(PHOTOMETRIC_RGB));
    assert!(codec.vget_field(TIFFTAG_JPEGTABLES).is_some());

    // print_dir, clone_codec, set_max_ratio, cleanup
    let mut printed = String::new();
    codec.print_dir(&mut printed, 0).unwrap();
    assert!(printed.contains("JPEG Tables: (4 bytes)"));
    let cloned = codec.clone_codec();
    assert_eq!(
        cloned.vget_field(TIFFTAG_JPEGQUALITY),
        Some(CodecFieldVal::I32(80))
    );
    assert_eq!(codec.vget_field(TIFFTAG_COMPRESSION), None);

    codec.set_max_ratio(40);
    codec.cleanup();
    assert_eq!(codec.quality(), 75);
    let mut empty_print = String::new();
    codec.print_dir(&mut empty_print, 0).unwrap();
    assert!(empty_print.is_empty());
}

#[test]
fn test_jpeg_upsampled_mcu_defaults_and_user_layout() {
    let mut codec = JpegCodec::new();
    assert!(!codec.is_upsampled());
    assert!(codec.handles_fill_order());
    // Default subsampling [2, 2] -> vertical MCU extent 16 regardless of photometric
    assert_eq!(codec.default_strip_size(0), 16);
    assert_eq!(codec.default_strip_size(1), 16);
    assert_eq!(codec.default_strip_size(8), 16);
    assert_eq!(codec.default_strip_size(16), 16);
    assert_eq!(codec.default_strip_size(17), 32);
    assert_eq!(codec.default_strip_size(u32::MAX), (u32::MAX / 16) * 16);
    assert_eq!(codec.default_tile_size(0, 0), (256, 256));
    assert_eq!(codec.default_tile_size(13, 17), (16, 32));

    // When image_length is set and s >= image_length, default_strip_size leaves s unrounded
    codec
        .vset_field(TIFFTAG_IMAGELENGTH, CodecFieldVal::U32(20))
        .unwrap();
    assert_eq!(codec.default_strip_size(10), 16);
    assert_eq!(codec.default_strip_size(20), 20);
    assert_eq!(codec.default_strip_size(25), 25);

    codec
        .vset_field(TIFFTAG_PHOTOMETRIC, CodecFieldVal::U16(PHOTOMETRIC_YCBCR))
        .unwrap();
    codec
        .vset_field(TIFFTAG_SAMPLESPERPIXEL, CodecFieldVal::U16(3))
        .unwrap();
    codec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![4, 2]))
        .unwrap();
    assert!(!codec.is_upsampled());
    assert_eq!(codec.default_strip_size(1), 16);
    assert_eq!(codec.default_strip_size(17), 32);
    assert_eq!(codec.default_tile_size(13, 17), (32, 32));

    let mut dir_raw = default_dir(13, 20, 3, PHOTOMETRIC_YCBCR);
    dir_raw.ycbcr_subsampling = [2, 2];
    let layout = codec.user_layout(&dir_raw, 13, 1, false).unwrap().unwrap();
    assert_eq!(layout.bits_per_sample, 8);
    assert_eq!(layout.row_bytes, 21);
    let layout2 = codec.user_layout(&dir_raw, 13, 3, false).unwrap().unwrap();
    // samplingrow_size = 7 * 6 = 42 -> row_bytes = 42 / 2 = 21 even for odd rows=3
    assert_eq!(layout2.row_bytes, 21);
    assert_eq!(layout2.expected_decoded_bytes, 7 * 2 * 6);
    // width=2, rows=3, sub=[2,2]: yblock=6, total=12 (divisible by 3!), row_bytes still 6/2 = 3
    let (odd_rb, odd_tot) = ycbcr_packed_layout(COMPRESSION_JPEG, 2, 3, [2, 2]).unwrap();
    assert_eq!((odd_rb, odd_tot), (3, 12));
    assert!(codec.user_layout(&dir_raw, 16, 4, true).unwrap().is_some());

    // Upsampled mode suppresses raw packed user_layout
    codec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RGB))
        .unwrap();
    assert!(codec.is_upsampled());
    assert!(codec.user_layout(&dir_raw, 16, 16, false).unwrap().is_none());

    // Subsampling helpers & overflow errors
    assert!(validate_ycbcr_subsampling(COMPRESSION_JPEG, [3, 1]).is_err());
    assert!(validate_ycbcr_subsampling(COMPRESSION_JPEG, [2, 0]).is_err());
    assert!(ycbcr_packed_layout(COMPRESSION_JPEG, u32::MAX, u32::MAX, [2, 2]).is_err());
}

#[test]
fn test_jpeg_roundtrip_gray_rgb_cmyk_unknown() {
    for &tmode in &[
        JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF,
        0,
        JPEGTABLESMODE_QUANT,
        JPEGTABLESMODE_HUFF,
    ] {
        let mut enc = JpegCodec::new();
        enc.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(95))
            .unwrap();
        enc.vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(tmode))
            .unwrap();
        let mut dir = default_dir(19, 13, 1, PHOTOMETRIC_MINISBLACK);
        let mut noop = NoopCodecIoContext::default();
        dir.read_mode = false;
        enc.fixup_tags(&mut dir, &mut noop).unwrap();
        enc.setup_encode(&dir).unwrap();
        enc.pre_encode(0, &dir).unwrap();
        let input: Vec<u8> = (0..(19 * 13)).map(|i| ((i * 11) % 256) as u8).collect();
        let chunk = make_chunk(19, 13, 1, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG);
        let mut compressed = Vec::new();
        let mut tr = AllocTracker::default();
        enc.encode_chunk(&input, &mut compressed, &chunk, &mut tr).unwrap();
        enc.post_encode().unwrap();

        let mut dec = JpegCodec::new();
        let mut rdir = dir.clone();
        rdir.read_mode = true;
        dec.setup_decode(&rdir, &mut noop).unwrap();
        dec.pre_decode(0, &rdir).unwrap();
        let mut decoded = vec![0u8; input.len()];
        let n = dec
            .decode_chunk(&compressed, &mut decoded, &chunk, &mut tr)
            .unwrap();
        assert_eq!(n, decoded.len());
        assert_max_diff(&input, &decoded, 16);
    }

    // Large noisy 128x128 RGB image exercises libtiff_rs_empty_output_buffer / realloc growth (>512 bytes)
    let w = 128_u32;
    let h = 128_u32;
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let mut state = 0x1234_5678_u32;
    for _ in 0..(w * h * 3) {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        rgb.push((state >> 24) as u8);
    }
    let mut enc = JpegCodec::new();
    enc.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(95))
        .unwrap();
    let mut dir = default_dir(w, h, 3, PHOTOMETRIC_RGB);
    dir.read_mode = false;
    let mut noop = NoopCodecIoContext::default();
    enc.fixup_tags(&mut dir, &mut noop).unwrap();
    enc.setup_encode(&dir).unwrap();
    let chunk = make_chunk(w, h, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut compressed = Vec::new();
    let mut tr = AllocTracker::default();
    enc.encode_chunk(&rgb, &mut compressed, &chunk, &mut tr).unwrap();
    assert!(compressed.len() > 2048, "expected destination buffer growth");
    let mut dec = JpegCodec::new();
    let mut rdir = dir.clone();
    rdir.read_mode = true;
    dec.setup_decode(&rdir, &mut noop).unwrap();
    let mut decoded = vec![0u8; rgb.len()];
    let n = dec
        .decode_chunk(&compressed, &mut decoded, &chunk, &mut tr)
        .unwrap();
    assert_eq!(n, rgb.len());

    // CMYK (PHOTOMETRIC_SEPARATED, 4 spp) & Unknown 3-comp / 4-comp
    for &(spp, phot) in &[
        (4_u16, PHOTOMETRIC_SEPARATED),
        (3_u16, PHOTOMETRIC_MINISWHITE),
        (4_u16, PHOTOMETRIC_RGB),
    ] {
        let mut enc = JpegCodec::new();
        enc.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(98))
            .unwrap();
        let mut d = default_dir(16, 16, spp, phot);
        d.read_mode = false;
        enc.fixup_tags(&mut d, &mut noop).unwrap();
        enc.setup_encode(&d).unwrap();
        let inp: Vec<u8> = (0..(16 * 16 * usize::from(spp)))
            .map(|i| ((i * 7 + 30) % 200 + 28) as u8)
            .collect();
        let c = make_chunk(16, 16, spp, phot, PLANARCONFIG_CONTIG);
        let mut out = Vec::new();
        enc.encode_chunk(&inp, &mut out, &c, &mut tr).unwrap();
        let mut dec = JpegCodec::new();
        d.read_mode = true;
        dec.setup_decode(&d, &mut noop).unwrap();
        let mut got = vec![0u8; inp.len()];
        let n = dec.decode_chunk(&out, &mut got, &c, &mut tr).unwrap();
        assert_eq!(n, inp.len());
        assert_max_diff(&inp, &got, 20);
    }
}

#[test]
fn test_jpeg_roundtrip_ycbcr_raw_and_upsampled() {
    let mut tr = AllocTracker::default();
    let mut noop = NoopCodecIoContext::default();

    for &sub in &[[1_u16, 1], [2, 1], [1, 2], [2, 2], [4, 2]] {
        let (w, h) = (19_u32, 13_u32);
        let mut enc = JpegCodec::new();
        enc.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(95))
            .unwrap();
        enc.vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RGB))
            .unwrap();
        let mut dir = default_dir(w, h, 3, PHOTOMETRIC_YCBCR);
        dir.ycbcr_subsampling = sub;
        dir.read_mode = false;
        enc.fixup_tags(&mut dir, &mut noop).unwrap();
        enc.setup_encode(&dir).unwrap();
        let rgb: Vec<u8> = (0..(w * h))
            .flat_map(|i| {
                let v = ((i * 5) % 180 + 40) as u8;
                [v, v.saturating_add(10), v.saturating_sub(10)]
            })
            .collect();
        let chunk = make_chunk(w, h, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
        let mut jpeg = Vec::new();
        enc.encode_chunk(&rgb, &mut jpeg, &chunk, &mut tr).unwrap();

        let mut dec = JpegCodec::new();
        dec.vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RGB))
            .unwrap();
        dir.read_mode = true;
        dec.setup_decode(&dir, &mut noop).unwrap();
        let mut got_rgb = vec![0u8; rgb.len()];
        let n = dec
            .decode_chunk(&jpeg, &mut got_rgb, &chunk, &mut tr)
            .unwrap();
        assert_eq!(n, rgb.len());
        assert_max_diff(&rgb, &got_rgb, 28);

        for &(rw, rh) in &[(13_u32, 20_u32), (17, 1)] {
            let mut raw_enc = JpegCodec::new();
            raw_enc
                .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(98))
                .unwrap();
            let mut rdir = default_dir(rw, rh, 3, PHOTOMETRIC_YCBCR);
            rdir.ycbcr_subsampling = sub;
            rdir.read_mode = false;
            raw_enc.fixup_tags(&mut rdir, &mut noop).unwrap();
            raw_enc.setup_encode(&rdir).unwrap();

            let (_, raw_len) = ycbcr_packed_layout(COMPRESSION_JPEG, rw, rh, sub).unwrap();
            let mut raw_in = Vec::with_capacity(raw_len);
            let y_cnt = usize::from(sub[0]) * usize::from(sub[1]);
            for idx in 0..(raw_len / (y_cnt + 2)) {
                let yv = ((idx * 13) % 160 + 48) as u8;
                raw_in.extend(std::iter::repeat_n(yv, y_cnt));
                raw_in.push(128);
                raw_in.push(128);
            }
            let rchunk = make_chunk(rw, rh, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
            let mut raw_jpeg = Vec::new();
            raw_enc
                .encode_chunk(&raw_in, &mut raw_jpeg, &rchunk, &mut tr)
                .unwrap();

            let mut raw_dec = JpegCodec::new();
            rdir.read_mode = true;
            raw_dec.setup_decode(&rdir, &mut noop).unwrap();
            let mut raw_out = vec![0u8; raw_len];
            let dn = raw_dec
                .decode_chunk(&raw_jpeg, &mut raw_out, &rchunk, &mut tr)
                .unwrap();
            assert_eq!(dn, raw_len);
            assert_max_diff(&raw_in, &raw_out, 16);
        }
    }
}

#[test]
fn test_jpeg_separate_planes_rgb_and_ycbcr() {
    let mut tr = AllocTracker::default();
    let mut noop = NoopCodecIoContext::default();

    // Separate RGB and unsubsampled YCbCr [1,1]: full 16x16 per plane
    for (phot, sub) in [(PHOTOMETRIC_RGB, [1_u16, 1_u16]), (PHOTOMETRIC_YCBCR, [1, 1])] {
        let (w, h) = (16_u32, 16_u32);
        let mut enc = JpegCodec::new();
        enc.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(95))
            .unwrap();
        let mut dir = default_dir(w, h, 3, phot);
        dir.planar_config = PLANARCONFIG_SEPARATE;
        dir.ycbcr_subsampling = sub;
        dir.read_mode = false;
        enc.fixup_tags(&mut dir, &mut noop).unwrap();
        enc.setup_encode(&dir).unwrap();

        let expected_tlen = if phot == PHOTOMETRIC_YCBCR { 574 } else { 289 };
        assert_eq!(dir.jpeg_tables.as_ref().map(Vec::len), Some(expected_tlen));

        let mut planes_in = Vec::new();
        let mut planes_jpeg = Vec::new();
        for plane in 0..3_u16 {
            enc.pre_encode(plane, &dir).unwrap();
            let pdata: Vec<u8> = (0..(w * h))
                .map(|i| (((i * (u32::from(plane) + 3)) % 180) + 40) as u8)
                .collect();
            let chunk = make_chunk(w, h, 3, phot, PLANARCONFIG_SEPARATE);
            let mut comp = Vec::new();
            enc.encode_chunk(&pdata, &mut comp, &chunk, &mut tr).unwrap();
            planes_in.push(pdata);
            planes_jpeg.push(comp);
        }

        let mut dec = JpegCodec::new();
        dir.read_mode = true;
        dec.setup_decode(&dir, &mut noop).unwrap();
        for plane in 0..3_u16 {
            dec.pre_decode(plane, &dir).unwrap();
            let chunk = make_chunk(w, h, 3, phot, PLANARCONFIG_SEPARATE);
            let mut got = vec![0u8; (w * h) as usize];
            let n = dec
                .decode_chunk(&planes_jpeg[usize::from(plane)], &mut got, &chunk, &mut tr)
                .unwrap();
            assert_eq!(n, got.len());
            assert_max_diff(&planes_in[usize::from(plane)], &got, 20);
        }
    }

    // Separate YCbCr [2,2]: Y is 16x16, Cb/Cr chroma planes encode/decode 8x8 at top-left stride 16
    let (w, h) = (16_u32, 16_u32);
    let mut enc = JpegCodec::new();
    enc.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(95))
        .unwrap();
    let mut dir = default_dir(w, h, 3, PHOTOMETRIC_YCBCR);
    dir.planar_config = PLANARCONFIG_SEPARATE;
    dir.ycbcr_subsampling = [2, 2];
    dir.read_mode = false;
    enc.fixup_tags(&mut dir, &mut noop).unwrap();
    assert_eq!(dir.jpeg_tables.as_ref().map(Vec::len), Some(574));
    enc.setup_encode(&dir).unwrap();

    let mut planes_in = Vec::new();
    let mut planes_jpeg = Vec::new();
    for plane in 0..3_u16 {
        enc.pre_encode(plane, &dir).unwrap();
        let mut pdata = vec![0_u8; (w * h) as usize];
        for r in 0..h {
            for x in 0..w {
                if plane == 0 || (r < 8 && x < 8) {
                    pdata[(r * w + x) as usize] =
                        (((r * 16 + x) * (u32::from(plane) + 3)) % 180 + 40) as u8;
                }
            }
        }
        let chunk = make_chunk(w, h, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_SEPARATE);
        let mut comp = Vec::new();
        enc.encode_chunk(&pdata, &mut comp, &chunk, &mut tr).unwrap();
        let hdr = jpeg_bridge_peek_header(COMPRESSION_JPEG, dir.jpeg_tables.as_deref(), Some(&comp), 0)
            .unwrap();
        if plane == 0 {
            assert_eq!((hdr.width, hdr.height, hdr.comp_id[0], hdr.quant_tbl_no[0]), (16, 16, 0, 0));
        } else {
            assert_eq!(
                (hdr.width, hdr.height, hdr.comp_id[0], hdr.quant_tbl_no[0]),
                (8, 8, plane as u8, 1)
            );
        }
        planes_in.push(pdata);
        planes_jpeg.push(comp);
    }

    let mut dec = JpegCodec::new();
    dir.read_mode = true;
    dec.setup_decode(&dir, &mut noop).unwrap();
    for plane in 0..3_u16 {
        dec.pre_decode(plane, &dir).unwrap();
        let chunk = make_chunk(w, h, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_SEPARATE);
        let mut got = vec![0xAA_u8; (w * h) as usize];
        let n = dec
            .decode_chunk(&planes_jpeg[usize::from(plane)], &mut got, &chunk, &mut tr)
            .unwrap();
        assert_eq!(n, got.len());
        assert_max_diff(&planes_in[usize::from(plane)], &got, 20);
    }

    // Interop against system `tiffcp -c jpeg -p separate` if installed
    if Path::new("/usr/bin/tiffcp").exists() {
        let tmp = TempDirGuard::new("sep_ycbcr");
        let in_path = tmp.path("in.tif");
        let sep_path = tmp.path("sep.tif");
        let reg = jpeg_registry();
        let fio = FileIo::open(&in_path, OpenAccess::WriteTruncate).unwrap();
        let mut wp = TiffPipeline::create_with_registry(Box::new(fio), "wl", reg.clone()).unwrap();
        wp.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        wp.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        wp.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        wp.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        wp.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
            .unwrap();
        wp.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
            .unwrap();
        wp.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16])).unwrap();
        let rgb: Vec<u8> = (0..(16 * 16 * 3)).map(|i| ((i * 5) % 200 + 25) as u8).collect();
        wp.write_encoded_strip(0, &rgb).unwrap();
        wp.write_directory().unwrap();
        drop(wp);

        let status = Command::new("/usr/bin/tiffcp")
            .args(["-c", "jpeg", "-p", "separate"])
            .arg(&in_path)
            .arg(&sep_path)
            .status()
            .unwrap();
        assert!(status.success());
        let fio_r = FileIo::open(&sep_path, OpenAccess::Read).unwrap();
        let mut rp = TiffPipeline::open_with_options(
            Box::new(fio_r),
            "r",
            OpenOptions::default(),
            std::sync::Arc::new(NoopDiagnosticHandler),
            reg,
        )
        .unwrap();
        let mut y_got = vec![0_u8; 256];
        let mut cb_got = vec![0_u8; 256];
        let mut cr_got = vec![0_u8; 256];
        assert_eq!(rp.read_encoded_strip(0, &mut y_got).unwrap(), 256);
        assert_eq!(rp.read_encoded_strip(1, &mut cb_got).unwrap(), 256);
        assert_eq!(rp.read_encoded_strip(2, &mut cr_got).unwrap(), 256);
        assert!(y_got.iter().any(|&v| v > 0));
        // Outside top-left 8x8 chroma sub-plane is zero-padded matching LibTIFF
        assert!(cb_got[8 * 16..].iter().all(|&b| b == 0));
        assert!(cr_got[8..16].iter().all(|&b| b == 0));
    }
}

#[test]
fn test_jpeg_fixup_tags_and_subsampling_probe() {
    let rgb = vec![128_u8; 16 * 16 * 3];
    let strip0 = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        75,
        0,
        2,
        1,
        0,
        -1,
        0,
    )
    .unwrap();

    let mut codec = JpegCodec::new();
    let mut dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    dir.read_mode = true;
    dir.ycbcr_subsampling = [2, 2];
    let mut io = MockCodecIo::new(strip0.as_slice().to_vec());
    codec.fixup_tags(&mut dir, &mut io).unwrap();
    assert_eq!(dir.ycbcr_subsampling, [2, 1]);
    assert_eq!(codec.ycbcr_subsampling(), [2, 1]);
    assert!(io
        .diags
        .lock()
        .expect("lock diags")
        .iter()
        .any(|d| d.is_warning && d.module == "JPEGFixupTagsSubsampling"));

    let mut err_io = MockCodecIo::new(Vec::new());
    err_io.offset_res = Err(TiffError::from(std::io::Error::other("offset io failure")));
    assert!(codec.fixup_tags(&mut dir, &mut err_io).is_err());

    let mut err_io2 = MockCodecIo::new(Vec::new());
    err_io2.count_res = Err(TiffError::from(std::io::Error::other("count io failure")));
    assert!(codec.fixup_tags(&mut dir, &mut err_io2).is_err());

    let mut unsup_io = MockCodecIo::new(Vec::new());
    unsup_io.offset_res = Err(TiffError::Unsupported("none".into()));
    codec.fixup_tags(&mut dir, &mut unsup_io).unwrap();

    let mut zero_io = MockCodecIo::new(Vec::new());
    zero_io.count_res = Ok(0);
    codec.fixup_tags(&mut dir, &mut zero_io).unwrap();

    // Deferred striles / zero strile count skips strip-0 SOF probing cleanly without OutOfRange error.
    let mut deferred_noop = NoopCodecIoContext::new();
    codec.fixup_tags(&mut dir, &mut deferred_noop).unwrap();

    // Read-mode metadata inspection succeeds on 12-bit SOF0; setup_decode rejects != 8-bit
    let mut hdr12 = strip0.as_slice().to_vec();
    let sof = find_marker(&hdr12, 0xC0).unwrap();
    hdr12[sof + 4] = 12;
    let mut io12 = MockCodecIo::new(hdr12);
    codec.fixup_tags(&mut dir, &mut io12).unwrap();

    let mut wdir = default_dir(32, 32, 3, PHOTOMETRIC_YCBCR);
    wdir.read_mode = false;
    wdir.bits_per_sample = 16;
    assert!(codec
        .fixup_tags(&mut wdir, &mut NoopCodecIoContext::default())
        .is_err());

    wdir.bits_per_sample = 8;
    wdir.samples_per_pixel = 1;
    assert!(codec.setup_encode(&wdir).is_err());

    wdir.samples_per_pixel = 3;
    wdir.ycbcr_subsampling = [4, 4];
    assert!(codec.setup_encode(&wdir).is_err());

    wdir.ycbcr_subsampling = [2, 2];
    wdir.rows_per_strip = 8;
    assert!(codec.setup_encode(&wdir).is_err());

    wdir.rows_per_strip = 0;
    assert!(codec.setup_encode(&wdir).is_err());

    wdir.is_tiled = true;
    wdir.tile_width = 16;
    wdir.tile_length = 8;
    assert!(codec.setup_encode(&wdir).is_err());

    wdir.tile_width = 0;
    wdir.tile_length = 16;
    assert!(codec.setup_encode(&wdir).is_err());

    let mut bad_spp = default_dir(16, 16, 0, PHOTOMETRIC_MINISBLACK);
    bad_spp.planar_config = PLANARCONFIG_SEPARATE;
    assert!(codec.setup_encode(&bad_spp).is_err());
    bad_spp.planar_config = PLANARCONFIG_CONTIG;
    assert!(codec.setup_encode(&bad_spp).is_err());
    assert!(codec
        .setup_decode(&bad_spp, &mut NoopCodecIoContext::default())
        .is_err());
    bad_spp.samples_per_pixel = 2;
    codec.setup_encode(&bad_spp).unwrap();
    codec
        .setup_decode(&bad_spp, &mut NoopCodecIoContext::default())
        .unwrap();
    bad_spp.samples_per_pixel = 1;
    bad_spp.photometric = PHOTOMETRIC_YCBCR;
    assert!(codec
        .setup_decode(&bad_spp, &mut NoopCodecIoContext::default())
        .is_err());
    bad_spp.bits_per_sample = 16;
    assert!(codec
        .setup_decode(&bad_spp, &mut NoopCodecIoContext::default())
        .is_err());
}

#[test]
fn test_jpeg_pipeline_end_to_end_and_tiffcp_interop() {
    let reg = jpeg_registry();

    // 1. Pipeline YCbCr RGB-upsampled stripped round-trip
    let mem = Box::new(MemoryIo::new("mem_ycbcr_rgb"));
    let mut wr = TiffPipeline::create_with_registry(mem, "w", reg.clone()).unwrap();
    let (w, h) = (32_u32, 32_u32);
    wr.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
        .unwrap();
    wr.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
        .unwrap();
    wr.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    wr.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8]))
        .unwrap();
    wr.set_field(
        TIFFTAG_PLANARCONFIG,
        TagValue::Short(vec![PLANARCONFIG_CONTIG]),
    )
    .unwrap();
    wr.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR]))
        .unwrap();
    wr.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG]))
        .unwrap();
    wr.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16]))
        .unwrap();
    wr.set_field(TIFFTAG_JPEGQUALITY, TagValue::Long(vec![95]))
        .unwrap();
    wr.set_field(
        TIFFTAG_JPEGCOLORMODE,
        TagValue::Long(vec![JPEGCOLORMODE_RGB as u32]),
    )
    .unwrap();

    let rgb: Vec<u8> = (0..(w * h))
        .flat_map(|i| {
            let v = ((i * 3) % 180 + 36) as u8;
            [v, v.saturating_add(12), v.saturating_sub(12)]
        })
        .collect();
    let strip_bytes = (w * 16 * 3) as usize;
    wr.write_encoded_strip(0, &rgb[..strip_bytes]).unwrap();
    wr.write_encoded_strip(1, &rgb[strip_bytes..]).unwrap();
    wr.write_directory().unwrap();
    let bytes = pipeline_bytes(wr);

    let mut rd = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(bytes, "mem_ycbcr_rgb")),
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(NoopDiagnosticHandler),
        reg.clone(),
    )
    .unwrap();
    rd.set_field(
        TIFFTAG_JPEGCOLORMODE,
        TagValue::Long(vec![JPEGCOLORMODE_RGB as u32]),
    )
    .unwrap();
    let mut out0 = vec![0u8; strip_bytes];
    let mut out1 = vec![0u8; strip_bytes];
    assert_eq!(rd.read_encoded_strip(0, &mut out0).unwrap(), strip_bytes);
    assert_eq!(rd.read_encoded_strip(1, &mut out1).unwrap(), strip_bytes);
    assert_max_diff(&rgb[..strip_bytes], &out0, 28);
    assert_max_diff(&rgb[strip_bytes..], &out1, 28);

    // 2. Pipeline YCbCr RAW tiled round-trip exercising UserChunkLayout on tiles
    let mem_t = Box::new(MemoryIo::new("mem_ycbcr_tile"));
    let mut wt = TiffPipeline::create_with_registry(mem_t, "w", reg.clone()).unwrap();
    wt.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![24]))
        .unwrap();
    wt.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![20]))
        .unwrap();
    wt.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    wt.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8]))
        .unwrap();
    wt.set_field(
        TIFFTAG_PLANARCONFIG,
        TagValue::Short(vec![PLANARCONFIG_CONTIG]),
    )
    .unwrap();
    wt.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR]))
        .unwrap();
    wt.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG]))
        .unwrap();
    wt.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    wt.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    wt.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]))
        .unwrap();
    let (_, tile_raw_bytes) = ycbcr_packed_layout(COMPRESSION_JPEG, 16, 16, [2, 2]).unwrap();
    let tile_in = vec![128_u8; tile_raw_bytes];
    for tile in 0..4_u32 {
        wt.write_encoded_tile(tile, &tile_in).unwrap();
    }
    wt.write_directory().unwrap();
    let tile_bytes = pipeline_bytes(wt);

    let mut rt = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(tile_bytes, "mem_ycbcr_tile")),
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(NoopDiagnosticHandler),
        reg.clone(),
    )
    .unwrap();
    for tile in 0..4_u32 {
        let mut got = vec![0u8; tile_raw_bytes];
        assert_eq!(rt.read_encoded_tile(tile, &mut got).unwrap(), tile_raw_bytes);
        assert_max_diff(&tile_in, &got, 4);
    }

    // 3. Interoperability with system /usr/bin/tiffcp -c jpeg (YCbCr stripped, RGB, and tiled)
    if Path::new("/usr/bin/tiffcp").exists() {
        let tmp = TempDirGuard::new("tiffcp_interop");
        let src_path = tmp.path("src_rgb.tif");
        let dst_ycbcr = tmp.path("out_ycbcr.tif");
        let dst_rgb = tmp.path("out_rgb.tif");
        let dst_tiled = tmp.path("out_tiled.tif");

        let fio = FileIo::open(&src_path, OpenAccess::WriteTruncate).expect("open src file");
        let mut src_pipe =
            TiffPipeline::create_with_registry(Box::new(fio), "w", reg.clone()).unwrap();
        src_pipe
            .set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32]))
            .unwrap();
        src_pipe
            .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32]))
            .unwrap();
        src_pipe
            .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        src_pipe
            .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8]))
            .unwrap();
        src_pipe
            .set_field(
                TIFFTAG_PLANARCONFIG,
                TagValue::Short(vec![PLANARCONFIG_CONTIG]),
            )
            .unwrap();
        src_pipe
            .set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
            .unwrap();
        src_pipe
            .set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![32]))
            .unwrap();
        src_pipe.write_encoded_strip(0, &rgb).unwrap();
        src_pipe.write_directory().unwrap();
        drop(src_pipe);

        for (args, out_p, expected_rgb_mode) in [
            (vec!["-c", "jpeg:95"], &dst_ycbcr, true),
            (vec!["-c", "jpeg:r:95"], &dst_rgb, false),
            (
                vec!["-t", "-w", "16", "-l", "16", "-c", "jpeg:95"],
                &dst_tiled,
                true,
            ),
        ] {
            let status = Command::new("/usr/bin/tiffcp")
                .args(&args)
                .arg(&src_path)
                .arg(out_p)
                .status()
                .expect("run tiffcp");
            assert!(status.success(), "tiffcp {:?} failed", args);

            let rf = FileIo::open(out_p, OpenAccess::Read).unwrap();
            let mut pipe = TiffPipeline::open_with_options(
                Box::new(rf),
                "r",
                OpenOptions::default(),
                std::sync::Arc::new(NoopDiagnosticHandler),
                reg.clone(),
            )
            .unwrap();
            if expected_rgb_mode {
                pipe.set_field(
                    TIFFTAG_JPEGCOLORMODE,
                    TagValue::Long(vec![JPEGCOLORMODE_RGB as u32]),
                )
                .unwrap();
            }
            if out_p == &dst_tiled {
                let mut tbuf = vec![0u8; 16 * 16 * 3];
                assert_eq!(pipe.read_encoded_tile(0, &mut tbuf).unwrap(), tbuf.len());
            } else {
                let nstrips = pipe.number_of_strips().unwrap();
                let sbytes = pipe.doc().strip_size64().unwrap() as usize;
                let mut full = Vec::new();
                for s in 0..nstrips {
                    let mut sbuf = vec![0u8; sbytes];
                    let n = pipe.read_encoded_strip(s, &mut sbuf).unwrap();
                    full.extend_from_slice(&sbuf[..n]);
                }
                assert_eq!(full.len(), rgb.len());
                assert_max_diff(&rgb, &full, 30);
            }
        }
    }
}

#[test]
fn test_jpeg_error_paths_and_c_bridge_edges() {
    let mut codec = JpegCodec::new();
    let mut tr = AllocTracker::default();
    let rgb_in = vec![100_u8; 16 * 16 * 3];
    let valid_jpeg = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb_in,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        75,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let chunk = make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut out = vec![0u8; 16 * 16 * 3];

    let mut bad_chunk = chunk.clone();
    bad_chunk.bits_per_sample = 12;
    assert!(codec
        .decode_chunk(valid_jpeg.as_slice(), &mut out, &bad_chunk, &mut tr)
        .is_err());
    assert!(codec
        .encode_chunk(&rgb_in, &mut Vec::new(), &bad_chunk, &mut tr)
        .is_err());
    bad_chunk.bits_per_sample = 8;
    bad_chunk.width = 0;
    assert!(codec
        .decode_chunk(valid_jpeg.as_slice(), &mut out, &bad_chunk, &mut tr)
        .is_err());
    assert!(codec
        .encode_chunk(&rgb_in, &mut Vec::new(), &bad_chunk, &mut tr)
        .is_err());

    assert!(codec
        .encode_chunk(&[0u8; 4], &mut Vec::new(), &chunk, &mut tr)
        .is_err());
    assert!(codec
        .decode_chunk(valid_jpeg.as_slice(), &mut out[..10], &chunk, &mut tr)
        .is_err());

    codec.set_max_ratio(1);
    assert!(codec
        .decode_chunk(valid_jpeg.as_slice(), &mut out, &chunk, &mut tr)
        .is_err());
    codec.set_max_ratio(0);

    let tight_opts = OpenOptions {
        max_single_mem_alloc: 100,
        ..Default::default()
    };
    let mut tight_tr = AllocTracker::new(&tight_opts);
    assert!(codec
        .decode_chunk(valid_jpeg.as_slice(), &mut out, &chunk, &mut tight_tr)
        .is_err());
    let cum_opts = OpenOptions {
        max_cumulated_mem_alloc: 2048,
        ..Default::default()
    };
    let mut cum_tr = AllocTracker::new(&cum_opts);
    assert_eq!(effective_jpeg_max_mem(&cum_tr), 2048);
    assert_eq!(effective_jpeg_max_mem_with_override(&cum_tr, 1024), 1024);
    assert_eq!(effective_jpeg_max_mem_with_override(&tr, 4096), 4096);
    cum_tr.alloc_bytes(2048, "fill").unwrap();
    let _ = effective_jpeg_max_mem(&cum_tr);

    let wrong_dim = make_chunk(32, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(codec
        .decode_chunk(
            valid_jpeg.as_slice(),
            &mut vec![0u8; 32 * 16 * 3],
            &wrong_dim,
            &mut tr
        )
        .is_err());
    let wrong_comp = make_chunk(16, 16, 1, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG);
    assert!(codec
        .decode_chunk(valid_jpeg.as_slice(), &mut vec![0u8; 256], &wrong_comp, &mut tr)
        .is_err());

    let jslice = valid_jpeg.as_slice();
    assert!(codec
        .decode_chunk(&jslice[..jslice.len() - 4], &mut out, &chunk, &mut tr)
        .is_err());
    assert!(codec
        .decode_chunk(&[0xFF, 0xD8, 0xFF], &mut out, &chunk, &mut tr)
        .is_err());

    let sos_pos = find_marker(jslice, 0xDA).unwrap();
    let mut corrupt_sos = jslice.to_vec();
    let ecs_start =
        sos_pos + 2 + u16::from_be_bytes([jslice[sos_pos + 2], jslice[sos_pos + 3]]) as usize;
    if ecs_start + 2 < corrupt_sos.len() - 2 {
        corrupt_sos[ecs_start] = 0xFF;
        corrupt_sos[ecs_start + 1] = 0x55;
    }
    assert!(codec
        .decode_chunk(&corrupt_sos, &mut out, &chunk, &mut tr)
        .is_err());

    assert!(
        jpeg_bridge_peek_header(COMPRESSION_JPEG, Some(&[0xFF, 0x00]), Some(jslice), 0).is_err()
    );

    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        jslice,
        16,
        16,
        3,
        JPEG_DECODE_MODE_RAW_YCBCR,
        false,
        0,
        &mut out,
    )
    .is_err());

    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        jslice,
        16,
        16,
        3,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut out[..10],
    )
    .is_err());

    let prog = build_progressive_jpeg(128, 128);
    let mut prog_out = vec![0u8; 128 * 128 * 3];
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        &prog,
        128,
        128,
        3,
        JPEG_DECODE_MODE_RGB,
        false,
        256,
        &mut prog_out,
    )
    .is_err());

    let mut with_com = Vec::new();
    with_com.extend_from_slice(&jslice[..2]);
    with_com.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x08, b'T', b'E', b'S', b'T', b'!', 0x00]);
    with_com.extend_from_slice(&jslice[2..]);
    let hdr_com = jpeg_bridge_peek_header(COMPRESSION_JPEG, None, Some(&with_com), 0).unwrap();
    assert_eq!(hdr_com.width, 16);
    assert_eq!(hdr_com.height, 16);
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        &with_com,
        16,
        16,
        3,
        JPEG_DECODE_MODE_RGB,
        false,
        0,
        &mut out,
    )
    .is_ok());

    let trunc_com = &[0xFF_u8, 0xD8, 0xFF, 0xFE, 0x10, 0x00, 0xAA];
    assert!(jpeg_bridge_peek_header(COMPRESSION_JPEG, None, Some(trunc_com), 0).is_err());

    assert!(crate::jpeg_bridge_ready());
    let mut short_err = [0 as c_char; 5];
    let mut hdr = LibtiffRsJpegHeader::default();
    let mut written = 0_usize;
    let mut out_ptr: *mut u8 = ptr::null_mut();
    let mut out_len = 0_usize;
    // SAFETY: Testing explicit C FFI null/zero boundary checks implemented in `jpeg_bridge.c`.
    unsafe {
        libtiff_rs_jpeg_free_buf(ptr::null_mut());
        assert_ne!(
            libtiff_rs_jpeg_peek_header(
                ptr::null(),
                0,
                ptr::null(),
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                0
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_peek_header(
                ptr::null(),
                0,
                ptr::null(),
                0,
                0,
                &mut hdr,
                short_err.as_mut_ptr(),
                short_err.len()
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_decode(
                ptr::null(),
                0,
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                0,
                &mut written,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_encode_tables(
                75,
                0,
                JPEG_ENC_MODE_GRAY,
                1,
                1,
                1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_encode_tables(
                75,
                3,
                99,
                1,
                1,
                1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_encode_image(
                ptr::null(),
                0,
                16,
                16,
                1,
                JPEG_ENC_MODE_GRAY,
                75,
                0,
                1,
                1,
                0,
                -1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_encode_image(
                rgb_in.as_ptr(),
                4,
                16,
                16,
                3,
                JPEG_ENC_MODE_RGB,
                75,
                0,
                1,
                1,
                0,
                -1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_encode_image(
                rgb_in.as_ptr(),
                4,
                16,
                16,
                3,
                JPEG_ENC_MODE_RAW_YCBCR,
                75,
                0,
                2,
                2,
                0,
                -1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_encode_image(
                rgb_in.as_ptr(),
                rgb_in.len(),
                16,
                16,
                3,
                99,
                75,
                0,
                1,
                1,
                0,
                -1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
    }

    let with_ri = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb_in,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        75,
        0,
        1,
        1,
        2,
        -1,
        0,
    )
    .unwrap();
    assert!(find_marker(with_ri.as_slice(), 0xDD).is_some());
    let empty_owned = OwnedJpegBuf {
        ptr: ptr::null_mut(),
        len: 0,
    };
    assert!(empty_owned.as_slice().is_empty());
    let fallback_err = [0 as c_char; ERR_BUF_LEN];
    assert_eq!(c_err_string(&fallback_err, "fallback"), "fallback");
}

#[test]
fn test_jpeg_coverage_completion() {
    use std::fmt;

    struct FailWriter;
    impl fmt::Write for FailWriter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    // 1. AllocTracker memory limit combinations
    let opts_both = OpenOptions {
        max_single_mem_alloc: 4096,
        max_cumulated_mem_alloc: 8192,
        ..Default::default()
    };
    let tr_both = AllocTracker::new(&opts_both);
    assert_eq!(effective_jpeg_max_mem(&tr_both), 4096);
    assert_eq!(effective_jpeg_max_mem_with_override(&tr_both, 0), 4096);

    let opts_single = OpenOptions {
        max_single_mem_alloc: 2048,
        ..Default::default()
    };
    let tr_single = AllocTracker::new(&opts_single);
    assert_eq!(effective_jpeg_max_mem(&tr_single), 2048);

    // 2. C setjmp error exits in encode_tables (11 comps -> JERR_COMPONENT_COUNT) & encode_image (h=4,v=4 -> JERR_BAD_MCU_SIZE)
    assert!(jpeg_bridge_encode_tables(
        COMPRESSION_JPEG,
        75,
        3,
        JPEG_ENC_MODE_UNKNOWN,
        11,
        1,
        1,
        0,
    )
    .is_err());
    let dummy_rgb = vec![128_u8; 16 * 16 * 3];
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &dummy_rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        75,
        0,
        4,
        4,
        0,
        -1,
        0,
    )
    .is_err());

    // 3. ycbcr_packed_layout zero dims and non-divisible rows (`5` rows, `[2,2]`)
    assert!(ycbcr_packed_layout(COMPRESSION_JPEG, 0, 8, [2, 2]).is_err());
    let (rb_odd, tot_odd) = ycbcr_packed_layout(COMPRESSION_JPEG, 16, 5, [2, 2]).unwrap();
    assert!(rb_odd > 0 && tot_odd > 0);

    // 4. Codec setup/validate/fixup/mirror tag/print_dir uncovered branches
    let mut codec = JpegCodec::new();
    codec
        .vset_field(
            TIFFTAG_JPEGTABLES,
            CodecFieldVal::Bytes(vec![0xFF, 0xD8, 0xFF, 0xD9]),
        )
        .unwrap();
    assert!(codec.print_dir(&mut FailWriter, 0).is_err());
    let dir_rgb = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    codec.setup_encode(&dir_rgb).unwrap();

    assert!(!codec
        .vset_field(TIFFTAG_SAMPLESPERPIXEL, CodecFieldVal::Bytes(vec![1]))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_IMAGELENGTH, CodecFieldVal::Bytes(vec![1]))
        .unwrap());

    let bad_dir = default_dir(16, 16, 0, PHOTOMETRIC_RGB);
    assert!(codec.setup_encode(&bad_dir).is_err());
    let mut bad_bps = dir_rgb.clone();
    bad_bps.bits_per_sample = 16;
    assert!(codec.setup_encode(&bad_bps).is_err());

    // Read-mode RGB skips strip-0 peek; YCbCr warns cleanly on corrupt strip 0
    let mut io_bad = MockCodecIo::new(vec![0xFF, 0x00, 0x11]);
    let mut rdir = dir_rgb.clone();
    rdir.read_mode = true;
    codec.fixup_tags(&mut rdir, &mut io_bad).unwrap();
    let mut y_bad_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    y_bad_dir.read_mode = true;
    codec.fixup_tags(&mut y_bad_dir, &mut io_bad).unwrap();
    assert!(io_bad
        .diags
        .lock()
        .expect("lock diags")
        .iter()
        .any(|d| d.is_warning && d.fmt.contains("Unable to auto-correct subsampling values")));

    // decode_chunk RAW_YCBCR corrupt peek error + encode_chunk spp=0/5 & huge width error
    let ychunk = make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    let mut tr = AllocTracker::default();
    let mut ycodec = JpegCodec::new();
    let mut yout = vec![0_u8; 512];
    assert!(ycodec
        .decode_chunk(&[0xFF, 0x00], &mut yout, &ychunk, &mut tr)
        .is_err());

    let mut enc_err = JpegCodec::new();
    let bad_spp_chunk = make_chunk(16, 16, 0, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(enc_err
        .encode_chunk(&dummy_rgb, &mut Vec::new(), &bad_spp_chunk, &mut tr)
        .is_err());
    let spp5_chunk = make_chunk(16, 16, 5, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG);
    assert!(enc_err
        .encode_chunk(&vec![0_u8; 16 * 16 * 5], &mut Vec::new(), &spp5_chunk, &mut tr)
        .is_err());
    let huge_chunk = make_chunk(70_000, 1, 1, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG);
    let huge_in = vec![0_u8; 70_000];
    assert!(enc_err
        .encode_chunk(&huge_in, &mut Vec::new(), &huge_chunk, &mut tr)
        .is_err());

    // 5. Direct C bridge branch completions
    let gray_in = vec![100_u8; 16 * 16];
    let gray_jpeg = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &gray_in,
        16,
        16,
        1,
        JPEG_ENC_MODE_GRAY,
        85,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut gray_out = vec![0_u8; 16 * 16];
    // Decode 1-comp gray in JPEG_DECODE_MODE_RGB
    assert_eq!(
        jpeg_bridge_decode(
            COMPRESSION_JPEG,
            None,
            gray_jpeg.as_slice(),
            16,
            16,
            1,
            JPEG_DECODE_MODE_RGB,
            false,
            0,
            &mut gray_out,
        )
        .unwrap(),
        256
    );
    // Non-abbreviated full JFIF passed as JPEGTables + non-empty input
    assert!(jpeg_bridge_peek_header(
        COMPRESSION_JPEG,
        Some(gray_jpeg.as_slice()),
        Some(gray_jpeg.as_slice()),
        0,
    )
    .is_err());
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        Some(gray_jpeg.as_slice()),
        gray_jpeg.as_slice(),
        16,
        16,
        1,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut gray_out,
    )
    .is_err());
    // Truncated EOI (`allow_no_eoi = false`, drop ONLY `[0xFF, 0xD9]`)
    let gs = gray_jpeg.as_slice();
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        &gs[..gs.len() - 2],
        16,
        16,
        1,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut gray_out,
    )
    .is_err());

    // 12-bit precision SOF rejected by decode
    let mut j12 = gs.to_vec();
    let sof12 = find_marker(&j12, 0xC0).unwrap();
    j12[sof12 + 4] = 12;
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        &j12,
        16,
        16,
        1,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut gray_out,
    )
    .is_err());

    // Synthetic 5-component SOF0 + 1-component SOS -> peek_header caps arrays at 4 components
    let sof5 = [
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x17, 8, 0, 8, 0, 8, 5, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0,
        4, 0x11, 0, 5, 0x11, 0, 0xFF, 0xDA, 0x00, 0x08, 1, 1, 0, 0, 0x3F, 0, 0xFF, 0xD9,
    ];
    let hdr5 = jpeg_bridge_peek_header(COMPRESSION_JPEG, None, Some(&sof5), 0).unwrap();
    assert_eq!(hdr5.num_components, 5);

    // Raw YCbCr tiny out buffer hits decode_raw_ycbcr_loop out_len < needed
    let ycbcr_in = vec![128_u8; 16 * 16 * 3];
    let ycbcr_jpeg = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &ycbcr_in,
        16,
        16,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        85,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut tiny = [0_u8; 8];
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        ycbcr_jpeg.as_slice(),
        16,
        16,
        3,
        JPEG_DECODE_MODE_RAW_YCBCR,
        false,
        0,
        &mut tiny,
    )
    .is_err());

    // JCS_YCCK -> JCS_CMYK via Adobe APP14 transform=2 on 4-component JPEG
    let cmyk_in = vec![120_u8; 16 * 16 * 4];
    let cmyk_jpeg = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &cmyk_in,
        16,
        16,
        4,
        JPEG_ENC_MODE_CMYK,
        85,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut ycck = Vec::new();
    ycck.extend_from_slice(&cmyk_jpeg.as_slice()[..2]);
    ycck.extend_from_slice(&[
        0xFF, 0xEE, 0x00, 0x0E, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 2,
    ]);
    ycck.extend_from_slice(&cmyk_jpeg.as_slice()[2..]);
    let mut ycck_out = vec![0_u8; 16 * 16 * 4];
    assert_eq!(
        jpeg_bridge_decode(
            COMPRESSION_JPEG,
            None,
            &ycck,
            16,
            16,
            4,
            JPEG_DECODE_MODE_NATIVE,
            false,
            0,
            &mut ycck_out,
        )
        .unwrap(),
        ycck_out.len()
    );
}

#[test]
fn test_jpeg_region_completion() {
    // 1. Abbreviated JPEGTables-only header peek (saw_sof == 0 -> L261 false branch)
    let tables_only = jpeg_bridge_encode_tables(
        COMPRESSION_JPEG,
        75,
        JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF,
        JPEG_ENC_MODE_RGB,
        3,
        1,
        1,
        0,
    )
    .unwrap();
    let hdr_tbl = jpeg_bridge_peek_header(COMPRESSION_JPEG, Some(tables_only.as_slice()), None, 0)
        .unwrap();
    assert_eq!(hdr_tbl.saw_sof, 0);

    // 2. checked_plane_bytes & ycbcr_packed_layout overflow paths
    assert!(checked_plane_bytes(COMPRESSION_JPEG, u32::MAX, u32::MAX, 3).is_err());
    assert!(ycbcr_packed_layout(COMPRESSION_JPEG, u32::MAX, 2_000_000_000, [1, 1]).is_err());

    // 3. vset_field edge & error branches
    let mut codec = JpegCodec::new();
    codec
        .vset_field(
            TIFFTAG_JPEGTABLES,
            CodecFieldVal::Bytes(tables_only.as_slice().to_vec()),
        )
        .unwrap();
    codec
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(0))
        .unwrap();
    let dir_rgb = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    codec.setup_encode(&dir_rgb).unwrap();
    codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(75))
        .unwrap();
    assert!(codec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::Bytes(vec![1]))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::Bytes(vec![1]))
        .is_err());
    for tag in [
        TIFFTAG_PHOTOMETRIC,
        TIFFTAG_PLANARCONFIG,
        TIFFTAG_BITSPERSAMPLE,
        TIFFTAG_YCBCRSUBSAMPLING,
    ] {
        assert!(!codec.vset_field(tag, CodecFieldVal::Bytes(vec![1])).unwrap());
    }

    // 4. fixup_tags read & write error paths
    let mut w_bps = dir_rgb.clone();
    w_bps.read_mode = false;
    w_bps.bits_per_sample = 16;
    assert!(JpegCodec::new()
        .fixup_tags(&mut w_bps, &mut NoopCodecIoContext::default())
        .is_err());

    let mut w_spp = default_dir(16, 16, 0, PHOTOMETRIC_RGB);
    w_spp.read_mode = false;
    assert!(JpegCodec::new()
        .fixup_tags(&mut w_spp, &mut NoopCodecIoContext::default())
        .is_err());

    // Read-mode YCbCr probe caps reads at 65_536 even when StripByteCounts == u64::MAX
    let mut r_ycbcr = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    r_ycbcr.read_mode = true;
    let mut io_ov = MockCodecIo::new(Vec::new());
    io_ov.count_res = Ok(u64::MAX);
    JpegCodec::new().fixup_tags(&mut r_ycbcr, &mut io_ov).unwrap();
    assert!(io_ov
        .diags
        .lock()
        .expect("lock diags")
        .iter()
        .any(|d| d.is_warning && d.fmt.contains("Unable to auto-correct subsampling values")));

    let tight = OpenOptions {
        max_single_mem_alloc: 8,
        ..Default::default()
    };
    let mut io_oom = MockCodecIo::new(vec![0_u8; 64]);
    io_oom.tracker = AllocTracker::new(&tight);
    assert!(JpegCodec::new().fixup_tags(&mut r_ycbcr, &mut io_oom).is_err());

    struct ReadErrIo(AllocTracker);
    impl CodecIoContext for ReadErrIo {
        fn read_raw_at(&mut self, _offset: u64, _buf: &mut [u8]) -> TiffResult<usize> {
            Err(TiffError::from(std::io::Error::other("read boom")))
        }
        fn strile_count(&self) -> u64 {
            1
        }
        fn strile_offset(&mut self, _index: u64) -> TiffResult<u64> {
            Ok(64)
        }
        fn strile_byte_count(&mut self, _index: u64) -> TiffResult<u64> {
            Ok(32)
        }
        fn emit_diagnostic(&self, _diag: &Diagnostic) {}
        fn tracker(&mut self) -> &mut AllocTracker {
            &mut self.0
        }
    }
    assert!(JpegCodec::new()
        .fixup_tags(&mut r_ycbcr, &mut ReadErrIo(AllocTracker::default()))
        .is_err());

    // Read-mode subsampling fixup with matching [2,2] and invalid [3,2] SOF0 sampling
    let y_in = vec![128_u8; 16 * 16 * 3];
    let y22 = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &y_in,
        16,
        16,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        75,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut y_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    y_dir.read_mode = true;
    JpegCodec::new()
        .fixup_tags(&mut y_dir, &mut MockCodecIo::new(y22.as_slice().to_vec()))
        .unwrap();

    let mut y32_bytes = y22.as_slice().to_vec();
    let sof = find_marker(&y32_bytes, 0xC0).unwrap();
    y32_bytes[sof + 11] = 0x32; // h_samp=3, v_samp=2
    JpegCodec::new()
        .fixup_tags(&mut y_dir, &mut MockCodecIo::new(y32_bytes.clone()))
        .unwrap();

    // Also probe with invalid [1,3] to cover second `matches!(sub[1], 1|2|4)` branch
    let mut y13_bytes = y22.as_slice().to_vec();
    let sof13 = find_marker(&y13_bytes, 0xC0).unwrap();
    y13_bytes[sof13 + 11] = 0x13;
    JpegCodec::new()
        .fixup_tags(&mut y_dir, &mut MockCodecIo::new(y13_bytes))
        .unwrap();

    // 5. Invalid subsampling [3, 1] across user_layout / setup_decode / encode_chunk / decode_chunk
    let mut bad_sub_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    bad_sub_dir.ycbcr_subsampling = [3, 1];
    assert!(JpegCodec::new().user_layout(&bad_sub_dir, 16, 16, false).is_err());
    assert!(JpegCodec::new()
        .setup_decode(&bad_sub_dir, &mut NoopCodecIoContext::default())
        .is_err());
    let mut bad_sub_codec = JpegCodec::new();
    bad_sub_codec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![3, 1]))
        .unwrap();
    let ychunk = make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    let mut tr = AllocTracker::default();
    assert!(bad_sub_codec
        .encode_chunk(&y_in, &mut Vec::new(), &ychunk, &mut tr)
        .is_err());
    assert!(JpegCodec::new()
        .decode_chunk(&y32_bytes, &mut vec![0; 512], &ychunk, &mut tr)
        .is_err());
}

#[test]
fn test_jpeg_wave4d_libtiff_parity_context_and_guards() {
    let mut noop = NoopCodecIoContext::default();
    let mut tr = AllocTracker::default();

    // 1. Non-YCbCr JPEGTables (289 B = 1 DQT + 2 DHT) vs YCbCr (574 B = 2 DQT + 4 DHT),
    // low-quality force_baseline=FALSE (16-bit DQT), and optimize_coding when HUFF flag absent.
    let mut rgb_enc = JpegCodec::new();
    let mut dir_rgb = default_dir(32, 32, 3, PHOTOMETRIC_RGB);
    dir_rgb.read_mode = false;
    rgb_enc.fixup_tags(&mut dir_rgb, &mut noop).unwrap();
    assert_eq!(dir_rgb.jpeg_tables.as_ref().map(Vec::len), Some(289));

    let mut y_enc = JpegCodec::new();
    let mut dir_y = default_dir(32, 32, 3, PHOTOMETRIC_YCBCR);
    dir_y.read_mode = false;
    y_enc.fixup_tags(&mut dir_y, &mut noop).unwrap();
    assert_eq!(dir_y.jpeg_tables.as_ref().map(Vec::len), Some(574));

    let mut q10_enc = JpegCodec::new();
    q10_enc
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(10))
        .unwrap();
    let mut dir_q10 = default_dir(32, 32, 3, PHOTOMETRIC_YCBCR);
    dir_q10.read_mode = false;
    q10_enc.fixup_tags(&mut dir_q10, &mut noop).unwrap();
    assert!(
        dir_q10.jpeg_tables.as_ref().map(Vec::len).unwrap() > 574,
        "force_baseline=FALSE at quality=10 emits 16-bit quantization entries"
    );

    // optimize_coding = TRUE when JPEGTABLESMODE_HUFF == 0 (mode=0 and mode=1)
    let flat_gray = vec![128_u8; 64 * 64];
    let gchunk = make_chunk(64, 64, 1, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG);
    let mut c_std = JpegCodec::new();
    c_std
        .vset_field(
            TIFFTAG_JPEGTABLESMODE,
            CodecFieldVal::I32(JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF),
        )
        .unwrap();
    let dir_g = default_dir(64, 64, 1, PHOTOMETRIC_MINISBLACK);
    c_std.setup_encode(&dir_g).unwrap();
    let mut out_std = Vec::new();
    c_std.encode_chunk(&flat_gray, &mut out_std, &gchunk, &mut tr).unwrap();

    let mut c_opt_quant = JpegCodec::new();
    c_opt_quant
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(JPEGTABLESMODE_QUANT))
        .unwrap();
    c_opt_quant.setup_encode(&dir_g).unwrap();
    let mut out_opt_quant = Vec::new();
    c_opt_quant
        .encode_chunk(&flat_gray, &mut out_opt_quant, &gchunk, &mut tr)
        .unwrap();

    let mut c_opt_none = JpegCodec::new();
    c_opt_none
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(0))
        .unwrap();
    c_opt_none.setup_encode(&dir_g).unwrap();
    let mut out_opt_none = Vec::new();
    c_opt_none
        .encode_chunk(&flat_gray, &mut out_opt_none, &gchunk, &mut tr)
        .unwrap();
    // Optimized DHT is ~32 bytes + ECS vs Annex K 216-byte DHT
    assert!(out_opt_quant.len() < 120 && out_opt_none.len() < out_opt_quant.len() + 80);

    // 2. r+ non-zero JPEGTables preservation vs dirty regeneration + pre_write_dir_fields + max_compression_ratio
    let custom_tables = dir_q10.jpeg_tables.clone().unwrap();
    let mut rplus_codec = JpegCodec::new();
    let mut rplus_dir = default_dir(32, 32, 3, PHOTOMETRIC_YCBCR);
    rplus_dir.jpeg_tables = Some(custom_tables.clone());
    rplus_dir.read_mode = false;
    rplus_codec.fixup_tags(&mut rplus_dir, &mut noop).unwrap();
    assert_eq!(rplus_dir.jpeg_tables.as_deref(), Some(custom_tables.as_slice()));
    rplus_codec.setup_encode(&rplus_dir).unwrap();
    assert_eq!(
        rplus_codec.vget_field(TIFFTAG_JPEGTABLES),
        Some(CodecFieldVal::Bytes(custom_tables.clone()))
    );
    // Changing quality marks encode tables dirty and regenerates
    rplus_codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(85))
        .unwrap();
    rplus_codec.setup_encode(&rplus_dir).unwrap();
    let dirty_fields = rplus_codec.pre_write_dir_fields(&rplus_dir);
    assert!(dirty_fields.iter().any(|(t, v)| {
        *t == TIFFTAG_REFERENCEBLACKWHITE
            && *v == TagValue::Rational(vec![(0, 1), (255, 1), (128, 1), (255, 1), (128, 1), (255, 1)])
    }));
    assert!(dirty_fields.iter().any(|(t, _)| *t == TIFFTAG_JPEGTABLES));
    rplus_codec.fixup_tags(&mut rplus_dir, &mut noop).unwrap();
    assert_ne!(rplus_dir.jpeg_tables.as_deref(), Some(custom_tables.as_slice()));

    // All-zero JPEGTables in directory is treated as uninitialized and overwritten
    let mut zero_tables_dir = default_dir(32, 32, 3, PHOTOMETRIC_YCBCR);
    zero_tables_dir.jpeg_tables = Some(vec![0_u8; 16]);
    zero_tables_dir.read_mode = false;
    JpegCodec::new().fixup_tags(&mut zero_tables_dir, &mut noop).unwrap();
    assert_eq!(zero_tables_dir.jpeg_tables.as_ref().map(Vec::len), Some(574));
    assert!(JpegCodec::new().pre_write_dir_fields(&dir_rgb).is_empty());

    // max_compression_ratio LibTIFF 4.7.2 values (256 / 384 / 512 / 768 / 0)
    let rcodec = JpegCodec::new();
    let mut rdir = default_dir(32, 32, 3, PHOTOMETRIC_YCBCR);
    assert_eq!(rcodec.max_compression_ratio(&rdir), 512);
    rdir.bits_per_sample = 12;
    assert_eq!(rcodec.max_compression_ratio(&rdir), 768);
    rdir.ycbcr_subsampling = [2, 1];
    assert_eq!(rcodec.max_compression_ratio(&rdir), 0);
    rdir.photometric = PHOTOMETRIC_RGB;
    assert_eq!(rcodec.max_compression_ratio(&rdir), 384);
    rdir.bits_per_sample = 8;
    assert_eq!(rcodec.max_compression_ratio(&rdir), 256);

    // 3. saw_sof == 0 with JPEGTables-only IFD succeeds without warning
    let mut tbl_only_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    tbl_only_dir.read_mode = true;
    tbl_only_dir.jpeg_tables = dir_y.jpeg_tables.clone();
    let mut zero_io = MockCodecIo::new(Vec::new());
    zero_io.count_res = Ok(0);
    JpegCodec::new().fixup_tags(&mut tbl_only_dir, &mut zero_io).unwrap();
    assert!(zero_io.diags.lock().unwrap().is_empty());

    // 4. spp=2 full roundtrip & spp=5 table generation (289 B) + single-scan encode check
    let mut s2 = JpegCodec::new();
    s2.vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(95))
        .unwrap();
    let mut dir2 = default_dir(16, 16, 2, PHOTOMETRIC_MINISBLACK);
    dir2.read_mode = false;
    s2.fixup_tags(&mut dir2, &mut noop).unwrap();
    assert_eq!(dir2.jpeg_tables.as_ref().map(Vec::len), Some(289));
    s2.setup_encode(&dir2).unwrap();
    let in2: Vec<u8> = (0..(16 * 16 * 2)).map(|i| ((i / 16) * 8 + 40) as u8).collect();
    let c2 = make_chunk(16, 16, 2, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG);
    let mut comp2 = Vec::new();
    s2.encode_chunk(&in2, &mut comp2, &c2, &mut tr).unwrap();
    let mut dec2 = JpegCodec::new();
    dir2.read_mode = true;
    dec2.setup_decode(&dir2, &mut noop).unwrap();
    let mut out2 = vec![0_u8; in2.len()];
    assert_eq!(dec2.decode_chunk(&comp2, &mut out2, &c2, &mut tr).unwrap(), in2.len());
    assert_max_diff(&in2, &out2, 16);

    let mut s5 = JpegCodec::new();
    let mut dir5 = default_dir(16, 16, 5, PHOTOMETRIC_SEPARATED);
    dir5.read_mode = false;
    s5.fixup_tags(&mut dir5, &mut noop).unwrap();
    assert_eq!(dir5.jpeg_tables.as_ref().map(Vec::len), Some(289));

    // 5. JCS_UNKNOWN 3-comp RGB with component IDs (1,2,3) avoids false YCbCr->RGB conversion
    let rgb_solid: Vec<u8> = (0..(16 * 16)).flat_map(|_| [220_u8, 40_u8, 15_u8]).collect();
    let unk_rgb = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb_solid,
        16,
        16,
        3,
        JPEG_ENC_MODE_UNKNOWN,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut dec_rgb = JpegCodec::new();
    let r_rgb_dir = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    dec_rgb.setup_decode(&r_rgb_dir, &mut noop).unwrap();
    let mut got_unk_rgb = vec![0_u8; rgb_solid.len()];
    dec_rgb
        .decode_chunk(
            unk_rgb.as_slice(),
            &mut got_unk_rgb,
            &make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
            &mut tr,
        )
        .unwrap();
    assert_max_diff(&rgb_solid, &got_unk_rgb, 6);

    // 6. Height mismatch: over-tall last strip vs non-last strip + short strip (RGB & RAW_YCBCR)
    let j16_rgb = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb_solid,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut strip_dir = default_dir(16, 24, 3, PHOTOMETRIC_RGB);
    strip_dir.rows_per_strip = 16;
    let mut s_dec = JpegCodec::new();
    s_dec.setup_decode(&strip_dir, &mut noop).unwrap();
    let mut c_nonlast = make_chunk(16, 8, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    c_nonlast.index = 0;
    assert!(s_dec
        .decode_chunk(j16_rgb.as_slice(), &mut vec![0; 16 * 8 * 3], &c_nonlast, &mut tr)
        .is_err());
    let mut c_last = c_nonlast.clone();
    c_last.index = 1;
    let mut got_last = vec![0_u8; 16 * 8 * 3];
    assert_eq!(
        s_dec.decode_chunk(j16_rgb.as_slice(), &mut got_last, &c_last, &mut tr).unwrap(),
        got_last.len()
    );
    assert_ne!(s_dec.last_decode_warn_flags() & LIBTIFF_RS_JPEG_WARN_OVERTALL, 0);
    assert_max_diff(&rgb_solid[..got_last.len()], &got_last, 8);

    let short_rgb = vec![180_u8; 16 * 8 * 3];
    let j8_rgb = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &short_rgb,
        16,
        8,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut got_padded = vec![0xEE_u8; 16 * 16 * 3];
    assert_eq!(
        s_dec
            .decode_chunk(
                j8_rgb.as_slice(),
                &mut got_padded,
                &make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
                &mut tr,
            )
            .unwrap(),
        16 * 16 * 3
    );
    assert_ne!(s_dec.last_decode_warn_flags() & LIBTIFF_RS_JPEG_WARN_SHORT_HEIGHT, 0);
    assert!(got_padded[16 * 8 * 3..].iter().all(|&b| b == 0));

    // Short-height RAW_YCBCR zero-pads remaining rows cleanly
    let j8_y = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &short_rgb,
        16,
        8,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        95,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .unwrap();
    let (_, raw8_sz) = ycbcr_packed_layout(COMPRESSION_JPEG, 16, 8, [2, 2]).unwrap();
    let (_, raw16_sz) = ycbcr_packed_layout(COMPRESSION_JPEG, 16, 16, [2, 2]).unwrap();
    let mut raw_dec = JpegCodec::new();
    raw_dec
        .setup_decode(&default_dir(16, 16, 3, PHOTOMETRIC_YCBCR), &mut noop)
        .unwrap();
    let mut raw_padded = vec![0xAA_u8; raw16_sz];
    assert_eq!(
        raw_dec
            .decode_chunk(
                j8_y.as_slice(),
                &mut raw_padded,
                &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG),
                &mut tr,
            )
            .unwrap(),
        raw16_sz
    );
    assert_ne!(raw_dec.last_decode_warn_flags() & LIBTIFF_RS_JPEG_WARN_SHORT_HEIGHT, 0);
    assert!(raw_padded[raw8_sz..].iter().all(|&b| b == 0));

    // 7. Non-unit Cb/Cr chroma subsampling: Y=2x2, Cb=2x1, Cr=1x2 (valid 1-MCU 16x16 stream)
    let nonunit_jpeg: Vec<u8> = vec![
        0xFF, 0xD8,
        0xFF, 0xDB, 0x00, 0x43, 0x00, // DQT 0 (all 1s)
        1,1,1,1,1,1,1,1, 1,1,1,1,1,1,1,1, 1,1,1,1,1,1,1,1, 1,1,1,1,1,1,1,1,
        1,1,1,1,1,1,1,1, 1,1,1,1,1,1,1,1, 1,1,1,1,1,1,1,1, 1,1,1,1,1,1,1,1,
        0xFF, 0xC4, 0x00, 0x14, 0x00, 1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0, 0x00, // DC 0: 0->diff0
        0xFF, 0xC4, 0x00, 0x14, 0x10, 1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0, 0x00, // AC 0: 0->EOB
        0xFF, 0xC0, 0x00, 0x11, 8, 0, 16, 0, 16, 3,
        1, 0x22, 0, // Y: 2x2
        2, 0x21, 0, // Cb: 2x1 (non-unit!)
        3, 0x12, 0, // Cr: 1x2 (non-unit!)
        0xFF, 0xDA, 0x00, 0x0C, 3, 1, 0x00, 2, 0x00, 3, 0x00, 0, 0x3F, 0,
        0x00, 0x00, // 8 blocks * 2 bits = 16 zero bits (DC=0, AC=EOB)
        0xFF, 0xD9,
    ];
    let mut nu_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    nu_dir.read_mode = true;
    nu_dir.ycbcr_subsampling = [2, 2];
    let mut nu_codec = JpegCodec::new();
    nu_codec
        .fixup_tags(&mut nu_dir, &mut MockCodecIo::new(nonunit_jpeg.clone()))
        .unwrap();
    assert_eq!(nu_dir.ycbcr_subsampling, [2, 2]);
    // RAW YCbCr rejects non-unit Cb/Cr; RGB mode upsamples cleanly
    assert!(nu_codec
        .decode_chunk(
            &nonunit_jpeg,
            &mut vec![0; 512],
            &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG),
            &mut tr,
        )
        .is_err());
    nu_codec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RGB))
        .unwrap();
    let mut nu_rgb = vec![0_u8; 16 * 16 * 3];
    assert_eq!(
        nu_codec
            .decode_chunk(
                &nonunit_jpeg,
                &mut nu_rgb,
                &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG),
                &mut tr,
            )
            .unwrap(),
        nu_rgb.len()
    );

    // 8. Benign JWRN_EXTRANEOUS_DATA warning & allow_no_eoi PREMATURE_EOF flag
    let eoi_pos = j16_rgb.as_slice().len() - 2;
    let mut with_ext = j16_rgb.as_slice()[..eoi_pos].to_vec();
    with_ext.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0xFF, 0xFE, 0x00, 0x02, 0xFF, 0xD9]);
    assert_eq!(
        dec_rgb
            .decode_chunk(
                &with_ext,
                &mut got_unk_rgb,
                &make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
                &mut tr,
            )
            .unwrap(),
        got_unk_rgb.len()
    );
    assert_ne!(dec_rgb.last_decode_warn_flags() & LIBTIFF_RS_JPEG_WARN_BENIGN, 0);

    let mut dctx = JpegDecCtxGuard::new(COMPRESSION_JPEG).unwrap();
    dctx.load_tables(None, 0, COMPRESSION_JPEG).unwrap();
    let (_, hdr_eof) = dctx
        .decode(
            &j16_rgb.as_slice()[..eoi_pos],
            16,
            16,
            3,
            JPEG_DECODE_MODE_NATIVE,
            true,
            false,
            0,
            &mut got_unk_rgb,
            COMPRESSION_JPEG,
        )
        .unwrap();
    assert_ne!(hdr_eof.warn_flags & LIBTIFF_RS_JPEG_WARN_PREMATURE_EOF, 0);

    // 9. Persistent multi-strip dec_ctx/enc_ctx reuse + error recovery + FillOrder=2 pipeline
    let reg = jpeg_registry();
    let mem_fo = Box::new(MemoryIo::new("mem_fillorder2"));
    let mut wp_fo = TiffPipeline::create_with_registry(mem_fo, "w", reg.clone()).unwrap();
    wp_fo.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    wp_fo.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    wp_fo.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
    wp_fo.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    wp_fo.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG])).unwrap();
    wp_fo.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
    wp_fo.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_JPEG])).unwrap();
    wp_fo.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB])).unwrap();
    wp_fo.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16])).unwrap();
    wp_fo.write_encoded_strip(0, &rgb_solid).unwrap();
    wp_fo.write_directory().unwrap();
    let fo_bytes = pipeline_bytes(wp_fo);

    let mut rp_fo = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(fo_bytes, "mem_fillorder2")),
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    let mut fo_out = vec![0_u8; rgb_solid.len()];
    assert_eq!(rp_fo.read_encoded_strip(0, &mut fo_out).unwrap(), rgb_solid.len());
    assert_max_diff(&rgb_solid, &fo_out, 12);

    // Persistent multi-strip encode & decode with mid-stream corrupt strip resetting dec_tables_synced
    let mut ms_enc = JpegCodec::new();
    let mut ms_dir = default_dir(16, 64, 3, PHOTOMETRIC_RGB);
    ms_dir.rows_per_strip = 16;
    ms_dir.read_mode = false;
    ms_enc.fixup_tags(&mut ms_dir, &mut noop).unwrap();
    ms_enc.setup_encode(&ms_dir).unwrap();
    let mut strips = Vec::new();
    for idx in 0..4_u64 {
        let mut c = make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
        c.index = idx;
        let mut comp = Vec::new();
        ms_enc.encode_chunk(&rgb_solid, &mut comp, &c, &mut tr).unwrap();
        strips.push(comp);
    }
    ms_dir.read_mode = true;
    let mut ms_dec = JpegCodec::new();
    ms_dec.setup_decode(&ms_dir, &mut noop).unwrap();
    let mut ms_out = vec![0_u8; rgb_solid.len()];
    for (idx, comp) in strips.iter().enumerate() {
        if idx == 2 {
            assert!(ms_dec
                .decode_chunk(
                    &[0xFF, 0xD8, 0xFF, 0xD9],
                    &mut ms_out,
                    &make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
                    &mut tr,
                )
                .is_err());
        }
        assert_eq!(
            ms_dec
                .decode_chunk(
                    comp,
                    &mut ms_out,
                    &make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
                    &mut tr,
                )
                .unwrap(),
            rgb_solid.len()
        );
        assert_max_diff(&rgb_solid, &ms_out, 10);
    }

    // 10. Encode/decode OOM paths, corrupt tables warning between tables & input, C ctx null checks
    assert!(jpeg_bridge_encode_tables(
        COMPRESSION_JPEG,
        75,
        JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        3,
        2,
        2,
        64,
    )
    .is_err());
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb_solid,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        75,
        0,
        1,
        1,
        0,
        -1,
        64,
    )
    .is_err());

    let mut oom_fix_codec = JpegCodec::new();
    let mut oom_fix_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    oom_fix_dir.read_mode = false;
    let mut oom_fix_io = NoopCodecIoContext::with_tracker(AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 128,
        ..Default::default()
    }));
    assert!(oom_fix_codec.fixup_tags(&mut oom_fix_dir, &mut oom_fix_io).is_err());

    let mut oom_tr = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 2048,
        ..Default::default()
    });
    let big_raw = vec![128_u8; 128 * 128 * 3];
    let mut ectx = JpegEncCtxGuard::new(COMPRESSION_JPEG).unwrap();
    assert!(ectx
        .encode_into(
            &big_raw,
            128,
            128,
            3,
            JPEG_ENC_MODE_RAW_YCBCR,
            75,
            0,
            2,
            2,
            0,
            -1,
            256,
            64,
            &mut Vec::new(),
            &mut oom_tr,
            COMPRESSION_JPEG,
        )
        .is_err());
    assert!(ectx
        .encode_tables(
            75,
            JPEGTABLESMODE_QUANT,
            JPEG_ENC_MODE_GRAY,
            1,
            1,
            1,
            64,
            COMPRESSION_JPEG,
        )
        .is_err());

    // Corrupt JPEGTables followed by valid strip must fail on tables before input
    let corrupt_tbl = [0xFF_u8, 0xD8, 0xFF, 0xDB, 0x00, 0x05, 0x00, 0x00, 0x00, 0xFF, 0xD9];
    assert!(dctx.load_tables(Some(&corrupt_tbl), 0, COMPRESSION_JPEG).is_err());
    assert!(jpeg_bridge_peek_header(
        COMPRESSION_JPEG,
        Some(&corrupt_tbl),
        Some(j16_rgb.as_slice()),
        0,
    )
    .is_err());

    // Explicit FFI null/invalid-arg checks on persistent context entrypoints
    let mut short_err = [0 as c_char; 64];
    let mut out_ptr: *const u8 = ptr::null();
    let mut out_len = 0_usize;
    let mut written = 0_usize;
    let mut hdr = LibtiffRsJpegHeader::default();
    // SAFETY: Verifying C entrypoints handle NULL contexts and invalid modes safely.
    unsafe {
        libtiff_rs_jpeg_dec_ctx_free(ptr::null_mut());
        libtiff_rs_jpeg_enc_ctx_free(ptr::null_mut());
        assert_ne!(
            libtiff_rs_jpeg_dec_ctx_load_tables(
                ptr::null_mut(),
                ptr::null(),
                0,
                0,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_dec_ctx_decode(
                ptr::null_mut(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                0,
                &mut written,
                &mut hdr,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_enc_ctx_encode_tables(
                ptr::null_mut(),
                75,
                3,
                0,
                1,
                1,
                1,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
        assert_ne!(
            libtiff_rs_jpeg_enc_ctx_encode(
                ptr::null_mut(),
                ptr::null(),
                0,
                16,
                16,
                1,
                0,
                75,
                0,
                1,
                1,
                0,
                -1,
                0,
                0,
                &mut out_ptr,
                &mut out_len,
                short_err.as_mut_ptr(),
                short_err.len(),
            ),
            0
        );
    }
}


#[test]
fn test_jpeg_wave4d_coverage_and_c_bridge_remaining_branches() {
    let mut tr = AllocTracker::default();
    let mut noop = NoopCodecIoContext::default();

    // Cover Debug impl & borrowed_c_slice empty/null error
    let dbg_str = format!("{:?}", JpegCodec::new());
    assert!(dbg_str.contains("JpegCodec"));
    assert!(borrowed_c_slice(ptr::null(), 0, COMPRESSION_JPEG).is_err());

    // Cover setup_encode with pre-populated non-zero dir.jpeg_tables (not yet in self)
    let mut rdir = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    let tables_rgb = jpeg_bridge_encode_tables(
        COMPRESSION_JPEG,
        75,
        JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF,
        JPEG_ENC_MODE_RGB,
        3,
        1,
        1,
        0,
    )
    .unwrap();
    rdir.jpeg_tables = Some(tables_rgb.as_slice().to_vec());
    let mut fresh = JpegCodec::new();
    fresh.setup_encode(&rdir).unwrap();
    assert_eq!(
        fresh.vget_field(TIFFTAG_JPEGTABLES),
        Some(CodecFieldVal::Bytes(tables_rgb.as_slice().to_vec()))
    );

    // Cover write-mode fixup_tags with tables_mode = 0 and matching dir.jpeg_tables
    let mut w_zero_mode = JpegCodec::new();
    w_zero_mode
        .vset_field(TIFFTAG_JPEGTABLESMODE, CodecFieldVal::I32(0))
        .unwrap();
    let mut w_dir = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    w_dir.read_mode = false;
    w_zero_mode.fixup_tags(&mut w_dir, &mut noop).unwrap();
    assert!(w_dir.jpeg_tables.is_none());

    let mut w_same = JpegCodec::new();
    let mut w_dir2 = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    w_dir2.read_mode = false;
    w_same.setup_encode(&w_dir2).unwrap();
    w_dir2.jpeg_tables = w_same
        .vget_field(TIFFTAG_JPEGTABLES)
        .and_then(|v| v.as_bytes().map(|b| b.to_vec()));
    w_same.fixup_tags(&mut w_dir2, &mut noop).unwrap();

    // Cover is_last_strip rows_per_strip = u32::MAX, tiled rejection, decode_chunk overflow & invalid sub
    let mut single_dir = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    single_dir.rows_per_strip = u32::MAX;
    let mut dec_max = JpegCodec::new();
    dec_max.setup_decode(&single_dir, &mut noop).unwrap();
    let rgb16 = vec![140_u8; 16 * 16 * 3];
    let j16 = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &rgb16,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        90,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut got_single = vec![0_u8; 16 * 8 * 3];
    dec_max
        .decode_chunk(
            j16.as_slice(),
            &mut got_single,
            &make_chunk(16, 8, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
            &mut tr,
        )
        .unwrap();
    assert!(dec_max
        .decode_chunk(
            j16.as_slice(),
            &mut got_single,
            &ChunkInfo {
                is_tiled: true,
                ..make_chunk(16, 8, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG)
            },
            &mut tr,
        )
        .is_err());

    assert!(dec_max
        .decode_chunk(
            j16.as_slice(),
            &mut got_single,
            &make_chunk(u32::MAX, 2, 1, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG),
            &mut tr,
        )
        .is_err());

    let mut invalid_sub_dec = JpegCodec::new();
    invalid_sub_dec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![3, 1]))
        .unwrap();
    assert!(invalid_sub_dec
        .decode_chunk(
            &[0xFF, 0xD8, 0xFF, 0xD9],
            &mut vec![0; 512],
            &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG),
            &mut tr,
        )
        .is_err());
    assert!(invalid_sub_dec
        .decode_chunk(
            &[0xFF, 0xD8, 0xFF, 0xD9],
            &mut vec![0; 256],
            &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_SEPARATE),
            &mut tr,
        )
        .is_err());

    // Cover encode_chunk separate short input + OOM on separate chroma subsampled vec
    let mut sep_enc = JpegCodec::new();
    sep_enc.pre_encode(1, &default_dir(16, 16, 3, PHOTOMETRIC_YCBCR)).unwrap();
    assert!(sep_enc
        .encode_chunk(
            &[0_u8; 4],
            &mut Vec::new(),
            &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_SEPARATE),
            &mut tr,
        )
        .is_err());
    let mut sep_oom_tr = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 16,
        ..Default::default()
    });
    assert!(sep_enc
        .encode_chunk(
            &vec![0_u8; 256],
            &mut Vec::new(),
            &make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_SEPARATE),
            &mut sep_oom_tr,
        )
        .is_err());

    // Cover C bridge: empty_output_buffer dest->max_mem_bytes clamp + OOM during image write
    let noisy: Vec<u8> = (0..(128 * 128 * 3))
        .map(|i| (((i * 2654435761_usize) >> 16) & 0xFF) as u8)
        .collect();
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &noisy,
        128,
        128,
        3,
        JPEG_ENC_MODE_RGB,
        100,
        0,
        1,
        1,
        0,
        -1,
        22_000,
    )
    .is_err());
    let mut ectx = JpegEncCtxGuard::new(COMPRESSION_JPEG).unwrap();
    assert!(ectx
        .encode_into(
            &noisy,
            128,
            128,
            3,
            JPEG_ENC_MODE_RGB,
            100,
            0,
            1,
            1,
            0,
            -1,
            4096,
            24_000,
            &mut Vec::new(),
            &mut tr,
            COMPRESSION_JPEG,
        )
        .is_err());

    // Cover dec_ctx_load_tables non-abbreviated JFIF rejection + truncated tables eof_warn
    let mut dctx = JpegDecCtxGuard::new(COMPRESSION_JPEG).unwrap();
    assert!(dctx
        .load_tables(Some(j16.as_slice()), 0, COMPRESSION_JPEG)
        .is_err());
    let trunc_tbl = [0xFF_u8, 0xD8, 0xFF, 0xFE, 0x00, 0x10, 0x00];
    assert!(dctx.load_tables(Some(&trunc_tbl), 0, COMPRESSION_JPEG).is_err());
    assert!(jpeg_bridge_peek_header(COMPRESSION_JPEG, Some(&trunc_tbl), Some(j16.as_slice()), 0).is_err());

    // Cover JWRN_HIT_MARKER on truncated scan with early EOI and JWRN_JPEG_EOF (`eof_warn = 1`)
    let sos_e = find_marker(j16.as_slice(), 0xDA).unwrap();
    let ecs_s = sos_e + 2 + u16::from_be_bytes([j16.as_slice()[sos_e + 2], j16.as_slice()[sos_e + 3]]) as usize;
    let mut early_eoi = j16.as_slice()[..ecs_s + 2].to_vec();
    early_eoi.extend_from_slice(&[0xFF, 0xD9]);
    let mut eof_out = vec![0_u8; 16 * 16 * 3];
    dctx.load_tables(None, 0, COMPRESSION_JPEG).unwrap();
    assert!(dctx
        .decode(
            &early_eoi,
            16,
            16,
            3,
            JPEG_DECODE_MODE_NATIVE,
            false,
            false,
            0,
            &mut eof_out,
            COMPRESSION_JPEG,
        )
        .is_err());
    // Trailing 0xFF before EOF with allow_no_eoi=true sets PREMATURE_EOF cleanly
    let mut eof_pad = j16.as_slice()[..j16.as_slice().len() - 2].to_vec();
    eof_pad.push(0xFF);
    let (_, hdr_eof2) = dctx
        .decode(
            &eof_pad,
            16,
            16,
            3,
            JPEG_DECODE_MODE_NATIVE,
            true,
            false,
            0,
            &mut eof_out,
            COMPRESSION_JPEG,
        )
        .unwrap();
    assert_ne!(hdr_eof2.warn_flags & LIBTIFF_RS_JPEG_WARN_PREMATURE_EOF, 0);
    // JPEGTables with SOF but missing SOS hits JWRN_JPEG_EOF inside read_markers
    let mut sof_no_sos = j16.as_slice()[..sos_e].to_vec();
    sof_no_sos.extend_from_slice(&[0xFF, 0xD9]);
    let _ = jpeg_bridge_peek_header(COMPRESSION_JPEG, None, Some(&sof_no_sos), 0);

    // Cover corrupt warning in read_header (`input`) and after jpeg_finish_decompress
    let mut bad_inp_hdr = j16.as_slice().to_vec();
    let sos_i = find_marker(&bad_inp_hdr, 0xDA).unwrap();
    // Corrupt SOS component ID to mismatch SOF -> JWRN / ERREXIT in read_header
    bad_inp_hdr[sos_i + 5] = 99;
    assert!(jpeg_bridge_peek_header(COMPRESSION_JPEG, None, Some(&bad_inp_hdr), 0).is_err());

    // Corrupt JPEGTables triggering non-benign warning before input (`JWRN_JFIF` vs `JWRN_HIT_MARKER`)
    let mut stray_hdr_tbl = tables_rgb.as_slice()[..tables_rgb.as_slice().len() - 2].to_vec();
    stray_hdr_tbl.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x10, 0x00]);
    assert!(jpeg_bridge_peek_header(
        COMPRESSION_JPEG,
        Some(&stray_hdr_tbl),
        Some(j16.as_slice()),
        0,
    )
    .is_err());

    // Cover C bridge upfront overflow checks & setjmp cleanups in one-shot + persistent contexts
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &[0_u8; 64],
        u32::MAX,
        u32::MAX,
        3,
        JPEG_ENC_MODE_RGB,
        90,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .is_err());
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &[0_u8; 64],
        u32::MAX,
        u32::MAX,
        3,
        JPEG_ENC_MODE_RAW_YCBCR,
        90,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .is_err());
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &[0_u8; 64],
        16,
        16,
        3,
        JPEG_ENC_MODE_RAW_YCBCR,
        90,
        0,
        3,
        1,
        0,
        -1,
        0,
    )
    .is_err());
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        j16.as_slice(),
        u32::MAX,
        u32::MAX,
        3,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut eof_out,
    )
    .is_err());
    assert!(jpeg_bridge_encode_tables(
        COMPRESSION_JPEG,
        75,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        3,
        2,
        2,
        1,
    )
    .is_err());
    assert!(ectx
        .encode_tables(
            75,
            3,
            JPEG_ENC_MODE_YCBCR_FROM_RGB,
            3,
            2,
            2,
            1,
            COMPRESSION_JPEG,
        )
        .is_err());
    assert!(ectx
        .encode_into(
            &noisy,
            128,
            128,
            3,
            JPEG_ENC_MODE_RGB,
            100,
            0,
            1,
            1,
            0,
            -1,
            1024,
            100,
            &mut Vec::new(),
            &mut tr,
            COMPRESSION_JPEG,
        )
        .is_err());
    let mut reserve_oom_tr = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 16,
        ..Default::default()
    });
    assert!(ectx
        .encode_into(
            &vec![128_u8; 16 * 16 * 3],
            16,
            16,
            3,
            JPEG_ENC_MODE_RGB,
            90,
            0,
            1,
            1,
            0,
            -1,
            256,
            65_536,
            &mut Vec::new(),
            &mut reserve_oom_tr,
            COMPRESSION_JPEG,
        )
        .is_err());
    assert!(dctx
        .decode(
            &[0xFF, 0xD8, 0xFF, 0xD9],
            16,
            16,
            3,
            JPEG_DECODE_MODE_NATIVE,
            false,
            false,
            0,
            &mut eof_out,
            COMPRESSION_JPEG,
        )
        .is_err());

    // Cover JWRN_NOT_SEQUENTIAL corrupt warning during JPEG decode (`start_input_pass`)
    let sos_pos = find_marker(j16.as_slice(), 0xDA).unwrap();
    let mut bad_seq = j16.as_slice().to_vec();
    let sos_len = u16::from_be_bytes([bad_seq[sos_pos + 2], bad_seq[sos_pos + 3]]) as usize;
    bad_seq[sos_pos + 2 + sos_len - 1] = 0x10;
    assert!(dctx
        .decode(
            &bad_seq,
            16,
            16,
            3,
            JPEG_DECODE_MODE_NATIVE,
            false,
            false,
            0,
            &mut eof_out,
            COMPRESSION_JPEG,
        )
        .is_err());

    // Cover encode_params_for_dir(spp=0) and ensure_encode_tables_with_budget error branch
    assert!(JpegCodec::encode_params_for_dir(PHOTOMETRIC_RGB, 0, PLANARCONFIG_CONTIG, 0, [1, 1]).is_err());
    let mut bad_tbl_enc = JpegCodec::new();
    let bad_spp_dir = default_dir(16, 16, 0, PHOTOMETRIC_RGB);
    assert!(bad_tbl_enc.ensure_encode_tables_with_budget(&bad_spp_dir, 65_536).is_err());

    // Cover pre_write_dir_fields non-dirty equal tables and write fixup_tags dirty equal tables
    let mut ycbcr_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    ycbcr_dir.read_mode = false;
    let mut ycbcr_codec = JpegCodec::new();
    let mut noop_write = NoopCodecIoContext::new();
    ycbcr_codec.fixup_tags(&mut ycbcr_dir, &mut noop_write).unwrap();
    let generated_tables = ycbcr_dir.jpeg_tables.clone().unwrap();
    // Same non-dirty tables -> pre_write_dir_fields emits only ReferenceBlackWhite
    let fields_clean = ycbcr_codec.pre_write_dir_fields(&ycbcr_dir);
    assert_eq!(fields_clean.len(), 1);
    assert_eq!(fields_clean[0].0, tiff_core::tags::TIFFTAG_REFERENCEBLACKWHITE);
    // Dirty (vset_field quality=75) with dir.jpeg_tables ALREADY equal -> skips re-assigning dir.jpeg_tables
    ycbcr_codec
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(75))
        .unwrap();
    ycbcr_codec.fixup_tags(&mut ycbcr_dir, &mut noop_write).unwrap();
    assert_eq!(ycbcr_dir.jpeg_tables.as_deref(), Some(generated_tables.as_slice()));

    // Cover RAW_YCBCR decode_chunk actual_sub ([1, 1]) != hint_sub ([2, 2]) post-decode checks
    let y11_short = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &vec![128_u8; 16 * 8 * 3],
        16,
        8,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        90,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut raw_mismatch = JpegCodec::new();
    let mut raw_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    raw_dir.rows_per_strip = 16;
    raw_dir.ycbcr_subsampling = [2, 2];
    let mut raw_noop = NoopCodecIoContext::new();
    raw_codec_setup_raw(&mut raw_mismatch, &raw_dir, &mut raw_noop);
    let raw_chunk = make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    // 1. Short output buffer (384 passes hint_sub [2,2] and C 16x8 [1,1], fails post-check 768)
    let mut small_raw_out = vec![0_u8; 384];
    assert!(raw_mismatch
        .decode_chunk(y11_short.as_slice(), &mut small_raw_out, &raw_chunk, &mut tr)
        .is_err());
    // 2. AllocTracker limit between hint (384) and actual (768)
    let mut big_raw_out = vec![0_u8; 768];
    let mut mid_oom_tr = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 500,
        ..Default::default()
    });
    assert!(raw_mismatch
        .decode_chunk(y11_short.as_slice(), &mut big_raw_out, &raw_chunk, &mut mid_oom_tr)
        .is_err());
    // 3. CompressionBombGuard max_ratio between hint (384 / len) and actual (768 / len)
    let len_y11 = y11_short.as_slice().len() as u64;
    let hint_ratio = 384_u64.div_ceil(len_y11);
    let mut ratio_mismatch = JpegCodec::new();
    raw_codec_setup_raw(&mut ratio_mismatch, &raw_dir, &mut raw_noop);
    ratio_mismatch.max_ratio = hint_ratio;
    assert!(ratio_mismatch
        .decode_chunk(y11_short.as_slice(), &mut big_raw_out, &raw_chunk, &mut tr)
        .is_err());
    // 4. Succeeding decode with actual_sub != hint_sub
    assert!(raw_mismatch
        .decode_chunk(y11_short.as_slice(), &mut big_raw_out, &raw_chunk, &mut tr)
        .is_ok());

    // Cover C bridge: JWRN_JPEG_EOF (`eof_warn = 1`), skip_input_data(0), missing-EOI tables,
    // tables-only peek (saw_sof == 0), and dest_grow max_mem_bytes OOM
    let trunc_no_eoi = &j16.as_slice()[..ecs_s + 2];
    assert!(jpeg_bridge_decode(
        COMPRESSION_JPEG,
        None,
        trunc_no_eoi,
        16,
        16,
        3,
        JPEG_DECODE_MODE_NATIVE,
        false,
        0,
        &mut eof_out,
    )
    .is_err());

    let mut with_empty_com = vec![0xFF_u8, 0xD8, 0xFF, 0xFE, 0x00, 0x02];
    with_empty_com.extend_from_slice(&j16.as_slice()[2..]);
    let hdr_com =
        jpeg_bridge_peek_header(COMPRESSION_JPEG, None, Some(&with_empty_com), 0).unwrap();
    assert_eq!(hdr_com.width, 16);

    assert!(jpeg_bridge_peek_header(COMPRESSION_JPEG, Some(&[0xFF, 0xD8]), None, 0).is_err());
    assert!(dctx
        .load_tables(Some(&[0xFF, 0xD8]), 0, COMPRESSION_JPEG)
        .is_err());
    let tbl_only_hdr =
        jpeg_bridge_peek_header(COMPRESSION_JPEG, Some(tables_rgb.as_slice()), None, 0).unwrap();
    assert_eq!(tbl_only_hdr.saw_sof, 0);
    let full_via_tbl_arg =
        jpeg_bridge_peek_header(COMPRESSION_JPEG, Some(j16.as_slice()), None, 0).unwrap();
    assert_eq!(full_via_tbl_arg.saw_sof, 1);

    // Mid-scan truncation of a multi-MCU noisy stream triggers JWRN_JPEG_EOF (`eof_warn = 1`)
    let noisy_jpg = jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &noisy,
        128,
        128,
        3,
        JPEG_ENC_MODE_RGB,
        90,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mid_trunc = &noisy_jpg.as_slice()[..noisy_jpg.as_slice().len() / 2];
    let mut noisy_dec_out = vec![0_u8; 128 * 128 * 3];
    assert!(dctx
        .decode(
            mid_trunc,
            128,
            128,
            3,
            JPEG_DECODE_MODE_NATIVE,
            true,
            false,
            0,
            &mut noisy_dec_out,
            COMPRESSION_JPEG,
        )
        .is_err());

    // Pseudo-random RGB 256x256 compresses to ~90-140KB at q=100 while internal cinfo->mem < 40KB,
    // cleanly hitting libtiff_rs_dest_grow new_cap > dest->max_mem_bytes
    let mut rng_state = 0x1234_5678_9ABC_DEF0_u64;
    let noisy256: Vec<u8> = (0..(256 * 256 * 3))
        .map(|_| {
            rng_state = rng_state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (rng_state >> 24) as u8
        })
        .collect();
    assert!(jpeg_bridge_encode_image(
        COMPRESSION_JPEG,
        &noisy256,
        256,
        256,
        3,
        JPEG_ENC_MODE_RGB,
        100,
        0,
        1,
        1,
        0,
        -1,
        60_000,
    )
    .is_err());

    // Cover jpeg_codec.rs write fixup check_limit, load_tables error, encode/decode overflow guards,
    // and subsampling error paths
    let mut tbl_limit_codec = JpegCodec::new();
    tbl_limit_codec
        .vset_field(
            TIFFTAG_JPEGTABLES,
            CodecFieldVal::Bytes(tables_rgb.as_slice().to_vec()),
        )
        .unwrap();
    let mut mock_limit_io = MockCodecIo::new(Vec::new());
    mock_limit_io.tracker = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 100,
        ..Default::default()
    });
    let mut write_rgb_dir = default_dir(16, 16, 3, PHOTOMETRIC_RGB);
    write_rgb_dir.read_mode = false;
    assert!(tbl_limit_codec
        .fixup_tags(&mut write_rgb_dir, &mut mock_limit_io)
        .is_err());

    let mut bad_dec_tbl = JpegCodec::new();
    bad_dec_tbl
        .vset_field(
            TIFFTAG_JPEGTABLES,
            CodecFieldVal::Bytes(vec![0xFF, 0xD8, 0x00, 0x00]),
        )
        .unwrap();
    assert!(bad_dec_tbl
        .decode_chunk(
            j16.as_slice(),
            &mut eof_out,
            &make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG),
            &mut tr,
        )
        .is_err());

    assert!(JpegCodec::encode_params_for_dir(
        PHOTOMETRIC_YCBCR,
        3,
        PLANARCONFIG_SEPARATE,
        0,
        [3, 1],
    )
    .is_err());
    let mut bad_sub_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    bad_sub_dir.ycbcr_subsampling = [3, 1];
    assert!(ycbcr_codec.validate_encode_dir(&bad_sub_dir).is_err());

    let ov_chunk_y = make_chunk(u32::MAX, u32::MAX, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    assert!(raw_mismatch
        .decode_chunk(y11_short.as_slice(), &mut big_raw_out, &ov_chunk_y, &mut tr)
        .is_err());
    let mut ycbcr_rgb_dec = JpegCodec::new();
    let mut y_rgb_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    ycbcr_rgb_dec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RGB))
        .unwrap();
    ycbcr_rgb_dec.setup_decode(&y_rgb_dir, &mut raw_noop).unwrap();
    assert!(ycbcr_rgb_dec
        .decode_chunk(j16.as_slice(), &mut big_raw_out, &ov_chunk_y, &mut tr)
        .is_err());
    y_rgb_dir.read_mode = false;
    ycbcr_rgb_dec.setup_encode(&y_rgb_dir).unwrap();
    assert!(ycbcr_rgb_dec
        .encode_chunk(&[], &mut Vec::new(), &ov_chunk_y, &mut tr)
        .is_err());

    let mut contig_raw_enc = JpegCodec::new();
    let mut raw_enc_dir = default_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    raw_enc_dir.read_mode = false;
    contig_raw_enc.setup_encode(&raw_enc_dir).unwrap();
    assert!(contig_raw_enc
        .encode_chunk(&[], &mut Vec::new(), &ov_chunk_y, &mut tr)
        .is_err());

    let mut sep_gray_enc = JpegCodec::new();
    let mut sg_dir = default_dir(16, 16, 3, PHOTOMETRIC_MINISBLACK);
    sg_dir.planar_config = PLANARCONFIG_SEPARATE;
    sg_dir.read_mode = false;
    sep_gray_enc.setup_encode(&sg_dir).unwrap();
    assert!(sep_gray_enc
        .encode_chunk(
            &[],
            &mut Vec::new(),
            &make_chunk(u32::MAX, u32::MAX, 3, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_SEPARATE),
            &mut tr,
        )
        .is_err());
    assert!(sep_enc
        .encode_chunk(
            &[],
            &mut Vec::new(),
            &ChunkInfo {
                index: 1,
                ..make_chunk(u32::MAX, u32::MAX, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_SEPARATE)
            },
            &mut tr,
        )
        .is_err());
}

fn raw_codec_setup_raw(codec: &mut JpegCodec, dir: &CodecDirSnapshot, io: &mut dyn CodecIoContext) {
    codec
        .vset_field(TIFFTAG_JPEGCOLORMODE, CodecFieldVal::I32(JPEGCOLORMODE_RAW))
        .unwrap();
    codec.setup_decode(dir, io).unwrap();
}
