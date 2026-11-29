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
    COMPRESSION_LERC, LERC_ADD_COMPRESSION_DEFLATE, LERC_ADD_COMPRESSION_NONE,
    LERC_ADD_COMPRESSION_ZSTD, LERC_VERSION_2_4, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_RGB,
    PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT,
    SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_IMAGELENGTH,
    TIFFTAG_IMAGEWIDTH, TIFFTAG_LERC_ADD_COMPRESSION, TIFFTAG_LERC_MAXZERROR,
    TIFFTAG_LERC_PARAMETERS, TIFFTAG_LERC_VERSION, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG,
    TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_ZIPQUALITY,
    TIFFTAG_ZSTD_LEVEL,
};
use tiff_io::codec_hooks::NoopCodecIoContext;
use tiff_io::stream::{FileIo, MemoryIo, NoopDiagnosticHandler};
use tiff_io::tag_value::TagValue;

use super::*;
use crate::pipeline::TiffPipeline;
use crate::registry::CodecRegistry;

#[repr(C)]
struct ZstdCCtx {
    _private: [u8; 0],
}

extern "C" {
    fn ZSTD_createCCtx() -> *mut ZstdCCtx;
    fn ZSTD_freeCCtx(cctx: *mut ZstdCCtx) -> usize;
    fn ZSTD_compressStream(
        zcs: *mut ZstdCCtx,
        output: *mut ZstdOutBuffer,
        input: *mut ZstdInBuffer,
    ) -> usize;
    fn ZSTD_endStream(zcs: *mut ZstdCCtx, output: *mut ZstdOutBuffer) -> usize;
}

struct ZstdCCtxGuard(*mut ZstdCCtx);

impl Drop for ZstdCCtxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `ZSTD_createCCtx` and is freed once.
            unsafe {
                let _ = ZSTD_freeCCtx(self.0);
            }
        }
    }
}

fn zstd_stream_unknown_size(input: &[u8]) -> Vec<u8> {
    // SAFETY: `ZSTD_createCCtx` takes no arguments and returns a valid context or null.
    let guard = ZstdCCtxGuard(unsafe { ZSTD_createCCtx() });
    assert!(!guard.0.is_null());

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
        let rc = unsafe { ZSTD_compressStream(guard.0, &mut out_buf, &mut in_buf) };
        // SAFETY: `ZSTD_isError` checks error status by value.
        assert_eq!(unsafe { ZSTD_isError(rc) }, 0);
    }
    loop {
        // SAFETY: Context and buffer bounds are valid.
        let rc = unsafe { ZSTD_endStream(guard.0, &mut out_buf) };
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

    let null_dctx = ZstdDCtxGuard(ptr::null_mut());
    drop(null_dctx);

    let mut tracker = tracker_with_limits(2048, 4096);
    tracker.record_alloc(1000, LERC_MODULE).unwrap();
    assert!(compute_lerc_blob_cap(512, &tracker) <= 2048);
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
        (TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(10)),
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
    zstd_compress_into(&huge_payload, 1, &mut big_zstd, &mut tracker).unwrap();
    let err = zstd_decompress_bounded(&big_zstd, 4096, &mut tracker).unwrap_err();
    assert!(matches!(err, TiffError::CompressionBomb { .. }));

    // Valid Zstd unknown-size frame header followed by invalid block header triggers
    // `ZSTD_decompressStream` error cleanup (`check_zstd_res` + `free_vec_bytes`).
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

    // Tight AllocTracker inside `zstd_compress_into` fails cleanly before compressing.
    let mut zstd_oom_tracker = tracker_with_limits(4, 4);
    assert!(matches!(
        zstd_compress_into(&raw, 1, &mut Vec::new(), &mut zstd_oom_tracker),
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
        zstd_decompress_bounded(&unknown_huge_zstd, 4096, &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));

    let mut small_cum = tracker_with_limits(0, 1024);
    assert!(matches!(
        zstd_decompress_bounded(&unknown_huge_zstd, 64 * 1024, &mut small_cum),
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
    assert!(codec.vget_field(TIFFTAG_LERC_PARAMETERS).is_none());

    let mut io = NoopCodecIoContext::new();
    let valid_dir = make_dir(16, 16, 3, 8, SAMPLEFORMAT_UINT, PLANARCONFIG_CONTIG);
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

    let cloned = codec.clone_codec();
    assert_eq!(cloned.scheme(), COMPRESSION_LERC);

    codec.cleanup();
    assert!(codec.vget_field(TIFFTAG_LERC_PARAMETERS).is_none());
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
    if !status.status.success() {
        return;
    }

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
    if be_out.status.success() {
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
}
