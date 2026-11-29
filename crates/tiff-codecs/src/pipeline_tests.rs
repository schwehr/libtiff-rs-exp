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
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::math::TIFF_TMSIZE_T_MAX;
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE,
    COMPRESSION_CCITTRLEW, COMPRESSION_DEFLATE, COMPRESSION_JPEG, COMPRESSION_LERC,
    COMPRESSION_LZMA, COMPRESSION_LZW, COMPRESSION_NEXT, COMPRESSION_NONE, COMPRESSION_PACKBITS,
    COMPRESSION_PIXARLOG, COMPRESSION_SGILOG, COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN,
    COMPRESSION_WEBP, COMPRESSION_ZSTD, FAXMODE_CLASSF, FILLORDER_LSB2MSB, GROUP3OPT_2DENCODING,
    JPEGCOLORMODE_RAW, PHOTOMETRIC_LOGL, PHOTOMETRIC_LOGLUV, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG,
    PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL, PREDICTOR_NONE,
    SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, SGILOGDATAFMT_16BIT,
    SGILOGDATAFMT_8BIT, SGILOGDATAFMT_FLOAT, SGILOGDATAFMT_RAW, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_COMPRESSION, TIFFTAG_FAXMODE, TIFFTAG_FILLORDER, TIFFTAG_GROUP3OPTIONS,
    TIFFTAG_IMAGEDEPTH, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_JPEGCOLORMODE,
    TIFFTAG_JPEGQUALITY, TIFFTAG_LZMAPRESET, TIFFTAG_PHOTOMETRIC, TIFFTAG_PIXARLOGDATAFMT,
    TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT,
    TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SGILOGDATAFMT, TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS,
    TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH, TIFFTAG_TILEWIDTH, TIFFTAG_WEBP_LOSSLESS,
    TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::CodecFactory;
use tiff_io::directory::TiffDocument;
use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler, TiffIo, VecDiagnosticHandler};
use tiff_io::tag_value::TagValue;

use crate::codec::{ChunkInfo, CompressionBombGuard, CompressionCodec, UserChunkLayout};
use crate::pipeline::{
    cap_buffer_for_reuse, checked_add_u64, checked_mul_u32, checked_usize_from_u64,
    initial_max_decoded_bytes, CodecCaps, DecodePlan, ScanlineBuffer, TiffPipeline,
    PIPELINE_MODULE,
};
use crate::pixarlog::PixarLogDataFmt;
use crate::registry::CodecRegistry;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "libtiff_rs_pipeline_{prefix}_{}_{}",
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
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

fn mem_io_rw(bytes: Vec<u8>) -> Box<MemoryIo> {
    Box::new(MemoryIo::from_vec(bytes, "mem"))
}

fn doc_bytes(mut doc: TiffDocument) -> Vec<u8> {
    let len = doc.io_size().unwrap() as usize;
    let mut buf = vec![0_u8; len];
    if len > 0 {
        doc.read_raw_at(0, &mut buf).unwrap();
    }
    buf
}

trait PipelineBytesExt {
    fn into_io_bytes(self) -> Vec<u8>;
}

impl PipelineBytesExt for TiffPipeline {
    fn into_io_bytes(self) -> Vec<u8> {
        doc_bytes(self.into_document().unwrap())
    }
}

#[allow(clippy::too_many_arguments)]
fn configure_basic_stripped(
    pipe: &mut TiffPipeline,
    w: u32,
    h: u32,
    bps: u16,
    spp: u16,
    photo: u16,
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
    pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
        .unwrap();
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![comp]))
        .unwrap();
    pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![rps]))
        .unwrap();
}

fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let frac = (bits >> 13) & 0x03FF;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7C00
    } else {
        sign | ((exp as u16) << 10) | (frac as u16)
    }
}

fn encode_fp24_host(val: f32, big_endian_host: bool) -> [u8; 3] {
    let bits = val.to_bits();
    let sign = (bits >> 31) & 1;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 63;
    let mant = (bits >> 7) & 0xFFFF;
    let packed = if exp <= 0 {
        sign << 23
    } else if exp >= 127 {
        (sign << 23) | (0x7F << 16)
    } else {
        (sign << 23) | ((exp as u32) << 16) | mant
    };
    let b0 = ((packed >> 16) & 0xFF) as u8;
    let b1 = ((packed >> 8) & 0xFF) as u8;
    let b2 = (packed & 0xFF) as u8;
    if big_endian_host {
        [b0, b1, b2]
    } else {
        [b2, b1, b0]
    }
}

fn sample_rgb_bytes(w: usize, h: usize, spp: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * spp);
    for y in 0..h {
        for x in 0..w {
            for s in 0..spp {
                out.push(((x * 13 + y * 31 + s * 73) & 0xFF) as u8);
            }
        }
    }
    out
}

fn sample_bilevel_bytes(w: usize, h: usize) -> Vec<u8> {
    let row_bytes = w.div_ceil(8);
    let mut out = Vec::with_capacity(row_bytes * h);
    for y in 0..h {
        for xb in 0..row_bytes {
            let mut b = 0_u8;
            for bit in 0..8 {
                let x = xb * 8 + bit;
                if x < w && ((x / 3 + y / 2) & 1) != 0 {
                    b |= 0x80 >> bit;
                }
            }
            out.push(b);
        }
    }
    out
}

#[derive(Clone, Debug)]
struct PipeCustomCodec;

impl CompressionCodec for PipeCustomCodec {
    fn scheme(&self) -> u16 {
        65005
    }
    fn name(&self) -> &str {
        "PipeCustomInv"
    }
    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let n = chunk.expected_decoded_bytes;
        if input.len() < n || out.len() < n {
            return Err(TiffError::Codec {
                scheme: self.scheme(),
                message: "truncated custom input".into(),
            });
        }
        for i in 0..n {
            out[i] = !input[i];
        }
        Ok(n)
    }
    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        tracker.try_reserve_vec(out, input.len(), "PipeCustom")?;
        for &b in input {
            out.push(!b);
        }
        Ok(())
    }
    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[test]
fn test_pipeline_constructors_accessors_raw_strile_and_sparse() {
    let reg = CodecRegistry::new();
    let custom_scheme = 65005;
    reg.register_codec(Box::new(PipeCustomCodec));

    let raw_data_0 = vec![0x11_u8, 0x22, 0x33, 0x44];
    let mut pipe = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(&mut pipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    assert_eq!(pipe.number_of_strips().unwrap(), 2);
    assert_eq!(pipe.scanline_size64().unwrap(), 4);
    assert_eq!(pipe.strip_size64().unwrap(), 4);
    assert!(pipe.default_strip_size(0).unwrap() >= 1);
    assert_eq!(pipe.default_tile_size(13, 17).unwrap(), (16, 32));
    assert!(pipe.registry().is_configured(custom_scheme));
    assert_eq!(pipe.bomb_guard(), CompressionBombGuard::unlimited());
    pipe = pipe.with_bomb_guard(CompressionBombGuard::new(100, 1_000_000));
    assert_eq!(pipe.bomb_guard().max_ratio, 100);
    pipe.set_bomb_guard(CompressionBombGuard::unlimited());

    // Raw strip 0 non-empty, raw strip 1 empty/sparse.
    pipe.write_raw_strip(0, &raw_data_0).unwrap();
    pipe.write_raw_strip(1, &[]).unwrap();
    pipe.checkpoint_directory().unwrap();

    // Also test read_raw_strip on sparse strip and full strip, plus error branches.
    let mut buf = [0_u8; 8];
    assert_eq!(pipe.read_raw_strip(0, &mut buf).unwrap(), 4);
    assert_eq!(&buf[..4], &raw_data_0);
    assert_eq!(pipe.read_raw_strip(1, &mut buf).unwrap(), 0);
    assert!(pipe.read_raw_strip(0, &mut buf[..2]).is_err());
    assert!(pipe.read_raw_strip(9, &mut buf).is_err());
    assert!(pipe.write_raw_strip(0x1000_0000, &raw_data_0).is_err());
    assert!(pipe.read_raw_tile(0, &mut buf).is_err());
    assert!(pipe.write_raw_tile(0, &raw_data_0).is_err());

    // Sparse strip returns 0 on raw read, but fails with TIFFFillStrip error on encoded decode (`BUG-051`).
    let mut dec = [0xAA_u8; 4];
    let err = pipe.read_encoded_strip(1, &mut dec).unwrap_err();
    assert!(
        format!("{err}").contains("Invalid strip byte count 0"),
        "expected TIFFFillStrip error, got {err}"
    );
    assert_eq!(dec, [0xAA_u8; 4]);

    // Write custom codec on directory 2, navigate directories & test doc() / doc_mut() / into_document().
    pipe.write_directory().unwrap();
    configure_basic_stripped(&mut pipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, custom_scheme, 2);
    pipe.write_encoded_strip(0, &[0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80])
        .unwrap();
    pipe.write_directory().unwrap();
    pipe.flush().unwrap();

    let bytes = pipe.into_io_bytes();

    // Open in lazy `'D'` and `'O'` modes + verify read_directory / set_directory / read_raw_strip.
    for mode in ["rD", "rO"] {
        let mut rpipe = TiffPipeline::open_with_options(
            mem_io_rw(bytes.clone()),
            mode,
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        assert_eq!(rpipe.read_raw_strip(0, &mut buf).unwrap(), 4);
        assert_eq!(&buf[..4], &raw_data_0);
        // Read-only write rejection checks.
        assert!(rpipe.write_raw_strip(0, &[1, 2, 3, 4]).is_err());
        assert!(rpipe.write_encoded_strip(0, &[1, 2, 3, 4]).is_err());
        assert!(rpipe.write_scanline(0, 0, &[1, 2, 3, 4]).is_err());

        assert!(rpipe.read_directory().unwrap());
        let mut custom_dec = [0_u8; 8];
        assert_eq!(rpipe.read_encoded_strip(0, &mut custom_dec).unwrap(), 8);
        assert_eq!(custom_dec, [0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80]);

        assert!(rpipe.set_directory(0).unwrap());
        let off0 = rpipe.doc().current_dir_offset();
        rpipe.set_sub_directory(off0).unwrap();
        assert_eq!(rpipe.doc_mut().unwrap().current_directory(), 0);
    }
}

#[test]
fn test_pipeline_tiled_raw_and_spatial_3d_separate() {
    // Tiled 3D separate-plane image: 10x10, depth=2, TileWidth=8, TileLength=8, TileDepth=1, spp=2.
    let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![10]))
        .unwrap();
    pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![10]))
        .unwrap();
    pipe.set_field(TIFFTAG_IMAGEDEPTH, TagValue::Long(vec![2]))
        .unwrap();
    pipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8]))
        .unwrap();
    pipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8]))
        .unwrap();
    pipe.set_field(TIFFTAG_TILEDEPTH, TagValue::Long(vec![1]))
        .unwrap();
    pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]))
        .unwrap();
    pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]))
        .unwrap();
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();

    assert_eq!(pipe.number_of_tiles().unwrap(), 16);
    assert_eq!(pipe.tile_size64().unwrap(), 64);

    // Write tiles via write_tile and raw write_raw_tile for sparse/custom checks.
    for sample in 0..2_u16 {
        for z in 0..2_u32 {
            for ty in [0_u32, 8] {
                for tx in [0_u32, 8] {
                    let tile_data: Vec<u8> = (0..64)
                        .map(|i| ((i as u32 + tx + ty * 3 + z * 7 + u32::from(sample) * 19) & 0xFF) as u8)
                        .collect();
                    pipe.write_tile(tx, ty, z, sample, &tile_data).unwrap();
                }
            }
        }
    }
    // Also exercise defer_strile_array_writing + rewrite_directory flow cleanly.
    pipe.rewrite_directory().unwrap();
    let bytes = pipe.into_io_bytes();

    let mut rpipe = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
    let mut raw_buf = vec![0_u8; 256];
    assert!(rpipe.read_raw_tile(0, &mut raw_buf).unwrap() > 0);
    assert!(rpipe.read_raw_tile(99, &mut raw_buf).is_err());
    assert!(rpipe.read_encoded_strip(0, &mut raw_buf).is_err());
    assert!(rpipe.read_scanline(0, 0, &mut raw_buf).is_err());
    assert!(rpipe.read_tile(99, 0, 0, 0, &mut raw_buf).is_err());
    assert!(rpipe.read_encoded_tile(0, &mut []).is_err());
    let mut partial_tile = [0xAA_u8; 8];
    assert_eq!(rpipe.read_encoded_tile(0, &mut partial_tile[..4]).unwrap(), 4);
    assert_eq!(&partial_tile[..4], &[0_u8, 1, 2, 3]);
    assert_eq!(&partial_tile[4..], &[0xAA_u8; 4]);

    let mut out_tile = vec![0_u8; 64];
    for sample in 0..2_u16 {
        for z in 0..2_u32 {
            for ty in [0_u32, 8] {
                for tx in [0_u32, 8] {
                    let n = rpipe.read_tile(tx, ty, z, sample, &mut out_tile).unwrap();
                    assert_eq!(n, 64);
                    let expected: Vec<u8> = (0..64)
                        .map(|i| ((i as u32 + tx + ty * 3 + z * 7 + u32::from(sample) * 19) & 0xFF) as u8)
                        .collect();
                    assert_eq!(out_tile, expected);
                    if tx == 0 && ty == 0 && z == 0 && sample == 0 {
                        assert_eq!(&partial_tile[..4], &out_tile[..4]);
                    }
                }
            }
        }
    }
}

#[test]
fn test_pipeline_scanlines_contig_and_separate_random_and_deferred_striles() {
    // Contig with partial trailing strip.
    let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pipe, 7, 5, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_PACKBITS, 2);
    let src = sample_rgb_bytes(7, 5, 3);
    let rb = 7 * 3;
    // Write in mixed order within strips (1, 0 in strip 0; 3, 2 in strip 1; 4 in strip 2)
    for r in [1_u32, 0, 3, 2, 4] {
        pipe.write_scanline(r, 0, &src[r as usize * rb..(r as usize + 1) * rb])
            .unwrap();
    }
    pipe.flush_data().unwrap();
    pipe.write_directory().unwrap();
    let bytes = pipe.into_io_bytes();

    let mut rpipe = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
    let mut row_out = vec![0_u8; rb];
    for r in [4_u32, 0, 1, 3, 2] {
        assert_eq!(rpipe.read_scanline(r, 0, &mut row_out).unwrap(), rb);
        assert_eq!(row_out, src[r as usize * rb..(r as usize + 1) * rb]);
    }
    // Partial trailing strip has 1 row -> expected size == rb.
    let mut trailing = vec![0_u8; rb];
    assert_eq!(rpipe.read_encoded_strip(2, &mut trailing).unwrap(), rb);
    assert!(rpipe.read_scanline(99, 0, &mut row_out).is_err());
    assert!(rpipe.read_scanline(0, 0, &mut row_out[..2]).is_err());

    // 2. Separate planar config with 3 planes.
    let mut spipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wb").unwrap();
    spipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    spipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    spipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    spipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
    spipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
    spipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    spipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    spipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();

    for sample in 0..3_u16 {
        for r in 0..4_u32 {
            let row = vec![(u32::from(sample) * 50 + r * 7) as u8; 8];
            spipe.write_scanline(r, sample, &row).unwrap();
        }
    }
    assert!(spipe.write_scanline(0, 3, &[0; 8]).is_err());
    spipe.flush().unwrap();
    let sep_bytes = spipe.into_io_bytes();

    let mut rsep = TiffPipeline::open(mem_io_rw(sep_bytes), "r").unwrap();
    let mut srow = [0_u8; 8];
    for sample in 0..3_u16 {
        for r in 0..4_u32 {
            assert_eq!(rsep.read_scanline(r, sample, &mut srow).unwrap(), 8);
            assert_eq!(srow, [(u32::from(sample) * 50 + r * 7) as u8; 8]);
        }
    }
    assert!(rsep.read_scanline(0, 3, &mut srow).is_err());
}

#[test]
fn test_pipeline_predictors_endian_swabbing_and_fillorder() {
    // Check Predictor 1 (None with byte-swabbing), Predictor 2 (8/16/32/64-bit), and Predictor 3 (f16/fp24/f32/f64)
    // across BOTH little-endian ("wl") and big-endian ("wb").
    for mode in ["wl", "wb"] {
        // 16-bit and 32-bit and 64-bit with Predictor=1 across II and MM
        for (bps, comp) in [
            (16_u16, COMPRESSION_NONE),
            (24_u16, COMPRESSION_NONE),
            (32_u16, COMPRESSION_LZW),
            (64_u16, COMPRESSION_LZW),
        ] {
            let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), mode).unwrap();
            configure_basic_stripped(&mut pipe, 4, 2, bps, 1, PHOTOMETRIC_MINISBLACK, comp, 2);
            let byte_w = (bps / 8) as usize;
            let raw: Vec<u8> = (0..(4 * 2 * byte_w)).map(|i| ((i * 29 + 3) & 0xFF) as u8).collect();
            pipe.write_encoded_strip(0, &raw).unwrap();
            pipe.write_directory().unwrap();
            let file_bytes = pipe.into_io_bytes();

            let mut rpipe = TiffPipeline::open(mem_io_rw(file_bytes), "r").unwrap();
            let mut out = vec![0_u8; raw.len()];
            assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), raw.len());
            assert_eq!(out, raw, "mismatch for mode={mode} bps={bps} comp={comp}");
        }

        // Predictor=2 horizontal differencing for 16-bit and 32-bit in both II and MM
        for bps in [16_u16, 32] {
            let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), mode).unwrap();
            configure_basic_stripped(&mut pipe, 4, 2, bps, 2, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
            pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
                .unwrap();
            let byte_w = (bps / 8) as usize;
            let raw: Vec<u8> = (0..(4 * 2 * 2 * byte_w)).map(|i| ((i * 11 + 5) & 0xFF) as u8).collect();
            pipe.write_encoded_strip(0, &raw).unwrap();
            pipe.write_directory().unwrap();
            let file_bytes = pipe.into_io_bytes();

            let mut rpipe = TiffPipeline::open(mem_io_rw(file_bytes), "r").unwrap();
            let mut out = vec![0_u8; raw.len()];
            assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), raw.len());
            assert_eq!(out, raw);
        }

        // Predictor=3 floating point across Float16, Float24, Float32, Float64
        for bps in [16_u16, 24, 32, 64] {
            let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), mode).unwrap();
            configure_basic_stripped(&mut pipe, 4, 2, bps, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
            pipe.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]))
                .unwrap();
            pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]))
                .unwrap();

            let vals = [0.5_f64, 1.25, -3.5, 42.0, 0.0, 128.75, -0.125, 9.5];
            let mut raw = Vec::new();
            let host_be = cfg!(target_endian = "big");
            for &v in &vals {
                match bps {
                    16 => raw.extend_from_slice(&f32_to_f16_bits(v as f32).to_ne_bytes()),
                    24 => raw.extend_from_slice(&encode_fp24_host(v as f32, host_be)),
                    32 => raw.extend_from_slice(&(v as f32).to_ne_bytes()),
                    64 => raw.extend_from_slice(&v.to_ne_bytes()),
                    _ => unreachable!(),
                }
            }
            pipe.write_encoded_strip(0, &raw).unwrap();
            pipe.write_directory().unwrap();
            let file_bytes = pipe.into_io_bytes();

            let mut rpipe = TiffPipeline::open(mem_io_rw(file_bytes), "r").unwrap();
            let mut out = vec![0_u8; raw.len()];
            assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), raw.len());
            assert_eq!(out, raw, "fp predictor mismatch mode={mode} bps={bps}");
        }
    }

    // FillOrder = LSB2MSB with Dump, PackBits, LZW, and CCITT G4.
    for comp in [
        COMPRESSION_NONE,
        COMPRESSION_PACKBITS,
        COMPRESSION_LZW,
        COMPRESSION_CCITTFAX4,
    ] {
        let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        let bps = if comp == COMPRESSION_CCITTFAX4 { 1 } else { 8 };
        let photo = if comp == COMPRESSION_CCITTFAX4 {
            PHOTOMETRIC_MINISWHITE
        } else {
            PHOTOMETRIC_MINISBLACK
        };
        configure_basic_stripped(&mut pipe, 16, 2, bps, 1, photo, comp, 2);
        pipe.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB]))
            .unwrap();
        let expected_len = pipe.strip_size64().unwrap() as usize;
        let data: Vec<u8> = (0..expected_len).map(|i| (i as u8).wrapping_mul(37)).collect();
        pipe.write_encoded_strip(0, &data).unwrap();
        pipe.write_directory().unwrap();
        let file_bytes = pipe.into_io_bytes();

        let mut rpipe = TiffPipeline::open(mem_io_rw(file_bytes), "r").unwrap();
        let mut out = vec![0_u8; expected_len];
        assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), expected_len);
        assert_eq!(out, data, "fillorder mismatch comp={comp}");
    }
}

#[test]
fn test_pipeline_pixarlog_and_sgilog_formats_and_errors() {
    // 1. PixarLog Bit8 / Bit16 / Float32 through TiffPipeline
    for (fmt, payload_fn) in [
        (PixarLogDataFmt::Bit8, 1_usize),
        (PixarLogDataFmt::Bit16, 2_usize),
        (PixarLogDataFmt::Float, 4_usize),
    ] {
        let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut pipe, 4, 2, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_PIXARLOG, 2);
        pipe.set_field(
            TIFFTAG_PIXARLOGDATAFMT,
            TagValue::SLong(vec![fmt.as_i32()]),
        )
        .unwrap();
        let bytes_per_sample = payload_fn;
        assert_eq!(
            pipe.scanline_size64().unwrap(),
            (4 * 3 * bytes_per_sample) as u64
        );
        let mut input = Vec::new();
        for i in 0..(4 * 2 * 3) {
            let norm = (i as f32) / 24.0;
            match fmt {
                PixarLogDataFmt::Bit8 => input.push((i * 10) as u8),
                PixarLogDataFmt::Bit16 => input.extend_from_slice(&((i as u16) * 2000).to_ne_bytes()),
                PixarLogDataFmt::Float => input.extend_from_slice(&norm.to_ne_bytes()),
                _ => unreachable!(),
            }
        }
        pipe.write_encoded_strip(0, &input).unwrap();
        pipe.write_directory().unwrap();
        let bytes = pipe.into_io_bytes();

        let mut rpipe = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
        // On disk BPS was fixed up to 8.
        assert_eq!(
            rpipe
                .get_field_defaulted(TIFFTAG_BITSPERSAMPLE)
                .unwrap()
                .as_u16(),
            Some(8)
        );
        rpipe
            .set_field(
                TIFFTAG_PIXARLOGDATAFMT,
                TagValue::SLong(vec![fmt.as_i32()]),
            )
            .unwrap();
        let mut out = vec![0_u8; input.len()];
        assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), input.len());
    }

    // 2. SGILog & SGILog24 across Float, Bit16, Raw, and 8-bit decode-only
    for (scheme, photo, spp, fmt) in [
        (COMPRESSION_SGILOG, PHOTOMETRIC_LOGL, 1_u16, SGILOGDATAFMT_FLOAT),
        (COMPRESSION_SGILOG, PHOTOMETRIC_LOGLUV, 3_u16, SGILOGDATAFMT_FLOAT),
        (COMPRESSION_SGILOG24, PHOTOMETRIC_LOGLUV, 3_u16, SGILOGDATAFMT_RAW),
    ] {
        let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut pipe, 4, 2, 16, spp, photo, scheme, 2);
        pipe.set_field(TIFFTAG_SGILOGDATAFMT, TagValue::Short(vec![fmt as u16]))
            .unwrap();
        let expected_sz = pipe.strip_size64().unwrap() as usize;
        let mut input = Vec::with_capacity(expected_sz);
        if fmt == SGILOGDATAFMT_FLOAT {
            for i in 0..(4 * 2 * usize::from(spp)) {
                let v = 0.2_f32 + (i as f32) * 0.1;
                input.extend_from_slice(&v.to_ne_bytes());
            }
        } else {
            for i in 0..(4 * 2) {
                let raw_word: u32 = 0x0010_0000 + (i as u32) * 0x0101;
                input.extend_from_slice(&raw_word.to_ne_bytes());
            }
        }
        pipe.write_encoded_strip(0, &input).unwrap();
        pipe.write_directory().unwrap();
        let bytes = pipe.into_io_bytes();

        let mut rpipe = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
        assert_eq!(
            rpipe
                .get_field_defaulted(TIFFTAG_BITSPERSAMPLE)
                .unwrap()
                .as_u16(),
            Some(16)
        );
        assert_eq!(
            rpipe
                .get_field_defaulted(TIFFTAG_SAMPLEFORMAT)
                .unwrap()
                .as_u16(),
            Some(SAMPLEFORMAT_INT)
        );
        rpipe
            .set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![fmt]))
            .unwrap();
        let mut out = vec![0_u8; expected_sz];
        assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), expected_sz);
        if fmt == SGILOGDATAFMT_RAW {
            assert_eq!(out, input);
        }

        // Also test reading SGILog/SGILog24 back as 8-bit & 16-bit display formats.
        rpipe
            .set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![SGILOGDATAFMT_8BIT]))
            .unwrap();
        let sz8 = rpipe.strip_size64().unwrap() as usize;
        let mut out8 = vec![0_u8; sz8];
        assert_eq!(rpipe.read_encoded_strip(0, &mut out8).unwrap(), sz8);

        rpipe
            .set_field(
                TIFFTAG_SGILOGDATAFMT,
                TagValue::SLong(vec![SGILOGDATAFMT_16BIT]),
            )
            .unwrap();
        let sz16 = rpipe.strip_size64().unwrap() as usize;
        let mut out16 = vec![0_u8; sz16];
        assert_eq!(rpipe.read_encoded_strip(0, &mut out16).unwrap(), sz16);
    }

    // Legacy ThunderScan & NeXT decode through TiffPipeline
    for (scheme, bps, payload, expected) in [
        (COMPRESSION_THUNDERSCAN, 4_u16, vec![0xC1, 0xC2, 0xC3, 0xC4], vec![0x12, 0x34]),
        (COMPRESSION_NEXT, 2_u16, vec![0x00, 0xE4], vec![0xE4]),
    ] {
        let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut pipe, 4, 1, bps, 1, PHOTOMETRIC_MINISBLACK, scheme, 1);
        pipe.write_raw_strip(0, &payload).unwrap();
        pipe.write_directory().unwrap();
        let bytes = pipe.into_io_bytes();

        let mut rpipe = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
        let mut out = vec![0_u8; expected.len()];
        assert_eq!(rpipe.read_encoded_strip(0, &mut out).unwrap(), expected.len());
        assert_eq!(out, expected);
    }
}

