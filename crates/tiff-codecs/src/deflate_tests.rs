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
 * IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE FOR
 * ANY SPECIAL, INCIDENTAL, INDIRECT OR CONSEQUENTIAL DAMAGES OF ANY KIND,
 * OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
 * WHETHER OR NOT ADVISED OF THE POSSIBILITY OF DAMAGE, AND ON ANY THEORY OF
 * LIABILITY, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
 * OF THIS SOFTWARE.
 */

use std::path::PathBuf;
use std::process::Command;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::TiffError;
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_DEFLATE, COMPRESSION_NONE, DEFLATE_SUBCODEC_LIBDEFLATE,
    DEFLATE_SUBCODEC_ZLIB, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, PREDICTOR_FLOATINGPOINT,
    PREDICTOR_HORIZONTAL, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_UINT,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_DEFLATE_SUBCODEC, TIFFTAG_IMAGELENGTH,
    TIFFTAG_IMAGEWIDTH, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR,
    TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_ZIPQUALITY,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, NoopCodecIoContext};
use tiff_io::{FileIo, NoopDiagnosticHandler, TagValue};

use super::{
    encode_to_spare, non_null_handle, DeflateCodec, DeflateSubCodec, LibdeflateCompressorGuard,
};
use crate::codec::{ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::pipeline::TiffPipeline;
use crate::registry::CodecRegistry;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "libtiff_rs_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self { path: dir }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn dir_snapshot(predictor: u16, sample_format: u16, bps: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        width: 16,
        length: 16,
        bits_per_sample: bps,
        samples_per_pixel: 3,
        sample_format,
        compression: COMPRESSION_ADOBE_DEFLATE,
        predictor,
        ..CodecDirSnapshot::default()
    }
}

fn chunk_info(expected_decoded_bytes: usize) -> ChunkInfo {
    ChunkInfo {
        expected_decoded_bytes,
        ..ChunkInfo::default()
    }
}

fn tracker_unlimited() -> AllocTracker {
    AllocTracker::new(&OpenOptions::default())
}

fn tracker_with_single(limit: usize) -> AllocTracker {
    AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(limit))
}

fn custom_deflate_registry() -> CodecRegistry {
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(DeflateCodec::adobe_deflate()));
    reg.register_codec(Box::new(DeflateCodec::legacy_deflate()));
    reg
}

fn read_all_strips(
    pipe: &mut TiffPipeline,
    width: u32,
    height: u32,
    spp: u16,
    bps: u16,
    rps: u32,
) -> Vec<u8> {
    let row_bytes = (width as usize) * (spp as usize) * (bps as usize / 8);
    let mut out = vec![0u8; (height as usize) * row_bytes];
    let strip_bytes = (rps as usize) * row_bytes;
    let n_strips = height.div_ceil(rps);
    for s in 0..n_strips {
        let start = (s as usize) * strip_bytes;
        let end = (start + strip_bytes).min(out.len());
        let n = pipe.read_encoded_strip(s, &mut out[start..end]).unwrap();
        assert_eq!(n, end - start);
    }
    out
}

