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
    COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW,
    COMPRESSION_LZW, COMPRESSION_NEXT, COMPRESSION_NONE, COMPRESSION_PACKBITS,
    COMPRESSION_PIXARLOG, COMPRESSION_SGILOG, COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN,
    FILLORDER_LSB2MSB, GROUP3OPT_2DENCODING, PHOTOMETRIC_LOGL,
    PHOTOMETRIC_LOGLUV, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB,
    PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL,
    SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, SGILOGDATAFMT_8BIT,
    SGILOGDATAFMT_16BIT, SGILOGDATAFMT_FLOAT, SGILOGDATAFMT_RAW, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_COMPRESSION, TIFFTAG_FILLORDER, TIFFTAG_GROUP3OPTIONS, TIFFTAG_IMAGEDEPTH,
    TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_PHOTOMETRIC, TIFFTAG_PIXARLOGDATAFMT,
    TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT,
    TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_SGILOGDATAFMT, TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS,
    TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH, TIFFTAG_TILEWIDTH,
};
use tiff_io::codec_hooks::{CodecFactory, CodecFieldVal, CodecIoContext};
use tiff_io::directory::TiffDocument;
use tiff_io::field::SetGetFieldType;
use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler, TiffIo, VecDiagnosticHandler};
use tiff_io::tag_value::TagValue;

use crate::codec::{ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::pipeline::{
    checked_add_u64, checked_mul_u32, checked_mul_u64, checked_u32_from_u64,
    checked_u32_from_usize, checked_usize_from_u64, codec_user_format_pair,
    tag_value_to_codec_field_val, PipelineCodecIo, TiffPipeline, PIPELINE_MODULE,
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
        doc_bytes(self.into_document())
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
    assert!(pipe.write_raw_strip(9, &raw_data_0).is_err());
    assert!(pipe.read_raw_tile(0, &mut buf).is_err());
    assert!(pipe.write_raw_tile(0, &raw_data_0).is_err());

    // Sparse strip decoded returns zero-filled strip.
    let mut dec = [0xAA_u8; 4];
    assert_eq!(pipe.read_encoded_strip(1, &mut dec).unwrap(), 4);
    assert_eq!(dec, [0, 0, 0, 0]);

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
        let _ = rpipe.doc_mut().current_directory();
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
    assert!(rpipe.read_encoded_tile(0, &mut raw_buf[..4]).is_err());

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
                }
            }
        }
    }
}