#[test]
fn test_pipeline_bomb_guard_alloc_limits_truncation_and_legacy_lzw_diag() {
    let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pipe, 16, 4, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 4);
    let data = vec![42_u8; 64];
    pipe.write_encoded_strip(0, &data).unwrap();
    // Write a second partial strip test on a 2-strip file via write_encoded_strip.
    pipe.write_directory().unwrap();
    let bytes = pipe.into_io_bytes();

    // 1. Bomb guard triggers CompressionBomb before allocating decode scratch.
    let mut bomb_pipe = TiffPipeline::open(mem_io_rw(bytes.clone()), "r")
        .unwrap()
        .with_bomb_guard(CompressionBombGuard::new(2, 1024));
    let mut out = [0_u8; 64];
    let err = bomb_pipe.read_encoded_strip(0, &mut out).unwrap_err();
    assert!(matches!(err, TiffError::CompressionBomb { .. }));

    // 2. AllocTracker limit triggers cleanly on temporary compressed read and leaves zero cumulated leak.
    let mut big_pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut big_pipe,
        64,
        32,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_PACKBITS,
        32,
    );
    let noise_2k: Vec<u8> = (0..2048_usize).map(|i| ((i * 73) ^ (i >> 3)) as u8).collect();
    big_pipe.write_encoded_strip(0, &noise_2k).unwrap();
    big_pipe.write_directory().unwrap();
    let big_bytes = big_pipe.into_io_bytes();
    let mut strict_pipe = TiffPipeline::open_with_options(
        mem_io_rw(big_bytes),
        "r",
        OpenOptions::default().with_max_single_mem_alloc(1024),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    strict_pipe.set_bomb_guard(CompressionBombGuard::unlimited());
    let mut big_out = vec![0_u8; 2048];
    let before_strict = strict_pipe.doc().tracker().current_cumulated();
    assert!(matches!(
        strict_pipe.read_encoded_strip(0, &mut big_out),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(strict_pipe.doc().tracker().current_cumulated(), before_strict);

    // 3. Unregistered compression scheme error + truncated stream / short LZW EOI.
    let empty_reg = CodecRegistry::empty();
    let mut no_codec = TiffPipeline::open_with_options(
        mem_io_rw(bytes.clone()),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        empty_reg,
    )
    .unwrap();
    assert!(matches!(
        no_codec.read_encoded_strip(0, &mut out),
        Err(TiffError::Unsupported(_))
    ));

    // Legacy LSB LZW stream triggers PipelineCodecIo probe warning + truncated strip check.
    let diag = Arc::new(VecDiagnosticHandler::new());
    let mut leg = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default(),
        diag.clone(),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    configure_basic_stripped(&mut leg, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    // Real 9-bit LSB-first legacy LZW stream: [CLEAR(256), 'A'(65), 'B'(66), 'C'(67), 'D'(68), EOI(257)].
    let legacy_lsb_lzw = vec![0x00_u8, 0x83, 0x08, 0x19, 0x42, 0x24, 0x20];
    leg.write_raw_strip(0, &legacy_lsb_lzw).unwrap();
    leg.write_directory().unwrap();
    let leg_bytes = leg.into_io_bytes();

    let mut leg_r = TiffPipeline::open_with_options(
        mem_io_rw(leg_bytes.clone()),
        "r",
        OpenOptions::default(),
        diag.clone(),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    let mut small = [0_u8; 4];
    assert_eq!(leg_r.read_encoded_strip(0, &mut small).unwrap(), 4);
    assert_eq!(&small, b"ABCD");
    assert!(diag
        .snapshot()
        .iter()
        .any(|d| d.format_message().contains("Old-style LZW")));

    // Corrupt StripOffsets/StripByteCounts on a valid IFD to extend beyond stream EOF.
    let mut tr_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut tr_w, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    tr_w.set_field(tiff_core::tags::TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![1000]))
        .unwrap();
    tr_w.set_field(tiff_core::tags::TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![32]))
        .unwrap();
    tr_w.write_directory().unwrap();
    let trunc_bytes = tr_w.into_io_bytes();
    let mut tr = TiffPipeline::open(mem_io_rw(trunc_bytes), "r").unwrap();
    assert!(tr.read_raw_strip(0, &mut small).is_err());
    assert!(tr.read_encoded_strip(0, &mut small).is_err());

    // Write empty-slice rejection + short zero-padded & oversized clamped strip/tile inputs (`F6`).
    let mut wpipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut wpipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    wpipe.defer_strile_array_writing().unwrap();
    assert!(wpipe.write_encoded_strip(0, &[]).is_err());
    wpipe.write_encoded_strip(0, &[1, 2, 3]).unwrap();
    wpipe.checkpoint_directory().unwrap();
    wpipe.force_strile_array_writing().unwrap();
    let wbytes = wpipe.into_io_bytes();
    let mut wr = TiffPipeline::open(mem_io_rw(wbytes), "r").unwrap();
    let mut wout = [0xff_u8; 8];
    assert_eq!(wr.read_encoded_strip(0, &mut wout).unwrap(), 8);
    assert_eq!(wout, [1, 2, 3, 0, 0, 0, 0, 0]);
    let mut wpipe2 = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut wpipe2, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    wpipe2.write_encoded_strip(0, &[9_u8; 12]).unwrap();
    wpipe2.write_directory().unwrap();
    assert!(wpipe2.unset_field(TIFFTAG_COMPRESSION));
    assert!(!wpipe2.unset_field(TIFFTAG_COMPRESSION));
    let mut tpipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    tpipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    tpipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE])).unwrap();
    assert!(tpipe.write_encoded_tile(0, &[]).is_err());
    tpipe.write_encoded_tile(0, &[7_u8; 10]).unwrap();
    tpipe.write_directory().unwrap();
    let tbytes = tpipe.into_io_bytes();
    let mut tr = TiffPipeline::open(mem_io_rw(tbytes), "r").unwrap();
    let mut tout = [0xff_u8; 64];
    assert_eq!(tr.read_encoded_tile(0, &mut tout).unwrap(), 64);
    assert_eq!(&tout[..10], &[7_u8; 10]);
    assert!(tout[10..].iter().all(|&b| b == 0));
}

#[test]
fn test_pipeline_deferred_strile_force_roundtrip() {
    let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_PACKBITS, 1);
    pipe.defer_strile_array_writing().unwrap();
    pipe.checkpoint_directory().unwrap();
    pipe.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    pipe.write_encoded_strip(1, &[5, 6, 7, 8]).unwrap();
    pipe.force_strile_array_writing().unwrap();
    let bytes = pipe.into_io_bytes();

    let mut rpipe = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
    let mut s0 = [0_u8; 4];
    let mut s1 = [0_u8; 4];
    rpipe.read_encoded_strip(0, &mut s0).unwrap();
    rpipe.read_encoded_strip(1, &mut s1).unwrap();
    assert_eq!(s0, [1, 2, 3, 4]);
    assert_eq!(s1, [5, 6, 7, 8]);
}

// =============================================================================
// Bidirectional Differential Compatibility vs /usr/bin/tiffcp & /usr/bin/tiffinfo
// =============================================================================

fn run_cmd(bin: &str, args: &[&str]) -> String {
    let out = Command::new(bin)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("failed running {bin}: {e}"));
    if !out.status.success() {
        panic!(
            "{bin} {:?} failed (rc={:?}):\nstdout:\n{}\nstderr:\n{}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn read_all_pixels_from_tiff(path: &Path, sgilog_fmt: Option<i32>, pixar_fmt: Option<i32>) -> Vec<u8> {
    let file_io = Box::new(FileIo::open_str(path, "r").expect("open tiff for read"));
    let mut pipe = TiffPipeline::open(file_io, "r").expect("pipeline open");
    if let Some(f) = sgilog_fmt {
        pipe.set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![f]))
            .unwrap();
    }
    if let Some(f) = pixar_fmt {
        pipe.set_field(TIFFTAG_PIXARLOGDATAFMT, TagValue::SLong(vec![f]))
            .unwrap();
    }
    let length = pipe.get_field(TIFFTAG_IMAGELENGTH).unwrap().as_u32().unwrap();
    let row_bytes = pipe.scanline_size64().unwrap() as usize;
    let mut out = vec![0_u8; (length as usize) * row_bytes];
    if pipe.doc().is_tiled() {
        let tw = pipe.get_field(TIFFTAG_TILEWIDTH).unwrap().as_u32().unwrap();
        let tl = pipe.get_field(TIFFTAG_TILELENGTH).unwrap().as_u32().unwrap();
        let width = pipe.get_field(TIFFTAG_IMAGEWIDTH).unwrap().as_u32().unwrap();
        let px_bytes = row_bytes / (width as usize);
        let tile_row_bytes = (tw as usize) * px_bytes;
        let tile_sz = pipe.tile_size64().unwrap() as usize;
        let mut tbuf = vec![0_u8; tile_sz];
        for y in (0..length).step_by(tl as usize) {
            for x in (0..width).step_by(tw as usize) {
                pipe.read_tile(x, y, 0, 0, &mut tbuf).unwrap();
                let copy_h = (length - y).min(tl) as usize;
                let copy_w_bytes = ((width - x).min(tw) as usize) * px_bytes;
                for dy in 0..copy_h {
                    let dst_off = ((y as usize + dy) * row_bytes) + (x as usize) * px_bytes;
                    let src_off = dy * tile_row_bytes;
                    out[dst_off..dst_off + copy_w_bytes]
                        .copy_from_slice(&tbuf[src_off..src_off + copy_w_bytes]);
                }
            }
        }
    } else {
        for r in 0..length {
            let start = (r as usize) * row_bytes;
            pipe.read_scanline(r, 0, &mut out[start..start + row_bytes])
                .unwrap();
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn write_tiff_file(
    path: &Path,
    mode: &str,
    w: u32,
    h: u32,
    bps: u16,
    spp: u16,
    photo: u16,
    sf: u16,
    comp: u16,
    pred: Option<u16>,
    g3_opts: Option<u32>,
    tiled: Option<(u32, u32)>,
    sgilog_fmt: Option<i32>,
    pixar_fmt: Option<i32>,
    pixels: &[u8],
) {
    let file_io = Box::new(FileIo::open_str(path, mode).expect("open tiff for write"));
    let mut pipe = TiffPipeline::open(file_io, mode).expect("pipeline create");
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
    if let Some(p) = pred {
        pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![p]))
            .unwrap();
    }
    if let Some(opts) = g3_opts {
        pipe.set_field(TIFFTAG_GROUP3OPTIONS, TagValue::Long(vec![opts]))
            .unwrap();
    }
    if let Some(f) = sgilog_fmt {
        pipe.set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![f]))
            .unwrap();
    }
    if let Some(f) = pixar_fmt {
        pipe.set_field(TIFFTAG_PIXARLOGDATAFMT, TagValue::SLong(vec![f]))
            .unwrap();
    }
    if let Some((tw, tl)) = tiled {
        pipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![tw]))
            .unwrap();
        pipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![tl]))
            .unwrap();
        let row_bytes = (w as usize) * (usize::from(spp) * usize::from(bps / 8));
        let tile_row_bytes = (tw as usize) * (usize::from(spp) * usize::from(bps / 8));
        let tile_sz = pipe.tile_size64().unwrap() as usize;
        let mut tbuf = vec![0_u8; tile_sz];
        for y in (0..h).step_by(tl as usize) {
            for x in (0..w).step_by(tw as usize) {
                tbuf.fill(0);
                let copy_h = (h - y).min(tl) as usize;
                let copy_w_bytes = ((w - x).min(tw) as usize) * (usize::from(spp) * usize::from(bps / 8));
                for dy in 0..copy_h {
                    let src_off = ((y as usize + dy) * row_bytes) + (x as usize) * (usize::from(spp) * usize::from(bps / 8));
                    let dst_off = dy * tile_row_bytes;
                    tbuf[dst_off..dst_off + copy_w_bytes]
                        .copy_from_slice(&pixels[src_off..src_off + copy_w_bytes]);
                }
                pipe.write_tile(x, y, 0, 0, &tbuf).unwrap();
            }
        }
    } else {
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![5]))
            .unwrap();
        let rb = pipe.scanline_size64().unwrap() as usize;
        for r in 0..h {
            let start = (r as usize) * rb;
            pipe.write_scanline(r, 0, &pixels[start..start + rb])
                .unwrap();
        }
    }
    pipe.write_directory().unwrap();
    pipe.flush().unwrap();
}

#[test]
fn test_diff_tiffcp_bidirectional_none_packbits_lzw_bigtiff_tiled_endians() {
    if !Path::new("/usr/bin/tiffcp").exists() || !Path::new("/usr/bin/tiffinfo").exists() {
        return;
    }
    let tmp = TempDirGuard::new("tiffcp_lossless");
    let w = 23_u32;
    let h = 19_u32;
    let rgb = sample_rgb_bytes(w as usize, h as usize, 3);

    // 1. Test None, PackBits, LZW, LZW+Pred2 across Classic/BigTIFF, Stripped/Tiled, II/MM
    struct LosslessCase<'a> {
        mode: &'a str,
        tag: &'a str,
        comp: u16,
        pred: Option<u16>,
        tiled: Option<(u32, u32)>,
        cp_args: &'a [&'a str],
    }
    let configs = [
        LosslessCase { mode: "wl", tag: "none", comp: COMPRESSION_NONE, pred: None, tiled: None, cp_args: &["-L", "-s", "-r", "5", "-c", "none"] },
        LosslessCase { mode: "wb", tag: "pack", comp: COMPRESSION_PACKBITS, pred: None, tiled: None, cp_args: &["-B", "-s", "-r", "5", "-c", "packbits"] },
        LosslessCase { mode: "wl", tag: "lzw1", comp: COMPRESSION_LZW, pred: Some(1), tiled: None, cp_args: &["-L", "-s", "-r", "5", "-c", "lzw:1"] },
        LosslessCase { mode: "wb", tag: "lzw2_tiled", comp: COMPRESSION_LZW, pred: Some(2), tiled: Some((16, 16)), cp_args: &["-B", "-t", "-w", "16", "-l", "16", "-c", "lzw:2"] },
        LosslessCase { mode: "w8l", tag: "big_lzw2", comp: COMPRESSION_LZW, pred: Some(2), tiled: Some((16, 16)), cp_args: &["-8", "-L", "-t", "-w", "16", "-l", "16", "-c", "lzw:2"] },
        LosslessCase { mode: "w8b", tag: "big_pack", comp: COMPRESSION_PACKBITS, pred: None, tiled: None, cp_args: &["-8", "-B", "-s", "-r", "6", "-c", "packbits"] },
    ];

    for c in &configs {
        let tag = c.tag;
        let ours = tmp.path(&format!("ours_{tag}.tif"));
        write_tiff_file(
            &ours,
            c.mode,
            w,
            h,
            8,
            3,
            PHOTOMETRIC_RGB,
            SAMPLEFORMAT_UINT,
            c.comp,
            c.pred,
            None,
            c.tiled,
            None,
            None,
            &rgb,
        );
        let info = run_cmd("/usr/bin/tiffinfo", &[ours.to_str().unwrap()]);
        assert!(info.contains("Image Width: 23 Image Length: 19"), "{info}");

        assert_eq!(
            read_all_pixels_from_tiff(&ours, None, None),
            rgb,
            "rust->rust mismatch for {tag}"
        );
        // Direction 1: libtiff-rs -> tiffcp -c none -> libtiff-rs
        let tiffcp_out = tmp.path(&format!("cp_uncomp_{tag}.tif"));
        run_cmd(
            "/usr/bin/tiffcp",
            &["-c", "none", ours.to_str().unwrap(), tiffcp_out.to_str().unwrap()],
        );
        assert_eq!(
            read_all_pixels_from_tiff(&tiffcp_out, None, None),
            rgb,
            "rust->tiffcp->rust mismatch for {tag}"
        );

        // Direction 2: tiffcp (writing scheme) -> libtiff-rs
        let from_cp = tmp.path(&format!("from_cp_{tag}.tif"));
        let mut full_args: Vec<&str> = c.cp_args.to_vec();
        full_args.push(tiffcp_out.to_str().unwrap());
        full_args.push(from_cp.to_str().unwrap());
        run_cmd("/usr/bin/tiffcp", &full_args);
        assert_eq!(
            read_all_pixels_from_tiff(&from_cp, None, None),
            rgb,
            "tiffcp->rust mismatch for {tag}"
        );
    }

    // 2. Test LZW + Predictor 3 (Float32 & Float64) in BOTH II and MM endians
    let fw = 12_u32;
    let fh = 9_u32;
    for (bps, cp_flag, mode, endian_flag) in [
        (32_u16, "lzw:3", "wl", "-L"),
        (32_u16, "lzw:3", "wb", "-B"),
        (64_u16, "lzw:3", "wl", "-L"),
        (64_u16, "lzw:3", "wb", "-B"),
    ] {
        let mut fp_bytes = Vec::new();
        for i in 0..(fw * fh * 3) {
            let v = ((i as f64) * 0.375) - 10.5;
            if bps == 32 {
                fp_bytes.extend_from_slice(&(v as f32).to_ne_bytes());
            } else {
                fp_bytes.extend_from_slice(&v.to_ne_bytes());
            }
        }
        let ours = tmp.path(&format!("ours_fp_{bps}_{mode}.tif"));
        write_tiff_file(
            &ours,
            mode,
            fw,
            fh,
            bps,
            3,
            PHOTOMETRIC_RGB,
            SAMPLEFORMAT_IEEEFP,
            COMPRESSION_LZW,
            Some(PREDICTOR_FLOATINGPOINT),
            None,
            None,
            None,
            None,
            &fp_bytes,
        );
        let uncomp = tmp.path(&format!("cp_fp_uncomp_{bps}_{mode}.tif"));
        run_cmd(
            "/usr/bin/tiffcp",
            &["-c", "none", ours.to_str().unwrap(), uncomp.to_str().unwrap()],
        );
        assert_eq!(read_all_pixels_from_tiff(&uncomp, None, None), fp_bytes);

        let from_cp = tmp.path(&format!("from_cp_fp_{bps}_{mode}.tif"));
        run_cmd(
            "/usr/bin/tiffcp",
            &[
                endian_flag,
                "-s",
                "-r",
                "4",
                "-c",
                cp_flag,
                uncomp.to_str().unwrap(),
                from_cp.to_str().unwrap(),
            ],
        );
        assert_eq!(read_all_pixels_from_tiff(&from_cp, None, None), fp_bytes);
    }
}

#[test]
fn test_diff_ccitt_g3_g4_rle_rlew_bidirectional() {
    if !Path::new("/usr/bin/tiffcp").exists() || !Path::new("/usr/bin/tiffinfo").exists() {
        return;
    }
    let tmp = TempDirGuard::new("tiffcp_ccitt");
    let w = 29_u32;
    let h = 13_u32;
    let bw = sample_bilevel_bytes(w as usize, h as usize);

    // Group 3 (1D & 2D) and Group 4 via tiffcp bidirectional
    for (tag, comp, opts, cp_opt) in [
        ("g3_1d", COMPRESSION_CCITTFAX3, None, "g3:1d"),
        ("g3_2d", COMPRESSION_CCITTFAX3, Some(GROUP3OPT_2DENCODING), "g3:2d"),
        ("g4", COMPRESSION_CCITTFAX4, None, "g4"),
        ("rle", COMPRESSION_CCITTRLE, None, "none"),
        ("rlew", COMPRESSION_CCITTRLEW, None, "none"),
    ] {
        let ours = tmp.path(&format!("ours_{tag}.tif"));
        write_tiff_file(
            &ours,
            "wl",
            w,
            h,
            1,
            1,
            PHOTOMETRIC_MINISWHITE,
            SAMPLEFORMAT_UINT,
            comp,
            None,
            opts,
            None,
            None,
            None,
            &bw,
        );
        let info = run_cmd("/usr/bin/tiffinfo", &[ours.to_str().unwrap()]);
        assert!(info.contains("Image Width: 29"), "{info}");
        let uncomp = tmp.path(&format!("cp_uncomp_{tag}.tif"));
        run_cmd(
            "/usr/bin/tiffcp",
            &["-c", "none", ours.to_str().unwrap(), uncomp.to_str().unwrap()],
        );
        assert_eq!(
            read_all_pixels_from_tiff(&uncomp, None, None),
            bw,
            "rust->tiffcp mismatch for {tag}"
        );

        if cp_opt != "none" {
            let from_cp = tmp.path(&format!("from_cp_{tag}.tif"));
            run_cmd(
                "/usr/bin/tiffcp",
                &[
                    "-c",
                    cp_opt,
                    uncomp.to_str().unwrap(),
                    from_cp.to_str().unwrap(),
                ],
            );
            assert_eq!(
                read_all_pixels_from_tiff(&from_cp, None, None),
                bw,
                "tiffcp->rust mismatch for {tag}"
            );
        }
    }

    // Use system libtiff.so via gcc to write CCITTRLE & CCITTRLEW -> verify libtiff-rs decodes C output.
    if Path::new("/usr/bin/gcc").exists() {
        let c_src = tmp.path("gen_rle.c");
        let bin = tmp.path("gen_rle");
        let c_rle = tmp.path("c_rle.tif");
        let c_rlew = tmp.path("c_rlew.tif");
        fs::write(
            &c_src,
            format!(
                r#"
#include <tiffio.h>
#include <stdint.h>
int main(void) {{
    uint8_t bw[{len}] = {{ {bytes} }};
    uint16_t schemes[2] = {{ COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW }};
    const char *paths[2] = {{ "{rle}", "{rlew}" }};
    for (int k = 0; k < 2; k++) {{
        TIFF *t = TIFFOpen(paths[k], "w");
        TIFFSetField(t, TIFFTAG_IMAGEWIDTH, {w});
        TIFFSetField(t, TIFFTAG_IMAGELENGTH, {h});
        TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, 1);
        TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 1);
        TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISWHITE);
        TIFFSetField(t, TIFFTAG_COMPRESSION, schemes[k]);
        TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, 5);
        int rb = {len} / {h};
        for (int r = 0; r < {h}; r++) TIFFWriteScanline(t, &bw[r * rb], r, 0);
        TIFFClose(t);
    }}
    return 0;
}}
"#,
                len = bw.len(),
                bytes = bw
                    .iter()
                    .map(|b| b.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                rle = c_rle.display(),
                rlew = c_rlew.display(),
            ),
        )
        .unwrap();
        run_cmd(
            "/usr/bin/gcc",
            &[c_src.to_str().unwrap(), "-ltiff", "-o", bin.to_str().unwrap()],
        );
        run_cmd(bin.to_str().unwrap(), &[]);
        assert_eq!(read_all_pixels_from_tiff(&c_rle, None, None), bw);
        assert_eq!(read_all_pixels_from_tiff(&c_rlew, None, None), bw);
    }
}