#[test]
fn scheme_identity_clone_debug_cleanup() {
    let adobe = DeflateCodec::adobe_deflate();
    assert_eq!(adobe.scheme(), COMPRESSION_ADOBE_DEFLATE);
    assert_eq!(adobe.name(), "AdobeDeflate");
    assert!(adobe.supports_predictor());
    assert!(!adobe.codec_fields().is_empty());
    assert_eq!(adobe.zip_quality(), -1);
    assert_eq!(adobe.subcodec(), DeflateSubCodec::Libdeflate);

    let legacy = DeflateCodec::legacy_deflate();
    assert_eq!(legacy.scheme(), COMPRESSION_DEFLATE);
    assert_eq!(legacy.name(), "Deflate");

    let err = DeflateCodec::new(COMPRESSION_NONE).unwrap_err();
    assert!(matches!(err, TiffError::Codec { scheme: 1, .. }));

    let mut cloned = adobe.clone();
    cloned.set_max_ratio(4096);
    assert!(format!("{cloned:?}").contains("DeflateCodec"));
    let boxed = cloned.clone_codec();
    assert_eq!(boxed.scheme(), COMPRESSION_ADOBE_DEFLATE);

    let dir = dir_snapshot(PREDICTOR_NONE, SAMPLEFORMAT_UINT, 8);
    assert_eq!(cloned.max_compression_ratio(&dir), 1032);
    assert_eq!(cloned.vget_field(TIFFTAG_PREDICTOR), None);
    cloned.setup_encode(&dir).unwrap();
    assert_eq!(cloned.vget_field(TIFFTAG_PREDICTOR), None);
    let mut io = NoopCodecIoContext::default();
    cloned.setup_decode(&dir, &mut io).unwrap();
    assert_eq!(cloned.vget_field(TIFFTAG_PREDICTOR), None);
    cloned.pre_encode(0, &dir).unwrap();
    cloned.pre_decode(0, &dir).unwrap();
    let mut tmp = Vec::new();
    let mut tracker = tracker_unlimited();
    cloned
        .encode_chunk(b"hello", &mut tmp, &chunk_info(5), &mut tracker)
        .unwrap();
    assert!(format!("{cloned:?}").contains("has_libdeflate_enc: true"));
    cloned
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
        .unwrap();
    assert_eq!(
        cloned.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
    );
    cloned.cleanup();
    assert_eq!(cloned.vget_field(TIFFTAG_PREDICTOR), None);
    assert!(format!("{cloned:?}").contains("has_libdeflate_enc: false"));
    assert!(cloned
        .setup_encode(&dir_snapshot(99, SAMPLEFORMAT_UINT, 8))
        .is_err());
}

#[test]
fn field_validation_and_recreation() {
    let mut codec = DeflateCodec::adobe_deflate();

    // Valid zip quality values via I32 / U16 / U32
    assert!(codec
        .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(-1))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_ZIPQUALITY),
        Some(CodecFieldVal::I32(-1))
    );
    assert!(codec
        .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::U16(9))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::U32(12))
        .unwrap());
    // Setting identical quality keeps state cleanly.
    assert!(codec
        .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(12))
        .unwrap());
    assert_eq!(codec.zip_quality(), 12);

    // Invalid zip qualities
    for bad in [
        CodecFieldVal::I32(-2),
        CodecFieldVal::I32(13),
        CodecFieldVal::U32(u32::MAX),
        CodecFieldVal::F64(6.0),
    ] {
        assert!(matches!(
            codec.vset_field(TIFFTAG_ZIPQUALITY, bad),
            Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ZIPQUALITY,
                ..
            })
        ));
    }

    // Subcodec switching
    assert!(codec
        .vset_field(
            TIFFTAG_DEFLATE_SUBCODEC,
            CodecFieldVal::I32(DEFLATE_SUBCODEC_ZLIB)
        )
        .unwrap());
    assert_eq!(codec.subcodec(), DeflateSubCodec::Zlib);
    assert_eq!(
        codec.vget_field(TIFFTAG_DEFLATE_SUBCODEC),
        Some(CodecFieldVal::I32(DEFLATE_SUBCODEC_ZLIB))
    );
    assert!(codec
        .vset_field(
            TIFFTAG_DEFLATE_SUBCODEC,
            CodecFieldVal::I32(DEFLATE_SUBCODEC_LIBDEFLATE)
        )
        .unwrap());
    assert!(matches!(
        codec.vset_field(TIFFTAG_DEFLATE_SUBCODEC, CodecFieldVal::I32(7)),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_DEFLATE_SUBCODEC,
            ..
        })
    ));
    assert!(matches!(
        codec.vset_field(TIFFTAG_DEFLATE_SUBCODEC, CodecFieldVal::F64(1.0)),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_DEFLATE_SUBCODEC,
            ..
        })
    ));

    // Predictor validation
    assert!(codec
        .vset_field(
            TIFFTAG_PREDICTOR,
            CodecFieldVal::U16(PREDICTOR_HORIZONTAL)
        )
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
    );
    assert!(matches!(
        codec.vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::I32(-1)),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_PREDICTOR,
            ..
        })
    ));
    assert!(matches!(
        codec.vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::F64(1.0)),
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_PREDICTOR,
            ..
        })
    ));
    assert!(codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::I32(99))
        .is_err());

    // Unknown tags
    assert!(!codec.vset_field(99999, CodecFieldVal::I32(1)).unwrap());
    assert_eq!(codec.vget_field(99999), None);
}

