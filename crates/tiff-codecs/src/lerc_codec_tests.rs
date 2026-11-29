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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tiff_core::alloc::OpenOptions;
use tiff_core::tags::{
    COMPRESSION_LERC, EXTRASAMPLE_UNASSALPHA, LERC_ADD_COMPRESSION_DEFLATE,
    LERC_ADD_COMPRESSION_NONE, LERC_ADD_COMPRESSION_ZSTD, LERC_VERSION_2_4, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION,
    TIFFTAG_EXTRASAMPLES, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_LERC_ADD_COMPRESSION,
    TIFFTAG_LERC_MAXZERROR, TIFFTAG_LERC_PARAMETERS, TIFFTAG_LERC_VERSION, TIFFTAG_PHOTOMETRIC,
    TIFFTAG_PLANARCONFIG, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_ZIPQUALITY, TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::codec_hooks::NoopCodecIoContext;
use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler};
use tiff_io::tag_value::TagValue;

use super::*;
use crate::pipeline::TiffPipeline;
use crate::registry::CodecRegistry;
use crate::zstd_codec::ffi::{
    ZSTD_CCtx_setParameter, ZSTD_compress2, ZSTD_compressStream, ZSTD_endStream, ZSTD_isError,
};
use crate::zstd_codec::{check_zstd_code, ZstdCCtxGuard, ZstdCodec, ZstdDCtxGuard};

const ZSTD_C_WINDOW_LOG: c_int = 101;

extern "C" {
    fn lerc_encode_4D(
        p_data: *const c_void,
        data_type: c_uint,
        n_depth: c_int,
        n_cols: c_int,
        n_rows: c_int,
        n_bands: c_int,
        n_masks: c_int,
        p_valid_bytes: *const u8,
        max_z_err: f64,
        p_out_buffer: *mut u8,
        out_buffer_size: c_uint,
        n_bytes_written: *mut c_uint,
        p_uses_no_data: *const u8,
        no_data_values: *const f64,
    ) -> c_uint;
}

fn zstd_stream_unknown_size(input: &[u8]) -> Vec<u8> {
    let cctx = ZstdCCtxGuard::new().expect("create ZstdCCtxGuard");

    // `ZSTD_compressStream` without pledged size omits Frame_Content_Size in the header.
    // SAFETY: `ZSTD_compressBound` is a pure size calculation.
    let bound = unsafe { ZSTD_compressBound(input.len()) };
    let mut out = vec![0_u8; bound + 128];
    let mut in_buf = ZstdInBuffer {
        src: input.as_ptr().cast::<c_void>(),
        size: input.len(),
        pos: 0,
    };
    let mut out_buf = ZstdOutBuffer {
        dst: out.as_mut_ptr().cast::<c_void>(),
        size: out.len(),
        pos: 0,
    };
    while in_buf.pos < in_buf.size {
        // SAFETY: Context and buffer bounds are valid.
        let rc = unsafe { ZSTD_compressStream(cctx.ptr.as_ptr(), &mut out_buf, &mut in_buf) };
        // SAFETY: `ZSTD_isError` checks error status by value.
        assert_eq!(unsafe { ZSTD_isError(rc) }, 0);
    }
    loop {
        // SAFETY: Context and buffer bounds are valid.
        let rc = unsafe { ZSTD_endStream(cctx.ptr.as_ptr(), &mut out_buf) };
        // SAFETY: `ZSTD_isError` checks error status by value.
        assert_eq!(unsafe { ZSTD_isError(rc) }, 0);
        if rc == 0 {
            break;
        }
    }
    out.truncate(out_buf.pos);
    // SAFETY: `out` contains a complete compressed Zstd frame.
    let fcs = unsafe { ZSTD_getFrameContentSize(out.as_ptr().cast::<c_void>(), out.len()) };
    assert_eq!(fcs, ZSTD_CONTENTSIZE_UNKNOWN);
    out
}

fn zstd_decompress_test_helper(
    input: &[u8],
    cap: usize,
    guard: &CompressionBombGuard,
    tracker: &mut AllocTracker,
) -> TiffResult<Vec<u8>> {
    let mut dctx = None;
    let mut buf = Vec::new();
    let mut blob = BlobBufGuard::new(&mut buf, tracker);
    let n = decompress_zstd_into_guard(&mut dctx, input, cap, guard, &mut blob)?;
    let out = blob.buf[..n].to_vec();
    Ok(out)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    dir: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "libtiff_rs_lerc_{prefix}_{}_{}",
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

fn make_chunk(w: u32, h: u32, spp: u16, bps: u16, sf: u16, planar: u16) -> ChunkInfo {
    let stride_samples = if planar == PLANARCONFIG_SEPARATE {
        1
    } else {
        usize::from(spp)
    };
    let elem_bytes = usize::from(bps / 8);
    let row_bytes = (w as u64) * (stride_samples as u64) * (elem_bytes as u64);
    ChunkInfo {
        width: w,
        rows: h,
        row_bytes,
        expected_decoded_bytes: (row_bytes as usize) * (h as usize),
        bits_per_sample: bps,
        samples_per_pixel: spp,
        planar_config: planar,
        photometric: if spp >= 3 {
            PHOTOMETRIC_RGB
        } else {
            PHOTOMETRIC_MINISBLACK
        },
        sample_format: sf,
        ..Default::default()
    }
}

fn make_dir(w: u32, h: u32, spp: u16, bps: u16, sf: u16, planar: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        compression: COMPRESSION_LERC,
        width: w,
        length: h,
        bits_per_sample: bps,
        samples_per_pixel: spp,
        planar_config: planar,
        photometric: if spp >= 3 {
            PHOTOMETRIC_RGB
        } else {
            PHOTOMETRIC_MINISBLACK
        },
        sample_format: sf,
        rows_per_strip: h,
        ..Default::default()
    }
}

fn tracker_with_limits(single: usize, cumulated: usize) -> AllocTracker {
    let opts = OpenOptions::new()
        .with_max_single_mem_alloc(single)
        .with_max_cumulated_mem_alloc(cumulated);
    AllocTracker::new(&opts)
}

#[test]
fn test_lerc_data_type_and_helpers() {
    let expected = [
        (8, SAMPLEFORMAT_INT, LercDataType::Char, 1),
        (8, SAMPLEFORMAT_UINT, LercDataType::UChar, 1),
        (16, SAMPLEFORMAT_INT, LercDataType::Short, 2),
        (16, SAMPLEFORMAT_UINT, LercDataType::UShort, 2),
        (32, SAMPLEFORMAT_INT, LercDataType::Int, 4),
        (32, SAMPLEFORMAT_UINT, LercDataType::UInt, 4),
        (32, SAMPLEFORMAT_IEEEFP, LercDataType::Float, 4),
        (64, SAMPLEFORMAT_IEEEFP, LercDataType::Double, 8),
    ];
    for (bps, sf, dt, sz) in expected {
        let got = LercDataType::from_tiff(bps, sf).unwrap();
        assert_eq!(got, dt);
        assert_eq!(got.elem_size(), sz);
    }

    assert!(LercDataType::from_tiff(8, SAMPLEFORMAT_IEEEFP).is_err());
    assert!(LercDataType::from_tiff(12, SAMPLEFORMAT_UINT).is_err());

    assert!(map_lerc_status("op", 0).is_ok());
    for code in 1..=6 {
        let err = map_lerc_status("op", code).unwrap_err();
        assert!(matches!(
            err,
            TiffError::Codec {
                scheme: COMPRESSION_LERC,
                ..
            }
        ));
    }

    assert!(matches!(
        map_zlib_err(TiffError::Codec {
            scheme: 8,
            message: "z".into()
        }),
        TiffError::Codec {
            scheme: COMPRESSION_LERC,
            ..
        }
    ));
    assert!(matches!(
        map_zlib_err(TiffError::CompressionBomb {
            decoded: 10,
            limit: 5
        }),
        TiffError::CompressionBomb { .. }
    ));

    let mut tracker = tracker_with_limits(2048, 4096);
    assert!(!is_valid_zlib_header(&[0x78]));
    assert!(is_valid_zlib_header(&[0x78, 0x9c]));
    assert!(!is_valid_zlib_header(&[0x78, 0x00]));

    assert_eq!(
        detect_add_compression(b"Lerc2 \x00"),
        LERC_ADD_COMPRESSION_NONE as u32
    );
    assert_eq!(
        detect_add_compression(&[0x28, 0xb5, 0x2f, 0xfd, 0x00]),
        LERC_ADD_COMPRESSION_ZSTD as u32
    );
    assert_eq!(
        detect_add_compression(&[0x78, 0x9c, 0x03, 0x00]),
        LERC_ADD_COMPRESSION_DEFLATE as u32
    );
    assert_eq!(
        detect_add_compression(&[0xde, 0xad]),
        LERC_ADD_COMPRESSION_NONE as u32
    );

    let mut cctx = ZstdCCtxGuard::new().unwrap();
    let mut zstd_tmp = Vec::new();
    compress_zstd_with_guard(&mut cctx, b"hello", 1, &mut zstd_tmp, &mut tracker).unwrap();
    assert!(!zstd_tmp.is_empty());
    let mut dctx = ZstdDCtxGuard::new().unwrap();
    dctx.prepare(20).unwrap();
    dctx.prepare(20).unwrap();

    tracker.record_alloc(1000, LERC_MODULE).unwrap();
    assert!(
        compute_lerc_blob_cap(
            512,
            64,
            128,
            &CompressionBombGuard::new(4, 0),
            &tracker
        ) <= 2048
    );
    tracker.record_free(1000);

    let g0 = effective_bomb_guard(&LercConfig::new(), &AllocTracker::default());
    assert_eq!(g0.max_decoded_bytes, 0);
    let g1 = effective_bomb_guard(
        &LercConfig::new().with_max_decoded_bytes(100),
        &AllocTracker::default(),
    );
    assert_eq!(g1.max_decoded_bytes, 100);
    let t200 = tracker_with_limits(200, 0);
    let g2 = effective_bomb_guard(&LercConfig::new(), &t200);
    assert_eq!(g2.max_decoded_bytes, 200);
    let g3 = effective_bomb_guard(
        &LercConfig::new().with_max_decoded_bytes(100),
        &t200,
    );
    assert_eq!(g3.max_decoded_bytes, 100);
}