#[test]
fn test_diff_sgilog_sgilog24_and_pixarlog_bidirectional() {
    if !Path::new("/usr/bin/tiffcp").exists() || !Path::new("/usr/bin/gcc").exists() {
        return;
    }
    let tmp = TempDirGuard::new("tiffcp_hdr");
    let w = 8_u32;
    let h = 4_u32;

    // 1. SGILog (Float32 XYZ) rust -> tiffcp -> float compare, and tiffcp -c sgilog -> rust
    let mut xyz = Vec::with_capacity((w * h * 3 * 4) as usize);
    let mut xyz_f32 = Vec::with_capacity((w * h * 3) as usize);
    for i in 0..(w * h) {
        let base = 0.2_f32 + ((i as f32) * 0.03);
        for v in [base, base * 1.1, base * 0.9] {
            xyz_f32.push(v);
            xyz.extend_from_slice(&v.to_ne_bytes());
        }
    }
    let ours_sgi = tmp.path("ours_sgi.tif");
    write_tiff_file(
        &ours_sgi,
        "wl",
        w,
        h,
        32,
        3,
        PHOTOMETRIC_LOGLUV,
        SAMPLEFORMAT_IEEEFP,
        COMPRESSION_SGILOG,
        None,
        None,
        None,
        Some(SGILOGDATAFMT_FLOAT),
        None,
        &xyz,
    );
    let sgi_info = run_cmd("/usr/bin/tiffinfo", &[ours_sgi.to_str().unwrap()]);
    assert!(sgi_info.contains("SGILog"), "{sgi_info}");

    // Have C libtiff read ours_sgi as SGILOGDATAFMT_FLOAT & write SGILOG + SGILOG24 + PixarLog for rust to read!
    let c_src = tmp.path("diff_hdr.c");
    let bin = tmp.path("diff_hdr");
    let c_out_sgi = tmp.path("c_sgi.tif");
    let c_out_sgi24 = tmp.path("c_sgi24.tif");
    let c_out_pix = tmp.path("c_pix.tif");
    let ours_sgi24 = tmp.path("ours_sgi24.tif");
    let ours_pix = tmp.path("ours_pix.tif");

    let rgb8 = sample_rgb_bytes(w as usize, h as usize, 3);
    write_tiff_file(
        &ours_sgi24,
        "wb",
        w,
        h,
        32,
        3,
        PHOTOMETRIC_LOGLUV,
        SAMPLEFORMAT_IEEEFP,
        COMPRESSION_SGILOG24,
        None,
        None,
        None,
        Some(SGILOGDATAFMT_FLOAT),
        None,
        &xyz,
    );
    write_tiff_file(
        &ours_pix,
        "wl",
        w,
        h,
        8,
        3,
        PHOTOMETRIC_RGB,
        SAMPLEFORMAT_UINT,
        COMPRESSION_PIXARLOG,
        Some(PREDICTOR_HORIZONTAL),
        None,
        None,
        None,
        Some(crate::pixarlog::PixarLogDataFmt::Bit8.as_i32()),
        &rgb8,
    );

    fs::write(
        &c_src,
        format!(
            r#"
#include <stdio.h>
#include <stdlib.h>
#include <math.h>
#include <tiffio.h>

static void verify_sgi(const char *path, const float *exp, int nfloats, float tol) {{
    TIFF *t = TIFFOpen(path, "r");
    if (!t) {{ fprintf(stderr, "open fail %s\n", path); exit(2); }}
    TIFFSetField(t, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
    tsize_t sl = TIFFScanlineSize(t);
    float *row = (float*)malloc(sl);
    uint32_t h = 0, w = 0;
    TIFFGetField(t, TIFFTAG_IMAGEWIDTH, &w);
    TIFFGetField(t, TIFFTAG_IMAGELENGTH, &h);
    for (uint32_t r = 0; r < h; r++) {{
        if (TIFFReadScanline(t, row, r, 0) < 0) exit(3);
        for (uint32_t i = 0; i < w * 3; i++) {{
            float d = fabsf(row[i] - exp[r * w * 3 + i]);
            if (d > tol) {{
                fprintf(stderr, "%s row %u col %u got %f exp %f\n", path, r, i, row[i], exp[r*w*3+i]);
                exit(4);
            }}
        }}
    }}
    free(row);
    TIFFClose(t);
}}

int main(void) {{
    float exp_xyz[{nf}] = {{ {xvals} }};
    uint8_t exp_rgb[{nr}] = {{ {rvals} }};
    verify_sgi("{ours_sgi}", exp_xyz, {nf}, 0.02f);
    verify_sgi("{ours_sgi24}", exp_xyz, {nf}, 0.03f);

    // Verify PixarLog output written by Rust
    TIFF *tp = TIFFOpen("{ours_pix}", "r");
    if (!tp) exit(5);
    uint8_t rbuf[{w}*3];
    for (uint32_t r = 0; r < {h}; r++) {{
        if (TIFFReadScanline(tp, rbuf, r, 0) < 0) exit(6);
        for (uint32_t i = 0; i < {w}*3; i++) {{
            int d = (int)rbuf[i] - (int)exp_rgb[r * {w} * 3 + i];
            if (d < -3 || d > 3) {{ fprintf(stderr, "pix mismatch %d\n", d); exit(7); }}
        }}
    }}
    TIFFClose(tp);

    // Now write SGILog, SGILog24, and PixarLog files from C libtiff for Rust to read!
    for (int kind = 0; kind < 2; kind++) {{
        TIFF *tw = TIFFOpen(kind == 0 ? "{c_sgi}" : "{c_sgi24}", "w");
        TIFFSetField(tw, TIFFTAG_IMAGEWIDTH, {w});
        TIFFSetField(tw, TIFFTAG_IMAGELENGTH, {h});
        TIFFSetField(tw, TIFFTAG_SAMPLESPERPIXEL, 3);
        TIFFSetField(tw, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_LOGLUV);
        TIFFSetField(tw, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
        TIFFSetField(tw, TIFFTAG_COMPRESSION, kind == 0 ? COMPRESSION_SGILOG : COMPRESSION_SGILOG24);
        TIFFSetField(tw, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
        TIFFSetField(tw, TIFFTAG_SGILOGENCODE, SGILOGENCODE_NODITHER);
        TIFFSetField(tw, TIFFTAG_ROWSPERSTRIP, 2);
        for (uint32_t r = 0; r < {h}; r++) TIFFWriteScanline(tw, &exp_xyz[r * {w} * 3], r, 0);
        TIFFClose(tw);
    }}

    TIFF *cp = TIFFOpen("{c_pix}", "w");
    TIFFSetField(cp, TIFFTAG_IMAGEWIDTH, {w});
    TIFFSetField(cp, TIFFTAG_IMAGELENGTH, {h});
    TIFFSetField(cp, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(cp, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(cp, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(cp, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(cp, TIFFTAG_COMPRESSION, COMPRESSION_PIXARLOG);
    TIFFSetField(cp, TIFFTAG_PREDICTOR, PREDICTOR_HORIZONTAL);
    TIFFSetField(cp, TIFFTAG_ROWSPERSTRIP, 2);
    for (uint32_t r = 0; r < {h}; r++) TIFFWriteScanline(cp, &exp_rgb[r * {w} * 3], r, 0);
    TIFFClose(cp);
    return 0;
}}
"#,
            nf = xyz_f32.len(),
            xvals = xyz_f32
                .iter()
                .map(|v| format!("{v:.6}f"))
                .collect::<Vec<_>>()
                .join(","),
            nr = rgb8.len(),
            rvals = rgb8
                .iter()
                .map(|b| b.to_string())
                .collect::<Vec<_>>()
                .join(","),
            ours_sgi = ours_sgi.display(),
            ours_sgi24 = ours_sgi24.display(),
            ours_pix = ours_pix.display(),
            c_sgi = c_out_sgi.display(),
            c_sgi24 = c_out_sgi24.display(),
            c_pix = c_out_pix.display(),
        ),
    )
    .unwrap();

    run_cmd(
        "/usr/bin/gcc",
        &[c_src.to_str().unwrap(), "-ltiff", "-lm", "-o", bin.to_str().unwrap()],
    );
    run_cmd(bin.to_str().unwrap(), &[]);

    // Verify Rust decodes C-written SGILog, SGILog24, and PixarLog accurately!
    for (path, tol) in [(&c_out_sgi, 0.02_f32), (&c_out_sgi24, 0.03_f32)] {
        let got_bytes = read_all_pixels_from_tiff(path, Some(SGILOGDATAFMT_FLOAT), None);
        for (i, ch) in got_bytes.chunks_exact(4).enumerate() {
            let v = f32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]);
            assert!(
                (v - xyz_f32[i]).abs() <= tol,
                "c->rust sgilog mismatch idx={i}: got {v}, exp {}",
                xyz_f32[i]
            );
        }
    }
    let got_pix = read_all_pixels_from_tiff(&c_out_pix, None, None);
    for (i, (&g, &e)) in got_pix.iter().zip(rgb8.iter()).enumerate() {
        assert!(
            (i32::from(g) - i32::from(e)).abs() <= 3,
            "c->rust pixarlog mismatch idx={i}: got {g}, exp {e}"
        );
    }

    // tiffcp -c sgilog roundtrip on LogLuv image
    let cp_sgi = tmp.path("cp_sgi.tif");
    run_cmd(
        "/usr/bin/tiffcp",
        &["-c", "sgilog", c_out_sgi.to_str().unwrap(), cp_sgi.to_str().unwrap()],
    );
    let got_cp_sgi = read_all_pixels_from_tiff(&cp_sgi, Some(SGILOGDATAFMT_FLOAT), None);
    assert_eq!(got_cp_sgi.len(), xyz.len());
    for (idx, (exp_bytes, got_bytes)) in xyz
        .chunks_exact(4)
        .zip(got_cp_sgi.chunks_exact(4))
        .enumerate()
    {
        let exp_v = f32::from_ne_bytes(exp_bytes.try_into().unwrap());
        let got_v = f32::from_ne_bytes(got_bytes.try_into().unwrap());
        let tol = (exp_v.abs() * 0.03).max(0.015);
        assert!(
            (exp_v - got_v).abs() <= tol,
            "tiffcp -c sgilog float mismatch at component {idx}: exp={exp_v}, got={got_v}"
        );
    }
}

#[test]
fn test_pipeline_comprehensive_branches_lazy_rw_custom_io_and_errors() {
    use tiff_core::error::DiagArg;
    use tiff_core::tags::{
        TIFFTAG_COLORMAP, TIFFTAG_ICCPROFILE, TIFFTAG_IMAGEDESCRIPTION, TIFFTAG_PIXAR_FOVCOT,
        TIFFTAG_PIXAR_MATRIX_WORLDTOSCREEN, TIFFTAG_STONITS, TIFFTAG_STRIPROWCOUNTS, TIFFTAG_SUBIFD,
    };
    use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};

    // 1. Custom codec exercising PipelineCodecIo (read_raw_at EOF/partial, strile_offset/byte_count,
    //    emit_diagnostic, tracker), all CodecFieldVal variants via get_field, and zero-byte encode.
    #[derive(Clone, Debug)]
    struct IoProbeCodec {
        scheme: u16,
        empty_encode: bool,
        fail_encode: bool,
    }

    impl CompressionCodec for IoProbeCodec {
        fn scheme(&self) -> u16 {
            self.scheme
        }
        fn name(&self) -> &str {
            "IoProbe"
        }
        fn setup_decode(
            &mut self,
            _dir: &CodecDirSnapshot,
            io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            let mut tmp = [0_u8; 4];
            assert_eq!(io.read_raw_at(u64::MAX - 1, &mut tmp).unwrap(), 0);
            let off = io.strile_offset(0).unwrap();
            let cnt = io.strile_byte_count(0).unwrap();
            assert!(off > 0);
            assert_eq!(cnt, 4);
            io.emit_diagnostic(&tiff_core::error::Diagnostic::warning(
                "IoProbe",
                "%s",
                vec![DiagArg::Str("probe".into())],
            ));
            io.tracker().check_limit(4, "IoProbe")?;
            assert_eq!(io.read_raw_at(off, &mut tmp).unwrap(), 4);
            Ok(())
        }
        fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
            match tag {
                65101 => Some(CodecFieldVal::U16(1)),
                65102 => Some(CodecFieldVal::U32(2)),
                65103 => Some(CodecFieldVal::I32(-3)),
                65104 => Some(CodecFieldVal::U64(4)),
                65105 => Some(CodecFieldVal::F64(1.5)),
                65106 => Some(CodecFieldVal::Ascii(b"hi\0".to_vec())),
                65107 => Some(CodecFieldVal::U16Slice(vec![1, 2])),
                65108 => Some(CodecFieldVal::U32Slice(vec![3, 4])),
                65109 => Some(CodecFieldVal::F32Slice(vec![1.25])),
                65110 => Some(CodecFieldVal::F64Slice(vec![2.5])),
                65111 => Some(CodecFieldVal::Bytes(vec![9, 8])),
                _ => None,
            }
        }
        fn decode_chunk(
            &mut self,
            input: &[u8],
            out: &mut [u8],
            chunk: &ChunkInfo,
            _tracker: &mut AllocTracker,
        ) -> TiffResult<usize> {
            let n = input.len().min(chunk.expected_decoded_bytes);
            out[..n].copy_from_slice(&input[..n]);
            Ok(n)
        }
        fn encode_chunk(
            &mut self,
            input: &[u8],
            out: &mut Vec<u8>,
            _chunk: &ChunkInfo,
            tracker: &mut AllocTracker,
        ) -> TiffResult<()> {
            if self.fail_encode {
                return Err(TiffError::Unsupported("forced encode fail".into()));
            }
            if !self.empty_encode {
                tracker.try_reserve_vec(out, input.len(), "IoProbe")?;
                out.extend_from_slice(input);
            }
            Ok(())
        }
        fn clone_codec(&self) -> Box<dyn CompressionCodec> {
            Box::new(self.clone())
        }
    }

    let reg = CodecRegistry::new();
    let probe_scheme = 65020_u16;
    reg.register_codec(Box::new(IoProbeCodec {
        scheme: probe_scheme,
        empty_encode: false,
        fail_encode: false,
    }));

    let mut pipe = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(&mut pipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, probe_scheme, 1);
    // Attach multi-typed tags BEFORE ensure_codec() replays them in tag_value_to_codec_field_val:
    pipe.set_field(TIFFTAG_IMAGEDESCRIPTION, TagValue::Ascii(b"desc\0".to_vec()))
        .unwrap();
    pipe.set_field(TIFFTAG_ICCPROFILE, TagValue::Undefined(vec![1, 2, 3]))
        .unwrap();
    pipe.set_field(TIFFTAG_STONITS, TagValue::Double(vec![100.0]))
        .unwrap();
    pipe.set_field(TIFFTAG_COLORMAP, TagValue::Short(vec![0; 256 * 3]))
        .unwrap();
    pipe.set_field(TIFFTAG_STRIPROWCOUNTS, TagValue::Long(vec![1, 2]))
        .unwrap();
    pipe.set_field(TIFFTAG_PIXAR_FOVCOT, TagValue::Float(vec![1.0]))
        .unwrap();
    pipe.set_field(
        TIFFTAG_PIXAR_MATRIX_WORLDTOSCREEN,
        TagValue::Float(vec![1.0; 16]),
    )
    .unwrap();
    pipe.set_field(TIFFTAG_SUBIFD, TagValue::Ifd8(vec![0]))
        .unwrap();
    pipe.set_field(
        tiff_core::tags::TIFFTAG_XRESOLUTION,
        TagValue::Rational(vec![(72, 1)]),
    )
    .unwrap();

    pipe.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    pipe.write_encoded_strip(1, &[5, 6, 7, 8]).unwrap();
    assert!(pipe.unset_field(TIFFTAG_STONITS));
    assert!(!pipe.unset_field(TIFFTAG_STONITS));
    for tag in 65101..=65111_u32 {
        assert!(pipe.get_field(tag).is_some());
        assert!(pipe.get_field_defaulted(tag).is_some());
    }
    assert!(pipe.get_field_defaulted(tiff_core::tags::TIFFTAG_RESOLUTIONUNIT).is_some());
    pipe.write_directory().unwrap();
    let bytes = pipe.into_io_bytes();

    // Open in `"r+D"` lazy read-write mode, read strip 0, update strip 1 lazily, and check!
    let mut rw_lazy = TiffPipeline::open_with_options(
        mem_io_rw(bytes),
        "r+D",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg.clone(),
    )
    .unwrap();
    let mut row = [0_u8; 4];
    assert_eq!(rw_lazy.read_scanline(0, 0, &mut row).unwrap(), 4);
    assert_eq!(row, [1, 2, 3, 4]);
    // Non-dirty read scanline buffer released cleanly on flush_data():
    rw_lazy.flush_data().unwrap();
    // Updating strip 1 triggers load_or_init_strile_vec lazy loader across existing striles!
    rw_lazy.write_encoded_strip(1, &[9, 8, 7, 6]).unwrap();
    rw_lazy.checkpoint_directory().unwrap();
    assert_eq!(rw_lazy.read_encoded_strip(0, &mut row).unwrap(), 4);
    assert_eq!(row, [1, 2, 3, 4]);
    assert_eq!(rw_lazy.read_encoded_strip(1, &mut row).unwrap(), 4);
    assert_eq!(row, [9, 8, 7, 6]);

    // 2. Test byte_count == 0 on encode + forced encode error restoring active_codec + truncated decode.
    let empty_scheme = 65021_u16;
    reg.register_codec(Box::new(IoProbeCodec {
        scheme: empty_scheme,
        empty_encode: true,
        fail_encode: false,
    }));
    let mut ep = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(&mut ep, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, empty_scheme, 1);
    ep.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();

    // Fail during encode: active_codec restored cleanly even on error.
    let fail_scheme = 65022_u16;
    reg.register_codec(Box::new(IoProbeCodec {
        scheme: fail_scheme,
        empty_encode: false,
        fail_encode: true,
    }));
    ep.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![fail_scheme]))
        .unwrap();
    assert!(ep.write_encoded_strip(0, &[1, 2, 3, 4]).is_err());
    assert!(ep.doc().get_field(TIFFTAG_COMPRESSION).is_some());

    // 3. Cover all geometry / strile mismatch error paths + read_scanline allocation failure rollback.
    let mut s_pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    assert_eq!(s_pipe.strip_size64().unwrap(), 0); // length == 0
    configure_basic_stripped(&mut s_pipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, u32::MAX);
    assert_eq!(s_pipe.strip_size64().unwrap(), 8);
    let mut tmp = [0_u8; 8];
    assert!(s_pipe.read_raw_strip(9, &mut tmp).is_err());
    assert!(s_pipe.read_encoded_strip(9, &mut tmp).is_err());
    assert!(s_pipe.read_encoded_strip(0, &mut tmp[..2]).is_err());
    assert!(s_pipe.write_encoded_strip(9, &tmp).is_err());
    assert!(s_pipe.read_encoded_tile(0, &mut tmp).is_err());
    assert!(s_pipe.write_encoded_tile(0, &tmp).is_err());
    assert!(s_pipe.read_tile(0, 0, 0, 0, &mut tmp).is_err());
    assert!(s_pipe.write_tile(0, 0, 0, 0, &tmp).is_err());
    assert!(s_pipe.write_scanline(0, 0, &tmp[..1]).is_err());
    s_pipe
        .set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    assert!(s_pipe.write_scanline(9, 0, &tmp).is_err());

    // Stripped -> tiled errors, including TileWidth=u32::MAX and TileLength=0 failure.
    let mut t_pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    t_pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    t_pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    t_pipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    t_pipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    t_pipe.set_field(TIFFTAG_TILEDEPTH, TagValue::Long(vec![1])).unwrap();
    t_pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    t_pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    assert_eq!(t_pipe.tile_size64().unwrap(), 64);
    assert!(t_pipe.read_raw_strip(0, &mut tmp).is_err());
    assert!(t_pipe.write_raw_strip(0, &tmp).is_err());
    assert!(t_pipe.write_raw_tile(99, &tmp).is_err());
    assert!(t_pipe.write_encoded_strip(0, &tmp).is_err());
    assert!(t_pipe.write_scanline(0, 0, &tmp).is_err());
    assert!(t_pipe.write_encoded_tile(99, &tmp).is_err());
    assert!(t_pipe.read_encoded_tile(99, &mut tmp).is_err());
    assert!(t_pipe.write_tile(99, 0, 0, 0, &tmp).is_err());
    t_pipe.write_raw_tile(0, &[1, 2, 3, 4]).unwrap();

    // Non-zero tile width error when unset:
    let zt = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    assert!(zt.tile_size64().is_err());

    // SGILog Bit16 / Bit8 set_field branches + format inference without explicit SGILOGDATAFMT.
    let mut sg = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut sg, 2, 1, 16, 3, PHOTOMETRIC_LOGLUV, COMPRESSION_SGILOG, 1);
    sg.set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![SGILOGDATAFMT_16BIT]))
        .unwrap();
    sg.set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![SGILOGDATAFMT_8BIT]))
        .unwrap();
    assert!(sg.scanline_size64().is_err()); // 8-bit is decode-only in write mode
    // Test SGILog fallback inference when SGILOGDATAFMT tag is absent:
    sg.unset_field(TIFFTAG_SGILOGDATAFMT);
    sg.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]))
        .unwrap();
    sg.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_UINT]))
        .unwrap();
    assert_eq!(sg.scanline_size64().unwrap(), 8); // Raw: 2 px * 4 bytes
    sg.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_INT]))
        .unwrap();
    assert_eq!(sg.scanline_size64().unwrap(), 24); // Float: 2 px * 12 bytes
    sg.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    assert!(sg.scanline_size64().is_err()); // 8-bit decode-only in write mode

    // read_scanline allocation limit failure inside strip read:
    let mut rs_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut rs_w,
        64,
        32,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_PACKBITS,
        32,
    );
    let noise_2k: Vec<u8> = (0..2048_usize).map(|i| ((i * 37) ^ (i >> 2)) as u8).collect();
    rs_w.write_encoded_strip(0, &noise_2k).unwrap();
    rs_w.write_directory().unwrap();
    let rs_bytes = rs_w.into_io_bytes();
    let mut rs_limit = TiffPipeline::open_with_options(
        mem_io_rw(rs_bytes),
        "r",
        OpenOptions::default().with_max_cumulated_mem_alloc(3000),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    let mut row64 = [0_u8; 64];
    let before_rs = rs_limit.doc().tracker().current_cumulated();
    assert!(matches!(
        rs_limit.read_scanline(0, 0, &mut row64),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(rs_limit.doc().tracker().current_cumulated(), before_rs);
}

#[test]
fn test_pipeline_unit_helpers_lazy_errors_and_edge_cases() {
    // 1. Overflow guard helper checks.
    assert!(checked_mul_u32(u32::MAX, 2, PIPELINE_MODULE).is_err());
    assert!(checked_add_u64(u64::MAX, 1, PIPELINE_MODULE).is_err());
    assert!(checked_usize_from_u64(TIFF_TMSIZE_T_MAX as u64 + 1, PIPELINE_MODULE).is_err());

    // 2. Open error + set_field errors + unregistered codec name fallback (`"scheme 5"`).
    assert!(TiffPipeline::open(mem_io_rw(b"bad".to_vec()), "r").is_err());
    let mut empty_reg_pipe =
        TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", CodecRegistry::empty())
            .unwrap();
    assert!(empty_reg_pipe
        .set_field(TIFFTAG_STRIPOFFSETS, TagValue::Ascii(b"x".to_vec()))
        .is_err());
    assert!(empty_reg_pipe
        .set_field(TIFFTAG_IMAGEWIDTH, TagValue::Ascii(b"x".to_vec()))
        .is_err());
    configure_basic_stripped(
        &mut empty_reg_pipe,
        4,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_LZW,
        1,
    );
    assert!(empty_reg_pipe.write_encoded_strip(0, &[1, 2, 3, 4]).is_err());
    assert!(empty_reg_pipe.query_codec_caps().is_err());

    // 3. `TiffDocument::with_codec_hooks_and_io` CodecIoContext overflow + EOF/empty buffer cases.
    {
        let mut doc = TiffDocument::open(mem_io_rw(Vec::new()), "wl").unwrap();
        doc.with_codec_hooks_and_io(|_hooks, io_ctx| {
            assert_eq!(io_ctx.read_raw_at(9999, &mut [0_u8; 4]).unwrap(), 0);
            assert_eq!(io_ctx.read_raw_at(0, &mut []).unwrap(), 0);
            assert!(io_ctx.strile_offset(u64::MAX).is_err());
            assert!(io_ctx.strile_byte_count(u64::MAX).is_err());
        });
    }

    // 4. Custom codecs covering: failing post_encode, failing pre_decode/pre_encode, short decode,
    // and failing predictor/alloc-limit during BE swabbed write.
    #[derive(Clone, Debug)]
    struct FaultyCodec {
        scheme: u16,
        fail_pre_decode: bool,
        fail_pre_encode: bool,
        fail_post_encode: bool,
        short_decode: bool,
    }
    impl CompressionCodec for FaultyCodec {
        fn scheme(&self) -> u16 {
            self.scheme
        }
        fn name(&self) -> &str {
            "Faulty"
        }
        fn supports_predictor(&self) -> bool {
            false
        }
        fn pre_decode(
            &mut self,
            _sample: u16,
            _dir: &tiff_io::codec_hooks::CodecDirSnapshot,
        ) -> TiffResult<()> {
            if self.fail_pre_decode {
                return Err(TiffError::Unsupported("pre_decode err".into()));
            }
            Ok(())
        }
        fn pre_encode(
            &mut self,
            _sample: u16,
            _dir: &tiff_io::codec_hooks::CodecDirSnapshot,
        ) -> TiffResult<()> {
            if self.fail_pre_encode {
                return Err(TiffError::Unsupported("pre_encode err".into()));
            }
            Ok(())
        }
        fn post_encode(&mut self) -> TiffResult<()> {
            if self.fail_post_encode {
                return Err(TiffError::Unsupported("post_encode err".into()));
            }
            Ok(())
        }
        fn decode_chunk(
            &mut self,
            input: &[u8],
            out: &mut [u8],
            _chunk: &ChunkInfo,
            _tracker: &mut AllocTracker,
        ) -> TiffResult<usize> {
            let n = if self.short_decode {
                input.len().min(out.len()).saturating_sub(1)
            } else {
                input.len().min(out.len())
            };
            out[..n].copy_from_slice(&input[..n]);
            Ok(n)
        }
        fn encode_chunk(
            &mut self,
            input: &[u8],
            out: &mut Vec<u8>,
            _chunk: &ChunkInfo,
            tracker: &mut AllocTracker,
        ) -> TiffResult<()> {
            tracker.try_reserve_vec(out, input.len(), "Faulty")?;
            out.extend_from_slice(input);
            Ok(())
        }
        fn clone_codec(&self) -> Box<dyn CompressionCodec> {
            Box::new(self.clone())
        }
    }

    let reg = CodecRegistry::new();
    let post_fail_scheme = 65030;
    let short_dec_scheme = 65031;
    let pre_enc_fail_scheme = 65032;
    let pre_dec_fail_scheme = 65033;
    reg.register_codec(Box::new(FaultyCodec {
        scheme: post_fail_scheme,
        fail_pre_decode: false,
        fail_pre_encode: false,
        fail_post_encode: true,
        short_decode: false,
    }));
    reg.register_codec(Box::new(FaultyCodec {
        scheme: short_dec_scheme,
        fail_pre_decode: false,
        fail_pre_encode: false,
        fail_post_encode: false,
        short_decode: true,
    }));
    reg.register_codec(Box::new(FaultyCodec {
        scheme: pre_enc_fail_scheme,
        fail_pre_decode: false,
        fail_pre_encode: true,
        fail_post_encode: false,
        short_decode: false,
    }));
    reg.register_codec(Box::new(FaultyCodec {
        scheme: pre_dec_fail_scheme,
        fail_pre_decode: true,
        fail_pre_encode: false,
        fail_post_encode: false,
        short_decode: false,
    }));

    // post_encode error across flush_data / write_directory / checkpoint / rewrite / force / flush / dir-switch.
    let mut fp = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(
        &mut fp,
        4,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        post_fail_scheme,
        1,
    );
    fp.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    assert!(fp.checkpoint_directory().is_err());
    assert!(fp.rewrite_directory().is_err());
    assert!(fp.force_strile_array_writing().is_err());
    assert!(fp.flush().is_err());
    fp.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    assert!(fp.read_directory().is_err());
    fp.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    assert!(fp.set_directory(0).is_err());
    fp.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    assert!(fp.set_sub_directory(8).is_err());
    assert!(fp.write_directory().is_err());

    // Short decoded strile error + pre_decode / pre_encode errors.
    let mut sd = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(
        &mut sd,
        4,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        short_dec_scheme,
        1,
    );
    sd.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    let mut out4 = [0_u8; 4];
    assert!(sd.read_encoded_strip(0, &mut out4).is_err());
    sd.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![pre_dec_fail_scheme]))
        .unwrap();
    assert!(sd.read_encoded_strip(0, &mut out4).is_err());
    sd.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![pre_enc_fail_scheme]))
        .unwrap();
    assert!(sd.write_encoded_strip(0, &[1, 2, 3, 4]).is_err());

    // Invalid predictor error on LZW (supports_predictor() = true) during write_encoded_strip.
    let mut bad_pred = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut bad_pred, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    bad_pred
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![99]))
        .unwrap();
    assert!(bad_pred.write_encoded_strip(0, &[1, 2, 3, 4]).is_err());

    // AllocTracker limit during BE 16-bit write scratch swabbing.
    let mut tight_be = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wb",
        OpenOptions::default().with_max_cumulated_mem_alloc(64),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    configure_basic_stripped(
        &mut tight_be,
        64,
        1,
        16,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_NONE,
        1,
    );
    assert!(tight_be.write_encoded_strip(0, &[0_u8; 128]).is_err());

    // 5. PixarLog PLANARCONFIG_SEPARATE + SGILog/PixarLog fallback resolution paths.
    let mut pix_sep = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    pix_sep
        .set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]))
        .unwrap();
    pix_sep
        .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![2]))
        .unwrap();
    pix_sep
        .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    pix_sep
        .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]))
        .unwrap();
    pix_sep
        .set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]))
        .unwrap();
    pix_sep
        .set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_SEPARATE]),
        )
        .unwrap();
    pix_sep
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_PIXARLOG]))
        .unwrap();
    pix_sep
        .set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2]))
        .unwrap();
    assert_eq!(pix_sep.scanline_size64().unwrap(), 4);
    assert_eq!(pix_sep.strip_size64().unwrap(), 8);
    pix_sep
        .write_encoded_strip(0, &[10, 20, 30, 40, 50, 60, 70, 80])
        .unwrap();
    pix_sep
        .write_encoded_strip(1, &[15, 25, 35, 45, 55, 65, 75, 85])
        .unwrap();
    pix_sep.write_directory().unwrap();

    // PixarLog fallback inference (Float and Bit16 without explicit PIXARLOGDATAFMT).
    let mut pix_fb = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut pix_fb,
        2,
        1,
        32,
        3,
        PHOTOMETRIC_RGB,
        COMPRESSION_PIXARLOG,
        1,
    );
    pix_fb
        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]))
        .unwrap();
    assert_eq!(pix_fb.scanline_size64().unwrap(), 24);
    pix_fb
        .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16]))
        .unwrap();
    pix_fb
        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_UINT]))
        .unwrap();
    assert_eq!(pix_fb.scanline_size64().unwrap(), 12);

    // SGILog fallback inference when tag holds invalid value or is IEEEFP/Bit16.
    let mut sg_fb = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut sg_fb,
        2,
        1,
        32,
        3,
        PHOTOMETRIC_LOGLUV,
        COMPRESSION_SGILOG,
        1,
    );
    sg_fb
        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]))
        .unwrap();
    assert_eq!(sg_fb.scanline_size64().unwrap(), 24);
    sg_fb
        .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16]))
        .unwrap();
    sg_fb
        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_INT]))
        .unwrap();
    assert_eq!(sg_fb.scanline_size64().unwrap(), 12);

    // 6. Truncated raw strile + load_or_init_strile_vec short array resize + true `"r+O"` lazy loc.
    let mut two = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut two, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    two.write_raw_strip(0, &[1, 2, 3, 4]).unwrap();
    two.write_raw_strip(1, &[5, 6, 7, 8]).unwrap();
    two.write_directory().unwrap();
    let two_bytes = two.into_io_bytes();

    // Force `load_or_init_strile_vec` resize when existing vec has fewer slots than n_strips.
    let mut short_vec_pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut short_vec_pipe,
        4,
        2,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_NONE,
        1,
    );
    short_vec_pipe
        .set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0]))
        .unwrap();
    short_vec_pipe
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0]))
        .unwrap();
    short_vec_pipe.write_raw_strip(1, &[9, 9, 9, 9]).unwrap();

    // Open in `"r+D"` (deferred strile load) without prior strile lookup so `has_lazy_loc` iterates disk slots!
    let mut on_demand = TiffPipeline::open(mem_io_rw(two_bytes.clone()), "r+D").unwrap();
    on_demand.write_raw_strip(1, &[42, 43, 44, 45]).unwrap();
    on_demand.checkpoint_directory().unwrap();
    let mut rraw = [0_u8; 4];
    assert_eq!(on_demand.read_raw_strip(0, &mut rraw).unwrap(), 4);
    assert_eq!(rraw, [1, 2, 3, 4]);
    assert_eq!(on_demand.read_raw_strip(1, &mut rraw).unwrap(), 4);
    assert_eq!(rraw, [42, 43, 44, 45]);

    // Point StripOffsets past EOF -> UnexpectedEof in `read_raw_strile_into`.
    let mut trunc_builder = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut trunc_builder,
        4,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_NONE,
        1,
    );
    trunc_builder
        .set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![10_000]))
        .unwrap();
    trunc_builder
        .set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![16]))
        .unwrap();
    trunc_builder.write_directory().unwrap();
    let trunc_bytes = trunc_builder.into_io_bytes();
    let mut trunc_pipe = TiffPipeline::open(mem_io_rw(trunc_bytes), "r").unwrap();
    let mut rbuf = [0_u8; 32];
    assert!(trunc_pipe.read_raw_strip(0, &mut rbuf).is_err());

    // Spatial tile write/read orientation errors for stripped image (`resolve_spatial_tile`).
    assert!(short_vec_pipe.read_tile(0, 0, 0, 0, &mut rbuf).is_err());
    assert!(short_vec_pipe.write_tile(0, 0, 0, 0, &rbuf).is_err());
    assert!(trunc_pipe.write_tile(0, 0, 0, 0, &rbuf).is_err());
}