#[test]
fn setup_predictor_checks() {
    let mut codec = DeflateCodec::adobe_deflate();
    let mut io = NoopCodecIoContext::default();

    for bps in [8u16, 16, 32, 64] {
        let dir = dir_snapshot(PREDICTOR_HORIZONTAL, SAMPLEFORMAT_UINT, bps);
        codec.setup_encode(&dir).unwrap();
        codec.setup_decode(&dir, &mut io).unwrap();
    }
    let bad_horiz = dir_snapshot(PREDICTOR_HORIZONTAL, SAMPLEFORMAT_UINT, 4);
    assert!(matches!(
        codec.setup_encode(&bad_horiz),
        Err(TiffError::Unsupported(_))
    ));

    for bps in [16u16, 24, 32, 64] {
        let dir = dir_snapshot(PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_IEEEFP, bps);
        codec.setup_encode(&dir).unwrap();
    }
    let bad_fp_fmt = dir_snapshot(PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_UINT, 32);
    assert!(matches!(
        codec.setup_encode(&bad_fp_fmt),
        Err(TiffError::Unsupported(_))
    ));
    let bad_fp_bps = dir_snapshot(PREDICTOR_FLOATINGPOINT, SAMPLEFORMAT_IEEEFP, 8);
    assert!(matches!(
        codec.setup_decode(&bad_fp_bps, &mut io),
        Err(TiffError::Unsupported(_))
    ));
}