#[test]
fn test_lerc_config_and_vset_vget() {
    let mut cfg = LercConfig::default();
    cfg.validate().unwrap();
    assert_eq!(
        cfg.vget_field(TIFFTAG_LERC_PARAMETERS),
        Some(CodecFieldVal::U32Slice(vec![
            LERC_VERSION_2_4 as u32,
            LERC_ADD_COMPRESSION_NONE as u32
        ]))
    );
    assert_eq!(
        cfg.vget_field(TIFFTAG_LERC_VERSION),
        Some(CodecFieldVal::U32(LERC_VERSION_2_4 as u32))
    );
    assert_eq!(
        cfg.vget_field(TIFFTAG_LERC_ADD_COMPRESSION),
        Some(CodecFieldVal::U32(LERC_ADD_COMPRESSION_NONE as u32))
    );
    assert_eq!(
        cfg.vget_field(TIFFTAG_LERC_MAXZERROR),
        Some(CodecFieldVal::F64(0.0))
    );
    assert_eq!(
        cfg.vget_field(TIFFTAG_ZIPQUALITY),
        Some(CodecFieldVal::I32(-1))
    );
    assert_eq!(
        cfg.vget_field(TIFFTAG_ZSTD_LEVEL),
        Some(CodecFieldVal::I32(9))
    );
    assert_eq!(cfg.vget_field(99999), None);

    assert!(cfg
        .vset_field(
            TIFFTAG_LERC_PARAMETERS,
            &CodecFieldVal::U32Slice(vec![4, 2])
        )
        .unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_LERC_VERSION, &CodecFieldVal::I32(4))
        .unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_LERC_ADD_COMPRESSION, &CodecFieldVal::U32(1))
        .unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_LERC_MAXZERROR, &CodecFieldVal::F64(0.25))
        .unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_ZIPQUALITY, &CodecFieldVal::I32(12))
        .unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_ZIPQUALITY, &CodecFieldVal::I32(6))
        .unwrap());
    assert!(cfg
        .vset_field(TIFFTAG_ZSTD_LEVEL, &CodecFieldVal::U32(3))
        .unwrap());
    assert!(!cfg.vset_field(99999, &CodecFieldVal::I32(0)).unwrap());
    assert_eq!(cfg.add_compression, 1);
    assert_eq!(cfg.max_z_error, 0.25);
    assert_eq!(cfg.zip_quality, 6);
    assert_eq!(cfg.zstd_level, 3);

    // Invalid tag payloads and types.
    for (tag, val) in [
        (TIFFTAG_LERC_PARAMETERS, CodecFieldVal::U32(4)),
        (
            TIFFTAG_LERC_PARAMETERS,
            CodecFieldVal::U32Slice(vec![4, 0, 1]),
        ),
        (TIFFTAG_LERC_PARAMETERS, CodecFieldVal::U32Slice(vec![3, 0])),
        (TIFFTAG_LERC_PARAMETERS, CodecFieldVal::U32Slice(vec![4, 9])),
        (TIFFTAG_LERC_VERSION, CodecFieldVal::U32(99)),
        (TIFFTAG_LERC_VERSION, CodecFieldVal::I32(-1)),
        (TIFFTAG_LERC_VERSION, CodecFieldVal::F64(4.0)),
        (TIFFTAG_LERC_ADD_COMPRESSION, CodecFieldVal::F64(0.0)),
        (TIFFTAG_LERC_ADD_COMPRESSION, CodecFieldVal::U32(99)),
        (TIFFTAG_LERC_MAXZERROR, CodecFieldVal::I32(0)),
        (TIFFTAG_LERC_MAXZERROR, CodecFieldVal::F64(-0.1)),
        (TIFFTAG_LERC_MAXZERROR, CodecFieldVal::F64(f64::NAN)),
        (TIFFTAG_ZIPQUALITY, CodecFieldVal::F64(5.0)),
        (TIFFTAG_ZIPQUALITY, CodecFieldVal::U32(u32::MAX)),
        (TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(-2)),
        (TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(13)),
        (TIFFTAG_ZSTD_LEVEL, CodecFieldVal::F64(3.0)),
        (TIFFTAG_ZSTD_LEVEL, CodecFieldVal::I32(0)),
        (TIFFTAG_ZSTD_LEVEL, CodecFieldVal::I32(999)),
    ] {
        assert!(matches!(
            cfg.vset_field(tag, &val),
            Err(TiffError::InvalidTagValue { .. })
        ));
    }

    assert!(LercConfig::new().with_version(2).validate().is_err());
    assert!(LercConfig::new().with_add_compression(7).validate().is_err());
    assert!(LercConfig::new().with_max_z_error(-1.0).validate().is_err());
    assert!(LercConfig::new().with_zip_quality(15).validate().is_err());
    assert!(LercConfig::new().with_zstd_level(0).validate().is_err());
    LercConfig::new().with_zip_quality(12).validate().unwrap();
}