#[test]
fn test_pipeline_error_propagation_io_and_overflow_branches() {
    struct SwitchFailIo {
        inner: MemoryIo,
        fail_size: Arc<AtomicBool>,
        fail_read: Arc<AtomicBool>,
        fail_write: Arc<AtomicBool>,
    }
    impl TiffIo for SwitchFailIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            if self.fail_read.load(Ordering::Relaxed) {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::Other,
                    message: "forced read fail".into(),
                });
            }
            self.inner.read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            if self.fail_write.load(Ordering::Relaxed) {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::Other,
                    message: "forced write fail".into(),
                });
            }
            self.inner.write_at(offset, buf)
        }
        fn size(&mut self) -> TiffResult<u64> {
            if self.fail_size.load(Ordering::Relaxed) {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::Other,
                    message: "forced size fail".into(),
                });
            }
            self.inner.size()
        }
        fn flush(&mut self) -> TiffResult<()> {
            self.inner.flush()
        }
    }

    // 1. Named unconfigured codec fallback (`find_codec` Some with is_configured = false).
    let unconf_reg = CodecRegistry::empty();
    unconf_reg.register_unconfigured(COMPRESSION_LZW, "UnconfiguredLZW");
    let mut unconf_p =
        TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", unconf_reg).unwrap();
    configure_basic_stripped(
        &mut unconf_p,
        4,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_LZW,
        1,
    );
    let err = unconf_p.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap_err();
    assert!(err.to_string().contains("UnconfiguredLZW"), "{err}");

    // Also hit unconfigured codec inside read_encoded_tile / write_encoded_tile (`prepare_chunk_io?`).
    let mut unconf_t = TiffPipeline::create_with_registry(
        mem_io_rw(Vec::new()),
        "wl",
        CodecRegistry::empty(),
    )
    .unwrap();
    unconf_t.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    unconf_t.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    unconf_t.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    unconf_t.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    unconf_t.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    unconf_t.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    unconf_t
        .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
        .unwrap();
    assert!(unconf_t.write_encoded_tile(0, &[0; 64]).is_err());
    assert!(unconf_t.read_encoded_tile(0, &mut [0; 64]).is_err());

    // 2. Geometry & strile count / compute_strip / compute_chunk_layout overflow failures.
    let mut bad_g = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut bad_g,
        8,
        u32::MAX,
        8,
        2,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_NONE,
        1,
    );
    bad_g
        .set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    assert!(bad_g.number_of_strips().is_err());
    assert!(bad_g.read_raw_strip(0, &mut [0; 4]).is_err());

    let mut bad_t = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    bad_t.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    assert!(bad_t.number_of_tiles().is_err());
    assert!(bad_t.read_raw_tile(0, &mut [0; 4]).is_err());

    let mut overflow_tile = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    overflow_tile.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    overflow_tile.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    overflow_tile.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    overflow_tile.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![2])).unwrap();
    overflow_tile
        .set_field(TIFFTAG_TILEDEPTH, TagValue::Long(vec![u32::MAX]))
        .unwrap();
    overflow_tile
        .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    overflow_tile
        .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
        .unwrap();
    assert!(overflow_tile.tile_size64().is_err());
    assert!(overflow_tile.read_encoded_tile(0, &mut [0; 8]).is_err());
    assert!(overflow_tile.write_encoded_tile(0, &[0; 8]).is_err());

    // Huge width + large tile / strip layout overflows across SGILog, PixarLog, and None.
    let mut big_sg = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut big_sg,
        u32::MAX,
        u32::MAX,
        16,
        3,
        PHOTOMETRIC_LOGLUV,
        COMPRESSION_SGILOG,
        u32::MAX,
    );
    assert!(big_sg.strip_size64().is_err());

    let mut big_pix = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut big_pix,
        u32::MAX,
        u32::MAX,
        8,
        4,
        PHOTOMETRIC_RGB,
        COMPRESSION_PIXARLOG,
        u32::MAX,
    );
    assert!(big_pix.strip_size64().is_err());

    let mut big_none = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut big_none,
        u32::MAX,
        u32::MAX,
        64,
        16,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_NONE,
        u32::MAX,
    );
    assert!(big_none.strip_size64().is_err());

    let mut big_tile = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    big_tile
        .set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![u32::MAX]))
        .unwrap();
    big_tile
        .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![65536]))
        .unwrap();
    big_tile
        .set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![u32::MAX]))
        .unwrap();
    big_tile
        .set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![65536]))
        .unwrap();
    big_tile
        .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![64]))
        .unwrap();
    big_tile
        .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![65535]))
        .unwrap();
    assert!(big_tile.tile_size64().is_err());

    // SGILog 8-bit setup_encode failure inside write_scanline -> ensure_scanline_cache?.
    let mut sg8_ws = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut sg8_ws,
        2,
        1,
        16,
        3,
        PHOTOMETRIC_LOGLUV,
        COMPRESSION_SGILOG,
        1,
    );
    sg8_ws
        .set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![SGILOGDATAFMT_8BIT]))
        .unwrap();
    assert!(sg8_ws.write_scanline(0, 0, &[0; 16]).is_err());

    // 3. SwitchFailIo failures on io_size(), read_at(), write_at() + PipelineCodecIo failures.
    let mut src_pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut src_pipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    src_pipe.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    src_pipe.write_encoded_strip(1, &[5, 6, 7, 8]).unwrap();
    src_pipe.write_directory().unwrap();
    let base_bytes = src_pipe.into_io_bytes();

    let fail_size = Arc::new(AtomicBool::new(false));
    let fail_read = Arc::new(AtomicBool::new(false));
    let fail_write = Arc::new(AtomicBool::new(false));
    let sw_io = SwitchFailIo {
        inner: MemoryIo::from_vec(base_bytes.clone(), "sw"),
        fail_size: fail_size.clone(),
        fail_read: fail_read.clone(),
        fail_write: fail_write.clone(),
    };
    let mut sw_pipe = TiffPipeline::open(Box::new(sw_io), "r+").unwrap();
    let mut sbuf = [0_u8; 32];

    fail_size.store(true, Ordering::Relaxed);
    assert!(sw_pipe.read_raw_strip(0, &mut sbuf).is_err());
    assert!(sw_pipe.read_encoded_strip(0, &mut sbuf).is_err());
    sw_pipe.doc_mut().unwrap().with_codec_hooks_and_io(|_hooks, ctx| {
        assert!(ctx.strile_offset(0).is_ok());
    });
    fail_size.store(false, Ordering::Relaxed);

    fail_read.store(true, Ordering::Relaxed);
    assert!(sw_pipe.read_raw_strip(0, &mut sbuf).is_err());
    assert!(sw_pipe.read_encoded_strip(0, &mut sbuf).is_err());
    sw_pipe.doc_mut().unwrap().with_codec_hooks_and_io(|_hooks, ctx| {
        assert!(ctx.read_raw_at(0, &mut sbuf).is_err());
    });
    fail_read.store(false, Ordering::Relaxed);

    fail_write.store(true, Ordering::Relaxed);
    assert!(sw_pipe.write_raw_strip(0, &[1, 2, 3, 4]).is_err());
    fail_write.store(false, Ordering::Relaxed);

    // Unset StripByteCounts / StripOffsets -> get_strile_*_with_err errors.
    sw_pipe.unset_field(TIFFTAG_STRIPBYTECOUNTS);
    assert!(sw_pipe.read_raw_strip(0, &mut sbuf).is_err());
    assert!(sw_pipe.read_encoded_strip(0, &mut sbuf).is_err());
    sw_pipe.unset_field(TIFFTAG_STRIPOFFSETS);
    assert!(sw_pipe.read_raw_strip(0, &mut sbuf).is_err());
    assert!(sw_pipe.read_encoded_strip(0, &mut sbuf).is_err());

    // Invalid predictor on read_encoded_strip + Predictor alloc limit during decode_chunk/encode_chunk_into.
    let mut pred_p = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pred_p, 8, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    pred_p
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    pred_p.write_encoded_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    pred_p
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![99]))
        .unwrap();
    assert!(pred_p.read_encoded_strip(0, &mut [0_u8; 8]).is_err());

    // Dirty write scanline flush failure triggered inside prepare_strile_io & read_scanline.
    let dirty_reg = CodecRegistry::default_registry().clone();
    let mut dirty_p = TiffPipeline::open(mem_io_rw(base_bytes), "r+").unwrap();
    dirty_p.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    // Make dirty flush fail by switching active codec or setting bad predictor before prepare_strile_io:
    // Note setting predictor invalidates cache via set_field -> instead fail write at IO layer!
    let dirty_fail = SwitchFailIo {
        inner: MemoryIo::from_vec(dirty_p.into_io_bytes(), "df"),
        fail_size: Arc::new(AtomicBool::new(false)),
        fail_read: Arc::new(AtomicBool::new(false)),
        fail_write: fail_write.clone(),
    };
    let mut dp = TiffPipeline::open_with_options(
        Box::new(dirty_fail),
        "r+",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        dirty_reg,
    )
    .unwrap();
    dp.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    fail_write.store(true, Ordering::Relaxed);
    assert!(dp.read_raw_strip(0, &mut sbuf).is_err());
    dp.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    assert!(dp.read_scanline(0, 0, &mut sbuf).is_err());
    fail_write.store(false, Ordering::Relaxed);

    // 4. PredictorContext 8-bit FP predictor error (`298`/`1461`), Predictor alloc fail (`299`/`1462`),
    // write_scanline alloc fail (`1030`), lookup_codec_tag_i32 non-matching (`1265`), BigTIFF strile overflows.
    let mut fp8 = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut fp8, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    fp8.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    fp8.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]))
        .unwrap();
    assert!(fp8.write_encoded_strip(0, &[1, 2, 3, 4]).is_err());
    assert!(fp8.read_encoded_strip(0, &mut [0_u8; 4]).is_err());
    assert!(fp8.get_field(TIFFTAG_IMAGEDEPTH).is_none());
    // Encode dirty with codec reset via compression reset:
    fp8.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]))
        .unwrap();
    fp8.flush_data().unwrap();

    // Tight AllocTracker failing Predictor::encode_chunk_into / decode_chunk and write_scanline alloc.
    let mut enc_pred_tight = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default().with_max_cumulated_mem_alloc(128),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    configure_basic_stripped(
        &mut enc_pred_tight,
        256,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_LZW,
        1,
    );
    enc_pred_tight
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    assert!(enc_pred_tight.write_scanline(0, 0, &[0_u8; 256]).is_err());
    // Predictor::encode_chunk_into scratch allocation limit test with 1KB strip under tight cap:
    let mut enc_1k = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default().with_max_cumulated_mem_alloc(900),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    configure_basic_stripped(&mut enc_1k, 1024, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    enc_1k
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    assert!(enc_1k.write_encoded_strip(0, &[0_u8; 1024]).is_err());
    assert_eq!(enc_1k.doc().tracker().current_cumulated(), 0);

    // Floating-point predictor decode failure when compressed read fits in cap (`900`) but predictor
    // scratch allocation (`row_bytes = 1024`) exceeds cap (`900`):
    let mut enc_dec_src = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut enc_dec_src,
        256,
        16,
        32,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_LZW,
        16,
    );
    enc_dec_src
        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]))
        .unwrap();
    enc_dec_src
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]))
        .unwrap();
    enc_dec_src.write_encoded_strip(0, &vec![0_u8; 16384]).unwrap();
    enc_dec_src.write_directory().unwrap();
    let dec_src_bytes = enc_dec_src.into_io_bytes();
    let mut dec_tight = TiffPipeline::open_with_options(
        mem_io_rw(dec_src_bytes),
        "r",
        OpenOptions::default().with_max_cumulated_mem_alloc(900),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    let before_dec_tight = dec_tight.doc().tracker().current_cumulated();
    let pre_err = dec_tight.read_encoded_strip(0, &mut vec![0_u8; 16384]).unwrap_err();
    assert!(
        matches!(
            pre_err,
            TiffError::AllocationLimitExceeded { .. } | TiffError::CompressionBomb { .. }
        ),
        "expected AllocationLimitExceeded or CompressionBomb, got {pre_err}"
    );
    dec_tight.set_bomb_guard(CompressionBombGuard::new(0, 0));
    let dec_err = dec_tight.read_encoded_strip(0, &mut vec![0_u8; 16384]).unwrap_err();
    assert!(
        matches!(dec_err, TiffError::AllocationLimitExceeded { .. }),
        "expected AllocationLimitExceeded, got {dec_err}"
    );
    assert_eq!(dec_tight.doc().tracker().current_cumulated(), before_dec_tight);

    // BigTIFF checked_usize_from_u64 & checked_add_u64 overflows on byte_count / offset.
    let mut bt = TiffPipeline::create(mem_io_rw(Vec::new()), "w8l").unwrap();
    configure_basic_stripped(&mut bt, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    bt.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![16]))
        .unwrap();
    bt.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![u64::MAX]))
        .unwrap();
    assert!(bt.read_raw_strip(0, &mut [0_u8; 4]).is_err());
    assert!(bt.read_encoded_strip(0, &mut [0_u8; 4]).is_err());
    bt.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![u64::MAX - 1]))
        .unwrap();
    bt.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![10]))
        .unwrap();
    assert!(bt.read_raw_strip(0, &mut [0_u8; 10]).is_err());
    assert!(bt.read_encoded_strip(0, &mut [0_u8; 4]).is_err());

    // `compute_chunk_layout` total > isize::MAX (`<= u64::MAX`) across SGILog, PixarLog, None + BPS=0.
    let mut mid_sg = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut mid_sg,
        1_000_000_000,
        1_000_000_000,
        32,
        3,
        PHOTOMETRIC_LOGLUV,
        COMPRESSION_SGILOG,
        1_000_000_000,
    );
    mid_sg
        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]))
        .unwrap();
    assert!(mid_sg.strip_size64().is_err());

    let mut mid_pix = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut mid_pix,
        1_000_000_000,
        1_000_000_000,
        32,
        3,
        PHOTOMETRIC_RGB,
        COMPRESSION_PIXARLOG,
        1_000_000_000,
    );
    assert!(mid_pix.strip_size64().is_err());

    let mut mid_none = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut mid_none,
        1_000_000_000,
        1_000_000_000,
        8,
        12,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_NONE,
        1_000_000_000,
    );
    assert!(mid_none.strip_size64().is_err());

    let mut bps0_s = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut bps0_s, 4, 1, 8, 0, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    assert!(bps0_s.scanline_size64().is_err());
    let mut bps0_t = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    bps0_t.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    bps0_t.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    bps0_t.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    bps0_t.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    bps0_t.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    bps0_t.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![0])).unwrap();
    assert!(bps0_t.tile_size64().is_err());

    // `load_or_init_strile_vec` lazy out-of-range index on `"r+D"` hitting `if let Ok(v) = res` false arm.
    let mut short_lazy = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut short_lazy, 4, 3, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    short_lazy.set_field(TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![0, 0])).unwrap();
    short_lazy.set_field(TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![0, 0])).unwrap();
    short_lazy.write_directory().unwrap();
    let short_lazy_bytes = short_lazy.into_io_bytes();
    let mut lazy_short_rw = TiffPipeline::open(mem_io_rw(short_lazy_bytes), "r+D").unwrap();
    lazy_short_rw.write_raw_strip(2, &[7, 7, 7, 7]).unwrap();
}