#[test]
fn roundtrip_levels_subcodecs_and_reuse() {
    let payload: Vec<u8> = (0..16384u32)
        .map(|i| ((i * 37) ^ (i >> 5)) as u8)
        .collect();
    let mut tracker = tracker_unlimited();
    let mut io = NoopCodecIoContext::default();
    let dir = dir_snapshot(PREDICTOR_NONE, SAMPLEFORMAT_UINT, 8);
    let info = chunk_info(payload.len());

    // Encode & decode across levels using libdeflate and zlib_raw, reusing handles.
    let mut enc_codec = DeflateCodec::adobe_deflate();
    let mut dec_codec = DeflateCodec::adobe_deflate();
    enc_codec.setup_encode(&dir).unwrap();
    dec_codec.setup_decode(&dir, &mut io).unwrap();

    // Quality mapping parity (`tif_zip.c:436-440`): -1 -> 7, 1..=5 -> q, 6..=9 -> q + 1, 10..=12 -> q.
    assert_eq!(DeflateCodec::effective_libdeflate_level(-1), 7);
    assert_eq!(DeflateCodec::effective_libdeflate_level(1), 1);
    assert_eq!(DeflateCodec::effective_libdeflate_level(5), 5);
    assert_eq!(DeflateCodec::effective_libdeflate_level(6), 7);
    assert_eq!(DeflateCodec::effective_libdeflate_level(9), 10);
    assert_eq!(DeflateCodec::effective_libdeflate_level(12), 12);

    // `zipquality == 0` under default Libdeflate subcodec routes encoding to zlib level 0 (stored blocks).
    enc_codec
        .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(0))
        .unwrap();
    enc_codec
        .vset_field(
            TIFFTAG_DEFLATE_SUBCODEC,
            CodecFieldVal::I32(DEFLATE_SUBCODEC_LIBDEFLATE),
        )
        .unwrap();
    let mut q0_bytes = Vec::new();
    enc_codec
        .encode_chunk(b"ABCDEF", &mut q0_bytes, &chunk_info(6), &mut tracker)
        .unwrap();
    assert_eq!(&q0_bytes[..3], &[0x78, 0x01, 0x01]);
    assert_eq!(enc_codec.subcodec(), DeflateSubCodec::Libdeflate);

    for &level in &[-1i32, 0, 1, 6, 9, 12] {
        enc_codec
            .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(level))
            .unwrap();
        enc_codec
            .vset_field(
                TIFFTAG_DEFLATE_SUBCODEC,
                CodecFieldVal::I32(DEFLATE_SUBCODEC_LIBDEFLATE),
            )
            .unwrap();
        let mut compressed = vec![0xCC; 3];
        enc_codec
            .encode_chunk(&payload, &mut compressed, &info, &mut tracker)
            .unwrap();
        assert_eq!(&compressed[..3], &[0xCC, 0xCC, 0xCC]);
        let compressed = &compressed[3..];

        // Decode with Libdeflate
        dec_codec
            .vset_field(
                TIFFTAG_DEFLATE_SUBCODEC,
                CodecFieldVal::I32(DEFLATE_SUBCODEC_LIBDEFLATE),
            )
            .unwrap();
        let mut out = vec![0u8; payload.len()];
        let n = dec_codec
            .decode_chunk(compressed, &mut out, &info, &mut tracker)
            .unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(out, payload);

        // Decode with Zlib fallback
        dec_codec
            .vset_field(
                TIFFTAG_DEFLATE_SUBCODEC,
                CodecFieldVal::I32(DEFLATE_SUBCODEC_ZLIB),
            )
            .unwrap();
        let mut out_z = vec![0u8; payload.len()];
        let nz = dec_codec
            .decode_chunk(compressed, &mut out_z, &info, &mut tracker)
            .unwrap();
        assert_eq!(nz, payload.len());
        assert_eq!(out_z, payload);
    }

    // Encode via Zlib (including level 12 clamping -> 9 and level -1) & decode via Libdeflate.
    enc_codec
        .vset_field(
            TIFFTAG_DEFLATE_SUBCODEC,
            CodecFieldVal::I32(DEFLATE_SUBCODEC_ZLIB),
        )
        .unwrap();
    enc_codec.setup_encode(&dir).unwrap();
    dec_codec.setup_decode(&dir, &mut io).unwrap();

    for &level in &[-1i32, 1, 9, 12] {
        enc_codec
            .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(level))
            .unwrap();
        let mut compressed = Vec::new();
        enc_codec
            .encode_chunk(&payload, &mut compressed, &info, &mut tracker)
            .unwrap();

        dec_codec
            .vset_field(
                TIFFTAG_DEFLATE_SUBCODEC,
                CodecFieldVal::I32(DEFLATE_SUBCODEC_LIBDEFLATE),
            )
            .unwrap();
        let mut out = vec![0u8; payload.len()];
        let n = dec_codec
            .decode_chunk(&compressed, &mut out, &info, &mut tracker)
            .unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(out, payload);
    }
}