#[test]
fn test_pipeline_scanlines_contig_and_separate_random_and_deferred_striles() {
    // 1. Contig with partial trailing strip + deferred strile array writing.
    let mut pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut pipe, 7, 5, 8, 3, PHOTOMETRIC_RGB, COMPRESSION_PACKBITS, 2);
    pipe.defer_strile_array_writing().unwrap();
    pipe.write_directory().unwrap();
    // Oops: write before data only tests deferred placeholders; let's create another IFD or rewrite:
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

    // 2. AllocTracker limit triggers cleanly and leaves zero cumulated leak.
    let mut big_pipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut big_pipe, 64, 32, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 32);
    big_pipe.write_encoded_strip(0, &vec![42_u8; 2048]).unwrap();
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
    assert!(matches!(
        strict_pipe.read_encoded_strip(0, &mut big_out),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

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
    // Raw legacy LSB clear(256), 'A'(65), EOI(257): triggers is_legacy_lsb_lzw & short decoded chunk!
    let legacy_short_lzw = vec![0x00_u8, 0x05, 0x41, 0x08, 0x01];
    leg.write_raw_strip(0, &legacy_short_lzw).unwrap();
    // Corrupt strile pointer beyond EOF on strip 0 after creating raw truncated file check:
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
    let _ = leg_r.read_encoded_strip(0, &mut small);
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

    // Write invalid input sizes + defer_strile + force_strile + unset_field checks.
    let mut wpipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut wpipe, 4, 2, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 2);
    wpipe.defer_strile_array_writing().unwrap();
    assert!(wpipe.write_encoded_strip(0, &[1, 2, 3]).is_err()); // not multiple of row_bytes=4
    wpipe.write_encoded_strip(0, &[1, 2, 3, 4]).unwrap(); // valid partial 1-row strip
    wpipe.write_directory().unwrap();
    let _ = wpipe.unset_field(TIFFTAG_COMPRESSION);
    let mut tpipe = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    tpipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    tpipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1])).unwrap();
    tpipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE])).unwrap();
    assert!(tpipe.write_encoded_tile(0, &[0; 10]).is_err());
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
        let _ = run_cmd("/usr/bin/tiffinfo", &[ours.to_str().unwrap()]);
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
    let _ = run_cmd("/usr/bin/tiffinfo", &[ours_sgi.to_str().unwrap()]);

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
            let _ = io.strile_offset(0);
            let _ = io.strile_byte_count(0);
            io.emit_diagnostic(&tiff_core::error::Diagnostic::warning(
                "IoProbe",
                "%s",
                vec![DiagArg::Str("probe".into())],
            ));
            io.tracker().check_limit(4, "IoProbe")?;
            let off = io.strile_offset(0).unwrap_or(0);
            let _ = io.read_raw_at(off, &mut tmp);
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
    assert!(s_pipe.write_scanline(9, 0, &tmp).is_err());
    assert!(s_pipe.write_scanline(0, 0, &tmp[..1]).is_err());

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
    configure_basic_stripped(&mut rs_w, 64, 32, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_NONE, 32);
    rs_w.write_encoded_strip(0, &vec![7_u8; 2048]).unwrap();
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
    assert!(matches!(
        rs_limit.read_scanline(0, 0, &mut row64),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
}

#[test]
fn test_pipeline_unit_helpers_lazy_errors_and_edge_cases() {
    // 1. Direct helper tests: tag_value_to_codec_field_val, overflow guards, codec_user_format_pair.
    let mismatch_val = TagValue::Long8(vec![1, 2]);
    for hint in [
        Some(SetGetFieldType::Int),
        Some(SetGetFieldType::Uint16),
        Some(SetGetFieldType::Uint32),
        Some(SetGetFieldType::Double),
        Some(SetGetFieldType::Ascii),
        None,
    ] {
        assert!(tag_value_to_codec_field_val(&mismatch_val, hint).is_none());
    }
    assert!(tag_value_to_codec_field_val(&TagValue::Rational(vec![(1, 2)]), None).is_none());
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Byte(vec![9]), Some(SetGetFieldType::Int)),
        Some(CodecFieldVal::I32(9))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Short(vec![5]), None),
        Some(CodecFieldVal::U16(5))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Short(vec![5, 6]), None),
        Some(CodecFieldVal::U16Slice(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Long(vec![7]), None),
        Some(CodecFieldVal::U32(7))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Long(vec![7, 8]), None),
        Some(CodecFieldVal::U32Slice(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::SLong(vec![-3]), None),
        Some(CodecFieldVal::I32(-3))
    ));
    assert!(tag_value_to_codec_field_val(&TagValue::SLong(vec![1, 2]), None).is_none());
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Long8(vec![42]), None),
        Some(CodecFieldVal::U64(42))
    ));
    assert!(tag_value_to_codec_field_val(&TagValue::Long8(vec![1, 2]), None).is_none());
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Double(vec![3.25]), None),
        Some(CodecFieldVal::F64(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Double(vec![1.0, 2.0]), None),
        Some(CodecFieldVal::F64Slice(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Float(vec![2.5]), None),
        Some(CodecFieldVal::F64(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Float(vec![1.0, 2.0]), None),
        Some(CodecFieldVal::F32Slice(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Ascii(b"hi".to_vec()), None),
        Some(CodecFieldVal::Ascii(_))
    ));
    assert!(matches!(
        tag_value_to_codec_field_val(&TagValue::Undefined(vec![1, 2]), None),
        Some(CodecFieldVal::Bytes(_))
    ));

    assert!(checked_u32_from_u64(u64::MAX, PIPELINE_MODULE).is_err());
    assert!(checked_u32_from_usize(u64::from(u32::MAX) as usize + 1, PIPELINE_MODULE).is_err());
    assert!(checked_mul_u32(u32::MAX, 2, PIPELINE_MODULE).is_err());
    assert!(checked_mul_u64(u64::MAX, 2, PIPELINE_MODULE).is_err());
    assert!(checked_add_u64(u64::MAX, 1, PIPELINE_MODULE).is_err());
    assert!(checked_usize_from_u64(TIFF_TMSIZE_T_MAX as u64 + 1, PIPELINE_MODULE).is_err());
    assert!(codec_user_format_pair(TIFFTAG_PIXARLOGDATAFMT, 999).is_none());
    assert!(codec_user_format_pair(TIFFTAG_SGILOGDATAFMT, 999).is_none());
    assert!(codec_user_format_pair(TIFFTAG_IMAGEWIDTH, 0).is_none());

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
    assert!(empty_reg_pipe.take_active_codec().is_err());

    // 3. PipelineCodecIo overflow + EOF/empty buffer cases.
    {
        let mut doc = TiffDocument::open(mem_io_rw(Vec::new()), "wl").unwrap();
        let mut io_ctx = PipelineCodecIo { doc: &mut doc };
        assert_eq!(io_ctx.read_raw_at(9999, &mut [0_u8; 4]).unwrap(), 0);
        assert_eq!(io_ctx.read_raw_at(0, &mut []).unwrap(), 0);
        assert!(io_ctx.strile_offset(u64::MAX).is_err());
        assert!(io_ctx.strile_byte_count(u64::MAX).is_err());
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
    {
        let mut ctx = PipelineCodecIo { doc: sw_pipe.doc_mut() };
        assert!(ctx.read_raw_at(0, &mut sbuf).is_err());
    }
    fail_size.store(false, Ordering::Relaxed);

    fail_read.store(true, Ordering::Relaxed);
    assert!(sw_pipe.read_raw_strip(0, &mut sbuf).is_err());
    assert!(sw_pipe.read_encoded_strip(0, &mut sbuf).is_err());
    {
        let mut ctx = PipelineCodecIo { doc: sw_pipe.doc_mut() };
        assert!(ctx.read_raw_at(0, &mut sbuf).is_err());
    }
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
    assert!(fp8.lookup_codec_tag_i32(TIFFTAG_IMAGEDEPTH).is_none());
    // Encode dirty with active_codec cleared via compression reset:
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
    // Adjust limit right so compressed+scratch triggers predictor encode failure cleanly:
    let mut enc_pred_ok = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut enc_pred_ok, 128, 1, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 1);
    enc_pred_ok
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    enc_pred_ok.write_encoded_strip(0, &[7_u8; 128]).unwrap();
    enc_pred_ok.write_directory().unwrap();
    let pred_ok_bytes = enc_pred_ok.into_io_bytes();
    // Note Predictor::encode_chunk_into scratch allocation limit test with 1KB strip under tight cap:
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
    // Predictor decode failure when compressed read fits in cap but scratch allocation exceeds cap:
    let mut enc_dec_src = TiffPipeline::create(mem_io_rw(Vec::new()), "wl").unwrap();
    configure_basic_stripped(&mut enc_dec_src, 64, 16, 8, 1, PHOTOMETRIC_MINISBLACK, COMPRESSION_LZW, 16);
    enc_dec_src
        .set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_HORIZONTAL]))
        .unwrap();
    enc_dec_src.write_encoded_strip(0, &[0_u8; 1024]).unwrap();
    enc_dec_src.write_directory().unwrap();
    let dec_src_bytes = enc_dec_src.into_io_bytes();
    drop(pred_ok_bytes);
    let mut dec_tight = TiffPipeline::open_with_options(
        mem_io_rw(dec_src_bytes),
        "r",
        OpenOptions::default().with_max_cumulated_mem_alloc(950),
        Arc::new(NoopDiagnosticHandler),
        CodecRegistry::default_registry().clone(),
    )
    .unwrap();
    let _ = dec_tight.read_encoded_strip(0, &mut [0_u8; 1024]);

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