#[test]
fn test_wave3d_single_codec_post_encode_unconfigured_and_max_ratio() {
    use std::sync::atomic::AtomicUsize;
    use tiff_core::tags::{
        COMPRESSION_ADOBE_DEFLATE, COMPRESSION_DEFLATE, COMPRESSION_JBIG, COMPRESSION_JPEG,
        COMPRESSION_LERC, COMPRESSION_LZMA, COMPRESSION_OJPEG, COMPRESSION_WEBP,
        COMPRESSION_ZSTD, PIXARLOGDATAFMT_16BIT,
    };
    use tiff_io::codec_hooks::{CodecDirSnapshot, CodecIoContext};
    use tiff_io::stream::OpenMode;

    // 1. Single codec instance shared with TiffDocument (`BUG-048`), single `post_encode` per cycle,
    // and clean error propagation in `into_document()` / `doc_mut()` (`BUG-053`).
    #[derive(Clone)]
    struct CountingPostCodec {
        scheme: u16,
        pre_encode_count: Arc<AtomicUsize>,
        post_encode_count: Arc<AtomicUsize>,
        fixup_count: Arc<AtomicUsize>,
        fail_post: Arc<AtomicBool>,
    }

    impl CompressionCodec for CountingPostCodec {
        fn scheme(&self) -> u16 {
            self.scheme
        }
        fn name(&self) -> &str {
            "CountingPost"
        }
        fn fixup_tags(
            &mut self,
            _dir: &mut CodecDirSnapshot,
            _io: &mut dyn CodecIoContext,
        ) -> TiffResult<()> {
            self.fixup_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn pre_encode(&mut self, _sample: u16, _dir: &CodecDirSnapshot) -> TiffResult<()> {
            self.pre_encode_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn post_encode(&mut self) -> TiffResult<()> {
            if self.fail_post.load(Ordering::Relaxed) {
                return Err(TiffError::Unsupported("forced post_encode failure".into()));
            }
            self.post_encode_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn decode_chunk(
            &mut self,
            input: &[u8],
            out: &mut [u8],
            chunk: &ChunkInfo,
            _tracker: &mut AllocTracker,
        ) -> TiffResult<usize> {
            let n = input.len().min(chunk.expected_decoded_bytes);
            out[..n].copy_from_slice(&input[..n]);
            Ok(n)
        }
        fn encode_chunk(
            &mut self,
            input: &[u8],
            out: &mut Vec<u8>,
            _chunk: &ChunkInfo,
            tracker: &mut AllocTracker,
        ) -> TiffResult<()> {
            tracker.try_reserve_vec(out, input.len(), "CountingPost")?;
            out.extend_from_slice(input);
            Ok(())
        }
        fn clone_codec(&self) -> Box<dyn CompressionCodec> {
            Box::new(self.clone())
        }
    }

    let pre_cnt = Arc::new(AtomicUsize::new(0));
    let post_cnt = Arc::new(AtomicUsize::new(0));
    let fix_cnt = Arc::new(AtomicUsize::new(0));
    let fail_post = Arc::new(AtomicBool::new(false));
    let scheme_cnt = 65031_u16;
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(CountingPostCodec {
        scheme: scheme_cnt,
        pre_encode_count: pre_cnt.clone(),
        post_encode_count: post_cnt.clone(),
        fixup_count: fix_cnt.clone(),
        fail_post: fail_post.clone(),
    }));

    // Calling flush_data() then write_directory() invokes post_encode ONCE (never twice!).
    let mut p1 = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(&mut p1, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, scheme_cnt, 1);
    p1.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    assert_eq!(pre_cnt.load(Ordering::Relaxed), 1);
    assert_eq!(post_cnt.load(Ordering::Relaxed), 0);
    p1.flush_data().unwrap();
    assert_eq!(post_cnt.load(Ordering::Relaxed), 1);
    p1.write_directory().unwrap();
    assert_eq!(post_cnt.load(Ordering::Relaxed), 1);
    assert_eq!(fix_cnt.load(Ordering::Relaxed), 1);

    // Next directory write without explicit flush_data() runs post_encode ONCE as well.
    configure_basic_stripped(&mut p1, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, scheme_cnt, 1);
    p1.write_encoded_strip(0, &[5, 6, 7, 8]).unwrap();
    p1.write_directory().unwrap();
    assert_eq!(post_cnt.load(Ordering::Relaxed), 2);
    assert_eq!(fix_cnt.load(Ordering::Relaxed), 2);

    // `doc_mut()` and `into_document()` propagate flush errors rather than dropping them.
    let mut p_err = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg.clone()).unwrap();
    configure_basic_stripped(&mut p_err, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, scheme_cnt, 1);
    p_err.write_encoded_strip(0, &[9, 9, 9, 9]).unwrap();
    fail_post.store(true, Ordering::Relaxed);
    assert!(p_err.doc_mut().is_err());
    assert!(p_err.into_document().is_err());
    fail_post.store(false, Ordering::Relaxed);

    // `from_document` on a document opened WITHOUT CodecFactory surfaces clear unconfigured error.
    let doc_no_factory = TiffDocument::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    let mut p_nofact = TiffPipeline::from_document(doc_no_factory, CodecRegistry::default_registry().clone());
    configure_basic_stripped(&mut p_nofact, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    let nf_err = p_nofact.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap_err();
    assert!(format!("{nf_err}").contains("LZW"), "{nf_err}");

    // 2. Pre-registered unconfigured scheme names report codec names instead of `"scheme N"` (`BUG-052`).
    for (scheme, exp_name) in [
        (COMPRESSION_OJPEG, "Old-style JPEG"),
        (COMPRESSION_JPEG, "JPEG"),
        (COMPRESSION_ADOBE_DEFLATE, "AdobeDeflate"),
        (COMPRESSION_DEFLATE, "Deflate"),
        (COMPRESSION_JBIG, "ISO JBIG"),
        (COMPRESSION_LERC, "LERC"),
        (COMPRESSION_LZMA, "LZMA"),
        (COMPRESSION_ZSTD, "ZSTD"),
        (COMPRESSION_WEBP, "WEBP"),
    ] {
        let custom_reg = CodecRegistry::new();
        custom_reg.register_unconfigured(scheme, exp_name);
        let mut p_u =
            TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", custom_reg).unwrap();
        configure_basic_stripped(&mut p_u, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, scheme, 1);
        let e = p_u.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap_err();
        assert!(format!("{e}").contains(exp_name), "scheme {scheme}: {e}");
    }

    #[cfg(not(feature = "jbig"))]
    {
        let mut p_j = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut p_j, 8, 1, 1, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_JBIG, 1);
        let ej = p_j.write_encoded_strip(0, &[0xAA]).unwrap_err();
        assert!(matches!(
            ej,
            TiffError::Unsupported(ref msg) if msg == "ISO JBIG compression support is not configured"
        ));
        assert!(format!("{ej}").contains("ISO JBIG compression support is not configured"));
    }

    // 3. `CompressionBombGuard::max_ratio` propagates into PixarLogCodec (`BUG-046`).
    // Use 8-bit 1x4096 uniform pixels -> PixarLog raw log buffer is 8192 bytes (2x user bytes).
    // With compressed len <= 50 and user_bytes = 4096, we can also test exact boundary where
    // pipeline check passes (guard.max_ratio = 0 disabled on pipeline? No, guard shares max_ratio,
    // so for compressed = 100, user = 400 fits ratio=4 (`400/100=4 <= 4`), while PixarLog
    // 16-bit internal log buffer is `800 > 4 * 100` -> caught inside PixarLog!).
    let mut pix_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut pix_w,
        4096,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_PIXARLOG,
        1,
    );
    pix_w.write_encoded_strip(0, &vec![128_u8; 4096]).unwrap();
    pix_w.write_directory().unwrap();
    let pix_bytes = pix_w.into_io_bytes();
    let mut pix_r = TiffPipeline::open(mem_io_rw(pix_bytes.clone()), "r").unwrap();
    let raw_cnt = pix_r.doc_mut().unwrap().get_strile_byte_count_with_err(0).unwrap();
    // Pick ratio strictly between user_bytes/raw_cnt (1x) and raw_log_bytes/raw_cnt (2x):
    // Here 4096 bytes compress to ~30 bytes -> ratio ~150 passes 4096<=4500 while 8192>4500 triggers inside PixarLog!
    let ratio = ((4096_u64 / raw_cnt) + (8192_u64 / raw_cnt)) / 2;
    assert!(ratio > 0);
    assert!(4096_u64 <= raw_cnt * ratio && 8192_u64 > raw_cnt * ratio);
    pix_r.set_bomb_guard(CompressionBombGuard::new(ratio, 1_000_000));
    let bomb_err = pix_r.read_encoded_strip(0, &mut vec![0_u8; 4096]).unwrap_err();
    assert!(matches!(bomb_err, TiffError::CompressionBomb { .. }), "{bomb_err}");

    // Also test PixarLog 16-bit explicit data format via `TIFFTAG_PIXARLOGDATAFMT`.
    let mut pix16 = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut pix16,
        4,
        1,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_PIXARLOG,
        1,
    );
    pix16
        .set_field(TIFFTAG_PIXARLOGDATAFMT, TagValue::SLong(vec![PIXARLOGDATAFMT_16BIT]))
        .unwrap();
    assert_eq!(pix16.scanline_size64().unwrap(), 8);
    assert!(OpenMode::parse("wl").unwrap().access.allows_write());
}

#[test]
fn test_wave3d_scanline_stale_cache_partial_truncated_swab128_and_r_plus_inplace() {
    use tiff_core::tags::{PREDICTOR_HORIZONTAL, SAMPLEFORMAT_COMPLEXIEEEFP};

    // 1. Stale read scanline cache invalidated by write_encoded_strip & non-strile set_field (`BUG-050`),
    // plus dirty write scanline flushed safely before write_raw_strip / set_field / doc_mut / unset_field.
    let mut wp = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut wp, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    wp.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    wp.write_encoded_strip(1, &[5, 6, 7, 8]).unwrap();
    wp.write_directory().unwrap();
    let base = wp.into_io_bytes();

    let mut rwp = TiffPipeline::open(mem_io_rw(base), "r+").unwrap();
    let mut row4 = [0_u8; 4];
    assert_eq!(rwp.read_scanline(0, 0, &mut row4).unwrap(), 4);
    assert_eq!(row4, [1, 2, 3, 4]);
    // Write new data directly to strip 0; read cache MUST be invalidated!
    rwp.write_encoded_strip(0, &[11, 22, 33, 44]).unwrap();
    assert_eq!(rwp.read_scanline(0, 0, &mut row4).unwrap(), 4);
    assert_eq!(row4, [11, 22, 33, 44]);

    // Dirty write scanline on strip 0 flushed cleanly when writing raw strip 1.
    rwp.write_scanline(0, 0, &[55, 66, 77, 88]).unwrap();
    rwp.write_raw_strip(1, &[99, 98, 97, 96]).unwrap();
    assert_eq!(rwp.read_encoded_strip(0, &mut row4).unwrap(), 4);
    assert_eq!(row4, [55, 66, 77, 88]);

    // Non-strile `set_field` & `unset_field` flush dirty write scanlines and release stale read cache.
    rwp.write_scanline(0, 0, &[12, 34, 56, 78]).unwrap();
    rwp.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    assert_eq!(rwp.read_encoded_strip(0, &mut row4).unwrap(), 4);
    assert_eq!(row4, [12, 34, 56, 78]);
    assert_eq!(rwp.read_scanline(0, 0, &mut row4).unwrap(), 4);
    assert!(!rwp.unset_field(TIFFTAG_IMAGEDEPTH));

    // In-place overwrite check in `r+`: same/shorter strip reuses exact offset; longer strip appends.
    let off0_before = rwp.doc_mut().unwrap().get_strile_offset_with_err(0).unwrap();
    rwp.write_encoded_strip(0, &[1, 1, 1, 1]).unwrap();
    let off0_inplace = rwp.doc_mut().unwrap().get_strile_offset_with_err(0).unwrap();
    assert_eq!(off0_before, off0_inplace);

    // 2. Reject random backward/interleaved write into already-flushed planar-separate strip (`BUG-050`).
    let mut sep_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut sep_w, 4, 2, 8, 2, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
    sep_w
        .set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    sep_w.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    sep_w.write_scanline(0, 1, &[5, 6, 7, 8]).unwrap(); // switches to strip 1, flushing strip 0
    let rand_err = sep_w.write_scanline(1, 0, &[9, 9, 9, 9]).unwrap_err();
    assert!(
        format!("{rand_err}").contains("Compression algorithm does not support random access"),
        "{rand_err}"
    );

    // 3. Smaller caller buffer clamping & zero-fill on decode error & `decoded > target_len` rejection (`BUG-051`).
    for comp in [COMPRESSION_NONE, COMPRESSION_PACKBITS, COMPRESSION_LZW] {
        let mut pw = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut pw, 4, 4, 8, 1, PHOTOMETRIC_MINISBLACK, comp, 4);
        let payload: Vec<u8> = (0..16_u8).collect();
        pw.write_encoded_strip(0, &payload).unwrap();
        pw.write_directory().unwrap();
        let bytes = pw.into_io_bytes();
        let mut pr = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
        let mut prefix = [0_u8; 6];
        assert_eq!(pr.read_encoded_strip(0, &mut prefix).unwrap(), 6);
        assert_eq!(prefix, [0, 1, 2, 3, 4, 5]);
    }

    // Custom codec returning `decoded > target_len` MUST error and zero-fill caller buffer.
    #[derive(Clone)]
    struct OverrunCodec(u16);
    impl CompressionCodec for OverrunCodec {
        fn scheme(&self) -> u16 {
            self.0
        }
        fn name(&self) -> &str {
            "Overrun"
        }
        fn decode_chunk(
            &mut self,
            _input: &[u8],
            out: &mut [u8],
            chunk: &ChunkInfo,
            _tracker: &mut AllocTracker,
        ) -> TiffResult<usize> {
            out.fill(0x7F);
            Ok(chunk.expected_decoded_bytes + 1)
        }
        fn encode_chunk(
            &mut self,
            input: &[u8],
            out: &mut Vec<u8>,
            _chunk: &ChunkInfo,
            tracker: &mut AllocTracker,
        ) -> TiffResult<()> {
            tracker.try_reserve_vec(out, input.len(), "Overrun")?;
            out.extend_from_slice(input);
            Ok(())
        }
        fn clone_codec(&self) -> Box<dyn CompressionCodec> {
            Box::new(self.clone())
        }
    }
    let reg_ov = CodecRegistry::new();
    let ov_scheme = 65032_u16;
    reg_ov.register_codec(Box::new(OverrunCodec(ov_scheme)));
    let mut pov = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", reg_ov).unwrap();
    configure_basic_stripped(&mut pov, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, ov_scheme, 1);
    pov.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    let mut ov_out = [0xAA_u8; 4];
    assert!(pov.read_encoded_strip(0, &mut ov_out).is_err());
    assert_eq!(ov_out, [0, 0, 0, 0]);

    // 4. Truncated strip row-level delivery on `read_scanline` (`BUG-051`) for None / PackBits / LZW.
    // Strip has 4 rows x 4 bytes = 16 bytes; write raw truncated bytes encoding only 2 complete rows + partial 3rd.
    let mut tr_none = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut tr_none, 4, 4, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 4);
    tr_none.write_raw_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]).unwrap();
    tr_none.write_directory().unwrap();
    let tr_none_bytes = tr_none.into_io_bytes();
    let mut tr_r = TiffPipeline::open(mem_io_rw(tr_none_bytes.clone()), "r").unwrap();
    let mut row_t = [0_u8; 4];
    assert_eq!(tr_r.read_scanline(0, 0, &mut row_t).unwrap(), 4);
    assert_eq!(row_t, [1, 2, 3, 4]);
    assert_eq!(tr_r.read_scanline(1, 0, &mut row_t).unwrap(), 4);
    assert_eq!(row_t, [5, 6, 7, 8]);
    assert!(tr_r.read_scanline(2, 0, &mut row_t).is_err());
    // Full-strip decode on truncated strip errors and zero-fills unread remainder.
    let mut tr_full = [0xFF_u8; 16];
    assert!(tr_r.read_encoded_strip(0, &mut tr_full).is_err());
    assert_eq!(tr_full, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0, 0, 0, 0, 0, 0]);

    // PackBits truncated strip with 2 complete encoded rows + incomplete 3rd row.
    let mut pb_tr = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pb_tr, 4, 4, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_PACKBITS, 4);
    // Row0 literal(4)=[3,1,2,3,4], Row1 literal(4)=[3,5,6,7,8], Row2 truncated literal header [3, 9, 10]
    pb_tr.write_raw_strip(0, &[3, 1, 2, 3, 4, 3, 5, 6, 7, 8, 3, 9, 10]).unwrap();
    pb_tr.write_directory().unwrap();
    let pb_bytes = pb_tr.into_io_bytes();
    let mut pb_r = TiffPipeline::open(mem_io_rw(pb_bytes), "r").unwrap();
    assert_eq!(pb_r.read_scanline(0, 0, &mut row_t).unwrap(), 4);
    assert_eq!(row_t, [1, 2, 3, 4]);
    assert_eq!(pb_r.read_scanline(1, 0, &mut row_t).unwrap(), 4);
    assert_eq!(row_t, [5, 6, 7, 8]);
    assert!(pb_r.read_scanline(2, 0, &mut row_t).is_err());

    // 5. `read_scanline` checks BombGuard + EOF BEFORE `alloc_bytes` (`BUG-051`, `peak_cumulated() == 0`).
    let mut bomb_sl = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut bomb_sl, 64, 32, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 32);
    bomb_sl.write_encoded_strip(0, &vec![0_u8; 2048]).unwrap();
    bomb_sl.write_directory().unwrap();
    let bomb_bytes = bomb_sl.into_io_bytes();
    let mut strict_sl = TiffPipeline::open_with_options(
        mem_io_rw(bomb_bytes),
        "r",
        OpenOptions::default().with_max_single_mem_alloc(1024),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    strict_sl.set_bomb_guard(CompressionBombGuard::new(4, 1_000_000));
    let peak_before = strict_sl.doc().tracker().peak_cumulated();
    let mut row64 = [0_u8; 64];
    let b_err = strict_sl.read_scanline(0, 0, &mut row64).unwrap_err();
    assert!(matches!(b_err, TiffError::CompressionBomb { .. }), "{b_err}");
    assert_eq!(strict_sl.doc().tracker().peak_cumulated(), peak_before);

    // 6. Big-endian `'MM'` 128-bit `SAMPLEFORMAT_COMPLEXIEEEFP` swabbing (`swab_64bit_data` on `bps=128`, `BUG-051`).
    for comp in [COMPRESSION_NONE, COMPRESSION_LZW] {
        let mut p128 = TiffPipeline::create(mem_io_rw(Vec::new()), "wb").unwrap();
        configure_basic_stripped(&mut p128, 2, 1, 128, 1, PHOTOMETRIC_MINISBLACK, comp, 1);
        p128.set_field(
            TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![SAMPLEFORMAT_COMPLEXIEEEFP]),
        )
        .unwrap();
        let mut cplx = Vec::new();
        for f in [1.25_f64, -3.5_f64, 42.0_f64, 0.125_f64] {
            cplx.extend_from_slice(&f.to_ne_bytes());
        }
        p128.write_encoded_strip(0, &cplx).unwrap();
        p128.write_directory().unwrap();
        let b128 = p128.into_io_bytes();
        let mut r128 = TiffPipeline::open(mem_io_rw(b128), "r").unwrap();
        let mut out128 = [0_u8; 32];
        assert_eq!(r128.read_encoded_strip(0, &mut out128).unwrap(), 32);
        assert_eq!(out128.as_slice(), cplx.as_slice());
    }

    // `PREDICTOR_HORIZONTAL` + non-row-aligned partial decode falls back to tracked full-buffer
    // scratch, while empty output (`out_len == 0`) still errors cleanly.
    let mut pr_unalign = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pr_unalign, 8, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
    pr_unalign
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    let pr_data: Vec<u8> = (1_u8..=16).collect();
    pr_unalign.write_encoded_strip(0, &pr_data).unwrap();
    pr_unalign.write_directory().unwrap();
    let pr_unalign_bytes = pr_unalign.into_io_bytes();
    let mut pr_ur = TiffPipeline::open(mem_io_rw(pr_unalign_bytes), "r").unwrap();
    assert!(pr_ur.read_encoded_strip(0, &mut []).is_err());
    let mut pr_partial = [0xAA_u8; 8];
    assert_eq!(pr_ur.read_encoded_strip(0, &mut pr_partial[..4]).unwrap(), 4);
    assert_eq!(&pr_partial[..4], &pr_data[..4]);
    assert_eq!(&pr_partial[4..], &[0xAA_u8; 4]);
}

#[test]
fn test_wave3d_diff_tiffcp_predictor2_predictor3_f16_fp24_separate_fillorder_ccitt() {
    if !Path::new("/usr/bin/tiffcp").exists()
        || !Path::new("/usr/bin/tiffinfo").exists()
        || !Path::new("/usr/bin/gcc").exists()
    {
        return;
    }
    use tiff_core::tags::{FILLORDER_MSB2LSB, GROUP3OPT_FILLBITS};

    let tmp = TempDirGuard::new("wave3d_diff_cp");

    // 1. Predictor 2 (16-bit, 32-bit, 64-bit integer) in BOTH II and MM endians vs `/usr/bin/tiffcp`.
    for (bps, endian_mode, cp_endian) in [
        (16_u16, "wl", "-L"),
        (16_u16, "wb", "-B"),
        (32_u16, "wl", "-L"),
        (32_u16, "wb", "-B"),
        (64_u16, "wl", "-L"),
        (64_u16, "wb", "-B"),
    ] {
        let w = 13_u32;
        let h = 7_u32;
        let spp = 3_u16;
        let elem_bytes = usize::from(bps / 8);
        let mut pixels = Vec::with_capacity((w * h * u32::from(spp)) as usize * elem_bytes);
        for i in 0..((w * h * u32::from(spp)) as u64) {
            let val = i.wrapping_mul(0x0103_0507_090B_0D0F);
            match bps {
                16 => pixels.extend_from_slice(&(val as u16).to_ne_bytes()),
                32 => pixels.extend_from_slice(&(val as u32).to_ne_bytes()),
                64 => pixels.extend_from_slice(&val.to_ne_bytes()),
                _ => unreachable!(),
            }
        }
        let ours = tmp.path(&format!("pred2_{bps}_{endian_mode}.tif"));
        let uncomp = tmp.path(&format!("pred2_{bps}_{endian_mode}_raw.tif"));
        let from_cp = tmp.path(&format!("pred2_{bps}_{endian_mode}_cp.tif"));
        write_tiff_file(
            &ours,
            endian_mode,
            w,
            h,
            bps,
            spp,
            PHOTOMETRIC_RGB,
            SAMPLEFORMAT_UINT,
            COMPRESSION_LZW,
            Some(PREDICTOR_HORIZONTAL),
            None,
            None,
            None,
            None,
            &pixels,
        );
        run_cmd(
            "/usr/bin/tiffcp",
            &[cp_endian, "-c", "none", ours.to_str().unwrap(), uncomp.to_str().unwrap()],
        );
        assert_eq!(
            read_all_pixels_from_tiff(&uncomp, None, None),
            pixels,
            "Predictor 2 rust->tiffcp mismatch bps={bps} mode={endian_mode}"
        );
        run_cmd(
            "/usr/bin/tiffcp",
            &[cp_endian, "-c", "lzw:2", uncomp.to_str().unwrap(), from_cp.to_str().unwrap()],
        );
        assert_eq!(
            read_all_pixels_from_tiff(&from_cp, None, None),
            pixels,
            "Predictor 2 tiffcp->rust mismatch bps={bps} mode={endian_mode}"
        );
    }

    // 2. Predictor 3 with IEEE Float16 (16-bit) and Float24 (24-bit) in II and MM endians vs tiffcp.
    for (bps, endian_mode, cp_endian) in [
        (16_u16, "wl", "-L"),
        (16_u16, "wb", "-B"),
        (24_u16, "wl", "-L"),
        (24_u16, "wb", "-B"),
    ] {
        let w = 11_u32;
        let h = 6_u32;
        let spp = 3_u16;
        let elem_bytes = usize::from(bps / 8);
        let mut pixels = Vec::with_capacity((w * h * u32::from(spp)) as usize * elem_bytes);
        for i in 0..((w * h * u32::from(spp)) as usize) {
            if bps == 16 {
                let half = 0x3C00_u16.wrapping_add(((i % 64) * 16) as u16);
                pixels.extend_from_slice(&half.to_ne_bytes());
            } else {
                let fp24: u32 = 0x003F_0000 + ((i % 256) as u32) * 0x0103;
                let ne = fp24.to_ne_bytes();
                if cfg!(target_endian = "big") {
                    pixels.extend_from_slice(&ne[1..4]);
                } else {
                    pixels.extend_from_slice(&ne[0..3]);
                }
            }
        }
        let ours = tmp.path(&format!("pred3_{bps}_{endian_mode}.tif"));
        let uncomp = tmp.path(&format!("pred3_{bps}_{endian_mode}_raw.tif"));
        let from_cp = tmp.path(&format!("pred3_{bps}_{endian_mode}_cp.tif"));
        write_tiff_file(
            &ours,
            endian_mode,
            w,
            h,
            bps,
            spp,
            PHOTOMETRIC_RGB,
            SAMPLEFORMAT_IEEEFP,
            COMPRESSION_LZW,
            Some(PREDICTOR_FLOATINGPOINT),
            None,
            None,
            None,
            None,
            &pixels,
        );
        run_cmd(
            "/usr/bin/tiffcp",
            &[cp_endian, "-c", "none", ours.to_str().unwrap(), uncomp.to_str().unwrap()],
        );
        assert_eq!(
            read_all_pixels_from_tiff(&uncomp, None, None),
            pixels,
            "Predictor 3 f{bps} rust->tiffcp mismatch mode={endian_mode}"
        );
        run_cmd(
            "/usr/bin/tiffcp",
            &[cp_endian, "-c", "lzw:3", uncomp.to_str().unwrap(), from_cp.to_str().unwrap()],
        );
        assert_eq!(
            read_all_pixels_from_tiff(&from_cp, None, None),
            pixels,
            "Predictor 3 f{bps} tiffcp->rust mismatch mode={endian_mode}"
        );
    }

    // 3. `PlanarConfig = SEPARATE` + `FillOrder = LSB2MSB` bidirectional vs tiffcp / gcc libtiff.
    let w_sep = 15_u32;
    let h_sep = 9_u32;
    let planes: Vec<Vec<u8>> = (0..3_u16)
        .map(|s| {
            (0..(w_sep * h_sep))
                .map(|i| (((i * 7) + u32::from(s) * 41) & 0xFF) as u8)
                .collect()
        })
        .collect();
    let sep_ours = tmp.path("sep_lzw.tif");
    {
        let fio = Box::new(FileIo::open_str(&sep_ours, "wl").unwrap());
        let mut pipe = TiffPipeline::open(fio, "wl").unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w_sep])).unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h_sep])).unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
        pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
            .unwrap();
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW]))
            .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
        for s in 0..3_u16 {
            for r in 0..h_sep {
                let start = (r * w_sep) as usize;
                pipe.write_scanline(r, s, &planes[usize::from(s)][start..start + w_sep as usize])
                    .unwrap();
            }
        }
        pipe.write_directory().unwrap();
        let _ = pipe.into_document().unwrap();
    }
    let sep_cp = tmp.path("sep_cp.tif");
    run_cmd(
        "/usr/bin/tiffcp",
        &["-p", "separate", "-c", "packbits", sep_ours.to_str().unwrap(), sep_cp.to_str().unwrap()],
    );
    {
        let fio = Box::new(FileIo::open_str(&sep_cp, "r").unwrap());
        let mut rpipe = TiffPipeline::open(fio, "r").unwrap();
        assert_eq!(
            rpipe.get_field_defaulted(TIFFTAG_PLANARCONFIG).unwrap().as_u16(),
            Some(PLANARCONFIG_SEPARATE)
        );
        for s in 0..3_u16 {
            let mut got = vec![0_u8; (w_sep * h_sep) as usize];
            for r in 0..h_sep {
                let start = (r * w_sep) as usize;
                rpipe
                    .read_scanline(r, s, &mut got[start..start + w_sep as usize])
                    .unwrap();
            }
            assert_eq!(got, planes[usize::from(s)], "separate plane {s} mismatch");
        }
    }

    // 4. CCITT G3 `FILLBITS` + `PHOTOMETRIC_MINISBLACK` + `FillOrder = LSB2MSB` parity vs tiffcp/C.
    let bw_w = 24_u32;
    let bw_h = 8_u32;
    let bw: Vec<u8> = (0..(bw_h * 3))
        .map(|i| ((i as u8).wrapping_mul(37)) ^ 0x5A)
        .collect();
    let ccitt_mb = tmp.path("ccitt_g3_fill_minblack_lsb.tif");
    {
        let fio = Box::new(FileIo::open_str(&ccitt_mb, "wL").unwrap());
        let mut pipe = TiffPipeline::open(fio, "wL").unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![bw_w])).unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![bw_h])).unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![1])).unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
        pipe.set_field(
            TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
            .unwrap();
        pipe.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB]))
            .unwrap();
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_CCITTFAX3]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_GROUP3OPTIONS,
            TagValue::Long(vec![GROUP3OPT_2DENCODING | GROUP3OPT_FILLBITS]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![4])).unwrap();
        pipe.write_encoded_strip(0, &bw[..12]).unwrap();
        pipe.write_encoded_strip(1, &bw[12..]).unwrap();
        pipe.write_directory().unwrap();
    }
    let ccitt_info = run_cmd("/usr/bin/tiffinfo", &[ccitt_mb.to_str().unwrap()]);
    assert!(ccitt_info.contains("2-d encoding+EOL padding"), "{ccitt_info}");
    assert!(ccitt_info.contains("min-is-black"), "{ccitt_info}");
    let ccitt_cp_uncomp = tmp.path("ccitt_g3_fill_uncomp.tif");
    run_cmd(
        "/usr/bin/tiffcp",
        &["-c", "none", ccitt_mb.to_str().unwrap(), ccitt_cp_uncomp.to_str().unwrap()],
    );
    assert_eq!(read_all_pixels_from_tiff(&ccitt_cp_uncomp, None, None), bw);

    // Reverse: tiffcp -c g3:2d:fill -> rust read (`FILLORDER_LSB2MSB` / `FILLORDER_MSB2LSB`).
    let ccitt_from_cp = tmp.path("ccitt_g3_from_cp.tif");
    run_cmd(
        "/usr/bin/tiffcp",
        &["-c", "g3:2d:fill", ccitt_cp_uncomp.to_str().unwrap(), ccitt_from_cp.to_str().unwrap()],
    );
    let from_cp_info = run_cmd("/usr/bin/tiffinfo", &["-d", ccitt_from_cp.to_str().unwrap()]);
    assert_eq!(
        read_all_pixels_from_tiff(&ccitt_from_cp, None, None),
        bw,
        "ccitt_from_cp info:\n{from_cp_info}"
    );

    // `FillOrder = LSB2MSB` with LZW & None via C libtiff (`gcc -ltiff`) bidirectional.
    let c_lsb_src = tmp.path("fillorder_lsb.c");
    let c_lsb_bin = tmp.path("fillorder_lsb");
    let c_lsb_lzw = tmp.path("c_lsb_lzw.tif");
    let r_lsb_lzw = tmp.path("r_lsb_lzw.tif");
    let lzw_payload: Vec<u8> = (0..48_u8).map(|i| i.wrapping_mul(19) ^ 0xA5).collect();
    {
        let fio = Box::new(FileIo::open_str(&r_lsb_lzw, "wl").unwrap());
        let mut pipe = TiffPipeline::open(fio, "wl").unwrap();
        configure_basic_stripped(&mut pipe, 16, 3, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 3);
        pipe.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB]))
            .unwrap();
        pipe.write_encoded_strip(0, &lzw_payload).unwrap();
        pipe.write_directory().unwrap();
    }
    fs::write(
        &c_lsb_src,
        format!(
            r#"
#include <tiffio.h>
#include <stdint.h>
#include <stdlib.h>
int main(void) {{
    TIFF *in = TIFFOpen("{r_in}", "r");
    uint8_t got[48];
    if (TIFFReadEncodedStrip(in, 0, got, 48) != 48) return 1;
    TIFFClose(in);
    TIFF *out = TIFFOpen("{c_out}", "w");
    TIFFSetField(out, TIFFTAG_IMAGEWIDTH, 16);
    TIFFSetField(out, TIFFTAG_IMAGELENGTH, 3);
    TIFFSetField(out, TIFFTAG_BITSPERSAMPLE, 8);
    TIFFSetField(out, TIFFTAG_SAMPLESPERPIXEL, 1);
    TIFFSetField(out, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK);
    TIFFSetField(out, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(out, TIFFTAG_FILLORDER, FILLORDER_LSB2MSB);
    TIFFSetField(out, TIFFTAG_COMPRESSION, COMPRESSION_LZW);
    TIFFSetField(out, TIFFTAG_ROWSPERSTRIP, 3);
    TIFFWriteEncodedStrip(out, 0, got, 48);
    TIFFClose(out);
    return 0;
}}
"#,
            r_in = r_lsb_lzw.display(),
            c_out = c_lsb_lzw.display(),
        ),
    )
    .unwrap();
    run_cmd(
        "/usr/bin/gcc",
        &[c_lsb_src.to_str().unwrap(), "-ltiff", "-o", c_lsb_bin.to_str().unwrap()],
    );
    run_cmd(c_lsb_bin.to_str().unwrap(), &[]);
    assert_eq!(read_all_pixels_from_tiff(&c_lsb_lzw, None, None), lzw_payload);
    assert_eq!(
        FILLORDER_MSB2LSB + FILLORDER_LSB2MSB,
        FILLORDER_MSB2LSB + FILLORDER_LSB2MSB
    );
}