#[test]
fn trailing_bytes_overlong_strip_and_error_paths() {
    let mut enc = DeflateCodec::legacy_deflate();
    let mut dec = DeflateCodec::legacy_deflate();
    let mut tracker = tracker_unlimited();

    let part1 = b"Hello multi-member zlib stream part 1! ";
    let part2 = b"And second concatenated member!";
    let mut c1 = Vec::new();
    let mut c2 = Vec::new();
    enc.encode_chunk(part1, &mut c1, &chunk_info(part1.len()), &mut tracker)
        .unwrap();
    enc.encode_chunk(part2, &mut c2, &chunk_info(part2.len()), &mut tracker)
        .unwrap();

    // Stops cleanly after the first complete zlib stream and ignores trailing members or garbage (`tif_zip.c`).
    let mut combined = Vec::new();
    combined.extend_from_slice(&c1);
    combined.extend_from_slice(&c2);
    let expected = [part1.as_slice(), part2.as_slice()].concat();
    let mut bad_tail = c1.clone();
    bad_tail.extend_from_slice(&[0xff, 0x00, 0x11, 0x22]);

    for sub in [DEFLATE_SUBCODEC_LIBDEFLATE, DEFLATE_SUBCODEC_ZLIB] {
        dec.vset_field(TIFFTAG_DEFLATE_SUBCODEC, CodecFieldVal::I32(sub))
            .unwrap();

        let mut out = vec![0u8; expected.len()];
        let n = dec
            .decode_chunk(&combined, &mut out, &chunk_info(part1.len()), &mut tracker)
            .unwrap();
        assert_eq!(n, part1.len());
        assert_eq!(&out[..n], part1);

        let mut out_bad_tail = vec![0u8; expected.len()];
        let n_tail = dec
            .decode_chunk(&bad_tail, &mut out_bad_tail, &chunk_info(part1.len()), &mut tracker)
            .unwrap();
        assert_eq!(n_tail, part1.len());
        assert_eq!(&out_bad_tail[..n_tail], part1);

        // Stream longer than strip fills `out` cleanly via prefix extraction without erroring.
        let small_len = part1.len() - 5;
        let mut small = vec![0u8; small_len];
        let n_overlong = dec
            .decode_chunk(&c1, &mut small, &chunk_info(small_len), &mut tracker)
            .unwrap();
        assert_eq!(n_overlong, small_len);
        assert_eq!(&small[..], &part1[..small_len]);

        // Caller buffer smaller than `expected_decoded_bytes` still fails capacity check.
        assert!(dec
            .decode_chunk(&c1, &mut small, &chunk_info(part1.len()), &mut tracker)
            .is_err());

        // Genuine truncated stream still fails closed.
        let mut trunc_out = vec![0u8; part1.len()];
        assert!(dec
            .decode_chunk(&c1[..c1.len() - 4], &mut trunc_out, &chunk_info(part1.len()), &mut tracker)
            .is_err());
    }

    // Empty input edge cases for both subcodecs.
    for sub in [DEFLATE_SUBCODEC_LIBDEFLATE, DEFLATE_SUBCODEC_ZLIB] {
        dec.vset_field(TIFFTAG_DEFLATE_SUBCODEC, CodecFieldVal::I32(sub))
            .unwrap();
        let ok0 = dec
            .decode_chunk(&[], &mut [], &chunk_info(0), &mut tracker)
            .unwrap();
        assert_eq!(ok0, 0);
        let mut nonempty = [0u8; 4];
        assert!(dec
            .decode_chunk(&[], &mut nonempty, &chunk_info(4), &mut tracker)
            .is_err());
    }

    // Corrupt single-member zlib input falls back and rejects cleanly.
    dec.vset_field(
        TIFFTAG_DEFLATE_SUBCODEC,
        CodecFieldVal::I32(DEFLATE_SUBCODEC_LIBDEFLATE),
    )
    .unwrap();
    let mut out_err = [0u8; 32];
    assert!(dec
        .decode_chunk(&[0x00, 0x01, 0x02, 0x03], &mut out_err, &chunk_info(32), &mut tracker)
        .is_err());

    // Mid-loop bomb guard check and fallback_zlib_decode Ok & Bomb coverage.
    let zeros = vec![0u8; 30_000];
    let mut c_zeros = Vec::new();
    enc.encode_chunk(&zeros, &mut c_zeros, &chunk_info(zeros.len()), &mut tracker)
        .unwrap();
    let mut padded_zeros = c_zeros.clone();
    padded_zeros.extend_from_slice(&[0u8; 100]);
    dec.set_max_ratio(500);
    let mut out_zeros = vec![0u8; zeros.len()];
    assert!(matches!(
        dec.decode_chunk(&padded_zeros, &mut out_zeros, &chunk_info(zeros.len()), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    let mut ok_fb = vec![0u8; part1.len()];
    assert_eq!(
        dec.fallback_zlib_decode(
            &c1,
            &mut ok_fb,
            0,
            c1.len(),
            CompressionBombGuard::new(2048, part1.len()),
        )
        .unwrap(),
        part1.len()
    );
    assert!(matches!(
        dec.fallback_zlib_decode(
            &c1,
            &mut ok_fb,
            10,
            1,
            CompressionBombGuard::new(10, 20),
        ),
        Err(TiffError::CompressionBomb { .. })
    ));
    dec.set_max_ratio(2048);

    // CompressionBombGuard check before decompressing AND clamped slice on expected_decoded_bytes == 0.
    let huge = chunk_info(10 * 1024 * 1024);
    let mut big_out = vec![0u8; 10 * 1024 * 1024];
    assert!(matches!(
        dec.decode_chunk(&c1[..4], &mut big_out, &huge, &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));

    dec.set_max_ratio(2);
    let limit = c_zeros.len() * 2;
    let mut sentinel_out = vec![0xAA_u8; zeros.len()];
    assert!(matches!(
        dec.decode_chunk(&c_zeros, &mut sentinel_out, &chunk_info(0), &mut tracker),
        Err(TiffError::CompressionBomb { .. })
    ));
    assert!(sentinel_out[limit..].iter().all(|&b| b == 0xAA));
    dec.set_max_ratio(2048);

    // AllocTracker limit during encode_chunk + encode_to_spare rollback on encode error.
    let mut prefixed = vec![0x55_u8; 3];
    assert!(encode_to_spare(&mut prefixed, 16, &mut tracker, "test", &mut |_| {
        Err(TiffError::Codec {
            scheme: COMPRESSION_ADOBE_DEFLATE,
            message: "synthetic encode failure".to_string(),
        })
    })
    .is_err());
    assert_eq!(prefixed, vec![0x55_u8; 3]);
    for sub in [DEFLATE_SUBCODEC_LIBDEFLATE, DEFLATE_SUBCODEC_ZLIB] {
        enc.vset_field(TIFFTAG_DEFLATE_SUBCODEC, CodecFieldVal::I32(sub))
            .unwrap();
        let mut tight = tracker_with_single(4);
        let mut tight_out = Vec::new();
        assert!(matches!(
            enc.encode_chunk(part1, &mut tight_out, &chunk_info(part1.len()), &mut tight),
            Err(TiffError::AllocationLimitExceeded { .. })
        ));
    }

    // Direct FFI allocation / insufficient buffer guards.
    assert!(non_null_handle(null_mut::<u8>(), "null_test").is_err());
    assert!(LibdeflateCompressorGuard::new(-1).is_err());
    let mut guard = LibdeflateCompressorGuard::new(6).unwrap();
    let mut tiny = [0u8; 1];
    assert!(guard.compress_into(part1, &mut tiny).is_err());
}

#[test]
fn differential_vs_tiffcp_roundtrips() {
    let dir = TempDirGuard::new("deflate_diff");
    let reg = custom_deflate_registry();

    // 1. Write 8-bit RGB image with horizontal predictor=2 and AdobeDeflate from Rust -> tiffcp -c none -> verify!
    let width = 32u32;
    let height = 24u32;
    let rgb: Vec<u8> = (0..(width * height * 3))
        .map(|i| ((i * 29 + 7) % 251) as u8)
        .collect();

    let rust_zip_p2 = dir.path.join("rust_zip_p2.tif");
    {
        let io = FileIo::open_str(&rust_zip_p2, "w").unwrap();
        let mut pipe = TiffPipeline::create_with_registry(Box::new(io), "w", reg.clone()).unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![width]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![height]))
            .unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_UINT]))
            .unwrap();
        pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![8]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_COMPRESSION,
            TagValue::Short(vec![COMPRESSION_ADOBE_DEFLATE]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PREDICTOR,
            TagValue::Short(vec![PREDICTOR_HORIZONTAL]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ZIPQUALITY, TagValue::SLong(vec![9]))
            .unwrap();

        for strip in 0..3u32 {
            let s = (strip as usize) * 8 * (width as usize) * 3;
            let e = s + 8 * (width as usize) * 3;
            pipe.write_encoded_strip(strip, &rgb[s..e]).unwrap();
        }
        pipe.flush().unwrap();
    }

    let c_uncomp = dir.path.join("c_from_rust.tif");
    let st = Command::new("/usr/bin/tiffcp")
        .args(["-c", "none"])
        .arg(&rust_zip_p2)
        .arg(&c_uncomp)
        .status()
        .expect("run tiffcp");
    assert!(st.success(), "tiffcp failed decoding Rust Deflate p2");

    {
        let io = FileIo::open_str(&c_uncomp, "r").unwrap();
        let mut pipe = TiffPipeline::open_with_options(
            Box::new(io),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        let decoded = read_all_strips(&mut pipe, width, height, 3, 8, 8);
        assert_eq!(decoded, rgb);
    }

    // 2. Compress with tiffcp (-c zip, -c zip:2:p9, -c zip:s0) -> decode in Rust!
    for opt in ["zip", "zip:2:p9", "zip:s0"] {
        let c_zip = dir.path.join(format!("c_{}.tif", opt.replace(':', "_")));
        let st2 = Command::new("/usr/bin/tiffcp")
            .args(["-c", opt, "-r", "8"])
            .arg(&c_uncomp)
            .arg(&c_zip)
            .status()
            .expect("run tiffcp");
        assert!(st2.success(), "tiffcp -c {opt} failed");

        let io = FileIo::open_str(&c_zip, "r").unwrap();
        let mut pipe = TiffPipeline::open_with_options(
            Box::new(io),
            "r",
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            reg.clone(),
        )
        .unwrap();
        let decoded = read_all_strips(&mut pipe, width, height, 3, 8, 8);
        assert_eq!(decoded, rgb, "mismatch for tiffcp -c {opt}");
    }

    // 3. Floating-point predictor 3 (f32 RGB) bidirectional vs tiffcp -c zip:3!
    let f32_bytes: Vec<u8> = (0..(16 * 16 * 3))
        .flat_map(|i| ((i as f32) * 0.125 + 1.5).to_le_bytes())
        .collect();
    let rust_f32_zip = dir.path.join("rust_f32_zip_p3.tif");
    {
        let io = FileIo::open_str(&rust_f32_zip, "w").unwrap();
        let mut pipe = TiffPipeline::create_with_registry(Box::new(io), "w", reg.clone()).unwrap();
        pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]))
            .unwrap();
        pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]))
            .unwrap();
        pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![32]))
            .unwrap();
        pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![SAMPLEFORMAT_IEEEFP]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![PLANARCONFIG_CONTIG]),
        )
        .unwrap();
        pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16]))
            .unwrap();
        pipe.set_field(
            TIFFTAG_COMPRESSION,
            TagValue::Short(vec![COMPRESSION_ADOBE_DEFLATE]),
        )
        .unwrap();
        pipe.set_field(
            TIFFTAG_PREDICTOR,
            TagValue::Short(vec![PREDICTOR_FLOATINGPOINT]),
        )
        .unwrap();
        pipe.write_encoded_strip(0, &f32_bytes).unwrap();
        pipe.flush().unwrap();
    }

    let c_f32_uncomp = dir.path.join("c_f32_none.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "none"])
        .arg(&rust_f32_zip)
        .arg(&c_f32_uncomp)
        .status()
        .unwrap()
        .success());

    let c_f32_zip = dir.path.join("c_f32_zip_p3.tif");
    assert!(Command::new("/usr/bin/tiffcp")
        .args(["-c", "zip:3"])
        .arg(&c_f32_uncomp)
        .arg(&c_f32_zip)
        .status()
        .unwrap()
        .success());

    let io = FileIo::open_str(&c_f32_zip, "r").unwrap();
    let mut pipe = TiffPipeline::open_with_options(
        Box::new(io),
        "r",
        OpenOptions::default(),
        Arc::new(NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    let round_f32 = read_all_strips(&mut pipe, 16, 16, 3, 32, 16);
    assert_eq!(round_f32, f32_bytes);
}