#[test]
fn test_lerc_roundtrips_all_scalar_types_and_add_compressions() {
    let mut tracker = AllocTracker::default();
    let w = 13_u32;
    let h = 7_u32;
    let n_pix = (w as usize) * (h as usize);

    for add_comp in [
        LERC_ADD_COMPRESSION_NONE as u32,
        LERC_ADD_COMPRESSION_DEFLATE as u32,
        LERC_ADD_COMPRESSION_ZSTD as u32,
    ] {
        let cfg = LercConfig::new().with_add_compression(add_comp);
        let specs: &[(u16, u16, u16, u16)] = &[
            (1, 8, SAMPLEFORMAT_INT, PLANARCONFIG_CONTIG),
            (1, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
            (3, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
            (1, 16, SAMPLEFORMAT_INT, PLANARCONFIG_CONTIG),
            (4, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
            (1, 32, SAMPLEFORMAT_INT, PLANARCONFIG_CONTIG),
            (2, 32, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
            (3, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_SEPARATE),
            (1, 64, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG),
        ];

        for &(spp, bps, sf, planar) in specs {
            let chunk = make_chunk(w, h, spp, bps, sf, planar);
            let stride = if planar == PLANARCONFIG_SEPARATE {
                1
            } else {
                usize::from(spp)
            };
            let count = n_pix * stride;
            let raw: Vec<u8> = match (bps, sf) {
                (8, _) => (0..count).map(|i| ((i * 29 + 7) & 0xff) as u8).collect(),
                (16, SAMPLEFORMAT_INT) => (0..count)
                    .flat_map(|i| (((i as i32 * 257) - 5000) as i16).to_ne_bytes())
                    .collect(),
                (16, SAMPLEFORMAT_UINT) => (0..count)
                    .flat_map(|i| ((i as u16).wrapping_mul(331)).to_ne_bytes())
                    .collect(),
                (32, SAMPLEFORMAT_INT) => (0..count)
                    .flat_map(|i| ((i as i32 * 10_007) - 500_000).to_ne_bytes())
                    .collect(),
                (32, SAMPLEFORMAT_UINT) => (0..count)
                    .flat_map(|i| ((i as u32).wrapping_mul(70_001)).to_ne_bytes())
                    .collect(),
                (32, SAMPLEFORMAT_IEEEFP) => (0..count)
                    .flat_map(|i| ((i as f32) * 0.125 - 4.5).to_ne_bytes())
                    .collect(),
                (64, SAMPLEFORMAT_IEEEFP) => (0..count)
                    .flat_map(|i| ((i as f64) * 0.0625 - 10.25).to_ne_bytes())
                    .collect(),
                _ => unreachable!(),
            };

            let mut encoded = Vec::new();
            encode_lerc(&raw, &mut encoded, &chunk, &cfg, &mut tracker).unwrap();

            let mut decoded = vec![0_u8; raw.len()];
            let n = decode_lerc(&encoded, &mut decoded, &chunk, &cfg, &mut tracker).unwrap();
            assert_eq!(n, raw.len());
            assert_eq!(decoded, raw);
        }
    }

    // Lossy float32 check: verify reconstructed error <= max_z_error.
    let chunk = make_chunk(16, 8, 1, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
    let src_f32: Vec<f32> = (0..128).map(|i| (i as f32) * 0.12345).collect();
    let raw: Vec<u8> = src_f32.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let max_z_err = 0.05;
    let lossy_cfg = LercConfig::new().with_max_z_error(max_z_err);
    let mut encoded = Vec::new();
    encode_lerc(&raw, &mut encoded, &chunk, &lossy_cfg, &mut tracker).unwrap();
    let mut decoded = vec![0_u8; raw.len()];
    decode_lerc(&encoded, &mut decoded, &chunk, &lossy_cfg, &mut tracker).unwrap();
    for (idx, chunk_bytes) in decoded.chunks_exact(4).enumerate() {
        let val = f32::from_ne_bytes(chunk_bytes.try_into().unwrap());
        assert!(((val as f64) - (src_f32[idx] as f64)).abs() <= max_z_err + 1e-6);
    }

    // Unaligned input & output buffers for multi-byte f64 samples.
    let f64_chunk = make_chunk(8, 4, 1, 64, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
    let f64_raw: Vec<u8> = (0..32)
        .flat_map(|i| ((i as f64) * 1.5 - 3.0).to_ne_bytes())
        .collect();
    let mut unaligned_in = vec![0xaa_u8; 1 + f64_raw.len()];
    unaligned_in[1..].copy_from_slice(&f64_raw);
    assert_ne!((unaligned_in[1..].as_ptr() as usize) % 8, 0);
    let mut enc_unaligned = Vec::new();
    encode_lerc(
        &unaligned_in[1..],
        &mut enc_unaligned,
        &f64_chunk,
        &LercConfig::new(),
        &mut tracker,
    )
    .unwrap();
    let mut unaligned_out = vec![0_u8; 1 + f64_raw.len()];
    assert_ne!((unaligned_out[1..].as_mut_ptr() as usize) % 8, 0);
    decode_lerc(
        &enc_unaligned,
        &mut unaligned_out[1..],
        &f64_chunk,
        &LercConfig::new(),
        &mut tracker,
    )
    .unwrap();
    assert_eq!(&unaligned_out[1..], &f64_raw[..]);
}

#[test]
fn test_lerc_validation_security_and_error_paths() {
    let mut tracker = AllocTracker::default();
    let chunk = make_chunk(8, 8, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let raw: Vec<u8> = (0..64).flat_map(|i| (i as u16).to_ne_bytes()).collect();

    let mut enc_none = Vec::new();
    encode_lerc(&raw, &mut enc_none, &chunk, &LercConfig::new(), &mut tracker).unwrap();
    let mut enc_deflate = Vec::new();
    encode_lerc(
        &raw,
        &mut enc_deflate,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_DEFLATE as u32),
        &mut tracker,
    )
    .unwrap();
    let mut enc_zstd = Vec::new();
    encode_lerc(
        &raw,
        &mut enc_zstd,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        &mut tracker,
    )
    .unwrap();

    let mut out = vec![0_u8; raw.len()];

    // Chunk & buffer validations.
    let mut zero_w = chunk.clone();
    zero_w.width = 0;
    assert!(encode_lerc(&raw, &mut Vec::new(), &zero_w, &LercConfig::new(), &mut tracker).is_err());

    let mut bad_planar = chunk.clone();
    bad_planar.planar_config = 9;
    assert!(
        encode_lerc(&raw, &mut Vec::new(), &bad_planar, &LercConfig::new(), &mut tracker).is_err()
    );

    let mut zero_spp = chunk.clone();
    zero_spp.samples_per_pixel = 0;
    assert!(
        encode_lerc(&raw, &mut Vec::new(), &zero_spp, &LercConfig::new(), &mut tracker).is_err()
    );

    let mut bad_bps = chunk.clone();
    bad_bps.bits_per_sample = 12;
    assert!(encode_lerc(&raw, &mut Vec::new(), &bad_bps, &LercConfig::new(), &mut tracker).is_err());

    let mut huge_rows = chunk.clone();
    huge_rows.rows = u32::MAX;
    assert!(
        encode_lerc(&raw, &mut Vec::new(), &huge_rows, &LercConfig::new(), &mut tracker).is_err()
    );

    let bad_cfg = LercConfig::new().with_version(2);
    assert!(encode_lerc(&raw, &mut Vec::new(), &chunk, &bad_cfg, &mut tracker).is_err());
    assert!(decode_lerc(&enc_none, &mut out, &chunk, &bad_cfg, &mut tracker).is_err());
    assert!(decode_lerc(&enc_none, &mut out, &zero_w, &LercConfig::new(), &mut tracker).is_err());

    assert!(encode_lerc(
        &raw[..10],
        &mut Vec::new(),
        &chunk,
        &LercConfig::new(),
        &mut tracker
    )
    .is_err());

    // Overflow checks in validate_chunk_layout.
    let huge_elems_chunk = ChunkInfo {
        width: i32::MAX as u32,
        rows: i32::MAX as u32,
        samples_per_pixel: 16,
        bits_per_sample: 64,
        sample_format: SAMPLEFORMAT_IEEEFP,
        planar_config: PLANARCONFIG_CONTIG,
        ..Default::default()
    };
    assert!(validate_chunk_layout(&huge_elems_chunk).is_err());

    let big_bytes_chunk = ChunkInfo {
        width: 1 << 30,
        rows: 1 << 30,
        samples_per_pixel: 4,
        bits_per_sample: 64,
        sample_format: SAMPLEFORMAT_IEEEFP,
        planar_config: PLANARCONFIG_CONTIG,
        ..Default::default()
    };
    assert!(validate_chunk_layout(&big_bytes_chunk).is_err());

    // Output too small, empty input, truncated payload.
    assert!(decode_lerc(&enc_none, &mut out[..4], &chunk, &LercConfig::new(), &mut tracker).is_err());
    assert!(decode_lerc(&[], &mut out, &chunk, &LercConfig::new(), &mut tracker).is_err());
    assert!(decode_lerc(&enc_none[..8], &mut out, &chunk, &LercConfig::new(), &mut tracker).is_err());

    // Header mismatch via lerc_getBlobInfo (wrong dims, wrong dt).
    let wrong_dims = make_chunk(4, 16, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    assert!(decode_lerc(&enc_none, &mut out, &wrong_dims, &LercConfig::new(), &mut tracker).is_err());
    let wrong_dt = make_chunk(8, 8, 1, 16, SAMPLEFORMAT_INT, PLANARCONFIG_CONTIG);
    assert!(decode_lerc(&enc_none, &mut out, &wrong_dt, &LercConfig::new(), &mut tracker).is_err());

    // Corrupt LERC body after valid header (same length) passes `lerc_getBlobInfo` and fails in
    // `lerc_decode`, exercising unaligned `aligned_buf` error cleanup cleanly.
    let mut bad_body = enc_none.clone();
    let tail_idx = bad_body.len().saturating_sub(2);
    bad_body[tail_idx] ^= 0xff;
    let mut unaligned_bad_out = vec![0_u8; 1 + raw.len()];
    let mut err_tracker = AllocTracker::default();
    assert!(decode_lerc(
        &bad_body,
        &mut unaligned_bad_out[1..],
        &chunk,
        &LercConfig::new(),
        &mut err_tracker
    )
    .is_err());
    assert_eq!(err_tracker.current_cumulated(), 0);

    // CompressionBombGuard ratio and max_decoded_bytes.
    let ratio_cfg = LercConfig::new().with_max_ratio(1);
    assert!(matches!(
        decode_lerc(&enc_none, &mut out, &chunk, &ratio_cfg, &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    let max_dec_cfg = LercConfig::new().with_max_decoded_bytes(16);
    assert!(matches!(
        decode_lerc(&enc_none, &mut out, &chunk, &max_dec_cfg, &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));

    // AllocTracker limit enforcement on decode, unaligned encode, and encoded buffer alloc.
    let mut tiny_tracker = tracker_with_limits(0, 16);
    assert!(matches!(
        decode_lerc(&enc_none, &mut out, &chunk, &LercConfig::new(), &mut tiny_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    let mut encode_tiny = tracker_with_limits(16, 16);
    assert!(matches!(
        encode_lerc(&raw, &mut Vec::new(), &chunk, &LercConfig::new(), &mut encode_tiny),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Tight budget allowing aligned_u64 (136 bytes) + unaligned copy, failing on raw_lerc alloc;
    // plus tiny budget failing immediately on alloc_aligned_u64, and out-vec reserve failure.
    let mut tiny_unalign = tracker_with_limits(8, 8);
    let mut unalign_raw = vec![0_u8; 1 + raw.len()];
    unalign_raw[1..].copy_from_slice(&raw);
    assert!(matches!(
        encode_lerc(
            &unalign_raw[1..],
            &mut Vec::new(),
            &chunk,
            &LercConfig::new(),
            &mut tiny_unalign
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    let mut tight_unalign = tracker_with_limits(140, 140);
    assert!(matches!(
        encode_lerc(
            &unalign_raw[1..],
            &mut Vec::new(),
            &chunk,
            &LercConfig::new(),
            &mut tight_unalign
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tight_unalign.current_cumulated(), 0);

    let mut out_reserve_fail = tracker_with_limits(0, enc_none.len() + 2);
    assert!(matches!(
        encode_lerc(
            &raw,
            &mut Vec::new(),
            &chunk,
            &LercConfig::new(),
            &mut out_reserve_fail
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(out_reserve_fail.current_cumulated(), 0);

    // Tight cumulated cap letting check_limit pass while unaligned decode alloc fails cleanly.
    let odd_chunk = make_chunk(5, 5, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let odd_raw: Vec<u8> = (0..25).flat_map(|i| (i as u16).to_ne_bytes()).collect();
    let mut enc_odd = Vec::new();
    encode_lerc(&odd_raw, &mut enc_odd, &odd_chunk, &LercConfig::new(), &mut tracker).unwrap();
    let mut odd_unaligned_out = vec![0_u8; 1 + odd_raw.len()];
    let mut dec_unalign_fail = tracker_with_limits(0, odd_raw.len() + 2);
    assert!(matches!(
        decode_lerc(
            &enc_odd,
            &mut odd_unaligned_out[1..],
            &odd_chunk,
            &LercConfig::new(),
            &mut dec_unalign_fail
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Corrupted Deflate and Zstd payloads inside LERC.
    assert!(decode_lerc(
        b"bad_deflate",
        &mut out,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_DEFLATE as u32),
        &mut tracker
    )
    .is_err());
    assert!(decode_lerc(
        &[0x28, 0xb5],
        &mut out,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        &mut tracker
    )
    .is_err());
    assert!(decode_lerc(
        &[0xde, 0xad, 0xbe, 0xef, 0x00, 0x01],
        &mut out,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        &mut tracker
    )
    .is_err());
    assert!(decode_lerc(
        &enc_zstd[..enc_zstd.len() - 4],
        &mut out,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        &mut tracker
    )
    .is_err());

    // Known-size Zstd frame exceeding cap -> CompressionBomb before decompressing.
    let huge_payload = vec![0x5a_u8; 32 * 1024];
    let mut big_zstd = Vec::new();
    let mut cctx_helper = ZstdCCtxGuard::new().unwrap();
    compress_zstd_with_guard(&mut cctx_helper, &huge_payload, 1, &mut big_zstd, &mut tracker)
        .unwrap();
    let bomb_none = CompressionBombGuard::unlimited();
    let err = zstd_decompress_test_helper(&big_zstd, 4096, &bomb_none, &mut tracker).unwrap_err();
    assert!(matches!(err, TiffError::CompressionBomb { .. }));

    // Valid Zstd unknown-size frame header followed by invalid block header triggers
    // `ZSTD_decompressStream` error cleanup (`BlobBufGuard` frees tracked bytes).
    let mut bad_zstd_stream = zstd_stream_unknown_size(&enc_none);
    if bad_zstd_stream.len() > 8 {
        for b in &mut bad_zstd_stream[6..] {
            *b ^= 0x55;
        }
    }
    assert!(decode_lerc(
        &bad_zstd_stream,
        &mut out,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        &mut tracker
    )
    .is_err());

    // Tight AllocTracker inside `compress_zstd_with_guard` fails cleanly before compressing.
    let mut zstd_oom_tracker = tracker_with_limits(4, 4);
    assert!(matches!(
        compress_zstd_with_guard(&mut cctx_helper, &raw, 1, &mut Vec::new(), &mut zstd_oom_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Streaming unknown-content-size Zstd frame: valid decode + streaming cap bomb + tracker limit.
    let unknown_sz_zstd = zstd_stream_unknown_size(&enc_none);
    let mut out_stream = vec![0_u8; raw.len()];
    decode_lerc(
        &unknown_sz_zstd,
        &mut out_stream,
        &chunk,
        &LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        &mut tracker,
    )
    .unwrap();
    assert_eq!(out_stream, raw);

    let unknown_huge_zstd = zstd_stream_unknown_size(&huge_payload);
    assert!(matches!(
        zstd_decompress_test_helper(&unknown_huge_zstd, 4096, &bomb_none, &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));

    let mut small_cum = tracker_with_limits(0, 1024);
    assert!(matches!(
        zstd_decompress_test_helper(&unknown_huge_zstd, 64 * 1024, &bomb_none, &mut small_cum),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(small_cum.current_cumulated(), 0);
}

#[test]
fn test_lerc_codec_trait_and_pipeline_roundtrip() {
    let mut codec = LercCodec::new();
    assert_eq!(codec.scheme(), COMPRESSION_LERC);
    assert_eq!(codec.name(), "LERC");
    assert_eq!(codec.codec_fields().len(), 6);
    codec.set_max_ratio(25);
    assert_eq!(codec.config().max_ratio, 25);
    assert_eq!(
        codec.vget_field(TIFFTAG_LERC_PARAMETERS),
        Some(CodecFieldVal::U32Slice(vec![4, 0]))
    );

    let mut io = NoopCodecIoContext::new();
    let valid_dir = make_dir(16, 16, 3, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    assert_eq!(codec.max_compression_ratio(&valid_dir), 0);
    assert!(codec
        .linked_dir_fields(TIFFTAG_LERC_PARAMETERS, &valid_dir)
        .is_empty());
    assert_eq!(
        codec.pre_write_dir_fields(&valid_dir),
        vec![(TIFFTAG_LERC_PARAMETERS, TagValue::Long(vec![4, 0]))]
    );
    codec.setup_decode(&valid_dir, &mut io).unwrap();
    codec.setup_encode(&valid_dir).unwrap();
    codec.pre_decode(0, &valid_dir).unwrap();
    codec.pre_encode(0, &valid_dir).unwrap();

    for bad_dir in [
        make_dir(16, 16, 0, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
        make_dir(16, 16, 1, 8, SAMPLEFORMAT_UINT, 9),
        make_dir(16, 16, 1, 12, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
    ] {
        assert!(codec.setup_decode(&bad_dir, &mut io).is_err());
    }

    assert!(codec
        .vset_field(
            TIFFTAG_LERC_PARAMETERS,
            CodecFieldVal::U32Slice(vec![4, LERC_ADD_COMPRESSION_ZSTD as u32])
        )
        .unwrap());
    assert!(codec.vget_field(TIFFTAG_LERC_PARAMETERS).is_some());
    assert!(codec
        .vset_field(TIFFTAG_LERC_VERSION, CodecFieldVal::U32(4))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_LERC_ADD_COMPRESSION, CodecFieldVal::U32(2))
        .unwrap());
    assert!(!codec.vset_field(99999, CodecFieldVal::U32(0)).unwrap());
    assert!(codec
        .vset_field(TIFFTAG_LERC_VERSION, CodecFieldVal::U32(99))
        .is_err());

    assert_eq!(
        codec.linked_dir_fields(TIFFTAG_LERC_ADD_COMPRESSION, &valid_dir),
        vec![(TIFFTAG_LERC_PARAMETERS, TagValue::Long(vec![4, 2]))]
    );
    let cloned = codec.clone_codec();
    assert_eq!(cloned.scheme(), COMPRESSION_LERC);

    codec.cleanup();
    assert_eq!(
        codec.vget_field(TIFFTAG_LERC_PARAMETERS),
        Some(CodecFieldVal::U32Slice(vec![4, 0]))
    );
    assert_eq!(codec.config().max_ratio, 25);

    // Codec auto-detects Zstd-wrapped payload even after cleanup() cleared explicit add_compression.
    let mut tracker = AllocTracker::default();
    let chunk = make_chunk(10, 6, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let raw: Vec<u8> = (0..60).flat_map(|i| (i as u16 * 17).to_ne_bytes()).collect();
    let mut enc = Vec::new();
    let mut enc_codec = LercCodec::with_config(
        LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
    );
    enc_codec
        .encode_chunk(&raw, &mut enc, &chunk, &mut tracker)
        .unwrap();

    let mut bad_expected = chunk.clone();
    bad_expected.expected_decoded_bytes = 4;
    let mut out = vec![0_u8; raw.len()];
    assert!(codec
        .decode_chunk(&enc, &mut out, &bad_expected, &mut tracker)
        .is_err());
    assert!(codec
        .decode_chunk(&enc, &mut out[..2], &chunk, &mut tracker)
        .is_err());
    let mut zero_chunk = chunk.clone();
    zero_chunk.width = 0;
    assert!(codec
        .decode_chunk(&enc, &mut out, &zero_chunk, &mut tracker)
        .is_err());
    let mut bad_cfg_codec = LercCodec::with_config(LercConfig::new().with_version(2));
    assert!(bad_cfg_codec
        .decode_chunk(&enc, &mut out, &chunk, &mut tracker)
        .is_err());

    let n = codec.decode_chunk(&enc, &mut out, &chunk, &mut tracker).unwrap();
    assert_eq!(n, raw.len());
    assert_eq!(out, raw);

    // Full TiffPipeline roundtrip with Zstd-wrapped multi-band float32.
    let w = 20_u32;
    let h = 12_u32;
    let spp = 2_u16;
    let pixels: Vec<u8> = (0..(w as usize * h as usize * usize::from(spp)))
        .flat_map(|i| ((i as f32) * 0.25 - 10.0).to_ne_bytes())
        .collect();

    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(LercCodec::new()));
    let mut mem_buf = Vec::new();
    {
        let io = Box::new(MemoryIo::from_vec(Vec::new(), "lerc_mem"));
        let mut pipe = TiffPipeline::create_with_registry(io, "wl", reg.clone()).unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spp]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
            .unwrap();
        pipe.set_field(TIFFTAG_LERC_PARAMETERS, TagValue::Long(vec![4, 2]))
            .unwrap();
        pipe.set_field(TIFFTAG_LERC_MAXZERROR, TagValue::Double(vec![0.0]))
            .unwrap();
        pipe.write_encoded_strip(0, &pixels).unwrap();
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
        let mut doc = pipe.into_document().unwrap();
        let sz = doc.io_size().unwrap() as usize;
        mem_buf.resize(sz, 0);
        doc.read_raw_at(0, &mut mem_buf).unwrap();
    }

    let mut rd = TiffPipeline::open_with_options(
        Box::new(MemoryIo::from_vec(mem_buf, "lerc_mem_r")),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    let mut read_back = vec![0_u8; pixels.len()];
    assert_eq!(rd.read_encoded_strip(0, &mut read_back).unwrap(), pixels.len());
    assert_eq!(read_back, pixels);
}

#[test]
fn test_lerc_differential_system_tiffcp() {
    let tiffcp = Path::new("/usr/bin/tiffcp");
    if !tiffcp.exists() {
        return;
    }
    let tmp = TempDirGuard::new("diff");
    let raw_in = tmp.path("raw.tif");
    let lerc_sys = tmp.path("lerc_sys.tif");

    let w = 24_u32;
    let h = 16_u32;
    let pixels_u16: Vec<u16> = (0..(w as usize * h as usize))
        .map(|i| ((i * 193 + 17) & 0xffff) as u16)
        .collect();
    let raw_bytes: Vec<u8> = pixels_u16.iter().flat_map(|v| v.to_ne_bytes()).collect();

    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(LercCodec::new()));

    // Write uncompressed TIFF for tiffcp to recompress with LERC.
    {
        let mut pipe = TiffPipeline::create_with_registry(
            Box::new(FileIo::open_str(&raw_in, "wl").unwrap()),
            "wl",
            reg.clone(),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![SAMPLEFORMAT_UINT]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
            .unwrap();
        pipe.write_encoded_strip(0, &raw_bytes).unwrap();
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
        let _ = pipe.into_document().unwrap();
    }

    let status = Command::new(tiffcp)
        .args(["-c", "lerc:s2", raw_in.to_str().unwrap(), lerc_sys.to_str().unwrap()])
        .output()
        .expect("run tiffcp -c lerc:s2");
    assert!(
        status.status.success(),
        "tiffcp -c lerc:s2 failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    // 1. Decode system tiffcp LERC+Zstd file with our LercCodec.
    let mut rd = TiffPipeline::open_with_options(
        Box::new(FileIo::open_str(&lerc_sys, "r").unwrap()),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg.clone(),
    )
    .unwrap();
    let mut decoded = vec![0_u8; raw_bytes.len()];
    assert_eq!(rd.read_encoded_strip(0, &mut decoded).unwrap(), raw_bytes.len());
    assert_eq!(decoded, raw_bytes);

    // 2. Encode LERC+Deflate with our crate and decode with system `tiffcp -c none`,
    //    then read big-endian LERC from `tiffcp -B -c lerc` as well!
    let rs_lerc = tmp.path("rs_lerc.tif");
    let sys_uncomp = tmp.path("sys_uncomp.tif");
    let sys_be_lerc = tmp.path("sys_be_lerc.tif");

    {
        let mut pipe = TiffPipeline::create_with_registry(
            Box::new(FileIo::open_str(&rs_lerc, "wl").unwrap()),
            "wl",
            reg.clone(),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![16]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![1]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![SAMPLEFORMAT_UINT]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
            .unwrap();
        pipe.set_field(TIFFTAG_LERC_PARAMETERS, TagValue::Long(vec![4, 1]))
            .unwrap();
        pipe.write_encoded_strip(0, &raw_bytes).unwrap();
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
        let _ = pipe.into_document().unwrap();
    }

    let dec_out = Command::new(tiffcp)
        .args(["-c", "none", rs_lerc.to_str().unwrap(), sys_uncomp.to_str().unwrap()])
        .output()
        .expect("run tiffcp -c none");
    assert!(
        dec_out.status.success(),
        "tiffcp decode failed: {}",
        String::from_utf8_lossy(&dec_out.stderr)
    );

    let mut rd_uncomp = TiffPipeline::open_with_options(
        Box::new(FileIo::open_str(&sys_uncomp, "r").unwrap()),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg.clone(),
    )
    .unwrap();
    let mut roundtrip = vec![0_u8; raw_bytes.len()];
    assert_eq!(
        rd_uncomp.read_encoded_strip(0, &mut roundtrip).unwrap(),
        raw_bytes.len()
    );
    assert_eq!(roundtrip, raw_bytes);

    let be_out = Command::new(tiffcp)
        .args(["-B", "-c", "lerc", raw_in.to_str().unwrap(), sys_be_lerc.to_str().unwrap()])
        .output()
        .expect("run tiffcp -B -c lerc");
    assert!(
        be_out.status.success(),
        "tiffcp -B -c lerc failed: {}",
        String::from_utf8_lossy(&be_out.stderr)
    );
    let mut rd_be = TiffPipeline::open_with_options(
        Box::new(FileIo::open_str(&sys_be_lerc, "r").unwrap()),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    let mut be_decoded = vec![0_u8; raw_bytes.len()];
    assert_eq!(
        rd_be.read_encoded_strip(0, &mut be_decoded).unwrap(),
        raw_bytes.len()
    );
    assert_eq!(be_decoded, raw_bytes);
}

#[test]
fn test_lerc_float_nan_masks_and_planar_roundtrip() {
    let mut tracker = AllocTracker::default();
    let cfg = LercConfig::new();

    // 1. f32 1-spp (unaligned 7x5) with mixed finite and NaN values.
    {
        let w = 7_u32;
        let h = 5_u32;
        let chunk = make_chunk(w, h, 1, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
        let mut vals = Vec::with_capacity((w * h) as usize);
        for i in 0..(w * h) {
            if i % 4 == 1 {
                vals.push(f32::NAN);
            } else {
                vals.push((i as f32) * 1.25 - 10.0);
            }
        }
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut enc = Vec::new();
        encode_lerc(&raw, &mut enc, &chunk, &cfg, &mut tracker).unwrap();
        let after_enc = tracker.current_cumulated();

        let mut info = [0_u32; LERC_INFO_LEN];
        // SAFETY: `enc` is a valid LERC blob.
        let info_st = unsafe {
            lerc_getBlobInfo(
                enc.as_ptr(),
                enc.len() as c_uint,
                info.as_mut_ptr(),
                std::ptr::null_mut(),
                info.len() as c_int,
                0,
            )
        };
        assert_eq!(info_st, 0);
        assert_eq!(info[INFO_NMASKS], 1);

        let mut dec = vec![0_u8; raw.len()];
        assert_eq!(
            decode_lerc(&enc, &mut dec, &chunk, &cfg, &mut tracker).unwrap(),
            raw.len()
        );
        assert_eq!(tracker.current_cumulated(), after_enc);
        for (idx, chunk4) in dec.chunks_exact(4).enumerate() {
            let got = f32::from_le_bytes(chunk4.try_into().unwrap());
            if vals[idx].is_nan() {
                assert!(got.is_nan(), "expected NaN at {idx}, got {got}");
            } else {
                assert_eq!(got.to_bits(), vals[idx].to_bits());
            }
        }
        let enc_cap = enc.capacity();
        drop(enc);
        tracker.record_free(enc_cap);
        assert_eq!(tracker.current_cumulated(), 0);
    }

    // 2. f32 3-spp uniform NaN (single shared mask: nDim=3, nBands=1, nMasks=1).
    {
        let w = 6_u32;
        let h = 4_u32;
        let chunk = make_chunk(w, h, 3, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
        let mut vals = Vec::with_capacity((w * h * 3) as usize);
        for px in 0..(w * h) {
            for b in 0..3 {
                if px % 3 == 0 {
                    vals.push(f32::NAN);
                } else {
                    vals.push((px as f32) + (b as f32) * 0.5);
                }
            }
        }
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut enc = Vec::new();
        encode_lerc(&raw, &mut enc, &chunk, &cfg, &mut tracker).unwrap();

        let mut info = [0_u32; LERC_INFO_LEN];
        // SAFETY: `enc` is a valid LERC blob.
        let info_st = unsafe {
            lerc_getBlobInfo(
                enc.as_ptr(),
                enc.len() as c_uint,
                info.as_mut_ptr(),
                std::ptr::null_mut(),
                info.len() as c_int,
                0,
            )
        };
        assert_eq!(info_st, 0);
        assert_eq!(info[INFO_NDIM], 3);
        assert_eq!(info[INFO_NBANDS], 1);
        assert_eq!(info[INFO_NMASKS], 1);

        let mut dec = vec![0_u8; raw.len()];
        decode_lerc(&enc, &mut dec, &chunk, &cfg, &mut tracker).unwrap();
        for (idx, chunk4) in dec.chunks_exact(4).enumerate() {
            let got = f32::from_le_bytes(chunk4.try_into().unwrap());
            if vals[idx].is_nan() {
                assert!(got.is_nan());
            } else {
                assert_eq!(got.to_bits(), vals[idx].to_bits());
            }
        }
    }

    // 3. f32 3-spp mixed per-band NaN (planar nDim=1, nBands=3, nMasks=3) + ZIPQUALITY=12 + ZSTD.
    {
        let w = 5_u32;
        let h = 5_u32;
        let chunk = make_chunk(w, h, 3, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
        let mut vals = Vec::with_capacity((w * h * 3) as usize);
        for px in 0..(w * h) {
            for b in 0..3 {
                if (px + b) % 5 == 0 {
                    vals.push(f32::NAN);
                } else {
                    vals.push((px as f32) * 2.0 - (b as f32));
                }
            }
        }
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        for outer_cfg in [
            cfg.clone(),
            LercConfig::new()
                .with_add_compression(LERC_ADD_COMPRESSION_DEFLATE as u32)
                .with_zip_quality(12),
            LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32),
        ] {
            let mut enc = Vec::new();
            encode_lerc(&raw, &mut enc, &chunk, &outer_cfg, &mut tracker).unwrap();
            let mut dec = vec![0_u8; raw.len()];
            decode_lerc(&enc, &mut dec, &chunk, &outer_cfg, &mut tracker).unwrap();
            for (idx, chunk4) in dec.chunks_exact(4).enumerate() {
                let got = f32::from_le_bytes(chunk4.try_into().unwrap());
                if vals[idx].is_nan() {
                    assert!(got.is_nan(), "expected NaN at sample {idx}");
                } else {
                    assert_eq!(got.to_bits(), vals[idx].to_bits());
                }
            }
        }
    }

    // 4. f64 2-spp mixed per-band NaN + all-NaN blob.
    {
        let w = 4_u32;
        let h = 4_u32;
        let chunk = make_chunk(w, h, 2, 64, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
        let mut vals = Vec::with_capacity((w * h * 2) as usize);
        for px in 0..(w * h) {
            vals.push(if px % 3 == 0 {
                f64::NAN
            } else {
                (px as f64) * 0.125
            });
            vals.push(if px % 3 == 1 {
                f64::NAN
            } else {
                -(px as f64) * 3.5
            });
        }
        let raw: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut enc = Vec::new();
        encode_lerc(&raw, &mut enc, &chunk, &cfg, &mut tracker).unwrap();
        let mut dec = vec![0_u8; raw.len()];
        decode_lerc(&enc, &mut dec, &chunk, &cfg, &mut tracker).unwrap();
        for (idx, chunk8) in dec.chunks_exact(8).enumerate() {
            let got = f64::from_le_bytes(chunk8.try_into().unwrap());
            if vals[idx].is_nan() {
                assert!(got.is_nan());
            } else {
                assert_eq!(got.to_bits(), vals[idx].to_bits());
            }
        }

        // All-NaN f64 chunk.
        let all_nan = vec![f64::NAN; (w * h * 2) as usize];
        let all_nan_bytes: Vec<u8> = all_nan.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut enc_nan = Vec::new();
        encode_lerc(&all_nan_bytes, &mut enc_nan, &chunk, &cfg, &mut tracker).unwrap();
        let mut dec_nan = vec![0_u8; all_nan_bytes.len()];
        decode_lerc(&enc_nan, &mut dec_nan, &chunk, &cfg, &mut tracker).unwrap();
        for chunk8 in dec_nan.chunks_exact(8) {
            assert!(f64::from_le_bytes(chunk8.try_into().unwrap()).is_nan());
        }
    }

    // 5. PLANARCONFIG_SEPARATE f32 NaN via TiffPipeline + differential check with system tiffcp.
    {
        let reg = CodecRegistry::new();
        reg.register_codec(Box::new(LercCodec::new()));
        let w = 8_u32;
        let h = 4_u32;
        let plane0: Vec<f32> = (0..(w * h))
            .map(|i| if i % 5 == 0 { f32::NAN } else { i as f32 })
            .collect();
        let plane1: Vec<f32> = (0..(w * h))
            .map(|i| if i % 4 == 2 { f32::NAN } else { -(i as f32) })
            .collect();
        let b0: Vec<u8> = plane0.iter().flat_map(|v| v.to_le_bytes()).collect();
        let b1: Vec<u8> = plane1.iter().flat_map(|v| v.to_le_bytes()).collect();

        let io = Box::new(MemoryIo::from_vec(Vec::new(), "lerc_sep_nan"));
        let mut pipe = TiffPipeline::create_with_registry(io, "wl", reg.clone()).unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![2]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![PHOTOMETRIC_MINISBLACK]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_SEPARATE]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
            .unwrap();
        pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
            .unwrap();
        pipe.write_encoded_strip(0, &b0).unwrap();
        pipe.write_encoded_strip(1, &b1).unwrap();
        pipe.write_directory().unwrap();
        pipe.flush().unwrap();
        let mut doc = pipe.into_document().unwrap();
        let sz = doc.io_size().unwrap() as usize;
        let mut bytes = vec![0_u8; sz];
        doc.read_raw_at(0, &mut bytes).unwrap();

        let mut rd = TiffPipeline::open_with_options(
            Box::new(MemoryIo::from_vec(bytes, "lerc_sep_nan_r")),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        for (strip, expected_vals) in [(0_u32, &plane0), (1_u32, &plane1)] {
            let mut got = vec![0_u8; b0.len()];
            assert_eq!(rd.read_encoded_strip(strip, &mut got).unwrap(), b0.len());
            for (idx, chunk4) in got.chunks_exact(4).enumerate() {
                let v = f32::from_le_bytes(chunk4.try_into().unwrap());
                if expected_vals[idx].is_nan() {
                    assert!(v.is_nan());
                } else {
                    assert_eq!(v.to_bits(), expected_vals[idx].to_bits());
                }
            }
        }

        // System tiffcp f32 NaN differential check (if installed).
        let tiffcp = Path::new("/usr/bin/tiffcp");
        if tiffcp.exists() {
            let tmp = TempDirGuard::new("f32_nan");
            let rs_tif = tmp.path("rs_nan.tif");
            let sys_none = tmp.path("sys_nan_none.tif");
            let sys_lerc = tmp.path("sys_nan_lerc.tif");
            let contig_vals: Vec<f32> = (0..(w * h * 3))
                .map(|i| if i % 7 == 0 { f32::NAN } else { (i as f32) * 0.5 })
                .collect();
            let contig_bytes: Vec<u8> = contig_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
            {
                let mut pw = TiffPipeline::create_with_registry(
                    Box::new(FileIo::open_str(&rs_tif, "wl").unwrap()),
                    "wl",
                    reg.clone(),
                )
                .unwrap();
                pw.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
                    .unwrap();
                pw.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
                    .unwrap();
                pw.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]))
                    .unwrap();
                pw.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
                    .unwrap();
                pw.set_field(
                    TIFFTAG_SAMPLEFORMAT,
                    TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]),
                )
                .unwrap();
                pw.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
                    .unwrap();
                pw.set_field(
                    TIFFTAG_PLANARCONFIG,
                    TagValue::Short(vec![PLANARCONFIG_CONTIG]),
                )
                .unwrap();
                pw.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
                    .unwrap();
                pw.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
                    .unwrap();
                pw.write_encoded_strip(0, &contig_bytes).unwrap();
                pw.write_directory().unwrap();
                pw.flush().unwrap();
                let _ = pw.into_document().unwrap();
            }
            let dec_out = Command::new(tiffcp)
                .args(["-c", "none", rs_tif.to_str().unwrap(), sys_none.to_str().unwrap()])
                .output()
                .expect("run tiffcp -c none on f32 NaN");
            assert!(
                dec_out.status.success(),
                "tiffcp f32 NaN decode failed: {}",
                String::from_utf8_lossy(&dec_out.stderr)
            );
            let enc_out = Command::new(tiffcp)
                .args(["-c", "lerc", sys_none.to_str().unwrap(), sys_lerc.to_str().unwrap()])
                .output()
                .expect("run tiffcp -c lerc on f32 NaN");
            assert!(
                enc_out.status.success(),
                "tiffcp f32 NaN encode failed: {}",
                String::from_utf8_lossy(&enc_out.stderr)
            );
            let mut rd_sys = TiffPipeline::open_with_options(
                Box::new(FileIo::open_str(&sys_lerc, "r").unwrap()),
                "r",
                OpenOptions::default(),
                Arc::new(NoopDiagnosticHandler),
                reg,
            )
            .unwrap();
            let mut sys_got = vec![0_u8; contig_bytes.len()];
            assert_eq!(
                rd_sys.read_encoded_strip(0, &mut sys_got).unwrap(),
                contig_bytes.len()
            );
            for (idx, chunk4) in sys_got.chunks_exact(4).enumerate() {
                let got = f32::from_le_bytes(chunk4.try_into().unwrap());
                if contig_vals[idx].is_nan() {
                    assert!(got.is_nan());
                } else {
                    assert_eq!(got.to_bits(), contig_vals[idx].to_bits());
                }
            }
        }
    }
}

#[test]
fn test_lerc_unassoc_alpha_mask_optimization_and_tiffcp_diff() {
    let w = 8_u32;
    let h = 4_u32;
    let dir = CodecDirSnapshot {
        extra_samples: vec![EXTRASAMPLE_UNASSALPHA],
        ..make_dir(w, h, 4, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG)
    };
    let chunk = make_chunk(w, h, 4, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut codec = LercCodec::new();
    let mut io = NoopCodecIoContext::new();
    let mut tracker = AllocTracker::default();

    // Case A: binary 0/255 alpha strips alpha channel into LERC validity mask (nDim=3, nMasks=1).
    let mut rgba_0_255 = Vec::with_capacity((w * h * 4) as usize);
    for i in 0..(w * h) {
        let opaque = i % 3 != 0;
        rgba_0_255.push((i as u8).wrapping_mul(17));
        rgba_0_255.push((i as u8).wrapping_mul(31));
        rgba_0_255.push((i as u8).wrapping_mul(53));
        rgba_0_255.push(if opaque { 255 } else { 0 });
    }
    codec.setup_encode(&dir).unwrap();
    codec.pre_encode(0, &dir).unwrap();
    let mut enc_0_255 = Vec::new();
    codec
        .encode_chunk(&rgba_0_255, &mut enc_0_255, &chunk, &mut tracker)
        .unwrap();

    let mut info = [0_u32; LERC_INFO_LEN];
    // SAFETY: `enc_0_255` is a valid LERC blob.
    let st_0_255 = unsafe {
        lerc_getBlobInfo(
            enc_0_255.as_ptr(),
            enc_0_255.len() as c_uint,
            info.as_mut_ptr(),
            std::ptr::null_mut(),
            info.len() as c_int,
            0,
        )
    };
    assert_eq!(st_0_255, 0);
    assert_eq!(info[INFO_NDIM], 3);
    assert_eq!(info[INFO_NMASKS], 1);

    codec.setup_decode(&dir, &mut io).unwrap();
    codec.pre_decode(0, &dir).unwrap();
    let mut dec_0_255 = vec![0_u8; rgba_0_255.len()];
    codec
        .decode_chunk(&enc_0_255, &mut dec_0_255, &chunk, &mut tracker)
        .unwrap();
    for px in 0..(w * h) as usize {
        let base = px * 4;
        if rgba_0_255[base + 3] == 255 {
            assert_eq!(&dec_0_255[base..base + 4], &rgba_0_255[base..base + 4]);
        } else {
            assert_eq!(&dec_0_255[base..base + 4], &[0, 0, 0, 0]);
        }
    }

    // Case B: all-255 alpha emits nDim=3, nMasks=0 and restores full RGBA cleanly.
    let mut rgba_opaque = rgba_0_255.clone();
    for px in 0..(w * h) as usize {
        rgba_opaque[px * 4 + 3] = 255;
    }
    let mut enc_opaque = Vec::new();
    codec
        .encode_chunk(&rgba_opaque, &mut enc_opaque, &chunk, &mut tracker)
        .unwrap();
    // SAFETY: `enc_opaque` is a valid LERC blob.
    let st_opaque = unsafe {
        lerc_getBlobInfo(
            enc_opaque.as_ptr(),
            enc_opaque.len() as c_uint,
            info.as_mut_ptr(),
            std::ptr::null_mut(),
            info.len() as c_int,
            0,
        )
    };
    assert_eq!(st_opaque, 0);
    assert_eq!(info[INFO_NDIM], 3);
    assert_eq!(info[INFO_NMASKS], 0);
    let mut dec_opaque = vec![0_u8; rgba_opaque.len()];
    codec
        .decode_chunk(&enc_opaque, &mut dec_opaque, &chunk, &mut tracker)
        .unwrap();
    assert_eq!(dec_opaque, rgba_opaque);

    // Case C: partial alpha (128) keeps 4 samples natively without alpha-stripping.
    let mut rgba_mixed = rgba_0_255.clone();
    rgba_mixed[7] = 128;
    let mut enc_mixed = Vec::new();
    codec
        .encode_chunk(&rgba_mixed, &mut enc_mixed, &chunk, &mut tracker)
        .unwrap();
    // SAFETY: `enc_mixed` is a valid LERC blob.
    let st_mixed = unsafe {
        lerc_getBlobInfo(
            enc_mixed.as_ptr(),
            enc_mixed.len() as c_uint,
            info.as_mut_ptr(),
            std::ptr::null_mut(),
            info.len() as c_int,
            0,
        )
    };
    assert_eq!(st_mixed, 0);
    assert_eq!(info[INFO_NDIM], 4);
    assert_eq!(info[INFO_NMASKS], 0);
    let mut dec_mixed = vec![0_u8; rgba_mixed.len()];
    codec
        .decode_chunk(&enc_mixed, &mut dec_mixed, &chunk, &mut tracker)
        .unwrap();
    assert_eq!(dec_mixed, rgba_mixed);

    // Differential check vs system tiffcp on unassociated RGBA (if installed).
    let tiffcp = Path::new("/usr/bin/tiffcp");
    if tiffcp.exists() {
        let reg = CodecRegistry::new();
        reg.register_codec(Box::new(LercCodec::new()));
        let tmp = TempDirGuard::new("rgba_unassalpha");
        let sys_lerc = tmp.path("sys_rgba.tif");
        let sys_none = tmp.path("sys_none.tif");
        let rs_rgba = tmp.path("rs_rgba.tif");
        {
            let mut pw = TiffPipeline::create_with_registry(
                Box::new(FileIo::open_str(&rs_rgba, "wl").unwrap()),
                "wl",
                reg.clone(),
            )
            .unwrap();
            pw.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![w]))
                .unwrap();
            pw.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![h]))
                .unwrap();
            pw.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
                .unwrap();
            pw.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![4]))
                .unwrap();
            pw.set_field(
                TIFFTAG_SAMPLEFORMAT,
                TagValue::Short(vec![SAMPLEFORMAT_UINT]),
            )
            .unwrap();
            pw.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
                .unwrap();
            pw.set_field(
                TIFFTAG_PLANARCONFIG,
                TagValue::Short(vec![PLANARCONFIG_CONTIG]),
            )
            .unwrap();
            pw.set_field(
                TIFFTAG_EXTRASAMPLES,
                TagValue::Short(vec![EXTRASAMPLE_UNASSALPHA]),
            )
            .unwrap();
            pw.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![h]))
                .unwrap();
            pw.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_LERC]))
                .unwrap();
            pw.write_encoded_strip(0, &rgba_0_255).unwrap();
            pw.write_directory().unwrap();
            pw.flush().unwrap();
            let _ = pw.into_document().unwrap();
        }
        let dec_out = Command::new(tiffcp)
            .args(["-c", "none", rs_rgba.to_str().unwrap(), sys_none.to_str().unwrap()])
            .output()
            .expect("run tiffcp -c none on RGBA");
        assert!(
            dec_out.status.success(),
            "tiffcp decode RGBA LERC failed: {}",
            String::from_utf8_lossy(&dec_out.stderr)
        );
        let enc_out = Command::new(tiffcp)
            .args(["-c", "lerc", sys_none.to_str().unwrap(), sys_lerc.to_str().unwrap()])
            .output()
            .expect("run tiffcp -c lerc on RGBA");
        assert!(
            enc_out.status.success(),
            "tiffcp encode RGBA LERC failed: {}",
            String::from_utf8_lossy(&enc_out.stderr)
        );
        let mut rd_sys = TiffPipeline::open_with_options(
            Box::new(FileIo::open_str(&sys_lerc, "r").unwrap()),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg,
        )
        .unwrap();
        let mut got = vec![0_u8; rgba_0_255.len()];
        assert_eq!(rd_sys.read_encoded_strip(0, &mut got).unwrap(), got.len());
        for px in 0..(w * h) as usize {
            let base = px * 4;
            if rgba_0_255[base + 3] == 255 {
                assert_eq!(&got[base..base + 4], &rgba_0_255[base..base + 4]);
            } else {
                assert_eq!(got[base + 3], 0);
            }
        }
    }
}

#[test]
fn test_lerc_multi_band_masks_and_crafted_blobs() {
    let mut tracker = AllocTracker::default();
    let cfg = LercConfig::new();
    let w = 4_u32;
    let h = 4_u32;
    let n_px = (w * h) as usize;

    // 1. u16 nDim=1, nBands=3 with nMasks=1 and nMasks=3.
    let planar_u16: Vec<u16> = (0..(n_px * 3)).map(|i| (i as u16) * 11 + 7).collect();
    for n_masks in [1_i32, 3_i32] {
        let mut masks = vec![1_u8; n_px * (n_masks as usize)];
        for m in 0..(n_masks as usize) {
            masks[m * n_px + m] = 0;
            masks[m * n_px + 5 + m] = 0;
        }
        let mut blob = vec![0_u8; 4096];
        let mut written: c_uint = 0;
        // SAFETY: Buffers and counts match LERC planar u16 layout.
        let status = unsafe {
            lerc_encode_4D(
                planar_u16.as_ptr().cast::<c_void>(),
                LercDataType::UShort as c_uint,
                1,
                w as c_int,
                h as c_int,
                3,
                n_masks,
                masks.as_ptr(),
                0.0,
                blob.as_mut_ptr(),
                blob.len() as c_uint,
                &mut written,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(status, 0);
        blob.truncate(written as usize);

        let chunk = make_chunk(w, h, 3, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
        let mut out = vec![0_u8; n_px * 3 * 2];
        assert_eq!(
            decode_lerc(&blob, &mut out, &chunk, &cfg, &mut tracker).unwrap(),
            out.len()
        );
        for px in 0..n_px {
            for b in 0..3 {
                let valid = if n_masks == 1 {
                    masks[px] != 0
                } else {
                    masks[b * n_px + px] != 0
                };
                let got = u16::from_le_bytes(out[(px * 3 + b) * 2..(px * 3 + b + 1) * 2].try_into().unwrap());
                if valid {
                    assert_eq!(got, planar_u16[b * n_px + px]);
                } else {
                    assert_eq!(got, 0);
                }
            }
        }
    }

    // 2. f32 nDim=1, nBands=3, nMasks=1: invalid mask pixels become NaN in all 3 interleaved bands.
    {
        let planar_f32: Vec<f32> = (0..(n_px * 3)).map(|i| (i as f32) + 1.5).collect();
        let mut mask = vec![1_u8; n_px];
        mask[2] = 0;
        mask[9] = 0;
        let mut blob = vec![0_u8; 4096];
        let mut written: c_uint = 0;
        // SAFETY: Buffers and counts match LERC planar f32 layout.
        let rc_f32 = unsafe {
            lerc_encode_4D(
                planar_f32.as_ptr().cast::<c_void>(),
                LercDataType::Float as c_uint,
                1,
                w as c_int,
                h as c_int,
                3,
                1,
                mask.as_ptr(),
                0.0,
                blob.as_mut_ptr(),
                blob.len() as c_uint,
                &mut written,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc_f32, 0);
        blob.truncate(written as usize);
        let chunk = make_chunk(w, h, 3, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
        let mut out = vec![0_u8; n_px * 3 * 4];
        decode_lerc(&blob, &mut out, &chunk, &cfg, &mut tracker).unwrap();
        for px in 0..n_px {
            for b in 0..3 {
                let off = (px * 3 + b) * 4;
                let got = f32::from_le_bytes(out[off..off + 4].try_into().unwrap());
                if mask[px] == 0 {
                    assert!(got.is_nan());
                } else {
                    assert_eq!(got.to_bits(), planar_f32[b * n_px + px].to_bits());
                }
            }
        }
    }

    // 3. Crafted error blobs: nUsesNoData != 0, trailing byte (blobSize != len), unsupported mask/band count.
    let single_u8: Vec<u8> = (0..n_px).map(|i| i as u8).collect();
    let chunk_u8_1 = make_chunk(w, h, 1, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut nodata_data: Vec<u8> = (0..(n_px * 2)).map(|i| ((i % 10) + 1) as u8).collect();
    nodata_data[0] = 255;
    let chunk_u8_2 = make_chunk(w, h, 2, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut nodata_blob = vec![0_u8; 4096];
    let mut written: c_uint = 0;
    let uses_nodata = [1_u8];
    let nodata_val = [255.0_f64];
    // SAFETY: Valid LERC 4D encode with mixed valid/nodata values inside pixel 0 (triggers nUsesNoData=1).
    let rc_nd = unsafe {
        lerc_encode_4D(
            nodata_data.as_ptr().cast::<c_void>(),
            LercDataType::UChar as c_uint,
            2,
            w as c_int,
            h as c_int,
            1,
            0,
            std::ptr::null(),
            0.0,
            nodata_blob.as_mut_ptr(),
            nodata_blob.len() as c_uint,
            &mut written,
            uses_nodata.as_ptr(),
            nodata_val.as_ptr(),
        )
    };
    assert_eq!(rc_nd, 0);
    nodata_blob.truncate(written as usize);
    let mut out1 = vec![0_u8; n_px];
    let mut out2 = vec![0_u8; n_px * 2];
    let before_nd = tracker.current_cumulated();
    let nodata_err = decode_lerc(&nodata_blob, &mut out2, &chunk_u8_2, &cfg, &mut tracker)
        .unwrap_err()
        .to_string();
    assert!(nodata_err.contains("usesNoData=1"), "unexpected: {nodata_err}");
    assert_eq!(tracker.current_cumulated(), before_nd);

    let mut clean_blob = Vec::new();
    encode_lerc(&single_u8, &mut clean_blob, &chunk_u8_1, &cfg, &mut tracker).unwrap();
    clean_blob.push(0xAA);
    assert!(decode_lerc(&clean_blob, &mut out1, &chunk_u8_1, &cfg, &mut tracker).is_err());
    let clean_cap = clean_blob.capacity();
    drop(clean_blob);
    tracker.record_free(clean_cap);

    // nBands=3 with nMasks=2 is unsupported by TIFF-in-LERC (nMasks must be 0, 1, or nBands).
    let masks2 = vec![1_u8; n_px * 2];
    let mut bad_mask_blob = vec![0_u8; 4096];
    let mut written2: c_uint = 0;
    // SAFETY: Encodes nMasks=2 across 3 bands via libLerc C API.
    let rc_m2 = unsafe {
        lerc_encode_4D(
            planar_u16.as_ptr().cast::<c_void>(),
            LercDataType::UShort as c_uint,
            1,
            w as c_int,
            h as c_int,
            3,
            2,
            masks2.as_ptr(),
            0.0,
            bad_mask_blob.as_mut_ptr(),
            bad_mask_blob.len() as c_uint,
            &mut written2,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if rc_m2 == 0 {
        bad_mask_blob.truncate(written2 as usize);
        let chunk3 = make_chunk(w, h, 3, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
        let mut out3 = vec![0_u8; n_px * 3 * 2];
        assert!(decode_lerc(&bad_mask_blob, &mut out3, &chunk3, &cfg, &mut tracker).is_err());
    }

    // Wrong nDim / nBands combination rejected cleanly.
    let chunk_u16_4 = make_chunk(w, h, 4, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut blob_3bands = vec![0_u8; 4096];
    let mut w3: c_uint = 0;
    // SAFETY: Encodes 3-band blob then decodes expecting 4 samples per pixel.
    let rc_b3 = unsafe {
        lerc_encode_4D(
            planar_u16.as_ptr().cast::<c_void>(),
            LercDataType::UShort as c_uint,
            1,
            w as c_int,
            h as c_int,
            3,
            0,
            std::ptr::null(),
            0.0,
            blob_3bands.as_mut_ptr(),
            blob_3bands.len() as c_uint,
            &mut w3,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(rc_b3, 0);
    blob_3bands.truncate(w3 as usize);
    let mut out4 = vec![0_u8; n_px * 4 * 2];
    assert!(decode_lerc(&blob_3bands, &mut out4, &chunk_u16_4, &cfg, &mut tracker).is_err());
    assert_eq!(tracker.current_cumulated(), 0);
}

#[test]
fn test_lerc_single_pass_fallback_zstd_window_max_and_guards() {
    let mut tracker = AllocTracker::default();
    let cfg = LercConfig::new();

    // 1. Force BufferTooSmall fallback inside `encode_raw_lerc_into_spare` with `initial_cap = 8`.
    let w = 64_u32;
    let h = 32_u32;
    let pixels: Vec<u8> = (0..(w * h * 2) as usize)
        .map(|i| ((i.wrapping_mul(29)) ^ (i >> 3)) as u8)
        .collect();
    let mut out = Vec::new();
    let written = encode_raw_lerc_into_spare(
        pixels.as_ptr().cast::<c_void>(),
        LercDataType::UShort,
        1,
        w as c_int,
        h as c_int,
        1,
        0,
        std::ptr::null(),
        &cfg,
        8,
        &mut out,
        &mut tracker,
        None,
    )
    .unwrap();
    assert!(written > 8);
    assert_eq!(out.len(), written);
    let chunk = make_chunk(w, h, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut decoded = vec![0_u8; pixels.len()];
    decode_lerc(&out, &mut decoded, &chunk, &cfg, &mut tracker).unwrap();
    assert_eq!(decoded, pixels);
    let out_cap = out.capacity();
    drop(out);
    tracker.record_free(out_cap);
    assert_eq!(tracker.current_cumulated(), 0);

    // 2. ZSTD_D_WINDOW_LOG_MAX limit enforcement: compress a LERC blob with ZSTD_C_WINDOW_LOG=18
    //    (256 KiB window), then decode under `max_single = 8192` -> AllocationLimitExceeded.
    let big_w = 256_u32;
    let big_h = 256_u32;
    let big_chunk = make_chunk(big_w, big_h, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let big_pixels: Vec<u8> = (0..(big_w * big_h * 2) as usize)
        .map(|i| ((i.wrapping_mul(131)) ^ (i >> 5)) as u8)
        .collect();
    let mut raw_lerc = Vec::new();
    encode_lerc(&big_pixels, &mut raw_lerc, &big_chunk, &cfg, &mut tracker).unwrap();

    let cctx = ZstdCCtxGuard::new().unwrap();
    // SAFETY: `cctx.ptr` is valid; setting windowLog=18 for test frame.
    let rc_set = unsafe { ZSTD_CCtx_setParameter(cctx.ptr.as_ptr(), ZSTD_C_WINDOW_LOG, 18) };
    // SAFETY: `ZSTD_isError` inspects return code by value.
    assert_eq!(unsafe { ZSTD_isError(rc_set) }, 0);
    // SAFETY: `ZSTD_compressBound` is a pure size query.
    let bound = unsafe { ZSTD_compressBound(raw_lerc.len()) };
    let mut big_zstd = vec![0_u8; bound];
    // SAFETY: Buffers and context are properly bounded.
    let zsz = unsafe {
        ZSTD_compress2(
            cctx.ptr.as_ptr(),
            big_zstd.as_mut_ptr().cast::<c_void>(),
            big_zstd.len(),
            raw_lerc.as_ptr().cast::<c_void>(),
            raw_lerc.len(),
        )
    };
    // SAFETY: `ZSTD_isError` inspects return code by value.
    assert_eq!(unsafe { ZSTD_isError(zsz) }, 0);
    big_zstd.truncate(zsz);

    let mut limited_tracker = tracker_with_limits(8192, 0);
    let mut big_dctx = None;
    let mut zbuf = Vec::new();
    let mut zguard = BlobBufGuard::new(&mut zbuf, &mut limited_tracker);
    let err = decompress_zstd_into_guard(
        &mut big_dctx,
        &big_zstd,
        usize::MAX,
        &CompressionBombGuard::new(0, 0),
        &mut zguard,
    )
    .unwrap_err();
    drop(zguard);
    assert!(
        matches!(err, TiffError::AllocationLimitExceeded { .. }),
        "expected AllocationLimitExceeded for large ZSTD window, got {err:?}"
    );
    assert_eq!(limited_tracker.current_cumulated(), 0);

    // 3. ZSTD empty frame (fcs == 0), truncated known-size frame, truncated unknown-size stream.
    let empty_zstd = {
        let mut empty_dst = vec![0_u8; 64];
        let empty_cctx = ZstdCCtxGuard::new().unwrap();
        let src: [u8; 0] = [];
        // SAFETY: Compresses empty 0-byte ZSTD frame with known Content_Size=0.
        let n = unsafe {
            ZSTD_compress2(
                empty_cctx.ptr.as_ptr(),
                empty_dst.as_mut_ptr().cast::<c_void>(),
                empty_dst.len(),
                src.as_ptr().cast::<c_void>(),
                0,
            )
        };
        // SAFETY: `ZSTD_isError` inspects return code by value.
        assert_eq!(unsafe { ZSTD_isError(n) }, 0);
        empty_dst.truncate(n);
        empty_dst
    };
    let zerr_empty = zstd_decompress_test_helper(
        &empty_zstd,
        4096,
        &CompressionBombGuard::new(0, 0),
        &mut tracker,
    )
    .unwrap_err();
    assert!(zerr_empty.to_string().contains("Empty ZSTD payload"));

    // Truncated known-size frame triggers stagnation check inside known-size loop.
    let known_frame = {
        let mut d = Vec::new();
        let mut fresh_cctx = ZstdCCtxGuard::new().unwrap();
        compress_zstd_with_guard(&mut fresh_cctx, &raw_lerc[..1024], 3, &mut d, &mut tracker)
            .unwrap();
        d
    };
    let trunc_known = &known_frame[..known_frame.len() - 2];
    let zerr_known = zstd_decompress_test_helper(
        trunc_known,
        raw_lerc.len() + 64,
        &CompressionBombGuard::new(0, 0),
        &mut tracker,
    )
    .unwrap_err();
    assert!(zerr_known.to_string().contains("Truncated or stalled"));
    let kf_cap = known_frame.capacity();
    drop(known_frame);
    tracker.record_free(kf_cap);

    // Truncated unknown-size stream triggers stagnation check inside streaming loop.
    let unk_stream = zstd_stream_unknown_size(&raw_lerc[..1024]);
    let zerr_unk = zstd_decompress_test_helper(
        &unk_stream[..unk_stream.len() - 2],
        raw_lerc.len() + 64,
        &CompressionBombGuard::new(0, 0),
        &mut tracker,
    )
    .unwrap_err();
    assert!(zerr_unk.to_string().contains("Truncated or stalled"));

    // 4. LERC+Deflate OOM & max_ratio bomb guard.
    let cfg_def = LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_DEFLATE as u32);
    let mut enc_def = Vec::new();
    encode_lerc(
        &raw_lerc[..2048],
        &mut enc_def,
        &make_chunk(32, 32, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG),
        &cfg_def,
        &mut tracker,
    )
    .unwrap();
    let chunk_def = make_chunk(32, 32, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut out_def = vec![0_u8; 2048];
    let mut oom_tracker = tracker_with_limits(8, 8);
    assert!(decode_lerc(&enc_def, &mut out_def, &chunk_def, &cfg_def, &mut oom_tracker).is_err());
    let bomb_def = LercConfig::new()
        .with_add_compression(LERC_ADD_COMPRESSION_DEFLATE as u32)
        .with_max_ratio(1);
    assert!(matches!(
        decode_lerc(&enc_def, &mut out_def, &chunk_def, &bomb_def, &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    let enc_def_cap = enc_def.capacity();
    drop(enc_def);
    tracker.record_free(enc_def_cap);
    let raw_lerc_cap = raw_lerc.capacity();
    drop(raw_lerc);
    tracker.record_free(raw_lerc_cap);
    assert_eq!(tracker.current_cumulated(), 0);

    // 5. width > i32::MAX fails chunk validation cleanly.
    let huge_w_chunk = make_chunk((i32::MAX as u32) + 1, 1, 1, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    assert!(encode_lerc(&[0_u8; 8], &mut Vec::new(), &huge_w_chunk, &cfg, &mut tracker).is_err());

    // 6. Multi-chunk context/buffer reuse via LercCodec does not leak AllocTracker bytes.
    let mut codec = LercCodec::new();
    let dir = make_dir(w, h, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut io = NoopCodecIoContext::new();
    codec.setup_encode(&dir).unwrap();
    codec.setup_decode(&dir, &mut io).unwrap();
    for round in 0..8_u32 {
        let add_comp = match round % 3 {
            0 => LERC_ADD_COMPRESSION_NONE,
            1 => LERC_ADD_COMPRESSION_DEFLATE,
            _ => LERC_ADD_COMPRESSION_ZSTD,
        };
        codec
            .vset_field(
                TIFFTAG_LERC_ADD_COMPRESSION,
                CodecFieldVal::U32(add_comp as u32),
            )
            .unwrap();
        codec.pre_encode(0, &dir).unwrap();
        let mut chunk_enc = Vec::new();
        codec
            .encode_chunk(&pixels, &mut chunk_enc, &chunk, &mut tracker)
            .unwrap();
        let after_enc = tracker.current_cumulated();
        codec.pre_decode(0, &dir).unwrap();
        let mut chunk_dec = vec![0_u8; pixels.len()];
        assert_eq!(
            codec
                .decode_chunk(&chunk_enc, &mut chunk_dec, &chunk, &mut tracker)
                .unwrap(),
            pixels.len()
        );
        assert_eq!(tracker.current_cumulated(), after_enc);
        assert!(codec
            .decode_chunk(&chunk_enc[..chunk_enc.len() - 1], &mut chunk_dec, &chunk, &mut tracker)
            .is_err());
        assert_eq!(tracker.current_cumulated(), after_enc);
        assert_eq!(chunk_dec, pixels);
        let chunk_cap = chunk_enc.capacity();
        drop(chunk_enc);
        tracker.record_free(chunk_cap);
        assert_eq!(
            tracker.current_cumulated(),
            0,
            "AllocTracker leaked on round {round}"
        );
    }
    let cloned = codec.clone();
    assert_eq!(cloned.config(), codec.config());
    codec.cleanup();
}

#[test]
fn test_lerc_branch_and_oom_coverage() {
    let mut tracker = AllocTracker::default();
    let cfg = LercConfig::new();

    // LercCodec Default + Debug + invalid dir checks across setup_encode/pre_encode/pre_decode.
    let mut def_codec = LercCodec::default();
    assert!(!format!("{def_codec:?}").is_empty());
    let mut bad_dir = make_dir(4, 4, 1, 12, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    assert!(def_codec.setup_encode(&bad_dir).is_err());
    assert!(def_codec.pre_encode(0, &bad_dir).is_err());
    assert!(def_codec.pre_decode(0, &bad_dir).is_err());
    bad_dir.bits_per_sample = 8;

    // ZSTD low-level helper errors: check_zstd_code error, window_log_max below min_bytes,
    // BlobBufGuard freeing oversized pre-allocated buffer on drop, and known-size stream error.
    assert!(check_zstd_code(usize::MAX, "test_op").is_err());
    assert!(matches!(
        ZstdCodec::compute_window_log_max(&tracker_with_limits(1, 0)),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    {
        let mut oversized = Vec::with_capacity(2048);
        let mut lim = tracker_with_limits(1024, 0);
        let mut guard = BlobBufGuard::new(&mut oversized, &mut lim);
        guard.reserve_for_use(128).unwrap();
        guard.reserve_for_use(64).unwrap();
        drop(guard);
        assert_eq!(oversized.capacity(), 0);
        assert_eq!(lim.current_cumulated(), 0);
    }

    // ZSTD bomb guard hit via CompressionBombGuard::new(1, 0) on both known-size & unknown-size.
    {
        let payload = vec![0x42_u8; 4096];
        let mut kcctx = ZstdCCtxGuard::new().unwrap();
        let mut kf = Vec::new();
        compress_zstd_with_guard(&mut kcctx, &payload, 3, &mut kf, &mut tracker).unwrap();
        let kf_cap = kf.capacity();
        assert!(matches!(
            zstd_decompress_test_helper(&kf, usize::MAX, &CompressionBombGuard::new(1, 0), &mut tracker),
            Err(TiffError::CompressionBomb { .. })
        ));
        drop(kf);
        tracker.record_free(kf_cap);

        let uf = zstd_stream_unknown_size(&payload);
        assert!(matches!(
            zstd_decompress_test_helper(&uf, usize::MAX, &CompressionBombGuard::new(1, 0), &mut tracker),
            Err(TiffError::CompressionBomb { .. })
        ));
    }

    // Corrupt known-size ZSTD frame inside decompress_zstd_into_guard loop (`ZSTD_isError(rc)`).
    let sample_chunk = make_chunk(32, 32, 1, 16, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let sample_data: Vec<u8> = (0..(32 * 32 * 2) as usize)
        .map(|i| (i.wrapping_mul(37) ^ (i >> 2)) as u8)
        .collect();
    let mut raw_sample_lerc = Vec::new();
    encode_lerc(&sample_data, &mut raw_sample_lerc, &sample_chunk, &cfg, &mut tracker).unwrap();
    let raw_sample_cap = raw_sample_lerc.capacity();
    let mut known_bad = Vec::new();
    let mut cctx = ZstdCCtxGuard::new().unwrap();
    compress_zstd_with_guard(&mut cctx, &raw_sample_lerc, 3, &mut known_bad, &mut tracker)
        .unwrap();
    let known_bad_cap = known_bad.capacity();
    assert!(known_bad.len() > 10);
    for b in &mut known_bad[9..] {
        *b ^= 0x55;
    }
    assert!(zstd_decompress_test_helper(
        &known_bad,
        raw_sample_lerc.len() + 64,
        &CompressionBombGuard::unlimited(),
        &mut tracker
    )
    .is_err());
    drop(known_bad);
    tracker.record_free(known_bad_cap);
    drop(raw_sample_lerc);
    tracker.record_free(raw_sample_cap);

    // Outer ZSTD encode failing inside `encode_raw_lerc_into_spare` via tight tracker.
    let zstd_cfg = LercConfig::new().with_add_compression(LERC_ADD_COMPRESSION_ZSTD as u32);
    let small_u8 = vec![1_u8; 16];
    let small_chunk = make_chunk(4, 4, 1, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    assert!(matches!(
        encode_lerc(
            &small_u8,
            &mut Vec::new(),
            &small_chunk,
            &zstd_cfg,
            &mut tracker_with_limits(64, 64)
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Unaligned f32 uniform-NaN encode (exercises `alloc_aligned_u64` copy and OOM cleanup).
    #[repr(align(8))]
    struct AlignedPad([u8; 24 * 4 + 1]);
    let f32_vals: Vec<f32> = (0..24)
        .map(|i| if i % 5 == 0 { f32::NAN } else { i as f32 })
        .collect();
    let mut unaligned_store = AlignedPad([0_u8; 24 * 4 + 1]);
    let f32_bytes: Vec<u8> = f32_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
    unaligned_store.0[1..].copy_from_slice(&f32_bytes);
    let f32_chunk = make_chunk(6, 4, 1, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
    let mut enc_unaligned = Vec::new();
    encode_lerc(&unaligned_store.0[1..], &mut enc_unaligned, &f32_chunk, &cfg, &mut tracker).unwrap();
    let enc_unaligned_cap = enc_unaligned.capacity();
    let mut dec_unaligned = vec![0_u8; 24 * 4];
    decode_lerc(&enc_unaligned, &mut dec_unaligned, &f32_chunk, &cfg, &mut tracker).unwrap();
    drop(enc_unaligned);
    tracker.record_free(enc_unaligned_cap);

    let mut tight_f32_mask = tracker_with_limits(0, 8);
    assert!(matches!(
        encode_lerc(
            &unaligned_store.0[1..],
            &mut Vec::new(),
            &f32_chunk,
            &cfg,
            &mut tight_f32_mask
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let mut tight_f32_align = tracker_with_limits(0, 24);
    assert!(matches!(
        encode_lerc(
            &unaligned_store.0[1..],
            &mut Vec::new(),
            &f32_chunk,
            &cfg,
            &mut tight_f32_align
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tight_f32_align.current_cumulated(), 0);

    // Mixed per-band f32 NaN encode & decode OOM paths (`PlanarBands` mask + `alloc_aligned_u64`).
    let w = 5_u32;
    let h = 5_u32;
    let planar_chunk = make_chunk(w, h, 3, 32, SAMPLEFORMAT_IEEEFP, PLANARCONFIG_CONTIG);
    let mut mixed_vals = Vec::with_capacity((w * h * 3) as usize);
    for px in 0..(w * h) {
        for b in 0..3 {
            if (px + b) % 5 == 0 {
                mixed_vals.push(f32::NAN);
            } else {
                mixed_vals.push(px as f32);
            }
        }
    }
    let mixed_bytes: Vec<u8> = mixed_vals.iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut tight_planar_mask = tracker_with_limits(0, 16);
    assert!(matches!(
        encode_lerc(
            &mixed_bytes,
            &mut Vec::new(),
            &planar_chunk,
            &cfg,
            &mut tight_planar_mask
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let mut tight_planar_enc = tracker_with_limits(0, 100);
    assert!(matches!(
        encode_lerc(
            &mixed_bytes,
            &mut Vec::new(),
            &planar_chunk,
            &cfg,
            &mut tight_planar_enc
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tight_planar_enc.current_cumulated(), 0);

    let mut mixed_enc = Vec::new();
    encode_lerc(&mixed_bytes, &mut mixed_enc, &planar_chunk, &cfg, &mut tracker).unwrap();
    let mixed_enc_cap = mixed_enc.capacity();
    // 320 >= expected_bytes (300) and >= mask_len (75), but < 75 + aligned_u64(304).
    let mut tight_planar_dec = tracker_with_limits(0, 320);
    let mut mixed_dec_out = vec![0_u8; mixed_bytes.len()];
    assert!(matches!(
        decode_lerc(
            &mixed_enc,
            &mut mixed_dec_out,
            &planar_chunk,
            &cfg,
            &mut tight_planar_dec
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tight_planar_dec.current_cumulated(), 0);
    drop(mixed_enc);
    tracker.record_free(mixed_enc_cap);

    // Unassociated 0/255 alpha encode & decode OOM paths (`color_buf` + `mask_buf` + DEFLATE blob guard).
    let aw = 8_u32;
    let ah = 4_u32;
    let alpha_dir = CodecDirSnapshot {
        extra_samples: vec![EXTRASAMPLE_UNASSALPHA],
        ..make_dir(aw, ah, 4, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG)
    };
    let alpha_chunk = make_chunk(aw, ah, 4, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
    let mut rgba = vec![0_u8; (aw * ah * 4) as usize];
    for px in 0..(aw * ah) as usize {
        rgba[px * 4] = px as u8;
        rgba[px * 4 + 3] = if px % 2 == 0 { 0 } else { 255 };
    }
    def_codec
        .vset_field(
            TIFFTAG_LERC_ADD_COMPRESSION,
            CodecFieldVal::U32(LERC_ADD_COMPRESSION_DEFLATE as u32),
        )
        .unwrap();
    def_codec.setup_encode(&alpha_dir).unwrap();
    def_codec.pre_encode(0, &alpha_dir).unwrap();
    let mut tight_alpha_color = tracker_with_limits(0, 16);
    assert!(matches!(
        def_codec.encode_chunk(&rgba, &mut Vec::new(), &alpha_chunk, &mut tight_alpha_color),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let mut tight_alpha_enc = tracker_with_limits(0, 100);
    assert!(matches!(
        def_codec.encode_chunk(&rgba, &mut Vec::new(), &alpha_chunk, &mut tight_alpha_enc),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tight_alpha_enc.current_cumulated(), 0);

    let mut alpha_enc = Vec::new();
    def_codec
        .encode_chunk(&rgba, &mut alpha_enc, &alpha_chunk, &mut tracker)
        .unwrap();
    let alpha_enc_cap = alpha_enc.capacity();
    let mut io = NoopCodecIoContext::new();
    def_codec.setup_decode(&alpha_dir, &mut io).unwrap();
    def_codec.pre_decode(0, &alpha_dir).unwrap();
    let mut tight_alpha_dec = tracker_with_limits(190, 190);
    let mut alpha_dec_out = vec![0_u8; rgba.len()];
    assert!(matches!(
        def_codec.decode_chunk(&alpha_enc, &mut alpha_dec_out, &alpha_chunk, &mut tight_alpha_dec),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tight_alpha_dec.current_cumulated(), 0);
    drop(alpha_enc);
    tracker.record_free(alpha_enc_cap);
    assert_eq!(tracker.current_cumulated(), 0);
}