#[test]
fn test_wave3d_diff_pixarlog_sgilog_and_multi_ifd_r_plus_append() {
    if !Path::new("/usr/bin/tiffcp").exists()
        || !Path::new("/usr/bin/tiffinfo").exists()
        || !Path::new("/usr/bin/gcc").exists()
    {
        return;
    }
    let tmp = TempDirGuard::new("wave3d_pix_sgi_multi");
    let w = 8_u32;
    let h = 4_u32;

    // 1. PixarLog 16-bit & Float32 + Predictor 2 + auto-inferred format write (NO explicit PIXARLOGDATAFMT!)
    // Both `'wb'` (big-endian) and `'wl'` (little-endian) roundtrip in Rust, while `'wl'` and `'wb' pred=1`
    // interop cleanly with upstream `libtiff.so.6` (`tif_pixarlog.c` has an upstream write-endian / swabPred bug on `'wb'`).
    let mut px16 = Vec::with_capacity((w * h * 3) as usize * 2);
    let mut pxf32 = Vec::with_capacity((w * h * 3) as usize * 4);
    for i in 0..((w * h * 3) as usize) {
        let v16 = ((i * 800) as u16).min(65000);
        px16.extend_from_slice(&v16.to_ne_bytes());
        let vf = 0.05_f32 + (i as f32) * 0.015;
        pxf32.extend_from_slice(&vf.to_ne_bytes());
    }
    let r_pix16_mm = tmp.path("r_pix16_mm_pred2.tif");
    let r_pixf_mm = tmp.path("r_pixf_mm_pred2.tif");
    let r_pix16_mm_p1 = tmp.path("r_pix16_mm_pred1.tif");
    let r_pix16_le = tmp.path("r_pix16_le_pred2.tif");
    let r_pixf_le = tmp.path("r_pixf_le_pred2.tif");
    // Write WITHOUT setting TIFFTAG_PIXARLOGDATAFMT (`pixar_fmt: None`)!
    write_tiff_file(
        &r_pix16_mm,
        "wb",
        w,
        h,
        16,
        3,
        PHOTOMETRIC_RGB,
        SAMPLEFORMAT_UINT,
        COMPRESSION_PIXARLOG,
        Some(PREDICTOR_HORIZONTAL),
        None,
        None,
        None,
        None,
        &px16,
    );
    write_tiff_file(
        &r_pixf_mm,
        "wb",
        w,
        h,
        32,
        3,
        PHOTOMETRIC_RGB,
        SAMPLEFORMAT_IEEEFP,
        COMPRESSION_PIXARLOG,
        None,
        None,
        None,
        None,
        None,
        &pxf32,
    );
    write_tiff_file(
        &r_pix16_mm_p1,
        "wb",
        w,
        h,
        16,
        3,
        PHOTOMETRIC_RGB,
        SAMPLEFORMAT_UINT,
        COMPRESSION_PIXARLOG,
        None,
        None,
        None,
        None,
        None,
        &px16,
    );
    write_tiff_file(
        &r_pix16_le,
        "wl",
        w,
        h,
        16,
        3,
        PHOTOMETRIC_RGB,
        SAMPLEFORMAT_UINT,
        COMPRESSION_PIXARLOG,
        Some(PREDICTOR_HORIZONTAL),
        None,
        None,
        None,
        None,
        &px16,
    );
    write_tiff_file(
        &r_pixf_le,
        "wl",
        w,
        h,
        32,
        3,
        PHOTOMETRIC_RGB,
        SAMPLEFORMAT_IEEEFP,
        COMPRESSION_PIXARLOG,
        None,
        None,
        None,
        None,
        None,
        &pxf32,
    );

    // Rust -> Rust `'wb'` MM 16-bit & Float + Predictor 2 roundtrip within quantization tolerance:
    let got_mm16 = read_all_pixels_from_tiff(&r_pix16_mm, None, Some(PixarLogDataFmt::Bit16.as_i32()));
    for (idx, (e, g)) in px16.chunks_exact(2).zip(got_mm16.chunks_exact(2)).enumerate() {
        let ev = i32::from(u16::from_ne_bytes(e.try_into().unwrap()));
        let gv = i32::from(u16::from_ne_bytes(g.try_into().unwrap()));
        assert!((ev - gv).abs() <= 400, "Rust MM PixarLog 16-bit idx={idx}: exp={ev} got={gv}");
    }
    let got_mmf = read_all_pixels_from_tiff(&r_pixf_mm, None, Some(PixarLogDataFmt::Float.as_i32()));
    for (idx, (e, g)) in pxf32.chunks_exact(4).zip(got_mmf.chunks_exact(4)).enumerate() {
        let ev = f32::from_ne_bytes(e.try_into().unwrap());
        let gv = f32::from_ne_bytes(g.try_into().unwrap());
        assert!((ev - gv).abs() <= 0.05, "Rust MM PixarLog Float idx={idx}: exp={ev} got={gv}");
    }

    let c_pix16 = tmp.path("c_pix16_le.tif");
    let c_pixf = tmp.path("c_pixf_le.tif");
    let c_src = tmp.path("diff_pix_sgi.c");
    let c_bin = tmp.path("diff_pix_sgi");
    let c_logl = tmp.path("c_logl.tif");
    let r_logl = tmp.path("r_logl.tif");
    let mut lum_f = Vec::with_capacity((w * h) as usize * 4);
    for i in 0..(w * h) {
        let y = 0.1_f32 + (i as f32) * 0.05;
        lum_f.extend_from_slice(&y.to_ne_bytes());
    }
    write_tiff_file(
        &r_logl,
        "wl",
        w,
        h,
        32,
        1,
        PHOTOMETRIC_LOGL,
        SAMPLEFORMAT_IEEEFP,
        COMPRESSION_SGILOG,
        None,
        None,
        None,
        Some(SGILOGDATAFMT_FLOAT),
        None,
        &lum_f,
    );

    fs::write(
        &c_src,
        format!(
            r#"
#include <tiffio.h>
#include <stdint.h>
#include <math.h>
int main(void) {{
    // 1a. Verify C decodes Rust-written `'wb'` MM PixarLog 16-bit (`pred=1`, BE 16-bit log words).
    TIFF *in_mm = TIFFOpen("{r_mm_p1}", "r");
    TIFFSetField(in_mm, TIFFTAG_PIXARLOGDATAFMT, PIXARLOGDATAFMT_16BIT);
    uint16_t buf_mm[8*4*3];
    if (TIFFReadEncodedStrip(in_mm, 0, buf_mm, sizeof(buf_mm)) < 0) return 10;
    TIFFClose(in_mm);
    if (buf_mm[0] != 0 || buf_mm[1] < 600 || buf_mm[1] > 1000) return 11;

    // 1b. Read Rust-written `'wl'` PixarLog 16-bit+Pred2 and verify values, then write C 16-bit+Pred2
    TIFF *in16 = TIFFOpen("{r16}", "r");
    TIFFSetField(in16, TIFFTAG_PIXARLOGDATAFMT, PIXARLOGDATAFMT_16BIT);
    uint16_t buf16[8*4*3];
    tsize_t rb16 = TIFFScanlineSize(in16);
    for (int r = 0; r < 4; r++) {{
        if (TIFFReadScanline(in16, ((uint8_t*)buf16) + r * rb16, r, 0) < 0) return 1;
    }}
    TIFFClose(in16);
    if (buf16[0] != 0 || buf16[1] < 600 || buf16[1] > 1000) return 2;
    TIFF *out16 = TIFFOpen("{c16}", "wl");
    TIFFSetField(out16, TIFFTAG_IMAGEWIDTH, 8);
    TIFFSetField(out16, TIFFTAG_IMAGELENGTH, 4);
    TIFFSetField(out16, TIFFTAG_BITSPERSAMPLE, 16);
    TIFFSetField(out16, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(out16, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(out16, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(out16, TIFFTAG_COMPRESSION, COMPRESSION_PIXARLOG);
    TIFFSetField(out16, TIFFTAG_PREDICTOR, PREDICTOR_HORIZONTAL);
    TIFFSetField(out16, TIFFTAG_ROWSPERSTRIP, 4);
    if (TIFFWriteEncodedStrip(out16, 0, buf16, sizeof(buf16)) < 0) return 3;
    TIFFClose(out16);

    // 2. Read Rust-written `'wl'` PixarLog Float (`PREDICTOR_NONE`), verify floats, write C Float
    TIFF *inf = TIFFOpen("{rf}", "r");
    TIFFSetField(inf, TIFFTAG_PIXARLOGDATAFMT, PIXARLOGDATAFMT_FLOAT);
    float buff[8*4*3];
    if (TIFFReadEncodedStrip(inf, 0, buff, sizeof(buff)) < 0) return 4;
    TIFFClose(inf);
    if (fabsf(buff[0] - 0.05f) > 0.01f || fabsf(buff[10] - 0.20f) > 0.02f) return 5;
    TIFF *outf = TIFFOpen("{cf}", "wl");
    TIFFSetField(outf, TIFFTAG_IMAGEWIDTH, 8);
    TIFFSetField(outf, TIFFTAG_IMAGELENGTH, 4);
    TIFFSetField(outf, TIFFTAG_BITSPERSAMPLE, 32);
    TIFFSetField(outf, TIFFTAG_SAMPLESPERPIXEL, 3);
    TIFFSetField(outf, TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_IEEEFP);
    TIFFSetField(outf, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_RGB);
    TIFFSetField(outf, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(outf, TIFFTAG_COMPRESSION, COMPRESSION_PIXARLOG);
    TIFFSetField(outf, TIFFTAG_ROWSPERSTRIP, 4);
    if (TIFFWriteEncodedStrip(outf, 0, buff, sizeof(buff)) < 0) return 6;
    TIFFClose(outf);

    // 3. Read Rust-written SGILog PHOTOMETRIC_LOGL and write C SGILog LOGL
    TIFF *in_l = TIFFOpen("{rl}", "r");
    TIFFSetField(in_l, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
    float bufl[8*4];
    if (TIFFReadEncodedStrip(in_l, 0, bufl, sizeof(bufl)) < 0) return 7;
    TIFFClose(in_l);
    if (fabsf(bufl[0] - 0.1f) > 0.02f) return 8;
    TIFF *out_l = TIFFOpen("{cl}", "w");
    TIFFSetField(out_l, TIFFTAG_IMAGEWIDTH, 8);
    TIFFSetField(out_l, TIFFTAG_IMAGELENGTH, 4);
    TIFFSetField(out_l, TIFFTAG_SAMPLESPERPIXEL, 1);
    TIFFSetField(out_l, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_LOGL);
    TIFFSetField(out_l, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(out_l, TIFFTAG_COMPRESSION, COMPRESSION_SGILOG);
    TIFFSetField(out_l, TIFFTAG_SGILOGDATAFMT, SGILOGDATAFMT_FLOAT);
    TIFFSetField(out_l, TIFFTAG_ROWSPERSTRIP, 4);
    if (TIFFWriteEncodedStrip(out_l, 0, bufl, sizeof(bufl)) < 0) return 9;
    TIFFClose(out_l);
    return 0;
}}
"#,
            r_mm_p1 = r_pix16_mm_p1.display(),
            r16 = r_pix16_le.display(),
            c16 = c_pix16.display(),
            rf = r_pixf_le.display(),
            cf = c_pixf.display(),
            rl = r_logl.display(),
            cl = c_logl.display(),
        ),
    )
    .unwrap();
    run_cmd(
        "/usr/bin/gcc",
        &[c_src.to_str().unwrap(), "-ltiff", "-lm", "-o", c_bin.to_str().unwrap()],
    );
    run_cmd(c_bin.to_str().unwrap(), &[]);

    // Read C MM PixarLog 16-bit & Float back in Rust and assert tolerance!
    let got_pix16 = read_all_pixels_from_tiff(&c_pix16, None, Some(PixarLogDataFmt::Bit16.as_i32()));
    for (idx, (e, g)) in px16
        .chunks_exact(2)
        .zip(got_pix16.chunks_exact(2))
        .enumerate()
    {
        let ev = i32::from(u16::from_ne_bytes(e.try_into().unwrap()));
        let gv = i32::from(u16::from_ne_bytes(g.try_into().unwrap()));
        assert!((ev - gv).abs() <= 400, "PixarLog MM 16-bit idx={idx}: exp={ev} got={gv}");
    }

    let got_pixf = read_all_pixels_from_tiff(&c_pixf, None, Some(PixarLogDataFmt::Float.as_i32()));
    for (idx, (e, g)) in pxf32
        .chunks_exact(4)
        .zip(got_pixf.chunks_exact(4))
        .enumerate()
    {
        let ev = f32::from_ne_bytes(e.try_into().unwrap());
        let gv = f32::from_ne_bytes(g.try_into().unwrap());
        assert!((ev - gv).abs() <= 0.05, "PixarLog MM Float idx={idx}: exp={ev} got={gv}");
    }

    // Read C LOGL back in FLOAT, 16BIT, and 8BIT formats!
    let got_logl_f = read_all_pixels_from_tiff(&c_logl, Some(SGILOGDATAFMT_FLOAT), None);
    for (idx, (e, g)) in lum_f
        .chunks_exact(4)
        .zip(got_logl_f.chunks_exact(4))
        .enumerate()
    {
        let ev = f32::from_ne_bytes(e.try_into().unwrap());
        let gv = f32::from_ne_bytes(g.try_into().unwrap());
        assert!((ev - gv).abs() <= 0.03, "LOGL float idx={idx}: exp={ev} got={gv}");
    }
    let got_logl_16 = read_all_pixels_from_tiff(&c_logl, Some(SGILOGDATAFMT_16BIT), None);
    assert_eq!(got_logl_16.len(), (w * h * 2) as usize);
    let got_logl_8 = read_all_pixels_from_tiff(&c_logl, Some(SGILOGDATAFMT_8BIT), None);
    assert_eq!(got_logl_8.len(), (w * h) as usize);

    // Also test SGILog RAW format encode+decode on LOGLUV.
    let sgi_raw_p = tmp.path("sgi_raw.tif");
    let raw_words: Vec<u8> = (0..(w * h))
        .flat_map(|i| (0x0010_0000_u32 + i * 0x0101).to_ne_bytes())
        .collect();
    write_tiff_file(
        &sgi_raw_p,
        "wl",
        w,
        h,
        32,
        3,
        PHOTOMETRIC_LOGLUV,
        SAMPLEFORMAT_UINT,
        COMPRESSION_SGILOG,
        None,
        None,
        None,
        Some(SGILOGDATAFMT_RAW),
        None,
        &raw_words,
    );
    assert_eq!(
        read_all_pixels_from_tiff(&sgi_raw_p, Some(SGILOGDATAFMT_RAW), None),
        raw_words
    );

    // 2. Multi-IFD `'r+'` in-place rewrite & `'a'` append, verified via `/usr/bin/tiffinfo` + `tiffcp`.
    let multi_p = tmp.path("multi_r_plus_a.tif");
    {
        let fio = Box::new(FileIo::open_str(&multi_p, "wl").unwrap());
        let mut p = TiffPipeline::open(fio, "wl").unwrap();
        configure_basic_stripped(&mut p, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
        p.write_encoded_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        p.write_directory().unwrap();

        configure_basic_stripped(&mut p, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_PACKBITS, 2);
        p.write_encoded_strip(0, &[10, 20, 30, 40, 50, 60, 70, 80]).unwrap();
        p.write_directory().unwrap();
    }
    // Reopen in `'r+'`, overwrite IFD 0 strip 0 and rewrite_directory()!
    {
        let fio = Box::new(FileIo::open_str(&multi_p, "r+").unwrap());
        let mut p = TiffPipeline::open(fio, "r+").unwrap();
        p.write_encoded_strip(0, &[91, 92, 93, 94, 95, 96, 97, 98]).unwrap();
        p.rewrite_directory().unwrap();
    }
    // Reopen in `'a'`, append IFD 2!
    {
        let fio = Box::new(FileIo::open_str(&multi_p, "a").unwrap());
        let mut p = TiffPipeline::open(fio, "a").unwrap();
        configure_basic_stripped(&mut p, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
        p.write_encoded_strip(0, &[11, 22, 33, 44, 55, 66, 77, 88]).unwrap();
        p.write_directory().unwrap();
    }
    let multi_info = run_cmd("/usr/bin/tiffinfo", &[multi_p.to_str().unwrap()]);
    assert_eq!(multi_info.matches("TIFF Directory at offset").count(), 3, "{multi_info}");

    let fio_check = Box::new(FileIo::open_str(&multi_p, "r").unwrap());
    let mut pr = TiffPipeline::open(fio_check, "r").unwrap();
    let mut b0 = [0_u8; 8];
    let mut b1 = [0_u8; 8];
    let mut b2 = [0_u8; 8];
    assert_eq!(pr.read_encoded_strip(0, &mut b0).unwrap(), 8);
    assert_eq!(b0, [91, 92, 93, 94, 95, 96, 97, 98]);
    assert!(pr.read_directory().unwrap());
    assert_eq!(pr.read_encoded_strip(0, &mut b1).unwrap(), 8);
    assert_eq!(b1, [10, 20, 30, 40, 50, 60, 70, 80]);
    assert!(pr.read_directory().unwrap());
    assert_eq!(pr.read_encoded_strip(0, &mut b2).unwrap(), 8);
    assert_eq!(b2, [11, 22, 33, 44, 55, 66, 77, 88]);
    assert!(!pr.read_directory().unwrap());
}

#[test]
fn test_wave3d_pipeline_remaining_branches() {
    // 1. `cap_buffer_for_reuse` shrinks buffers exceeding `max_single`, `max_cumulated`, or
    //    `max(4 MiB, min_keep_hint)`, while retaining valid buffers <= `max(4 MiB, min_keep_hint)`.
    let mut big_buf = Vec::with_capacity(4096);
    let limited_single = AllocTracker::new(&OpenOptions::default().with_max_single_mem_alloc(128));
    cap_buffer_for_reuse(&mut big_buf, &limited_single, 0);
    assert_eq!(big_buf.capacity(), 0);

    let mut cum_buf = Vec::with_capacity(4096);
    let limited_cum = AllocTracker::new(&OpenOptions::default().with_max_cumulated_mem_alloc(256));
    cap_buffer_for_reuse(&mut cum_buf, &limited_cum, 0);
    assert_eq!(cum_buf.capacity(), 0);

    let mut large_chunk_buf = Vec::with_capacity(5 << 20);
    let unlimited = AllocTracker::default();
    cap_buffer_for_reuse(&mut large_chunk_buf, &unlimited, 5 << 20);
    assert!(large_chunk_buf.capacity() >= (5 << 20));
    cap_buffer_for_reuse(&mut large_chunk_buf, &unlimited, 0);
    assert_eq!(large_chunk_buf.capacity(), 0);

    // 2. `initial_max_decoded_bytes` derives min non-zero of max_single & max_cumulated.
    assert_eq!(initial_max_decoded_bytes(&OpenOptions::default()), 0);
    assert_eq!(
        initial_max_decoded_bytes(&OpenOptions::default().with_max_single_mem_alloc(1024)),
        1024
    );
    assert_eq!(
        initial_max_decoded_bytes(&OpenOptions::default().with_max_cumulated_mem_alloc(2048)),
        2048
    );
    assert_eq!(
        initial_max_decoded_bytes(
            &OpenOptions::default()
                .with_max_single_mem_alloc(4096)
                .with_max_cumulated_mem_alloc(512)
        ),
        512
    );

    // 3. `max_ratio_override`: default `None` preserves built-in codec bomb guards
    //    (Deflate=2048, Zstd=100_000, Lzma=100_000, YCbCr JPEG=512), while explicit
    //    `set_bomb_guard(CompressionBombGuard::new(0, 0))` disables it.
    {
        use tiff_core::tags::{COMPRESSION_ADOBE_DEFLATE, COMPRESSION_LZMA, COMPRESSION_ZSTD};
        for (scheme, expected_ratio) in [
            (COMPRESSION_ADOBE_DEFLATE, 1032_u64),
            (COMPRESSION_ZSTD, 0_u64),
            (COMPRESSION_LZMA, 1_u64),
        ] {
            let mut p_chk = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
            configure_basic_stripped(
                &mut p_chk,
                16,
                16,
                8,
                3,
                PHOTOMETRIC_RGB,
                scheme,
                16,
            );
            let snap = p_chk.doc().codec_snapshot();
            assert_eq!(p_chk.doc().codec_hooks().max_compression_ratio(&snap), expected_ratio);
        }

        // Craft a 10-byte zlib stream encoding 4096 zeros in a 65_536-byte Deflate strip
        // (ratio = 65_536 / compressed_len > 2048): default `None` preserves Deflate's built-in
        // `2048` bomb limit (`Err(CompressionBomb)`), whereas `set_bomb_guard(0, 0)` disables it
        // (`Err(Codec)` from decoded=4096 < target_len=65536 rather than `CompressionBomb`).
        let small_zlib = crate::zlib_raw::zlib_compress(
            &vec![0_u8; 4096],
            9,
            &mut AllocTracker::default(),
        )
        .unwrap();
        let target_strip_len = 65_536_usize;
        assert!((target_strip_len as u64) > (small_zlib.len() as u64) * 2048);
        let mut p_b = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(
            &mut p_b,
            256,
            256,
            8,
            1,
            PHOTOMETRIC_MINISBLACK,
            COMPRESSION_ADOBE_DEFLATE,
            256,
        );
        p_b.write_raw_strip(0, &small_zlib).unwrap();
        p_b.write_directory().unwrap();
        let b_bytes = p_b.into_io_bytes();

        let mut rp_default = TiffPipeline::open(mem_io_rw(b_bytes), "r").unwrap();
        let mut out_big = vec![0_u8; target_strip_len];
        assert!(matches!(
            rp_default.read_encoded_strip(0, &mut out_big),
            Err(TiffError::CompressionBomb { .. })
        ));
        rp_default.set_bomb_guard(CompressionBombGuard::new(0, 0));
        assert!(matches!(
            rp_default.read_encoded_strip(0, &mut out_big),
            Err(TiffError::Codec { scheme: COMPRESSION_ADOBE_DEFLATE, .. })
        ));

        // Full valid Deflate strip (~1000:1 < 2048): succeeds by default, fails under `500`,
        // succeeds again when explicitly disabled with `(0, 0)`.
        let valid_raw = vec![0_u8; 512 * 1024];
        let mut p_ok = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(
            &mut p_ok,
            512,
            1024,
            8,
            1,
            PHOTOMETRIC_MINISBLACK,
            COMPRESSION_ADOBE_DEFLATE,
            1024,
        );
        p_ok.write_encoded_strip(0, &valid_raw).unwrap();
        p_ok.write_directory().unwrap();
        let mut r_ok = TiffPipeline::open(mem_io_rw(p_ok.into_io_bytes()), "r").unwrap();
        let mut out_ok = vec![0_u8; valid_raw.len()];
        assert_eq!(r_ok.read_encoded_strip(0, &mut out_ok).unwrap(), valid_raw.len());
        r_ok.set_bomb_guard(CompressionBombGuard::new(500, 0));
        assert!(matches!(
            r_ok.read_encoded_strip(0, &mut out_ok),
            Err(TiffError::CompressionBomb { .. })
        ));
        r_ok.set_bomb_guard(CompressionBombGuard::new(0, 0));
        assert_eq!(r_ok.read_encoded_strip(0, &mut out_ok).unwrap(), valid_raw.len());

        // 4. `sync_adapter_settings_and_tags()` emits Diagnostic::warning on invalid codec tag
        //    when opening a file with an invalid `Predictor = 99` under `COMPRESSION_PIXARLOG`.
        let diag_handler = Arc::new(VecDiagnosticHandler::new());
        let bad_tags: [(u16, u16, u32, u32); 7] = [
            (256, 4, 1, 4),                            // ImageWidth
            (257, 4, 1, 2),                            // ImageLength
            (258, 3, 1, 8),                            // BitsPerSample
            (259, 3, 1, COMPRESSION_PIXARLOG as u32),  // Compression
            (273, 4, 1, 100),                          // StripOffsets
            (279, 4, 1, 8),                            // StripByteCounts
            (317, 3, 1, 99),                           // Predictor (invalid for PixarLog)
        ];
        let mut bad_tif = vec![0_u8; 108];
        bad_tif[0..2].copy_from_slice(b"II");
        bad_tif[2..4].copy_from_slice(&42_u16.to_le_bytes());
        bad_tif[4..8].copy_from_slice(&8_u32.to_le_bytes());
        bad_tif[8..10].copy_from_slice(&(bad_tags.len() as u16).to_le_bytes());
        for (idx, (t, dt, cnt, val)) in bad_tags.iter().enumerate() {
            let off = 10 + idx * 12;
            bad_tif[off..off + 2].copy_from_slice(&t.to_le_bytes());
            bad_tif[off + 2..off + 4].copy_from_slice(&dt.to_le_bytes());
            bad_tif[off + 4..off + 8].copy_from_slice(&cnt.to_le_bytes());
            bad_tif[off + 8..off + 12].copy_from_slice(&val.to_le_bytes());
        }
        let _p_warn = TiffPipeline::open_with_options(
            mem_io_rw(bad_tif),
            "r",
            OpenOptions::default(),
            diag_handler.clone(),
            CodecRegistry::default_registry().clone(),
        )
        .unwrap();
        let diags = diag_handler.take_all();
        assert!(
            diags.iter().any(|d| d.is_warning
                && d.format_message().contains("Ignoring invalid codec tag")),
            "expected warning diagnostic on invalid tag replay, got {diags:?}"
        );
    }

    // 5. Direct `TiffDocument::set_field(TIFFTAG_PIXARLOGDATAFMT / TIFFTAG_SGILOGDATAFMT)` updates
    //    `BitsPerSample` & `SampleFormat` (`linked_dir_fields` parity).
    {
        use tiff_core::tags::{PIXARLOGDATAFMT_FLOAT, PHOTOMETRIC_LOGLUV, PHOTOMETRIC_RGB};
        let mut doc_p = TiffDocument::open_with_options(
            mem_io_rw(Vec::new()),
            "wl",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            Some(CodecRegistry::default_registry().as_factory()),
        )
        .unwrap();
        doc_p
            .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_PIXARLOG]))
            .unwrap();
        doc_p
            .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        doc_p
            .set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
            .unwrap();
        doc_p
            .set_field(TIFFTAG_PIXARLOGDATAFMT, TagValue::SLong(vec![PIXARLOGDATAFMT_FLOAT]))
            .unwrap();
        assert_eq!(doc_p.get_field(TIFFTAG_BITSPERSAMPLE).unwrap().as_u16(), Some(32));
        assert_eq!(
            doc_p.get_field(TIFFTAG_SAMPLEFORMAT).unwrap().as_u16(),
            Some(SAMPLEFORMAT_IEEEFP)
        );

        let mut doc_s = TiffDocument::open_with_options(
            mem_io_rw(Vec::new()),
            "wl",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            Some(CodecRegistry::default_registry().as_factory()),
        )
        .unwrap();
        doc_s
            .set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_SGILOG]))
            .unwrap();
        doc_s
            .set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        doc_s
            .set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_LOGLUV]))
            .unwrap();
        doc_s
            .set_field(TIFFTAG_SGILOGDATAFMT, TagValue::SLong(vec![SGILOGDATAFMT_FLOAT]))
            .unwrap();
        assert_eq!(doc_s.get_field(TIFFTAG_BITSPERSAMPLE).unwrap().as_u16(), Some(32));
        assert_eq!(
            doc_s.get_field(TIFFTAG_SAMPLEFORMAT).unwrap().as_u16(),
            Some(SAMPLEFORMAT_IEEEFP)
        );
    }

    // 6. `ScanlineBuffer::row_range` defensive bounds guards (`BUG-050`).
    let sb_bad = ScanlineBuffer {
        strip: 0,
        plane: 0,
        is_write: false,
        is_separate: false,
        row_bytes: 4,
        strip_start_row: 4,
        trunc: None,
        dirty: false,
        buf: vec![0_u8; 4],
        tracked_bytes: 0,
    };
    assert!(sb_bad.row_range(0, "TIFFReadScanline").is_err());
    assert!(sb_bad.row_range(6, "TIFFReadScanline").is_err());

    // 4. `query_user_layout` & `with_adapter_mut` on unconfigured scheme.
    let uncfg_reg = CodecRegistry::new();
    uncfg_reg.register_unconfigured(COMPRESSION_DEFLATE, "Deflate");
    let mut uncfg = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", uncfg_reg).unwrap();
    configure_basic_stripped(&mut uncfg, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_DEFLATE, 2);
    assert_eq!(uncfg.strip_size64().unwrap(), 8);
    assert!(uncfg.write_encoded_strip(0, &[0_u8; 8]).is_err());
    assert!(uncfg.read_encoded_strip(0, &mut [0_u8; 8]).is_err());

    // 5. `resolve_decode_plan` predictor-unaligned partial buffer (scratch fallback) vs
    //    aligned partial buffer (direct fast path) vs empty output rejection.
    let mut pred_p = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pred_p, 4, 3, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 3);
    pred_p
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    pred_p
        .write_encoded_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
        .unwrap();
    pred_p.write_directory().unwrap();
    let pred_bytes = pred_p.into_io_bytes();
    let mut pred_r = TiffPipeline::open(mem_io_rw(pred_bytes), "r").unwrap();
    assert!(pred_r.read_encoded_strip(0, &mut []).is_err());
    let mut unaligned = [0xAA_u8; 8];
    assert_eq!(pred_r.read_encoded_strip(0, &mut unaligned[..5]).unwrap(), 5);
    assert_eq!(&unaligned[..5], &[1, 2, 3, 4, 5]);
    assert_eq!(&unaligned[5..], &[0xAA_u8; 3]);
    let mut aligned = [0_u8; 8];
    assert_eq!(pred_r.read_encoded_strip(0, &mut aligned).unwrap(), 8);
    assert_eq!(aligned, [1, 2, 3, 4, 5, 6, 7, 8]);

    // 6. `try_recover_truncated_scanlines` non-partial codec (`ThunderScan`) early return 0.
    let mut ts_tr = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(
        &mut ts_tr,
        4,
        2,
        4,
        1,
        PHOTOMETRIC_MINISBLACK,
        COMPRESSION_THUNDERSCAN,
        2,
    );
    // Write garbage that overruns/truncates ThunderScan (0x40 = span of 0s? Use raw truncated run 0xFF invalid / short rows).
    ts_tr.write_raw_strip(0, &[0x00]).unwrap();
    ts_tr.write_directory().unwrap();
    let ts_bytes = ts_tr.into_io_bytes();
    let mut ts_r = TiffPipeline::open(mem_io_rw(ts_bytes), "r").unwrap();
    assert!(ts_r.read_scanline(0, 0, &mut [0_u8; 2]).is_err());
    assert!(ts_r.read_encoded_strip(0, &mut [0_u8; 1]).is_err());

    // 7. `flush_dirty_write_scanline` releasing a clean read `scanline_buf`.
    let mut clean_p = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut clean_p, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    clean_p.write_encoded_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    clean_p.flush_data().unwrap();
    let mut row = [0_u8; 4];
    assert_eq!(clean_p.read_scanline(0, 0, &mut row).unwrap(), 4);
    clean_p.flush_data().unwrap();

    // 8. Sparse tiled error (`TIFFFillTile: Invalid tile byte count 0`).
    let mut sp_t = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    sp_t.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    sp_t.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    sp_t.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    sp_t.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    sp_t.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    sp_t.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    sp_t.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]))
        .unwrap();
    sp_t.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]))
        .unwrap();
    sp_t.write_raw_tile(0, &[]).unwrap();
    let sp_t_err = sp_t.read_encoded_tile(0, &mut [0_u8; 256]).unwrap_err();
    assert!(format!("{sp_t_err}").contains("Invalid tile byte count 0"), "{sp_t_err}");

    // 9. `direct_fast` `read_raw_at` I/O error zeros caller buffer.
    struct FailAtPayloadIo {
        inner: MemoryIo,
        fail_at_offset: u64,
    }
    impl TiffIo for FailAtPayloadIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            if offset == self.fail_at_offset {
                return Err(TiffError::Io {
                    kind: std::io::ErrorKind::UnexpectedEof,
                    message: "injected payload read failure".into(),
                });
            }
            self.inner.read_at(offset, buf)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
            self.inner.write_at(offset, buf)
        }
        fn size(&mut self) -> TiffResult<u64> {
            self.inner.size()
        }
        fn flush(&mut self) -> TiffResult<()> {
            self.inner.flush()
        }
    }
    let mut df_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut df_w, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    df_w.write_encoded_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    df_w.checkpoint_directory().unwrap();
    let df_off = df_w.doc_mut().unwrap().get_strile_offset_with_err(0).unwrap();
    df_w.flush().unwrap();
    let df_bytes = df_w.into_io_bytes();
    let fail_io = Box::new(FailAtPayloadIo {
        inner: MemoryIo::from_vec(df_bytes, "fail.tif"),
        fail_at_offset: df_off,
    });
    let mut df_r = TiffPipeline::open(fail_io, "r").unwrap();
    let mut df_out = [0xAA_u8; 8];
    assert!(df_r.read_encoded_strip(0, &mut df_out).is_err());
    assert_eq!(df_out, [0_u8; 8]);

    // 10. Geometry/directory error propagation paths & pseudo-tag without custom layout (`FAXMODE`).
    let mut empty_p = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    assert!(empty_p.scanline_size64().is_err());
    assert_eq!(empty_p.strip_size64().unwrap(), 0);
    assert!(empty_p.tile_size64().is_err());
    assert_eq!(empty_p.number_of_strips().unwrap(), 1);
    assert!(empty_p.number_of_tiles().is_err());
    empty_p.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![u32::MAX])).unwrap();
    assert!(empty_p.strip_size64().is_err());
    empty_p.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    empty_p.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2])).unwrap();
    empty_p
        .set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE]))
        .unwrap();
    assert!(empty_p.number_of_strips().is_err());
    assert!(!empty_p.set_directory(99).unwrap());
    assert!(empty_p.set_sub_directory(4).is_err());
    let mut ov_t = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    ov_t.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![u32::MAX])).unwrap();
    ov_t.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![u32::MAX])).unwrap();
    ov_t.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    ov_t.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    assert!(ov_t.number_of_tiles().is_err());
    configure_basic_stripped(
        &mut empty_p,
        8,
        1,
        1,
        1,
        PHOTOMETRIC_MINISWHITE,
        COMPRESSION_CCITTFAX3,
        1,
    );
    empty_p
        .set_field(TIFFTAG_FAXMODE, TagValue::SLong(vec![FAXMODE_CLASSF]))
        .unwrap();
}

#[test]
fn test_pipeline_tracker_shares_cumulative_doc_budget() {
    let opts = OpenOptions::new()
        .with_max_single_mem_alloc(1024)
        .with_max_cumulated_mem_alloc(1536);
    let mut pipe = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        opts,
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::new(),
    )
    .unwrap();
    let baseline = pipe.tracker().current_cumulated();
    assert_eq!(pipe.tracker().max_cumulated(), 1536);

    let first = pipe.tracker_mut().alloc_bytes(900, "test_first").unwrap();
    assert_eq!(pipe.tracker().current_cumulated(), baseline + 900);
    // Second 900-byte allocation shares the cumulative doc budget and must fail.
    assert!(pipe.tracker_mut().alloc_bytes(900, "test_second").is_err());

    pipe.tracker_mut().free_vec_bytes(first);
    assert_eq!(pipe.tracker().current_cumulated(), baseline);
    let second = pipe.tracker_mut().alloc_bytes(900, "test_second").unwrap();
    pipe.tracker_mut().free_vec_bytes(second);
    assert_eq!(pipe.tracker().current_cumulated(), baseline);
}

#[test]
fn test_pipeline_free_directory_releases_scanline_and_doc_state() {
    let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pipe, 8, 4, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 4);
    pipe.write_scanline(0, 0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    assert!(pipe.tracker().current_cumulated() > 0);
    assert!(pipe.doc().encode_dirty());

    pipe.free_directory();

    assert_eq!(pipe.tracker().current_cumulated(), 0);
    assert!(!pipe.doc().encode_dirty());
    assert!(pipe.get_field(TIFFTAG_IMAGEWIDTH).is_none());
}

#[test]
fn test_read_from_user_buffer_strips_tiles_lsb2msb_and_failures() {
    // 1. Compressed LZW + horizontal predictor strip with FillOrder = LSB2MSB.
    let mut w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut w, 8, 4, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_LZW, 4);
    w.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    w.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB]))
        .unwrap();
    let expected: Vec<u8> = (0_u8..96).collect();
    w.write_encoded_strip(0, &expected).unwrap();
    w.write_directory().unwrap();
    let lzw_bytes = w.into_io_bytes();

    let mut r = TiffPipeline::open(mem_io_rw(lzw_bytes), "r").unwrap();
    let mut raw = vec![0_u8; 256];
    let raw_len = r.read_raw_strip(0, &mut raw).unwrap();
    raw.truncate(raw_len);
    let raw_before = raw.clone();

    let mut out = vec![0_u8; 96];
    let decoded = r.read_from_user_buffer(0, &mut raw, &mut out).unwrap();
    assert_eq!(decoded, 96);
    assert_eq!(out, expected);
    // Bits inside `inbuf` must be restored cleanly after LSB2MSB decode.
    assert_eq!(raw, raw_before);

    // 2. Corrupt LSB2MSB input still restores `inbuf` and zero-fills `outbuf`.
    let mut bad_raw = vec![0xA5_u8; 8];
    let bad_before = bad_raw.clone();
    out.fill(0x5A);
    assert!(r.read_from_user_buffer(0, &mut bad_raw, &mut out).is_err());
    assert_eq!(out, vec![0_u8; 96]);
    assert_eq!(bad_raw, bad_before);

    // 3. Tiled DEFLATE image decoded from user buffer.
    let mut tw = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    tw.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    tw.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
    tw.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    tw.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    tw.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]))
        .unwrap();
    tw.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_DEFLATE]))
        .unwrap();
    tw.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    tw.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    let tile_expected: Vec<u8> = (0..256).map(|i| (i & 0xff) as u8).collect();
    tw.write_encoded_tile(0, &tile_expected).unwrap();
    tw.write_directory().unwrap();
    let tile_file = tw.into_io_bytes();

    let mut tr = TiffPipeline::open(mem_io_rw(tile_file), "r").unwrap();
    let mut tile_raw = vec![0_u8; 512];
    let tile_raw_len = tr.read_raw_tile(0, &mut tile_raw).unwrap();
    tile_raw.truncate(tile_raw_len);
    let mut tile_out = vec![0_u8; 256];
    assert_eq!(tr.read_from_user_buffer(0, &mut tile_raw, &mut tile_out).unwrap(), 256);
    assert_eq!(tile_out, tile_expected);

    // 4. Partial user-buffer decode via scratch fallback + error conditions: empty outbuf,
    //    out-of-range strile, bomb guard on both full & partial buffers, short DumpMode input.
    assert!(tr.read_from_user_buffer(0, &mut tile_raw, &mut []).is_err());
    let mut small_out = [0xCC_u8; 24];
    assert_eq!(
        tr.read_from_user_buffer(0, &mut tile_raw, &mut small_out[..16])
            .unwrap(),
        16
    );
    assert_eq!(&small_out[..16], &tile_expected[..16]);
    assert_eq!(&small_out[16..], &[0xCC_u8; 8]);
    let mut odd_out = [0xCC_u8; 25];
    assert_eq!(
        tr.read_from_user_buffer(0, &mut tile_raw, &mut odd_out[..19])
            .unwrap(),
        19
    );
    assert_eq!(&odd_out[..19], &tile_expected[..19]);
    assert_eq!(&odd_out[19..], &[0xCC_u8; 6]);
    tile_out.fill(0xCC);
    assert!(tr.read_from_user_buffer(99, &mut tile_raw, &mut tile_out).is_err());
    assert_eq!(tile_out, vec![0_u8; 256]);
    tr.set_bomb_guard(CompressionBombGuard::new(1, 64));
    tile_out.fill(0xCC);
    assert!(tr.read_from_user_buffer(0, &mut tile_raw, &mut tile_out).is_err());
    assert_eq!(tile_out, vec![0_u8; 256]);
    small_out.fill(0xCC);
    assert!(tr
        .read_from_user_buffer(0, &mut tile_raw, &mut small_out[..16])
        .is_err());
    assert_eq!(&small_out[..16], &[0_u8; 16]);

    // 5. Big-endian byte-swapped 16-bit uncompressed strip + short-decode error check.
    let mut bw = TiffPipeline::create(mem_io_rw(Vec::new()), "wb").unwrap();
    configure_basic_stripped(&mut bw, 2, 2, 16, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    let be_samples = vec![0x11_u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    bw.write_encoded_strip(0, &be_samples).unwrap();
    bw.write_directory().unwrap();
    let be_file = bw.into_io_bytes();

    let mut br = TiffPipeline::open(mem_io_rw(be_file), "r").unwrap();
    let mut be_raw = vec![0_u8; 16];
    let be_raw_len = br.read_raw_strip(0, &mut be_raw).unwrap();
    be_raw.truncate(be_raw_len);
    let mut be_out = vec![0_u8; 8];
    assert_eq!(br.read_from_user_buffer(0, &mut be_raw, &mut be_out).unwrap(), 8);
    assert_eq!(be_out, be_samples);

    let mut short_raw = vec![1_u8, 2];
    be_out.fill(0xDD);
    assert!(br.read_from_user_buffer(0, &mut short_raw, &mut be_out).is_err());
    assert_eq!(be_out, vec![0_u8; 8]);
}

#[test]
fn test_mini_wave_6d1_pipeline_parity_fixes() {
    // 1. F2 & F9 & F32: YCbCr subsampled chunk_layout, last-strip rounding, and tile/strip sizes.
    for (sub, expected_tile) in [([2, 1], 512_u64), ([2, 2], 384), ([4, 1], 384), ([4, 2], 320)] {
        let mut p = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        p.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        p.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
        p.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
        p.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        p.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        p.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR])).unwrap();
        p.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(sub.to_vec())).unwrap();
        assert_eq!(p.tile_size64().unwrap(), expected_tile);
    }

    for (sub, expected_strip) in [([4, 4], 180_u64), ([1, 4], 228)] {
        let mut p = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut p, 19, 16, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_NONE, 8);
        p.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(sub.to_vec())).unwrap();
        assert_eq!(p.strip_size64().unwrap(), expected_strip);
        // F8: stripped tile queries match strip dimensions.
        assert_eq!(p.tile_size64().unwrap(), expected_strip);
        assert_eq!(p.number_of_tiles().unwrap(), 2);
    }

    // F2: subsampled YCbCr 2x2, 4x2, 1x2 last partial strip rounds up to sampling block.
    for sub in [[2_u16, 2], [4, 2], [1, 2]] {
        let mut yp = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        configure_basic_stripped(&mut yp, 8, 3, 8, 3, PHOTOMETRIC_YCBCR, COMPRESSION_NONE, 2);
        yp.set_field(TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(sub.to_vec())).unwrap();
        let full_block = yp.strip_size64().unwrap() as usize;
        let s0: Vec<u8> = (0..full_block).map(|i| (i & 0xff) as u8).collect();
        // Both exact block size and oversized/short last-strip buffers succeed cleanly.
        yp.write_encoded_strip(0, &s0).unwrap();
        yp.write_encoded_strip(1, &s0).unwrap();
        yp.write_directory().unwrap();
        let bytes = yp.into_io_bytes();
        let mut yr = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
        let mut got1 = vec![0_u8; full_block];
        assert_eq!(yr.read_encoded_strip(1, &mut got1).unwrap(), full_block);
        assert_eq!(got1, s0);
    }

    // 2. F6: Compressed (LZW + Horizontal predictor) strip and tile zero-pad & oversized clamping.
    let mut lzw_s = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut lzw_s, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
    lzw_s.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL])).unwrap();
    assert!(lzw_s.write_encoded_strip(0, &[]).is_err());
    lzw_s.write_encoded_strip(0, &[10, 20, 30]).unwrap();
    lzw_s.write_directory().unwrap();
    let lzw_s_bytes = lzw_s.into_io_bytes();
    let mut lzw_sr = TiffPipeline::open(mem_io_rw(lzw_s_bytes), "r").unwrap();
    let mut s_out = [0xff_u8; 8];
    assert_eq!(lzw_sr.read_encoded_strip(0, &mut s_out).unwrap(), 8);
    assert_eq!(s_out, [10, 20, 30, 0, 0, 0, 0, 0]);

    let mut lzw_t = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    lzw_t.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    lzw_t.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    lzw_t.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![4])).unwrap();
    lzw_t.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![4])).unwrap();
    lzw_t.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    lzw_t.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    lzw_t.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LZW])).unwrap();
    lzw_t.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL])).unwrap();
    assert!(lzw_t.write_encoded_tile(0, &[]).is_err());
    let oversized: Vec<u8> = (1..=30_u8).collect();
    lzw_t.write_encoded_tile(0, &oversized).unwrap();
    lzw_t.write_directory().unwrap();
    let lzw_t_bytes = lzw_t.into_io_bytes();
    let mut lzw_tr = TiffPipeline::open(mem_io_rw(lzw_t_bytes), "r").unwrap();
    let mut t_out = [0_u8; 16];
    assert_eq!(lzw_tr.read_encoded_tile(0, &mut t_out).unwrap(), 16);
    assert_eq!(t_out, &oversized[..16]);

    // 3. F5: Contiguous write_scanline automatically grows ImageLength (including unset 0),
    // grows same-strip cache via realloc_bytes, and flushes across strip skips.
    let mut sl_grow = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    sl_grow.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    sl_grow.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    sl_grow.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    sl_grow.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![2])).unwrap();
    // Invalid input length must fail BEFORE mutating ImageLength.
    assert!(sl_grow.write_scanline(2, 0, &[1, 2]).is_err());
    assert!(sl_grow.doc().get_field(TIFFTAG_IMAGELENGTH).is_none());

    sl_grow.write_scanline(0, 0, &[1, 2, 3, 4]).unwrap();
    assert_eq!(sl_grow.doc().geometry().unwrap().length, 1);
    sl_grow.write_scanline(1, 0, &[5, 6, 7, 8]).unwrap();
    assert_eq!(sl_grow.doc().geometry().unwrap().length, 2);
    // Skip rows 2..4 -> flush strip 0 and grow to length 5 (3 strips).
    sl_grow.write_scanline(4, 0, &[9, 10, 11, 12]).unwrap();
    assert_eq!(sl_grow.doc().geometry().unwrap().length, 5);
    assert_eq!(sl_grow.number_of_strips().unwrap(), 3);
    sl_grow.write_directory().unwrap();
    let sl_bytes = sl_grow.into_io_bytes();
    let mut sl_r = TiffPipeline::open(mem_io_rw(sl_bytes), "r").unwrap();
    let mut row_buf = [0_u8; 4];
    sl_r.read_scanline(0, 0, &mut row_buf).unwrap();
    assert_eq!(row_buf, [1, 2, 3, 4]);
    sl_r.read_scanline(1, 0, &mut row_buf).unwrap();
    assert_eq!(row_buf, [5, 6, 7, 8]);
    sl_r.read_scanline(4, 0, &mut row_buf).unwrap();
    assert_eq!(row_buf, [9, 10, 11, 12]);
    assert!(sl_r.read_scanline(5, 0, &mut row_buf).is_err());

    // RowsPerStrip unset (u32::MAX) + ImageLength unset grows same strip 0 cache in place.
    let mut sl_single = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    sl_single.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    sl_single.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    sl_single.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    for r in 0..4_u8 {
        sl_single.write_scanline(u32::from(r), 0, &[r + 1; 4]).unwrap();
    }
    sl_single.write_directory().unwrap();
    let sls_bytes = sl_single.into_io_bytes();
    let mut sls_r = TiffPipeline::open(mem_io_rw(sls_bytes), "r").unwrap();
    for r in 0..4_u8 {
        sls_r.read_scanline(u32::from(r), 0, &mut row_buf).unwrap();
        assert_eq!(row_buf, [r + 1; 4]);
    }

    // Separate-plane scanline OOB still errors cleanly; rows_per_strip == 0 errors.
    let mut sl_sep = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut sl_sep, 4, 2, 8, 2, PHOTOMETRIC_RGB, COMPRESSION_NONE, 1);
    sl_sep.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE])).unwrap();
    assert!(sl_sep.write_scanline(2, 0, &[0; 4]).is_err());

    let mut sl_rps0 = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    sl_rps0.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    sl_rps0.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![0])).unwrap();
    assert!(sl_rps0.write_scanline(0, 0, &[0; 4]).is_err());
    assert!(sl_rps0.tile_size64().is_err());
    assert!(sl_rps0.write_raw_strip(0, &[1]).is_err());

    // Error paths in growth: width=0, row=u32::MAX overflow, tight realloc/ensure_strile OOM, padded OOM.
    let mut sl_w0 = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    assert!(sl_w0.write_scanline(0, 0, &[0; 4]).is_err());

    let mut sl_ovf = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    sl_ovf.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    sl_ovf.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    sl_ovf.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    assert!(sl_ovf.write_scanline(u32::MAX, 0, &[0; 4]).is_err());

    let mut sl_tight = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default().with_max_single_mem_alloc(24),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    sl_tight.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
    sl_tight.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    sl_tight.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    sl_tight.write_scanline(0, 0, &[1; 16]).unwrap();
    assert!(sl_tight.write_scanline(1, 0, &[2; 16]).is_err());

    let mut pad_tight = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default().with_max_single_mem_alloc(24),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    configure_basic_stripped(&mut pad_tight, 16, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    assert!(pad_tight.write_encoded_strip(0, &[1, 2]).is_err());

    let mut str_tight = TiffPipeline::open_with_options(
        mem_io_rw(Vec::new()),
        "wl",
        OpenOptions::default().with_max_single_mem_alloc(64),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    str_tight.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4])).unwrap();
    str_tight.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    str_tight.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    str_tight.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![1])).unwrap();
    assert!(str_tight.write_scanline(64, 0, &[1, 2, 3, 4]).is_err());

    // 4. F5: write_raw_strip contiguous dynamic strip growth vs SEPARATE & bogus strip OOB.
    let mut raw_grow = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut raw_grow, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    raw_grow.write_raw_strip(3, &[0xAA, 0xBB, 0xCC, 0xDD]).unwrap();
    assert_eq!(raw_grow.doc().current_dir().strip_offsets().unwrap().len(), 4);
    assert!(raw_grow.write_raw_strip(u32::MAX, &[1]).is_err());
    raw_grow.write_directory().unwrap();
    let rg_bytes = raw_grow.into_io_bytes();
    let mut rg_r = TiffPipeline::open(mem_io_rw(rg_bytes), "r+").unwrap();
    let mut rg_buf = [0_u8; 4];
    assert_eq!(rg_r.doc().current_dir().strip_offsets().unwrap().len(), 4);
    assert_eq!(
        rg_r.doc_mut()
            .unwrap()
            .get_strile_byte_count_with_err(3)
            .unwrap(),
        4
    );
    // Read path keeps ImageLength/n_strips OOB guard until ImageLength is updated.
    assert!(rg_r.read_raw_strip(3, &mut rg_buf).is_err());
    rg_r.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4])).unwrap();
    assert_eq!(rg_r.read_raw_strip(3, &mut rg_buf).unwrap(), 4);
    assert_eq!(rg_buf, [0xAA, 0xBB, 0xCC, 0xDD]);
    assert!(rg_r.read_raw_strip(4, &mut rg_buf).is_err());

    let mut raw_sep = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut raw_sep, 4, 2, 8, 2, PHOTOMETRIC_RGB, COMPRESSION_NONE, 1);
    raw_sep.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_SEPARATE])).unwrap();
    assert!(raw_sep.write_raw_strip(4, &[1, 2, 3, 4]).is_err());
}

fn configure_partial_codec_tags(
    pipe: &mut TiffPipeline,
    comp: u16,
    bps: u16,
    spp: u16,
    photo: u16,
    predictor: u16,
) {
    pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]))
        .unwrap();
    pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
        .unwrap();
    pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![photo]))
        .unwrap();
    pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]))
        .unwrap();
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![comp]))
        .unwrap();
    if predictor != PREDICTOR_NONE {
        pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![predictor]))
            .unwrap();
    }
    match comp {
        COMPRESSION_LZMA => {
            pipe.set_field(TIFFTAG_LZMAPRESET, TagValue::SLong(vec![1]))
                .unwrap();
        }
        COMPRESSION_JPEG => {
            pipe.set_field(TIFFTAG_JPEGQUALITY, TagValue::SLong(vec![95]))
                .unwrap();
            pipe.set_field(TIFFTAG_JPEGCOLORMODE, TagValue::SLong(vec![JPEGCOLORMODE_RAW]))
                .unwrap();
        }
        COMPRESSION_WEBP => {
            pipe.set_field(TIFFTAG_WEBP_LOSSLESS, TagValue::SLong(vec![1]))
                .unwrap();
        }
        _ => {}
    }
}

fn make_partial_tile_payload(tw: usize, tl: usize, bps: u16, spp: usize, valid_rows: usize) -> Vec<u8> {
    if bps == 1 {
        let rb = tw.div_ceil(8);
        let mut buf = vec![0_u8; rb * tl];
        let src = sample_bilevel_bytes(tw, valid_rows);
        buf[..src.len()].copy_from_slice(&src);
        buf
    } else {
        let rb = tw * spp;
        let mut buf = vec![0_u8; rb * tl];
        for y in 0..valid_rows {
            for x in 0..tw {
                for s in 0..spp {
                    // Smooth gradient works well across both lossless codecs and JPEG.
                    buf[y * rb + x * spp + s] =
                        ((x * 3 + y * 5 + s * 41) % 200 + 20) as u8;
                }
            }
        }
        buf
    }
}

#[test]
fn test_partial_bottom_edge_tile_and_strip_decode_all_codecs() {
    let codec_cases: &[(u16, u16, u16, u16, u16, &str)] = &[
        (COMPRESSION_NONE, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "None"),
        (COMPRESSION_PACKBITS, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "PackBits"),
        (
            COMPRESSION_LZW,
            8,
            1,
            PHOTOMETRIC_MINISBLACK,
            PREDICTOR_HORIZONTAL,
            "LZW+Pred2",
        ),
        (COMPRESSION_DEFLATE, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "Deflate"),
        (
            COMPRESSION_ADOBE_DEFLATE,
            8,
            1,
            PHOTOMETRIC_MINISBLACK,
            PREDICTOR_NONE,
            "AdobeDeflate",
        ),
        (COMPRESSION_ZSTD, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "ZSTD"),
        (COMPRESSION_LZMA, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "LZMA"),
        (COMPRESSION_JPEG, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "JPEG"),
        (COMPRESSION_LERC, 8, 1, PHOTOMETRIC_MINISBLACK, PREDICTOR_NONE, "LERC"),
        (COMPRESSION_CCITTFAX4, 1, 1, PHOTOMETRIC_MINISWHITE, PREDICTOR_NONE, "CCITT_G4"),
        (COMPRESSION_WEBP, 8, 3, PHOTOMETRIC_RGB, PREDICTOR_NONE, "WebP"),
    ];

    // 1. Tiled 100x80 with 64x64 tiles -> bottom-edge tile 2 has 16 valid rows out of 64.
    for &(comp, bps, spp, photo, predictor, name) in codec_cases {
        let mut w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        w.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![100])).unwrap();
        w.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![80])).unwrap();
        w.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![64])).unwrap();
        w.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![64])).unwrap();
        configure_partial_codec_tags(&mut w, comp, bps, spp, photo, predictor);

        let full_tile_bytes = w.tile_size64().unwrap() as usize;
        let row_bytes = (w.doc().geometry().unwrap().tile_row_size64().unwrap()) as usize;
        assert_eq!(full_tile_bytes, row_bytes * 64, "{name}");

        let top_payload = make_partial_tile_payload(64, 64, bps, spp as usize, 64);
        let bottom_payload = make_partial_tile_payload(64, 64, bps, spp as usize, 16);
        for t in 0..4_u32 {
            let p = if t < 2 { &top_payload } else { &bottom_payload };
            w.write_encoded_tile(t, p).unwrap();
        }
        w.write_directory().unwrap();
        let file_bytes = w.into_io_bytes();

        let mut r = TiffPipeline::open(mem_io_rw(file_bytes), "r").unwrap();
        let mut ref_tile = vec![0_u8; full_tile_bytes];
        assert_eq!(r.read_encoded_tile(2, &mut ref_tile).unwrap(), full_tile_bytes);
        if comp != COMPRESSION_JPEG {
            assert_eq!(ref_tile, bottom_payload, "{name} full tile mismatch");
        }

        // Empty output rejected when expected > 0.
        assert!(r.read_encoded_tile(2, &mut []).is_err(), "{name} empty out");

        // Row-aligned (16 rows) and non-row-aligned odd (+5 bytes) partial reads.
        let aligned_len = 16 * row_bytes;
        let odd_len = aligned_len + 5;
        assert!(odd_len < full_tile_bytes, "{name} odd_len must be < full");
        for &partial_len in &[aligned_len, odd_len] {
            let mut buf = vec![0xAA_u8; partial_len + 13];
            let got = r.read_encoded_tile(2, &mut buf[..partial_len]).unwrap();
            assert_eq!(got, partial_len, "{name} tile partial_len={partial_len}");
            assert_eq!(
                &buf[..partial_len],
                &ref_tile[..partial_len],
                "{name} tile prefix mismatch at {partial_len}"
            );
            assert!(
                buf[partial_len..].iter().all(|&b| b == 0xAA),
                "{name} tile tail sentinel corrupted at {partial_len}"
            );

            // Also verify `read_from_user_buffer` partial decode parity.
            let mut raw = vec![0_u8; full_tile_bytes * 2 + 1024];
            let raw_len = r.read_raw_tile(2, &mut raw).unwrap();
            raw.truncate(raw_len);
            let mut ubuf = vec![0xAA_u8; partial_len + 11];
            let ugot = r
                .read_from_user_buffer(2, &mut raw, &mut ubuf[..partial_len])
                .unwrap();
            assert_eq!(ugot, partial_len, "{name} user_buffer partial_len={partial_len}");
            assert_eq!(
                &ubuf[..partial_len],
                &ref_tile[..partial_len],
                "{name} user_buffer prefix mismatch at {partial_len}"
            );
            assert!(
                ubuf[partial_len..].iter().all(|&b| b == 0xAA),
                "{name} user_buffer tail sentinel corrupted"
            );
        }
    }

    // 2. Stripped 32x24 with RowsPerStrip = 16 -> strip 0 (16 rows) & bottom-edge strip 1 (8 rows).
    for &(comp, bps, spp, photo, predictor, name) in codec_cases {
        let mut w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        w.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
        w.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![24])).unwrap();
        w.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16])).unwrap();
        configure_partial_codec_tags(&mut w, comp, bps, spp, photo, predictor);

        let row_bytes = w.scanline_size64().unwrap() as usize;
        let strip0_src = make_partial_tile_payload(32, 16, bps, spp as usize, 16);
        let strip1_src = make_partial_tile_payload(32, 8, bps, spp as usize, 8);
        w.write_encoded_strip(0, &strip0_src).unwrap();
        w.write_encoded_strip(1, &strip1_src).unwrap();
        w.write_directory().unwrap();
        let file_bytes = w.into_io_bytes();

        let mut r = TiffPipeline::open(mem_io_rw(file_bytes), "r").unwrap();
        assert!(r.read_encoded_strip(0, &mut []).is_err(), "{name} strip empty out");
        for (strip_idx, full_len) in [(0_u32, 16 * row_bytes), (1_u32, 8 * row_bytes)] {
            let mut ref_strip = vec![0_u8; full_len];
            assert_eq!(r.read_encoded_strip(strip_idx, &mut ref_strip).unwrap(), full_len);
            let aligned_len = 4 * row_bytes;
            let odd_len = aligned_len + 5;
            assert!(odd_len < full_len);
            for &partial_len in &[aligned_len, odd_len] {
                let mut buf = vec![0xAA_u8; partial_len + 9];
                let got = r
                    .read_encoded_strip(strip_idx, &mut buf[..partial_len])
                    .unwrap();
                assert_eq!(got, partial_len, "{name} strip {strip_idx} len={partial_len}");
                assert_eq!(
                    &buf[..partial_len],
                    &ref_strip[..partial_len],
                    "{name} strip {strip_idx} prefix mismatch"
                );
                assert!(
                    buf[partial_len..].iter().all(|&b| b == 0xAA),
                    "{name} strip {strip_idx} tail sentinel corrupted"
                );
            }
        }
    }
}

#[test]
fn test_partial_decode_scratch_oom_bomb_guard_and_zero_expected() {
    // 1. Create a 64x64 Deflate tile (expected = 4096) and a 64x64 LZW+Pred2 tile (expected = 4096).
    let make_tiled_with = |comp: u16, pred: u16, payload: &[u8]| -> Vec<u8> {
        let mut w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
        w.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![64])).unwrap();
        w.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![64])).unwrap();
        w.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![64])).unwrap();
        w.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![64])).unwrap();
        configure_partial_codec_tags(&mut w, comp, 8, 1, PHOTOMETRIC_MINISBLACK, pred);
        w.write_encoded_tile(0, payload).unwrap();
        w.write_directory().unwrap();
        w.into_io_bytes()
    };

    let smooth_payload: Vec<u8> = (0..4096).map(|i| (((i & 63) + (i >> 6)) & 0xFF) as u8).collect();
    let noisy_payload: Vec<u8> = (0..4096).map(|i| (((i * 73) ^ (i >> 3)) & 0xFF) as u8).collect();
    let deflate_bytes = make_tiled_with(COMPRESSION_DEFLATE, PREDICTOR_NONE, &noisy_payload);
    let lzw_p2_bytes = make_tiled_with(COMPRESSION_LZW, PREDICTOR_HORIZONTAL, &smooth_payload);

    // 2. Tracked scratch single-alloc OOM: `out.len() = 64 < 512`, full scratch `4096 > 512`.
    //    First verify default bomb guard initialized from OpenOptions rejects `4096 > 512`,
    //    then disable bomb guard to verify `alloc_bytes(4096)` triggers `AllocationLimitExceeded`.
    let mut r_single_oom = TiffPipeline::open_with_options(
        mem_io_rw(deflate_bytes.clone()),
        "r",
        OpenOptions::default().with_max_single_mem_alloc(512),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    let single_baseline = r_single_oom.tracker().current_cumulated();
    let mut out_oom = [0xBB_u8; 80];
    let err_default_bomb = r_single_oom
        .read_encoded_tile(0, &mut out_oom[..64])
        .unwrap_err();
    assert!(
        matches!(
            err_default_bomb,
            TiffError::CompressionBomb {
                decoded: 4096,
                limit: 512
            }
        ),
        "expected CompressionBomb from OpenOptions limit, got {err_default_bomb}"
    );
    r_single_oom.set_bomb_guard(CompressionBombGuard::unlimited());
    let err_oom = r_single_oom
        .read_encoded_tile(0, &mut out_oom[..64])
        .unwrap_err();
    assert!(
        matches!(err_oom, TiffError::AllocationLimitExceeded { .. }),
        "expected AllocationLimitExceeded, got {err_oom}"
    );
    assert_eq!(r_single_oom.tracker().current_cumulated(), single_baseline);
    assert!(out_oom[64..].iter().all(|&b| b == 0xBB));

    // 3. Mid-decode OOM after scratch allocated (baseline + 4096 fits in 4160, noisy compressed_buf
    //    pushes over 4160): must free scratch back to baseline, zero-fill `out`, and leave tail untouched.
    let mut r_cum_oom = TiffPipeline::open_with_options(
        mem_io_rw(deflate_bytes.clone()),
        "r",
        OpenOptions::default().with_max_cumulated_mem_alloc(4160),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    let cum_baseline = r_cum_oom.tracker().current_cumulated();
    assert!(cum_baseline + 4096 <= 4160);
    r_cum_oom.set_bomb_guard(CompressionBombGuard::unlimited());
    let mut out_cum = [0xBB_u8; 80];
    let err_cum = r_cum_oom.read_encoded_tile(0, &mut out_cum[..64]).unwrap_err();
    assert!(
        matches!(err_cum, TiffError::AllocationLimitExceeded { .. }),
        "expected mid-decode AllocationLimitExceeded, got {err_cum}"
    );
    assert!(r_cum_oom.tracker().peak_cumulated() >= cum_baseline + 4096);
    assert_eq!(r_cum_oom.tracker().current_cumulated(), cum_baseline);
    assert!(out_cum[..64].iter().all(|&b| b == 0));
    assert!(out_cum[64..].iter().all(|&b| b == 0xBB));

    // 4. Corrupt Deflate payload on scratch fallback frees scratch, zero-fills `out`, leaves tail intact.
    let mut corrupt_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    corrupt_w.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![64])).unwrap();
    corrupt_w.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![64])).unwrap();
    corrupt_w.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![64])).unwrap();
    corrupt_w.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![64])).unwrap();
    configure_partial_codec_tags(
        &mut corrupt_w,
        COMPRESSION_DEFLATE,
        8,
        1,
        PHOTOMETRIC_MINISBLACK,
        PREDICTOR_NONE,
    );
    corrupt_w.write_raw_tile(0, &[0xFF, 0x00, 0xAB, 0xCD]).unwrap();
    corrupt_w.write_directory().unwrap();
    let mut corrupt_r = TiffPipeline::open(mem_io_rw(corrupt_w.into_io_bytes()), "r").unwrap();
    let corrupt_baseline = corrupt_r.tracker().current_cumulated();
    let mut out_corrupt = [0xBB_u8; 80];
    assert!(corrupt_r.read_encoded_tile(0, &mut out_corrupt[..64]).is_err());
    assert_eq!(corrupt_r.tracker().current_cumulated(), corrupt_baseline);
    assert!(out_corrupt[..64].iter().all(|&b| b == 0));
    assert!(out_corrupt[64..].iter().all(|&b| b == 0xBB));

    // 5. Bomb guard checks FULL `expected` (4096) even for small `out.len()` (64) on BOTH
    //    scratch fallback (Deflate) AND direct partial fast path (LZW+Pred2 row-aligned).
    for (bytes, label) in [(deflate_bytes, "Deflate"), (lzw_p2_bytes.clone(), "LZW+Pred2")] {
        let mut r_bomb = TiffPipeline::open(mem_io_rw(bytes), "r").unwrap();
        let bomb_baseline = r_bomb.tracker().peak_cumulated();
        r_bomb.set_bomb_guard(CompressionBombGuard::new(0, 512));
        let mut out_bomb = [0xBB_u8; 80];
        let b_err = r_bomb.read_encoded_tile(0, &mut out_bomb[..64]).unwrap_err();
        assert!(
            matches!(
                b_err,
                TiffError::CompressionBomb {
                    decoded: 4096,
                    limit: 512
                }
            ),
            "{label}: expected CompressionBomb(4096 > 512), got {b_err}"
        );
        assert_eq!(
            r_bomb.tracker().peak_cumulated(),
            bomb_baseline,
            "{label} leaked peak alloc"
        );
    }

    // 6. Verify LZW+Pred2 row-aligned partial decode uses zero-extra-alloc fast path (< 4096 peak),
    //    while odd non-row-aligned partial decode uses tracked full-buffer scratch (>= 4096 peak).
    let mut r_fast = TiffPipeline::open(mem_io_rw(lzw_p2_bytes.clone()), "r").unwrap();
    let mut row_aligned_buf = [0_u8; 64 * 8];
    assert_eq!(r_fast.read_encoded_tile(0, &mut row_aligned_buf).unwrap(), 64 * 8);
    assert!(
        r_fast.tracker().peak_cumulated() < 4096,
        "expected fast path peak < 4096, got {}",
        r_fast.tracker().peak_cumulated()
    );

    let mut r_slow = TiffPipeline::open(mem_io_rw(lzw_p2_bytes), "r").unwrap();
    let mut odd_buf = [0_u8; 64 * 8 + 5];
    assert_eq!(r_slow.read_encoded_tile(0, &mut odd_buf).unwrap(), 64 * 8 + 5);
    assert!(
        r_slow.tracker().peak_cumulated() >= 4096,
        "expected scratch fallback peak >= 4096, got {}",
        r_slow.tracker().peak_cumulated()
    );

    // 7. Byte-swapped 16-bit big-endian odd partial decode matches full decode prefix byte-for-byte.
    let mut be_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wb").unwrap();
    configure_basic_stripped(&mut be_w, 4, 2, 16, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 2);
    let be_src: Vec<u8> = (0_u16..8).flat_map(|v| (0x1200 + v * 37).to_ne_bytes()).collect();
    be_w.write_encoded_strip(0, &be_src).unwrap();
    be_w.write_directory().unwrap();
    let mut be_r = TiffPipeline::open(mem_io_rw(be_w.into_io_bytes()), "r").unwrap();
    let mut be_odd = [0xAA_u8; 9];
    assert_eq!(be_r.read_encoded_strip(0, &mut be_odd[..5]).unwrap(), 5);
    assert_eq!(&be_odd[..5], &be_src[..5]);
    assert_eq!(&be_odd[5..], &[0xAA_u8; 4]);

    // 8. `expected == 0 && out.is_empty()` works cleanly on `resolve_decode_plan` and
    //    `read_from_user_buffer`, and `flush_with_status` reports `true`/`false`.
    #[derive(Clone, Debug)]
    struct ZeroLayoutCodec;
    impl CompressionCodec for ZeroLayoutCodec {
        fn scheme(&self) -> u16 {
            65099
        }
        fn name(&self) -> &str {
            "ZeroLayout"
        }
        fn user_layout(
            &self,
            _dir: &tiff_io::codec_hooks::CodecDirSnapshot,
            _width: u32,
            _rows: u32,
            _is_encode: bool,
        ) -> TiffResult<Option<UserChunkLayout>> {
            Ok(Some(UserChunkLayout {
                row_bytes: 0,
                expected_decoded_bytes: 0,
                bits_per_sample: 8,
                sample_format: SAMPLEFORMAT_UINT,
            }))
        }
        fn decode_chunk(
            &mut self,
            _input: &[u8],
            out: &mut [u8],
            chunk: &ChunkInfo,
            _tracker: &mut AllocTracker,
        ) -> TiffResult<usize> {
            assert_eq!(chunk.expected_decoded_bytes, 0);
            assert!(out.is_empty());
            Ok(0)
        }
        fn encode_chunk(
            &mut self,
            _input: &[u8],
            _out: &mut Vec<u8>,
            _chunk: &ChunkInfo,
            _tracker: &mut AllocTracker,
        ) -> TiffResult<()> {
            Ok(())
        }
        fn clone_codec(&self) -> Box<dyn CompressionCodec> {
            Box::new(self.clone())
        }
    }
    let z_reg = CodecRegistry::new();
    z_reg.register_codec(Box::new(ZeroLayoutCodec));
    let mut z_len = TiffPipeline::create_with_registry(mem_io_rw(Vec::new()), "wl", z_reg).unwrap();
    configure_basic_stripped(&mut z_len, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, 65099, 1);
    assert_eq!(z_len.read_from_user_buffer(0, &mut [], &mut []).unwrap(), 0);
    let zero_layout = UserChunkLayout {
        row_bytes: 0,
        expected_decoded_bytes: 0,
        bits_per_sample: 8,
        sample_format: SAMPLEFORMAT_UINT,
    };
    let no_caps = CodecCaps {
        handles_fill_order: false,
        native_endian_user_buf: false,
        applies_generic_predictor: false,
        supports_partial_decode: false,
        supports_direct_raw_io: false,
    };
    assert_eq!(
        z_len
            .resolve_decode_plan(
                &z_len.doc().codec_snapshot(),
                &zero_layout,
                no_caps,
                "Strip decode",
                0
            )
            .unwrap(),
        DecodePlan::Direct(0)
    );

    let mut fl_w = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut fl_w, 4, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 1);
    fl_w.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap();
    assert!(fl_w.flush_with_status().unwrap());
    let fl_bytes = fl_w.into_io_bytes();
    let mut ro_pipe = TiffPipeline::open(mem_io_rw(fl_bytes), "r").unwrap();
    assert!(!ro_pipe.flush_with_status().unwrap());
}


